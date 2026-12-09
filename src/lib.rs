//! SigmaOS-dpkg-repack — dpkg-repack(1)-compatible repackager.
//!
//! Rebuilds a `.deb` archive from an *installed* package: reads the
//! package stanza from `var/lib/dpkg/status`, the file list from
//! `var/lib/dpkg/info/<pkg>.list`, packs the payload as a `ustar` archive,
//! adds a `control.tar` (control fields + `md5sums` when present), and
//! wraps everything in a Debian `ar` archive.
//!
//! The dpkg root defaults to `/` and can be redirected with
//! `SIGMAOS_DPKG_ROOT` (used by tests and containers).
//!
//! Part of the SigmaOS multi-repository component ecosystem. This crate
//! declares its interface in `COMPONENT.toml` (`provides` / `depends_on`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Errors raised by this component.
#[derive(Debug, thiserror::Error)]
pub enum ComponentError {
    /// I/O failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Package not installed / stanza missing.
    #[error("package '{0}' is not installed (no stanza in dpkg status)")]
    NotInstalled(String),
    /// Missing `.list` file for an installed package.
    #[error("missing info file for '{0}'")]
    MissingInfo(String),
    /// Archive member name too long for ustar.
    #[error("path too long for ustar: {0}")]
    NameTooLong(String),
    /// Invalid usage.
    #[error("{0}")]
    Usage(String),
}

/// Result alias.
pub type ComponentResult<T> = Result<T, ComponentError>;

/// dpkg database root (`/` normally, fixture dir in tests).
#[derive(Debug, Clone)]
pub struct DpkgRoot {
    /// Filesystem prefix; dpkg paths are resolved under it.
    pub root: PathBuf,
}

impl DpkgRoot {
    /// Root from `SIGMAOS_DPKG_ROOT` or `/`.
    pub fn from_env() -> Self {
        Self {
            root: std::env::var("SIGMAOS_DPKG_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/")),
        }
    }

    fn status_path(&self) -> PathBuf {
        self.root.join("var/lib/dpkg/status")
    }

    fn info_path(&self, pkg: &str, suffix: &str) -> PathBuf {
        self.root.join(format!("var/lib/dpkg/info/{pkg}.{suffix}"))
    }
}

/// A parsed `Package:` stanza from dpkg status (field -> value).
pub type Stanza = Vec<(String, String)>;

/// Parse dpkg status text into stanzas (paragraphs separated by blank
/// lines), returning `(package-name, fields)` pairs.
pub fn parse_status(text: &str) -> Vec<(String, Stanza)> {
    let mut out = Vec::new();
    let mut fields: Stanza = Vec::new();
    let mut cur_name = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !cur_name.is_empty() {
                out.push((cur_name.clone(), std::mem::take(&mut fields)));
                cur_name.clear();
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_string();
            let v = v.trim().to_string();
            if k == "Package" {
                cur_name = v.clone();
            }
            fields.push((k, v));
        }
    }
    if !cur_name.is_empty() {
        out.push((cur_name, fields));
    }
    out
}

/// Find the stanza for `pkg` in the dpkg status file.
pub fn find_stanza(root: &DpkgRoot, pkg: &str) -> ComponentResult<Stanza> {
    let text = fs::read_to_string(root.status_path())?;
    for (name, stanza) in parse_status(&text) {
        if name == pkg {
            return Ok(stanza);
        }
    }
    Err(ComponentError::NotInstalled(pkg.to_string()))
}

/// Read `<pkg>.list`: newline-separated paths relative to `/` (i.e.
/// relative to the dpkg root). Comments/blank lines skipped.
pub fn read_file_list(root: &DpkgRoot, pkg: &str) -> ComponentResult<Vec<String>> {
    let p = root.info_path(pkg, "list");
    if !p.exists() {
        return Err(ComponentError::MissingInfo(pkg.to_string()));
    }
    let text = fs::read_to_string(&p)?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect())
}

/// Fields carried into the generated `control` file, in deb-control order.
const CONTROL_FIELDS: &[&str] = &[
    "Package",
    "Source",
    "Version",
    "Architecture",
    "Maintainer",
    "Installed-Size",
    "Depends",
    "Pre-Depends",
    "Recommends",
    "Suggests",
    "Enhances",
    "Breaks",
    "Conflicts",
    "Replaces",
    "Provides",
    "Essential",
    "Section",
    "Priority",
    "Homepage",
    "Description",
    "Multi-Arch",
    "Built-Using",
    "Changes",
    "Original-Maintainer",
    "Uploaders",
];

/// Render the `control` file content for a repacked package.
pub fn render_control(stanza: &Stanza, pkg: &str) -> String {
    let mut out = String::new();
    let mut seen = std::collections::BTreeSet::new();
    for want in CONTROL_FIELDS {
        for (k, v) in stanza {
            if k == want {
                out.push_str(&format!("{k}: {v}\n"));
                seen.insert(k.clone());
            }
        }
    }
    // Any remaining fields not in the canonical order, preserving order.
    for (k, v) in stanza {
        if !seen.contains(k) && !CONTROL_FIELDS.contains(&k.as_str()) {
            out.push_str(&format!("{k}: {v}\n"));
        }
    }
    if !stanza.iter().any(|(k, _)| k == "Package") {
        out = format!("Package: {pkg}\n{out}");
    }
    out
}

// ---------------------------------------------------------------- ustar --

const TAR_BLOCK: usize = 512;

fn octal(v: u64, width: usize) -> String {
    format!("{:0width$o}", v, width = width - 1)
}

fn tar_header(
    name: &str,
    size: u64,
    mtime: u64,
    typeflag: u8,
    mode: u32,
    linkname: &str,
) -> ComponentResult<[u8; TAR_BLOCK]> {
    let mut h = [0u8; TAR_BLOCK];
    let (prefix, base) = split_tar_name(name)?;
    h[..base.len()].copy_from_slice(base.as_bytes());
    let put = |h: &mut [u8; TAR_BLOCK], off: usize, s: &str, len: usize| {
        let n = s.len().min(len);
        h[off..off + n].copy_from_slice(&s.as_bytes()[..n]);
    };
    put(&mut h, 100, &octal(mode as u64, 8), 8);
    put(&mut h, 108, "0000000", 8); // uid
    put(&mut h, 116, "0000000", 8); // gid
    put(&mut h, 124, &format!("{:011o}", size), 12);
    put(&mut h, 136, &format!("{:011o}", mtime), 12);
    // chksum filled later (spaces)
    h[156..157].copy_from_slice(&[typeflag]);
    put(&mut h, 157, linkname, 100);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    put(&mut h, 265, "root", 32); // uname
    put(&mut h, 297, "root", 32); // gname
    put(&mut h, 329, "0000000", 8); // devmajor
    put(&mut h, 337, "0000000", 8); // devminor
    if !prefix.is_empty() {
        put(&mut h, 345, &prefix, 155);
    }
    // checksum: sum of header bytes with chksum field as spaces
    for b in &mut h[148..156] {
        *b = b' ';
    }
    let sum: u64 = h.iter().map(|&b| b as u64).sum();
    let chk = format!("{:06o}\0 ", sum);
    h[148..156].copy_from_slice(chk.as_bytes());
    Ok(h)
}

fn split_tar_name(name: &str) -> ComponentResult<(String, String)> {
    if name.len() <= 100 {
        return Ok((String::new(), name.to_string()));
    }
    // Split at a '/' so base <= 100 and prefix <= 155.
    for (i, c) in name.char_indices().rev() {
        if c == '/' && name.len() - i - 1 <= 100 && i <= 155 {
            return Ok((name[..i].to_string(), name[i + 1..].to_string()));
        }
    }
    Err(ComponentError::NameTooLong(name.to_string()))
}

/// A tar member: `(arcname, typeflag, mode, data, linkname)`.
/// For symlinks (`b'2'`) `linkname` holds the target and `data` is empty;
/// for directories (`b'5'`) `data` is empty.
pub type TarMember = (String, u8, u32, Vec<u8>, String);

/// Write a ustar archive.
pub fn write_tar<W: Write>(mut w: W, members: &[TarMember]) -> ComponentResult<()> {
    for (name, typeflag, mode, data, linkname) in members {
        let size = if *typeflag == b'5' || *typeflag == b'2' {
            0
        } else {
            data.len() as u64
        };
        let mtime = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let hdr = tar_header(name, size, mtime, *typeflag, *mode, linkname)?;
        w.write_all(&hdr)?;
        if size > 0 {
            w.write_all(data)?;
            let pad = (TAR_BLOCK - (data.len() % TAR_BLOCK)) % TAR_BLOCK;
            w.write_all(&vec![0u8; pad])?;
        }
    }
    w.write_all(&vec![0u8; TAR_BLOCK * 2])?; // end-of-archive
    Ok(())
}

// ------------------------------------------------------------------ ar --

/// Write a Debian `ar` archive with the given (name, data) members.
/// Member names are stored BSD-style as `name/` padded to 16 bytes,
/// matching what `dpkg-deb` emits.
pub fn write_ar<W: Write>(mut w: W, members: &[(&str, &[u8])]) -> ComponentResult<()> {
    w.write_all(b"!<arch>\n")?;
    for (name, data) in members {
        // ar member header: 16 name + 12 mtime + 6 uid + 6 gid + 8 mode
        // + 10 size + 2 magic = 60 bytes.
        let header = format!(
            "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
            format!("{name}/"),
            "0",      // mtime
            "0",      // uid
            "0",      // gid
            "100644", // mode
            data.len(),
        );
        debug_assert_eq!(header.len(), 60);
        w.write_all(header.as_bytes())?;
        w.write_all(data)?;
        if data.len() % 2 == 1 {
            w.write_all(b"\n")?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------- repack ----

/// Collect payload members for `pkg` from the dpkg file list.
pub fn collect_payload(root: &DpkgRoot, pkg: &str) -> ComponentResult<Vec<TarMember>> {
    let list = read_file_list(root, pkg)?;
    let mut members = Vec::new();
    for rel in &list {
        let fs_path = root.root.join(rel.trim_start_matches('/'));
        let md = match fs::symlink_metadata(&fs_path) {
            Ok(m) => m,
            Err(_) => continue, // vanished file: skip like dpkg-repack
        };
        let name = rel.trim_start_matches('/').to_string();
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            md.permissions().mode() & 0o7777
        };
        if md.is_dir() {
            members.push((name, b'5', mode | 0o040000, Vec::new(), String::new()));
        } else if md.file_type().is_symlink() {
            let target = fs::read_link(&fs_path)?;
            members.push((
                name,
                b'2',
                0o120777,
                Vec::new(),
                target.to_string_lossy().into_owned(),
            ));
        } else if md.is_file() {
            members.push((
                name,
                b'0',
                0o100000 | mode,
                fs::read(&fs_path)?,
                String::new(),
            ));
        }
    }
    Ok(members)
}

/// Repack `pkg` into a `.deb` at `out_path`.
pub fn repack(root: &DpkgRoot, pkg: &str, out_path: &Path) -> ComponentResult<()> {
    let stanza = find_stanza(root, pkg)?;
    let control_text = render_control(&stanza, pkg);
    let payload = collect_payload(root, pkg)?;

    // control.tar members: control (+ md5sums if present).
    let mut control_members: Vec<TarMember> = vec![(
        "./control".to_string(),
        b'0',
        0o100644,
        control_text.into_bytes(),
        String::new(),
    )];
    let md5_path = root.info_path(pkg, "md5sums");
    if md5_path.exists() {
        control_members.push((
            "./md5sums".to_string(),
            b'0',
            0o100644,
            fs::read(&md5_path)?,
            String::new(),
        ));
    }

    let mut control_tar = Vec::new();
    write_tar(&mut control_tar, &control_members)?;
    let mut data_tar = Vec::new();
    write_tar(&mut data_tar, &payload)?;

    let mut deb = Vec::new();
    write_ar(
        &mut deb,
        &[
            ("debian-binary", b"2.0\n"),
            ("control.tar", &control_tar),
            ("data.tar", &data_tar),
        ],
    )?;
    fs::write(out_path, &deb)?;
    Ok(())
}
