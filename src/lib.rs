// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! dpkg-repack — SigmaOS package repackager.
//!
//! Rebuilds `.deb` packages from installed package data by shelling out to
//! `dpkg-query`/`dpkg-deb` exactly like upstream: the status stanza comes
//! from `dpkg-query -s`, the file list from `dpkg-query -L` (LC_ALL=C, with
//! diversion annotations), control files from `dpkg-query --control-path`,
//! payload files via `cp -p`/`cp -pd`/`cp -a`, the control file is
//! regenerated through `Dpkg::Control` field-transfer/ordering rules, and
//! non-root invocations re-exec through `fakeroot -u`.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// perl $! / diagnostics model
// ---------------------------------------------------------------------------

static LAST_ERRNO: AtomicI32 = AtomicI32::new(0);

fn record_errno(e: &std::io::Error) {
    LAST_ERRNO.store(e.raw_os_error().unwrap_or(0), Ordering::Relaxed);
}

fn clear_errno() {
    LAST_ERRNO.store(0, Ordering::Relaxed);
}

/// perl `$!` stringification (strerror of the recorded errno).
fn errno_string() -> String {
    let n = LAST_ERRNO.load(Ordering::Relaxed);
    let s = std::io::Error::from_raw_os_error(n).to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

fn is_terminal(stream: &std::io::Stderr) -> bool {
    use std::io::IsTerminal;
    stream.is_terminal()
}

/// `setup_color()` — `-t *STDOUT or -t *STDERR`; a failed `-t` probe leaves
/// `$!` = ENOTTY(25). Memoized like perl's `state`.
fn use_color() -> bool {
    static USE_COLOR: OnceLock<bool> = OnceLock::new();
    *USE_COLOR.get_or_init(|| {
        use std::io::IsTerminal;
        if std::io::stdout().is_terminal() {
            true
        } else {
            LAST_ERRNO.store(25, Ordering::Relaxed);
            is_terminal(&std::io::stderr())
        }
    })
}

fn pretty(msg: &str, spec: &str) -> String {
    if use_color() {
        format!("\x1b[{spec}m{msg}\x1b[0m")
    } else {
        msg.to_string()
    }
}

/// `report($type, $msg)` — "prog: name: msg\n" with ANSI colors.
fn report_string(prog: &str, name: &str, color: &str, msg: &str) -> String {
    let p = pretty(&format!("{prog}: "), "1");
    let n = pretty(name, color);
    format!("{p}{n}: {msg}\n")
}

fn error_report(prog: &str, msg: &str) -> String {
    report_string(prog, "error", "1;31", msg)
}

/// perl `die` exit status: `$!` or 255 when errno is 0.
fn die_status() -> i32 {
    let n = LAST_ERRNO.load(Ordering::Relaxed);
    if n != 0 {
        n
    } else {
        255
    }
}

/// The exception value carried by `die`/`eval` — the report text itself.
#[derive(Debug)]
struct Die(String);

impl Die {
    fn message(&self) -> &str {
        &self.0
    }
}

/// `error($msg)` — die with the error report as the exception.
fn error_die(prog: &str, msg: &str) -> Die {
    Die(error_report(prog, msg))
}

/// `syserr($msg)` — "msg: $!" then die.
fn syserr(prog: &str, msg: &str) -> Die {
    Die(error_report(prog, &format!("{msg}: {}", errno_string())))
}

/// `subprocerr($cmdline)` after wait_child — die via error().
fn subproc_die(prog: &str, cmdline: &str, status: &std::process::ExitStatus) -> Die {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(code) = status.code() {
            return error_die(
                prog,
                &format!("{cmdline} subprocess returned exit status {code}"),
            );
        }
        if let Some(sig) = status.signal() {
            return error_die(
                prog,
                &format!("{cmdline} subprocess was killed by signal {sig}"),
            );
        }
        Die(error_report(
            prog,
            &format!(
                "{cmdline} subprocess failed with unknown status code {}",
                status.into_raw()
            ),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        error_die(prog, &format!("{cmdline} subprocess failed"))
    }
}

/// `warning($msg)` — report to stderr, execution continues.
fn warning(err: &mut dyn Write, prog: &str, msg: &str) {
    let _ = write!(err, "{}", report_string(prog, "warning", "1;33", msg));
}

/// `info($msg)` — report to STDOUT ($info_fh), execution continues.
fn info_msg(out: &mut dyn Write, prog: &str, msg: &str) {
    let _ = write!(out, "{}", report_string(prog, "info", "32", msg));
}

// ---------------------------------------------------------------------------
// perl string helpers
// ---------------------------------------------------------------------------

fn is_pspace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn rtrim_ps(s: &str) -> &str {
    s.trim_end_matches(is_pspace)
}

fn ltrim_ps(s: &str) -> &str {
    s.trim_start_matches(is_pspace)
}

// ---------------------------------------------------------------------------
// Dpkg::Control::HashCore::Tie — case-insensitive field storage
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Stanza {
    /// display names (field_capitalize'd) in first-store order
    order: Vec<String>,
    /// lc(field name) -> value (values may contain '\n')
    map: HashMap<String, String>,
}

fn lc(name: &str) -> String {
    name.to_lowercase()
}

impl Stanza {
    fn get(&self, name: &str) -> Option<&str> {
        self.map.get(&lc(name)).map(|s| s.as_str())
    }

    fn contains(&self, name: &str) -> bool {
        self.map.contains_key(&lc(name))
    }

    /// tied STORE: first store of a key pushes field_capitalize(lc key)
    /// onto in_order.
    fn set(&mut self, name: &str, value: String) {
        let k = lc(name);
        if !self.map.contains_key(&k) {
            self.order.push(field_capitalize(&k));
        }
        self.map.insert(k, value);
    }

    /// `$self->{$cf} .= "\n$line"` — append a continuation line.
    fn append_cont(&mut self, cf_raw: &str, line: &str) {
        if let Some(v) = self.map.get_mut(&lc(cf_raw)) {
            v.push('\n');
            v.push_str(line);
        }
    }
}

/// `field_capitalize($name)` — known field name or ucfirst-per-dash of lc.
fn field_capitalize(name: &str) -> String {
    let l = lc(name);
    if let Some((canon, _)) = FIELD_TABLE.iter().find(|(n, _)| lc(n) == l) {
        return canon.to_string();
    }
    l.split('-')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// `Dpkg::Control::HashCore::parse` — one stanza; returns (stanza, had_fields).
/// `desc` is the parse description used in "syntax error in <desc>".
fn parse_stanza(text: &str, desc: &str, prog: &str) -> Result<Option<Stanza>, Die> {
    let mut st = Stanza::default();
    let mut paraborder = true;
    let mut cf: Option<String> = None;
    let mut lno = 0usize;

    macro_rules! perr {
        ($($t:tt)*) => {
            return Err(error_die(
                prog,
                &format!("syntax error in {desc} at line {lno}: {}", format!($($t)*)),
            ))
        };
    }

    for raw in text.split('\n') {
        lno += 1;
        let line = rtrim_ps(raw);
        if line.is_empty() && paraborder {
            continue;
        }
        let lead = line.chars().next();
        if lead == Some('#') {
            continue;
        }
        paraborder = false;

        // split /\s*:\s*/, $_, 2 — name is text before first ':'
        // with surrounding whitespace stripped; value likewise.
        let (name, value) = match line.find(':') {
            Some(colon) => (rtrim_ps(&line[..colon]), ltrim_ps(&line[colon + 1..])),
            None => (line, ""),
        };
        // NB: leading whitespace is NOT stripped from the name — the
        // split delimiter \s*:\s* only eats ws adjacent to the colon.
        // An indented "Foo: bar" therefore fails ^\S+$ and is treated as
        // a continuation line, matching perl.

        if !name.is_empty() && !name.chars().any(is_pspace) {
            if lead == Some('-') {
                perr!("field cannot start with a hyphen");
            }
            if st.contains(name) {
                perr!("duplicate field {name} found");
            }
            st.set(name, value.to_string());
            cf = Some(name.to_string());
            continue;
        }

        // continuation: /^\s(\s*\S.*)$/ — line starts with ws and has
        // non-ws content after it.
        if lead.is_some_and(is_pspace) {
            let capture = &line[1..]; // first ws char consumed by ^\s
            if capture.chars().any(|c| !is_pspace(c)) {
                let Some(cfkey) = cf.clone() else {
                    perr!("continued value line not in field");
                };
                let mut cont = capture;
                if !cont.is_empty() && cont.chars().all(|c| c == '.') {
                    cont = &cont[1..];
                }
                st.append_cont(&cfkey, cont);
                continue;
            }
        }

        if line.is_empty() {
            break;
        }
        perr!("line with unknown format (not field-colon-value)");
    }

    if st.order.is_empty() {
        Ok(None)
    } else {
        Ok(Some(st))
    }
}

// ---------------------------------------------------------------------------
// Dpkg::Control::Fields — allowed masks + CTRL_DEB order + transfer
// ---------------------------------------------------------------------------

const CTRL_DEB: u32 = 1 << 5;
const CTRL_FILE_STATUS: u32 = 1 << 8;

static FIELD_TABLE: &[(&str, u32)] = &[
    ("Acquire-By-Hash", 1024),
    ("Architecture", 49534),
    ("Architectures", 1024),
    ("Auto-Built-Package", 296),
    ("Binary", 32852),
    ("Binary-Only", 576),
    ("Binary-Only-Changes", 32768),
    ("Breaks", 298),
    ("Bugs", 425),
    ("Build-Architecture", 32768),
    ("Build-Conflicts", 21),
    ("Build-Conflicts-Arch", 21),
    ("Build-Conflicts-Indep", 21),
    ("Build-Date", 32768),
    ("Build-Depends", 21),
    ("Build-Depends-Arch", 21),
    ("Build-Depends-Indep", 21),
    ("Build-Essential", 298),
    ("Build-Kernel-Version", 32768),
    ("Build-Origin", 32768),
    ("Build-Path", 32768),
    ("Build-Profiles", 2),
    ("Build-Tainted-By", 32768),
    ("Built-For-Profiles", 362),
    ("Built-Using", 298),
    ("ButAutomaticUpgrades", 1024),
    ("Changed-By", 64),
    ("Changelogs", 1024),
    ("Changes", 576),
    ("Checksums-Md5", 32852),
    ("Checksums-Sha1", 32852),
    ("Checksums-Sha256", 32852),
    ("Classes", 16384),
    ("Closes", 576),
    ("Codename", 1024),
    ("Comment", 14336),
    ("Components", 1024),
    ("Conffiles", 256),
    ("Config-Version", 256),
    ("Conflicts", 298),
    ("Copyright", 6144),
    ("Date", 1600),
    ("Depends", 16682),
    ("Description", 1407),
    ("Directory", 4),
    ("Disclaimer", 2048),
    ("Distribution", 576),
    ("Enhances", 298),
    ("Environment", 32768),
    ("Essential", 298),
    ("Features", 16384),
    ("Filename", 8),
    ("Files", 4180),
    ("Format", 34900),
    ("Homepage", 319),
    ("Installed-Build-Depends", 32768),
    ("Installed-Size", 296),
    ("Installer-Menu-Item", 298),
    ("Kernel-Version", 298),
    ("Label", 1024),
    ("License", 14336),
    ("Maintainer", 893),
    ("MD5sum", 1032),
    ("Multi-Arch", 298),
    ("No-Support-for-Architecture-all", 1024),
    ("NotAutomatic", 1024),
    ("Origin", 1341),
    ("Package", 302),
    ("Package-List", 20),
    ("Package-Type", 298),
    ("Parent", 128),
    ("Pre-Depends", 298),
    ("Priority", 303),
    ("Protected", 298),
    ("Provides", 298),
    ("Recommends", 298),
    ("Replaces", 298),
    ("Restrictions", 16384),
    ("Rules-Requires-Root", 1),
    ("Section", 303),
    ("SHA1", 1032),
    ("SHA256", 1032),
    ("Size", 8),
    ("Source", 35705),
    ("Standards-Version", 21),
    ("Static-Built-Using", 298),
    ("Status", 256),
    ("Subarchitecture", 298),
    ("Suggests", 298),
    ("Suite", 1024),
    ("Tag", 298),
    ("Task", 298),
    ("Test-Command", 16384),
    ("Tests", 16384),
    ("Tests-Directory", 16384),
    ("Testsuite", 21),
    ("Testsuite-Triggers", 21),
    ("Timestamp", 512),
    ("Triggers-Awaited", 256),
    ("Triggers-Pending", 256),
    ("Uploaders", 21),
    ("Upstream-Contact", 2048),
    ("Upstream-Name", 2048),
    ("Urgency", 576),
    ("Valid-Until", 1024),
    ("Vcs-Arch", 21),
    ("Vcs-Browser", 21),
    ("Vcs-Bzr", 21),
    ("Vcs-Cvs", 21),
    ("Vcs-Darcs", 21),
    ("Vcs-Git", 21),
    ("Vcs-Hg", 21),
    ("Vcs-Mtn", 21),
    ("Vcs-Svn", 21),
    ("Vendor", 128),
    ("Vendor-Url", 128),
    ("Version", 34684),
];

/// field_ordered_list(CTRL_DEB) — canonical names in output order.
static CTRL_DEB_ORDER: &[&str] = &[
    "Package",
    "Package-Type",
    "Source",
    "Version",
    "Kernel-Version",
    "Built-For-Profiles",
    "Auto-Built-Package",
    "Architecture",
    "Subarchitecture",
    "Installer-Menu-Item",
    "Build-Essential",
    "Essential",
    "Protected",
    "Origin",
    "Bugs",
    "Maintainer",
    "Installed-Size",
    "Pre-Depends",
    "Depends",
    "Recommends",
    "Suggests",
    "Enhances",
    "Conflicts",
    "Breaks",
    "Replaces",
    "Provides",
    "Built-Using",
    "Static-Built-Using",
    "Section",
    "Priority",
    "Multi-Arch",
    "Homepage",
    "Description",
    "Tag",
    "Task",
];

fn field_mask(name: &str) -> Option<u32> {
    let l = lc(name);
    FIELD_TABLE
        .iter()
        .find(|(n, _)| lc(n) == l)
        .map(|(_, m)| *m)
}

/// `field_is_allowed_in($field, @types)` — Some(true/false) for known
/// fields; None for non-official fields (perl `return` undef).
fn field_is_allowed_in(name: &str, types: &[u32]) -> Option<bool> {
    let mask = field_mask(name)?;
    if types.is_empty() {
        return Some(false);
    }
    Some(types.iter().all(|t| mask & t != 0))
}

/// `field_transfer_single($from, $to, $field)` — returns the new field
/// name when copied.
fn transfer_single(
    from: &Stanza,
    to: &mut Stanza,
    field: &str,
    prog: &str,
    err: &mut dyn Write,
) -> Option<String> {
    let fname = field_capitalize(field);

    if field_is_allowed_in(&fname, &[CTRL_FILE_STATUS, CTRL_DEB]) == Some(true) {
        if let Some(v) = from.get(&fname) {
            to.set(&fname, v.to_string());
            return Some(fname);
        }
        // $to->{$field} = undef registers the key; output() drops it via
        // drop_empty — model as no copy.
        return None;
    }

    // Custom fields: /^X([SBC]*)-/i on the capitalized name. For a
    // CTRL_DEB target only dest-letters containing 'B' copy (stripped);
    // everything else matching the pattern is silently skipped.
    let fl = fname.to_lowercase();
    if let Some(rest) = fl.strip_prefix('x') {
        if let Some(dash) = rest.find('-') {
            let dest = &rest[..dash];
            if dest.chars().all(|c| "sbc".contains(c)) {
                if dest.contains('b') {
                    // s/^X([SBC]*)-//i — strip X + dest letters + dash
                    let stripped = &fname[1 + dest.len() + 1..];
                    if let Some(v) = from.get(&fname) {
                        to.set(stripped, v.to_string());
                        return Some(stripped.to_string());
                    }
                    return None;
                }
                return None;
            }
        }
    }

    // elsif (not field_is_allowed_in($field, $from_type)) → warning
    if field_is_allowed_in(&fname, &[CTRL_FILE_STATUS]) != Some(true) {
        warning(
            err,
            prog,
            &format!(
                "unknown information field '{fname}' in input data in stanza in dpkg's status file"
            ),
        );
    }
    None
}

/// `field_transfer_all($from, $to)`.
fn transfer_all(from: &Stanza, to: &mut Stanza, prog: &str, err: &mut dyn Write) {
    // keys %$from — perl hash order is unspecified; insertion order is the
    // deterministic equivalent (output order is fixed by out_order anyway).
    let names: Vec<String> = from.order.clone();
    for k in names {
        transfer_single(from, to, &k, prog, err);
    }
}

// ---------------------------------------------------------------------------
// Dpkg::Control::HashCore::output — deb822 serialization (CTRL_DEB)
// ---------------------------------------------------------------------------

fn stanza_output(st: &Stanza) -> String {
    // out_order set → ordered fields first (by CTRL_DEB_ORDER index),
    // unordered fields after, sorted `$a cmp $b`.
    let mut keyed: Vec<(usize, &String)> = Vec::new();
    let mut unord: Vec<&String> = Vec::new();
    for k in &st.order {
        if !st.map.contains_key(&lc(k)) {
            continue;
        }
        match CTRL_DEB_ORDER.iter().position(|n| lc(n) == lc(k)) {
            Some(i) => keyed.push((i, k)),
            None => unord.push(k),
        }
    }
    keyed.sort_by_key(|(i, _)| *i);
    unord.sort();

    let mut out = String::new();
    for (_, k) in keyed
        .into_iter()
        .chain(unord.into_iter().map(|k| (usize::MAX, k)))
    {
        let value = &st.map[&lc(k)];
        // drop_empty: skip whitespace-only fields
        if !value.chars().any(|c| !is_pspace(c)) {
            continue;
        }
        let mut parts = value.split('\n');
        let first = parts.next().unwrap_or("");
        let mut kv = format!("{k}:");
        if !first.is_empty() {
            kv.push(' ');
            kv.push_str(first);
        }
        kv.push('\n');
        for l in parts {
            let l = rtrim_ps(l);
            if l.is_empty() || !l.is_empty() && l.chars().all(|c| c == '.') {
                kv.push_str(" .");
                kv.push_str(l);
                kv.push('\n');
            } else {
                kv.push(' ');
                kv.push_str(l);
                kv.push('\n');
            }
        }
        out.push_str(&kv);
    }
    out
}

// ---------------------------------------------------------------------------
// subprocess helpers (Dpkg::IPC spawn / wait_child)
// ---------------------------------------------------------------------------

/// `spawn(exec => \@cmd, to_pipe/to_string => \$fh)` + read + `wait_child`.
/// Child stderr is inherited (passthrough). Returns stdout on exit-0,
/// Err(Die) on spawn failure or non-zero exit (subprocerr semantics).
fn run_capture(prog: &str, cmd: &[String], envs: &[(&str, &str)]) -> Result<String, Die> {
    let cmdline = cmd.join(" ");
    let mut c = std::process::Command::new(&cmd[0]);
    c.args(&cmd[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    for (k, v) in envs {
        c.env(k, v);
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            record_errno(&e);
            return Err(syserr(prog, &format!("cannot spawn {}", cmdline)));
        }
    };
    let mut buf = Vec::new();
    if let Some(mut so) = child.stdout.take() {
        use std::io::Read;
        let _ = so.read_to_end(&mut buf);
        clear_errno();
    }
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            record_errno(&e);
            return Err(syserr(prog, &format!("wait for {cmdline}")));
        }
    };
    if !status.success() {
        return Err(subproc_die(prog, &cmdline, &status));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// `SafeSystem(@cmd)` — spawn + wait_child, stdio inherited.
fn safe_system(prog: &str, cmd: &[String]) -> Result<(), Die> {
    let cmdline = cmd.join(" ");
    let st = match std::process::Command::new(&cmd[0]).args(&cmd[1..]).status() {
        Ok(s) => s,
        Err(e) => {
            record_errno(&e);
            return Err(syserr(prog, &format!("cannot spawn {}", cmdline)));
        }
    };
    if !st.success() {
        return Err(subproc_die(prog, &cmdline, &st));
    }
    Ok(())
}

/// `Dpkg::Path::find_command($name)` — PATH search for an executable.
fn find_command(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(md) = std::fs::metadata(&cand) {
                    if md.permissions().mode() & 0o111 != 0 {
                        return Some(cand.to_string_lossy().into_owned());
                    }
                }
            }
            #[cfg(not(unix))]
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// filesystem helpers
// ---------------------------------------------------------------------------

/// perl `$>` — effective uid via libc geteuid, which libfakeroot
/// intercepts. rustix bypasses libc, so detect the `fakeroot -u` fake
/// (FAKED_MODE=unknown-is-real + libfakeroot LD_PRELOAD) via the env.
fn under_fakeroot() -> bool {
    let faked = std::env::var("FAKED_MODE")
        .map(|v| v == "unknown-is-real")
        .unwrap_or(false);
    let preload = std::env::var("LD_PRELOAD")
        .map(|v| v.contains("fakeroot"))
        .unwrap_or(false);
    faked && preload
}

fn euid() -> u32 {
    if under_fakeroot() {
        0
    } else {
        rustix::process::geteuid().as_raw()
    }
}

/// perl `chown` — returns count semantics approximated; callers decide
/// whether failure is fatal (SafeChown) or ignored (dir recreation).
fn do_chown(path: &str, uid: u32, gid: u32) -> std::io::Result<()> {
    rustix::fs::chown(
        std::path::Path::new(path),
        Some(rustix::fs::Uid::from_raw(uid)),
        Some(rustix::fs::Gid::from_raw(gid)),
    )
    .map_err(|e| std::io::Error::other(e.to_string()))
}

/// `SafeChown($uid, $gid, @paths)` — syserr on partial/failed chown.
fn safe_chown(prog: &str, uid: u32, gid: u32, paths: &[String]) -> Result<(), Die> {
    // Under fakeroot, chown is faked by libfakeroot.
    let faked = under_fakeroot()
        || std::env::var("LD_PRELOAD")
            .map(|v| v.contains("fakeroot"))
            .unwrap_or(false);
    for p in paths {
        if faked {
            continue;
        }
        match do_chown(p, uid, gid) {
            Ok(()) => {}
            Err(e) => {
                record_errno(&e);
                return Err(syserr(
                    prog,
                    &format!("cannot change ownership on '{}'", paths.join(" ")),
                ));
            }
        }
    }
    Ok(())
}

/// `SafeMkdir($dir, $perms)` — mkdir + chmod (sticky/suid bits safe).
fn safe_mkdir(prog: &str, dir: &str, perms: u32) -> Result<(), Die> {
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) => {
            record_errno(&e);
            return Err(syserr(prog, &format!("cannot make directory '{dir}'")));
        }
    }
    set_mode(dir, perms).map_err(|e| {
        record_errno(&e);
        syserr(prog, &format!("cannot change permissions on '{dir}'"))
    })
}

#[cfg(unix)]
fn set_mode(path: &str, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &str, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// perl `stat` — follows symlinks; returns (mode, uid, gid).
fn stat_path(path: &str) -> Option<(u32, u32, u32)> {
    let md = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((md.mode(), md.uid(), md.gid()))
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        Some((0o755, 0, 0))
    }
}

fn lexists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_symlink(path: &str) -> bool {
    std::fs::symlink_metadata(path)
        .map(|md| md.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_dir(path: &str) -> bool {
    std::fs::metadata(path)
        .map(|md| md.is_dir())
        .unwrap_or(false)
}

fn is_file_pipe(path: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path)
            .map(|md| md.file_type().is_fifo())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

// ---------------------------------------------------------------------------
// tempdir — File::Temp->newdir(TEMPLATE => "dpkg-repack.$pkg.XXXXXX")
// ---------------------------------------------------------------------------

const TMP_SUFFIX_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";

fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ (d.as_secs() << 20))
        .unwrap_or(0x9e3779b97f4a7c15);
    // xorshift64*
    let mut x = n | 1;
    let mut s = String::with_capacity(6);
    for _ in 0..6 {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545F4914F6CDD1D);
        s.push(TMP_SUFFIX_CHARS[(v >> 33) as usize % TMP_SUFFIX_CHARS.len()] as char);
    }
    s
}

/// Guard that removes the build dir on drop unless --generate (CLEANUP=>0).
struct BuildDir {
    path: String,
    cleanup: bool,
}

impl Drop for BuildDir {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn make_dirs(prog: &str, pkgname: &str, generate: bool) -> Result<BuildDir, Die> {
    // File::Temp->newdir creates in the current directory for this template.
    let mut dir = String::new();
    for _ in 0..1000 {
        let cand = format!("dpkg-repack.{pkgname}.{}", rand_suffix());
        match std::fs::create_dir(&cand) {
            Ok(()) => {
                dir = cand;
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                record_errno(&e);
                return Err(syserr(prog, &format!("cannot make directory '{cand}'")));
            }
        }
    }
    if dir.is_empty() {
        return Err(error_die(prog, "cannot create temporary directory"));
    }
    // SafeChmod($dir, 0755) — File::Temp makes 0700 dirs.
    set_mode(&dir, 0o755).map_err(|e| {
        record_errno(&e);
        syserr(prog, &format!("cannot change permissions on '{dir}'"))
    })?;
    // SafeMkdir("$dir/DEBIAN", 0755)
    let debian = format!("{dir}/DEBIAN");
    safe_mkdir(prog, &debian, 0o755)?;
    Ok(BuildDir {
        path: dir,
        cleanup: !generate,
    })
}

// ---------------------------------------------------------------------------
// dpkg-query wrappers
// ---------------------------------------------------------------------------

fn dpkg_query_root(rootdir: &str) -> String {
    format!("--root={rootdir}/")
}

/// Extract_Status — `dpkg-query --root=$rootdir/ -s $pkgname` → status stanza.
/// Upstream parses the pipe BEFORE wait_child, so a parse error dies before
/// the exit-status check; a non-zero exit with a valid stanza dies in
/// wait_child (subprocerr). Both paths end in eval-caught dies.
fn extract_status(prog: &str, rootdir: &str, pkgname: &str) -> Result<Stanza, Die> {
    let cmd = [
        "dpkg-query".to_string(),
        dpkg_query_root(rootdir),
        "-s".to_string(),
        pkgname.to_string(),
    ];
    let cmdline = cmd.join(" ");
    // spawn with piped stdout, inherited stderr
    let mut c = std::process::Command::new(&cmd[0]);
    c.args(&cmd[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            record_errno(&e);
            return Err(syserr(prog, &format!("cannot spawn {cmdline}")));
        }
    };
    let mut buf = Vec::new();
    if let Some(mut so) = child.stdout.take() {
        use std::io::Read;
        let _ = so.read_to_end(&mut buf);
        clear_errno();
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    // parse first (dies on syntax error before wait_child runs); an empty
    // parse is NOT an error — wait_child's exit-status check fires first.
    let parsed = parse_stanza(&text, &format!("dpkg status for {pkgname}"), prog)?;
    // wait_child → subprocerr on non-zero exit
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            record_errno(&e);
            return Err(syserr(prog, &format!("wait for {cmdline}")));
        }
    };
    if !status.success() {
        return Err(subproc_die(prog, &cmdline, &status));
    }
    let st = parsed.unwrap_or_default();
    // $inst->{Status} !~ /^\S+\s+\S+\s+installed$/
    let status_v = st.get("Status").unwrap_or("");
    if !status_re_installed(status_v) {
        return Err(error_die(
            prog,
            &format!("package {pkgname} is not fully installed: {status_v}"),
        ));
    }
    Ok(st)
}

/// `/^\S+\s+\S+\s+installed$/` on the Status field value.
fn status_re_installed(s: &str) -> bool {
    fn tok_end(s: &str) -> Option<usize> {
        // length of leading \S+ run
        let e = s.find(is_pspace).unwrap_or(s.len());
        if e == 0 {
            None
        } else {
            Some(e)
        }
    }
    let Some(e1) = tok_end(s) else { return false };
    let rest = s[e1..].trim_start_matches(is_pspace);
    if rest.len() == s[e1..].len() {
        return false; // \s+ required
    }
    let Some(e2) = tok_end(rest) else {
        return false;
    };
    let rest2 = rest[e2..].trim_start_matches(is_pspace);
    if rest2.len() == rest[e2..].len() {
        return false;
    }
    rest2 == "installed"
}

// ---------------------------------------------------------------------------
// Install_Files — copy payload files per `dpkg-query -L` output
// ---------------------------------------------------------------------------

/// Conffiles field parsing — returns (normal, obsolete, remove_on_upgrade).
/// Each is a list of path prefixes as captured by the perl regexes.
fn parse_conffiles(value: Option<&str>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut normal = Vec::new();
    let mut obsolete = Vec::new();
    let mut removing = Vec::new();
    for line in value.unwrap_or("").split('\n') {
        // /^(.*)\s+(\S+)\s+obsolete$/ etc. — emulate greedy (.*):
        // PREFIX = everything before the ws run preceding the last \S+
        // token before the state word.
        if let Some((p, _t)) = conffile_match(line, "obsolete") {
            obsolete.push(p);
        } else if let Some((p, _t)) = conffile_match(line, "remove-on-upgrade") {
            removing.push(p);
        } else if let Some((p, _t)) = conffile_match(line, "") {
            normal.push(p);
        }
    }
    (normal, obsolete, removing)
}

/// Emulates `^(.*)\s+(\S+)\s+STATE$` (STATE empty → `^(.*)\s+(\S+)$`).
/// Returns (prefix_capture, token).
fn conffile_match(line: &str, state: &str) -> Option<(String, String)> {
    // Work on byte indices; field lines are ASCII-ish paths.
    let bytes = line.as_bytes();
    let n = bytes.len();
    let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let is_nws = |b: u8| !is_ws(b);

    // Determine the region that must end with \S+ [\s+ STATE].
    let mut end = n;
    if !state.is_empty() {
        // line must end with STATE preceded by \s+
        if !line.ends_with(state) {
            return None;
        }
        let pre = &line[..n - state.len()];
        // char before STATE must be ws; find the ws run before STATE
        let pre_bytes = pre.as_bytes();
        let mut i = pre_bytes.len();
        while i > 0 && is_ws(pre_bytes[i - 1]) {
            i -= 1;
        }
        if i == pre_bytes.len() {
            return None; // no ws before STATE
        }
        // i = start of the ws run before STATE; the \S+ token ends there
        end = i;
    } else {
        // (\S+)$ — trailing ws means no match? $ allows before final \n only;
        // line has no \n. Trailing ws → \S+ can't reach $ → no match.
        if n > 0 && is_ws(bytes[n - 1]) {
            return None;
        }
    }

    // token = maximal \S+ run ending at `end`
    let mut tok_start = end;
    while tok_start > 0 && is_nws(bytes[tok_start - 1]) {
        tok_start -= 1;
    }
    if tok_start == end {
        return None; // empty token
    }
    // ws run before token (the \s+ between (.*) and (\S+)) must exist
    let mut ws_start = tok_start;
    while ws_start > 0 && is_ws(bytes[ws_start - 1]) {
        ws_start -= 1;
    }
    if ws_start == tok_start {
        return None; // no ws before token
    }
    // (.*) = line[..ws_start] — may be empty only if ws_start==0 and the
    // ws run began at position 0? (.*) can match empty; then \s+ matched
    // the leading ws — allowed since (.*) isn't anchored to non-empty.
    let prefix = &line[..ws_start];
    let token = &line[tok_start..end];
    Some((prefix.to_string(), token.to_string()))
}

/// perl `readlink` for the %filelist membership test.
fn readlink(path: &str) -> Option<String> {
    std::fs::read_link(path)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

#[allow(clippy::too_many_arguments)]
fn install_files(
    prog: &str,
    rootdir: &str,
    pkgname: &str,
    build_dir: &str,
    inst: &Stanza,
    _out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Vec<String>, Die> {
    let (conffiles, obsolete_conffiles, removing_conffiles) =
        parse_conffiles(inst.get("Conffiles"));

    // `dpkg-query --root=$rootdir/ -L $pkgname` with LC_ALL=C
    let cmd = vec![
        "dpkg-query".to_string(),
        dpkg_query_root(rootdir),
        "-L".to_string(),
        pkgname.to_string(),
    ];
    let filelist_text = run_capture(prog, &cmd, &[("LC_ALL", "C")])?;
    // perl split /\n/ drops trailing empty fields
    let filelist: Vec<&str> = filelist_text.split('\n').collect();
    // perl split /\n/ drops trailing empty fields
    let mut filelist = filelist;
    while filelist.last() == Some(&"") {
        filelist.pop();
    }
    let filelist_set: std::collections::HashSet<&str> = filelist.iter().copied().collect();

    let mut x = 0usize;
    while x < filelist.len() {
        let origfn = filelist[x];
        let fn_path: String;
        let next = filelist.get(x + 1).copied();

        // diversion: next line reports where this file was diverted to
        let diverted = next.and_then(|nl| {
            if let Some(pos) = nl.find("locally diverted to: ") {
                Some(nl[pos + "locally diverted to: ".len()..].to_string())
            } else if let Some(pos) = nl.find("diverted by ") {
                // /diverted by .*? to: (.*)/ — first " to: " after "diverted by "
                let rest = &nl[pos + "diverted by ".len()..];
                rest.find(" to: ").map(|t| rest[t + 5..].to_string())
            } else {
                None
            }
        });

        if let Some(cap) = diverted {
            fn_path = format!("{rootdir}/{cap}");
            // NB: upstream's `$x++` inside `foreach` is a no-op — the
            // diversion annotation line is NOT skipped; it is processed
            // as a filename on the next iteration (and warns as missing).
        } else if origfn.contains("package diverts others to: ") {
            // `next` in foreach — this line is skipped entirely
            x += 1;
            continue;
        } else {
            fn_path = format!("{rootdir}{origfn}");
        }

        if obsolete_conffiles.iter().any(|c| c == &fn_path) {
            warning(err, prog, &format!("skipping obsolete conffile {fn_path}"));
            x += 1;
            continue;
        }
        if removing_conffiles.iter().any(|c| c == &fn_path) {
            warning(
                err,
                prog,
                &format!("skipping remove-on-upgrade conffile {fn_path}"),
            );
            x += 1;
            continue;
        }

        let exists = lexists(&fn_path);
        if !exists {
            // -e follows links; -l covers dangling symlinks.
            // warning(...) if none { $_ eq $fn } @conffiles — warns when
            // the missing path is NOT one of the package's conffiles.
            if !conffiles.iter().any(|c| c == &fn_path) {
                warning(err, prog, &format!("cannot find file '{fn_path}'"));
            }
            x += 1;
            continue;
        }

        // directory handling
        let is_l = is_symlink(&fn_path);
        let d_follows = is_dir(&fn_path); // -d follows symlinks
        let mut treat_as_dir = d_follows && !is_l;
        if !treat_as_dir && d_follows && is_l {
            // symlink → dir: treat as real dir only if the link target is
            // not itself a packaged file AND the next filelist entry lives
            // under this directory.
            let target_in_list = readlink(&fn_path)
                .map(|t| filelist_set.contains(t.as_str()))
                .unwrap_or(false);
            let next_under = next
                .map(|nl| {
                    let prefix = format!("{origfn}/");
                    nl.starts_with(&prefix)
                })
                .unwrap_or(false);
            // $x + 1 <= $#filelist — next exists
            treat_as_dir = !target_in_list && next_under;
        }

        if treat_as_dir {
            // Recreate the directory tree with source modes/ownership.
            // perl: $f .= "/$dir" for split(m/\/+/, $origfn)
            let mut f = String::new();
            for dir in split_slashes(origfn) {
                f.push('/');
                f.push_str(&dir);
                let bd_path = format!("{build_dir}{f}");
                if is_dir(&bd_path) {
                    continue;
                }
                let src_stat_path = format!("{rootdir}{f}");
                let Some((mode, uid, gid)) = stat_path(&src_stat_path) else {
                    return Err(error_die(
                        prog,
                        "Can't call method \"mode\" on an undefined value",
                    ));
                };
                safe_mkdir(prog, &bd_path, mode & 0o7777)?;
                let _ = do_chown(&bd_path, uid, gid); // result ignored upstream
            }
            x += 1;
            continue;
        }

        if is_file_pipe(&fn_path) {
            safe_system(
                prog,
                &[
                    "cp".into(),
                    "-a".into(),
                    fn_path.clone(),
                    format!("{build_dir}/{origfn}"),
                ],
            )?;
        } else {
            safe_system(
                prog,
                &[
                    "cp".into(),
                    "-pd".into(),
                    fn_path.clone(),
                    format!("{build_dir}/{origfn}"),
                ],
            )?;
        }
        x += 1;
    }

    Ok(conffiles)
}

/// perl `split(m/\/+/, $s)` — fields between slash runs; leading empty
/// field kept, trailing empties dropped.
fn split_slashes(s: &str) -> Vec<String> {
    let mut fields: Vec<String> = Vec::new();
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut cur = String::new();
    while i < n {
        if bytes[i] == b'/' {
            fields.push(std::mem::take(&mut cur));
            while i < n && bytes[i] == b'/' {
                i += 1;
            }
        } else {
            cur.push(bytes[i] as char);
            i += 1;
        }
    }
    fields.push(cur);
    while fields.len() > 1 && fields.last().is_some_and(|p| p.is_empty()) {
        fields.pop();
    }
    fields
}

// ---------------------------------------------------------------------------
// Install_DEBIAN / Install_Control
// ---------------------------------------------------------------------------

/// basename via `m/^.*\.(.*?)$/` — text after the LAST dot; None if no dot.
fn control_basename(path: &str) -> Option<String> {
    let fname = path.rsplit('/').next().unwrap_or(path);
    fname.rfind('.').map(|i| fname[i + 1..].to_string())
}

#[allow(clippy::too_many_arguments)]
fn install_debian(
    prog: &str,
    rootdir: &str,
    pkgname: &str,
    build_dir: &str,
    inst: &Stanza,
    conffiles: &[String],
    arch: &Option<String>,
    tags: &TagFlags,
    _out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Die> {
    let debian = format!("{build_dir}/DEBIAN");

    // `dpkg-query --root=$rootdir/ --control-path $pkgname` — one path per
    // line; each copied with `cp -p` to DEBIAN/<basename-after-last-dot>.
    let cmd = vec![
        "dpkg-query".to_string(),
        dpkg_query_root(rootdir),
        "--control-path".to_string(),
        pkgname.to_string(),
    ];
    let text = run_capture(prog, &cmd, &[])?;
    for fn_path in text.lines() {
        let base = control_basename(fn_path).unwrap_or_default();
        safe_system(
            prog,
            &[
                "cp".into(),
                "-p".into(),
                fn_path.to_string(),
                format!("{debian}/{base}"),
            ],
        )?;
    }

    // conffiles file — only when the (present) conffile list is non-empty
    if !conffiles.is_empty() {
        let mut s = String::new();
        for c in conffiles {
            s.push_str(c);
            s.push('\n');
        }
        write_file_644(prog, &format!("{debian}/conffiles"), &s)?;
        safe_chown(prog, 0, 0, &[format!("{debian}/conffiles")])?;
    }

    install_control(prog, &debian, inst, arch, tags, err)
}

/// `save()` — open('>'), output(), close; umask 022 ⇒ mode 0644.
fn write_file_644(prog: &str, path: &str, contents: &str) -> Result<(), Die> {
    match std::fs::write(path, contents) {
        Ok(()) => {
            clear_errno();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
            }
            Ok(())
        }
        Err(e) => {
            record_errno(&e);
            Err(syserr(prog, &format!("cannot write {path}")))
        }
    }
}

fn install_control(
    prog: &str,
    debian: &str,
    inst: &Stanza,
    arch: &Option<String>,
    tags: &TagFlags,
    err: &mut dyn Write,
) -> Result<(), Die> {
    let mut ctrl = Stanza::default();
    transfer_all(inst, &mut ctrl, prog, err);

    if tags.description {
        // my $date = qx'date -R'; chomp $date;
        let date = std::process::Command::new("date")
            .arg("-R")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string())
            .unwrap_or_default();
        let cur = ctrl.get("Description").unwrap_or("").to_string();
        ctrl.set(
            "Description",
            format!("{cur}\n\n(Repackaged on {date} by dpkg-repack.)"),
        );
    }
    if tags.version {
        let cur = ctrl.get("Version").unwrap_or("").to_string();
        ctrl.set("Version", format!("{cur}+repack"));
    }
    if let Some(a) = arch {
        if !a.is_empty() && a != "0" {
            ctrl.set("Architecture", a.clone());
        }
    }

    let ctrl_path = format!("{debian}/control");
    write_file_644(prog, &ctrl_path, &stanza_output(&ctrl))?;
    safe_chown(prog, 0, 0, &[ctrl_path])
}

// ---------------------------------------------------------------------------
// --tag handling
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TagFlags {
    description: bool,
    version: bool,
}

/// `split /,/, $tags` — perl split drops trailing empty fields only.
fn split_commas(s: &str) -> Vec<&str> {
    let mut v: Vec<&str> = s.split(',').collect();
    while v.last() == Some(&"") {
        v.pop();
    }
    v
}

// ---------------------------------------------------------------------------
// Getopt::Long — posix_default bundling_values no_ignore_case
// ---------------------------------------------------------------------------

const USAGE: &str = "Usage: dpkg-repack [<option>...] <package-name>...\n\nOptions:\n      --root=<dir>      Take package from filesystem rooted on <dir>.\n      --arch=<arch>     Force the package to be built for architecture <arch>.\n      --generate        Generate build directory but do not build deb.\n                          To build use: \"dpkg-deb --build dpkg-repack.../ .\".\n      --tag=<type>      Tag the package as being repackaged.\n                          Types: none, description, version, all.\n  -d, --deb-option=<option>\n                        Pass build <option> to dpkg-deb.\n  -?, --help            Show this usage information.\n      --version         Show the version.\n\n<package-name> is the name of the package(s) to attempt to repack.\n";

#[derive(Default)]
struct Cli {
    rootdir: String,
    arch: Option<String>,
    deb_options: Vec<String>,
    generate: bool,
    tags: String,
    operands: Vec<String>,
}

enum GetoptOut {
    Cli(Cli),
    Done(i32),
}

/// Getopt::Long error → bare "MSG\n" on stderr, parsing continues, $ret=0.
fn getopt_err(err: &mut dyn Write, msg: &str) {
    let _ = writeln!(err, "{msg}");
}

/// value-option argument resolution shared by long/short forms.
/// Returns Some(value) or None after emitting the error.
fn opt_value(
    name: &str,
    attached: Option<&str>,
    args: &[String],
    i: &mut usize,
    err: &mut dyn Write,
    ok: &mut bool,
) -> Option<String> {
    match attached {
        Some(v) if !v.is_empty() => Some(v.to_string()),
        Some(_) => {
            getopt_err(err, &format!("Option {name} requires an argument"));
            *ok = false;
            None
        }
        None => {
            *i += 1;
            match args.get(*i) {
                Some(v) => Some(v.clone()),
                None => {
                    getopt_err(err, &format!("Option {name} requires an argument"));
                    *ok = false;
                    None
                }
            }
        }
    }
}

fn getopt(args: &[String], err: &mut dyn Write) -> (GetoptOut, bool) {
    let mut cli = Cli::default();
    let mut ok = true;
    let mut i = 0usize;
    let n = args.len();

    while i < n {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            cli.operands.extend_from_slice(&args[i..]);
            break;
        }
        if a.len() > 2 && a.starts_with("--") {
            let body = &a[2..];
            let (name, attached) = match body.find('=') {
                Some(p) => (&body[..p], Some(&body[p + 1..])),
                None => (body, None),
            };
            // single-char long name resolves to the short option
            let mut chars = name.chars();
            let single = chars.next().is_some() && chars.next().is_none();
            if single {
                let nc = name.chars().next().unwrap();
                match nc {
                    'r' | 'a' | 'd' => {
                        if let Some(v) =
                            opt_value(&nc.to_string(), attached, args, &mut i, err, &mut ok)
                        {
                            match nc {
                                'r' => cli.rootdir = v,
                                'a' => cli.arch = Some(v),
                                _ => cli.deb_options.push(v),
                            }
                        }
                    }
                    'g' | '?' => {
                        if attached.is_some() {
                            getopt_err(err, &format!("Option {nc} does not take an argument"));
                            ok = false;
                        } else {
                            match nc {
                                'g' => cli.generate = true,
                                _ => {
                                    let _ = write!(err, "{USAGE}");
                                    return (GetoptOut::Done(0), ok);
                                }
                            }
                        }
                    }
                    _ => {
                        getopt_err(err, &format!("Unknown option: {nc}"));
                        ok = false;
                    }
                }
            } else {
                match name {
                    "root" | "arch" | "deb-option" | "tag" => {
                        if let Some(v) = opt_value(name, attached, args, &mut i, err, &mut ok) {
                            match name {
                                "root" => cli.rootdir = v,
                                "arch" => cli.arch = Some(v),
                                "tag" => cli.tags = v,
                                _ => cli.deb_options.push(v),
                            }
                        }
                    }
                    "generate" | "help" | "version" => {
                        if attached.is_some() {
                            getopt_err(err, &format!("Option {name} does not take an argument"));
                            ok = false;
                        } else {
                            match name {
                                "generate" => cli.generate = true,
                                "help" => {
                                    let _ = write!(err, "{USAGE}");
                                    return (GetoptOut::Done(0), ok);
                                }
                                _ => {
                                    let _ =
                                        writeln!(std::io::stdout(), "dpkg-repack (SigmaOS) 0.1.0");
                                    return (GetoptOut::Done(0), ok);
                                }
                            }
                        }
                    }
                    _ => {
                        getopt_err(err, &format!("Unknown option: {name}"));
                        ok = false;
                    }
                }
            }
        } else if a.len() > 1 && a.starts_with('-') {
            // short option — bundling_values: the option char consumes the
            // rest of the cluster as its value (or the next argument).
            let nc = a[1..].chars().next().unwrap();
            let rest = &a[2..];
            match nc {
                'r' | 'a' | 'd' => {
                    let attached_val = if rest.is_empty() { None } else { Some(rest) };
                    if let Some(v) =
                        opt_value(&nc.to_string(), attached_val, args, &mut i, err, &mut ok)
                    {
                        match nc {
                            'r' => cli.rootdir = v,
                            'a' => cli.arch = Some(v),
                            _ => cli.deb_options.push(v),
                        }
                    }
                }
                'g' | '?' => {
                    if !rest.is_empty() {
                        getopt_err(err, &format!("Option {nc} does not take an argument"));
                        ok = false;
                    } else {
                        match nc {
                            'g' => cli.generate = true,
                            _ => {
                                let _ = write!(err, "{USAGE}");
                                return (GetoptOut::Done(0), ok);
                            }
                        }
                    }
                }
                _ => {
                    // Getopt::Long reports the whole cluster after '-'
                    getopt_err(err, &format!("Unknown option: {}", &a[1..]));
                    ok = false;
                }
            }
        } else {
            // first non-option → all remaining args are operands
            cli.operands.extend_from_slice(&args[i..]);
            break;
        }
        i += 1;
    }
    (GetoptOut::Cli(cli), ok)
}

// ---------------------------------------------------------------------------
// Archive_Package
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn archive_package(
    prog: &str,
    rootdir: &str,
    pkgname: &str,
    arch: &Option<String>,
    generate: bool,
    tags: &TagFlags,
    deb_options: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Die> {
    let inst = extract_status(prog, rootdir, pkgname)?;

    // umask 022 — upstream sets the process umask here. All perl-side file
    // creations are explicitly chmod'd (0755 dirs, 0644 files); the only
    // remaining umask-sensitive child is dpkg-deb, spawned via `sh -c
    // 'umask 022; exec ...'` below.

    let build = make_dirs(prog, pkgname, generate)?;
    let conffiles = install_files(prog, rootdir, pkgname, &build.path, &inst, out, err)?;
    install_debian(
        prog,
        rootdir,
        pkgname,
        &build.path,
        &inst,
        &conffiles,
        arch,
        tags,
        out,
        err,
    )?;

    // @cmd = ('dpkg-deb', @deb_options, '--build', $build_dir, '.')
    let mut disp_cmd = String::from("dpkg-deb");
    for o in deb_options {
        disp_cmd.push(' ');
        disp_cmd.push_str(o);
    }
    disp_cmd.push_str(" --build ");
    disp_cmd.push_str(&build.path);
    disp_cmd.push_str(" .");

    if generate {
        info_msg(
            out,
            prog,
            &format!("created {} for {}", build.path, pkgname),
        );
        info_msg(out, prog, &format!("to build use: \"{disp_cmd}\""));
        return Ok(());
    }

    // SafeSystem(@cmd) — run under umask 022 like the perl child would be.
    let mut real_cmd = vec!["dpkg-deb".to_string()];
    real_cmd.extend(deb_options.iter().cloned());
    real_cmd.push("--build".to_string());
    real_cmd.push(build.path.clone());
    real_cmd.push(".".to_string());

    let st = {
        let mut c = std::process::Command::new("sh");
        c.arg("-c")
            .arg("umask 022; exec \"$@\"")
            .arg("sh")
            .args(&real_cmd)
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit());
        match c.status() {
            Ok(s) => s,
            Err(e) => {
                record_errno(&e);
                return Err(syserr(prog, &format!("cannot spawn {}", disp_cmd)));
            }
        }
    };
    if !st.success() {
        return Err(subproc_die(prog, &disp_cmd, &st));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// run flow — mirrors the perl script top level
// ---------------------------------------------------------------------------

/// basename of $0 — `$Dpkg::PROGNAME`.
fn progname(argv0: &str) -> String {
    argv0.rsplit('/').next().unwrap_or(argv0).to_string()
}

/// `execute(argv, out, err)` — argv includes argv[0]. Returns exit code.
pub fn execute(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let prog = progname(args.first().map(|s| s.as_str()).unwrap_or("dpkg-repack"));
    let argv: Vec<String> = args.to_vec();

    // if ($> != 0) — try fakeroot -u $0 @ARGV
    if euid() != 0 {
        if let Some(fakeroot) = find_command("fakeroot") {
            // exec replaces the process; emulate with spawn+wait.
            match std::process::Command::new(&fakeroot)
                .arg("-u")
                .args(&argv)
                .status()
            {
                Ok(st) => {
                    if let Some(code) = st.code() {
                        return code;
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        if let Some(sig) = st.signal() {
                            return 128 + sig;
                        }
                    }
                    return 1;
                }
                Err(e) => {
                    record_errno(&e);
                    let d = syserr(&prog, &format!("cannot exec {fakeroot}"));
                    let _ = write!(err, "{}", d.message());
                    return die_status();
                }
            }
        }
        let d = error_die(
            &prog,
            "this program should be run as root (or you could use fakeroot -u); aborting",
        );
        let _ = write!(err, "{}", d.message());
        return die_status();
    }

    // FAKED_MODE set and ne 'unknown-is-real' → warning
    if let Ok(faked) = std::env::var("FAKED_MODE") {
        if faked != "unknown-is-real" {
            warning(
                err,
                &prog,
                "fakeroot run without its -u flag may corrupt some file permissions",
            );
        }
    }

    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let (go, ok) = getopt(&rest, err);
    let cli = match go {
        GetoptOut::Done(rc) => return rc,
        GetoptOut::Cli(c) => c,
    };

    // Handle metadata tagging — runs before the operand check, so a bad
    // --tag dies even when getopt failed or no packages were given.
    let mut tags = TagFlags {
        description: true,
        version: false,
    };
    for t in split_commas(&cli.tags) {
        match t {
            "none" => {
                tags.description = false;
                tags.version = false;
            }
            "all" => {
                tags.description = true;
                tags.version = true;
            }
            "description" => tags.description = true,
            "version" => tags.version = true,
            _ => {
                let d = error_die(&prog, &format!("unknown --tag type '{t}'"));
                let _ = write!(err, "{}", d.message());
                return die_status();
            }
        }
    }

    if cli.operands.is_empty() || !ok {
        let _ = write!(err, "{USAGE}");
        return 1;
    }

    for pkg in &cli.operands {
        // eval { Archive_Package($pkgname); 1 } or do { print STDERR "$@";
        //   warning("problems found processing $pkgname, the package may be
        //   broken"); }
        if let Err(d) = archive_package(
            &prog,
            &cli.rootdir,
            pkg,
            &cli.arch,
            cli.generate,
            &tags,
            &cli.deb_options,
            out,
            err,
        ) {
            let _ = write!(err, "{}", d.message());
            warning(
                err,
                &prog,
                &format!("problems found processing {pkg}, the package may be broken"),
            );
        }
    }
    0
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn prog() -> &'static str {
        "dpkg-repack"
    }

    // --- parse_stanza ---

    #[test]
    fn parse_basic_stanza() {
        // Arrange
        let text = "Package: foo\nVersion: 1.0\nDescription: line1\n line2\n .\n line3\n";
        // Act
        let st = parse_stanza(text, "test", prog()).unwrap().unwrap();
        // Assert
        assert_eq!(st.get("Package"), Some("foo"));
        assert_eq!(st.get("Version"), Some("1.0"));
        assert_eq!(st.get("Description"), Some("line1\nline2\n\nline3"));
        assert_eq!(st.order, vec!["Package", "Version", "Description"]);
    }

    #[test]
    fn parse_case_insensitive_lookup() {
        // Arrange
        let text = "package: foo\nVERSION: 1.0\n";
        // Act
        let st = parse_stanza(text, "test", prog()).unwrap().unwrap();
        // Assert — display names canonicalized, lookup case-insensitive
        assert_eq!(st.get("Package"), Some("foo"));
        assert_eq!(st.order, vec!["Package", "Version"]);
    }

    #[test]
    fn parse_duplicate_field_errors() {
        // Arrange
        let text = "Package: a\npackage: b\n";
        // Act
        let r = parse_stanza(text, "test stanza", prog());
        // Assert
        assert!(r.is_err());
    }

    #[test]
    fn parse_indented_field_is_continuation() {
        // Arrange — indented "Foo: bar" is NOT a field in deb822
        let text = "Description: d\n NotAField: v\n";
        // Act
        let st = parse_stanza(text, "test", prog()).unwrap().unwrap();
        // Assert
        assert_eq!(st.get("Description"), Some("d\nNotAField: v"));
        assert!(!st.contains("NotAField"));
    }

    #[test]
    fn parse_empty_garbage_line_errors() {
        // Arrange
        let text = "Package: a\nnot a field line\n";
        // Act
        let r = parse_stanza(text, "test stanza", prog());
        // Assert — "not a field line" has no colon and spaces → unknown format
        assert!(r.is_err());
    }

    // --- stanza_output ---

    #[test]
    fn output_orders_by_ctrl_deb() {
        // Arrange — insert out of order
        let mut st = Stanza::default();
        st.set("Description", "desc".into());
        st.set("Package", "pkg".into());
        st.set("Version", "1.0".into());
        st.set("Custom-Thing", "x".into());
        // Act
        let out = stanza_output(&st);
        // Assert — Package, Version, Description ordered; Custom-Thing last
        let pi = out.find("Package:").unwrap();
        let vi = out.find("Version:").unwrap();
        let di = out.find("Description:").unwrap();
        let ci = out.find("Custom-Thing:").unwrap();
        assert!(pi < vi && vi < di && di < ci);
    }

    #[test]
    fn output_dot_escapes_empty_lines() {
        // Arrange
        let mut st = Stanza::default();
        st.set("Description", "a\n\nb".into());
        // Act
        let out = stanza_output(&st);
        // Assert
        assert!(out.contains("Description: a\n .\n b\n"));
    }

    #[test]
    fn output_skips_whitespace_only_fields() {
        // Arrange — drop_empty for CTRL_DEB
        let mut st = Stanza::default();
        st.set("Package", "p".into());
        st.set("Description", "   \n  ".into());
        // Act
        let out = stanza_output(&st);
        // Assert
        assert!(!out.contains("Description"));
    }

    // --- transfer ---

    #[test]
    fn transfer_copies_allowed_fields() {
        // Arrange
        let mut from = Stanza::default();
        from.set("Package", "p".into());
        from.set("Version", "1".into());
        let mut to = Stanza::default();
        let mut sink = Vec::new();
        // Act
        transfer_all(&from, &mut to, prog(), &mut sink);
        // Assert
        assert_eq!(to.get("Package"), Some("p"));
        assert_eq!(to.get("Version"), Some("1"));
    }

    #[test]
    fn transfer_strips_xb_prefix() {
        // Arrange
        let mut from = Stanza::default();
        from.set("XB-Custom", "v".into());
        let mut to = Stanza::default();
        let mut sink = Vec::new();
        // Act
        transfer_all(&from, &mut to, prog(), &mut sink);
        // Assert — XB- stripped for CTRL_DEB target
        assert_eq!(to.get("Custom"), Some("v"));
    }

    #[test]
    fn transfer_drops_xs_and_plain_x() {
        // Arrange
        let mut from = Stanza::default();
        from.set("XS-Foo", "a".into());
        from.set("X-Bar", "b".into());
        let mut to = Stanza::default();
        let mut sink = Vec::new();
        // Act
        transfer_all(&from, &mut to, prog(), &mut sink);
        // Assert — S-dest and empty-dest X fields don't copy to CTRL_DEB
        assert!(!to.contains("Foo"));
        assert!(!to.contains("Bar"));
        assert!(!to.contains("XS-Foo"));
        assert!(!to.contains("X-Bar"));
    }

    #[test]
    fn transfer_warns_unknown_field() {
        // Arrange
        let mut from = Stanza::default();
        from.set("Not-A-Field", "v".into());
        let mut to = Stanza::default();
        let mut sink = Vec::new();
        // Act
        transfer_all(&from, &mut to, prog(), &mut sink);
        // Assert
        let w = String::from_utf8(sink).unwrap();
        assert!(w.contains("unknown information field 'Not-A-Field'"));
        assert!(w.contains("stanza in dpkg's status file"));
    }

    #[test]
    fn transfer_skips_status_only_fields() {
        // Arrange — Conffiles/Status are STATUS-only, no warning
        let mut from = Stanza::default();
        from.set("Conffiles", "/etc/x abc\n".into());
        from.set("Status", "install ok installed".into());
        let mut to = Stanza::default();
        let mut sink = Vec::new();
        // Act
        transfer_all(&from, &mut to, prog(), &mut sink);
        // Assert
        assert!(!to.contains("Conffiles"));
        assert!(!to.contains("Status"));
        assert!(String::from_utf8(sink).unwrap().is_empty());
    }

    // --- conffile_match ---

    #[test]
    fn conffile_normal() {
        // Arrange & Act
        let m = conffile_match("/etc/foo.conf abc123", "");
        // Assert
        assert_eq!(m, Some(("/etc/foo.conf".into(), "abc123".into())));
    }

    #[test]
    fn conffile_obsolete() {
        // Arrange & Act
        let m = conffile_match("/etc/foo.conf abc123 obsolete", "obsolete");
        // Assert
        assert_eq!(m, Some(("/etc/foo.conf".into(), "abc123".into())));
    }

    #[test]
    fn conffile_removing() {
        // Arrange & Act
        let m = conffile_match("/etc/foo.conf abc remove-on-upgrade", "remove-on-upgrade");
        // Assert
        assert_eq!(m, Some(("/etc/foo.conf".into(), "abc".into())));
    }

    #[test]
    fn conffile_bare_path_no_match() {
        // Arrange & Act — single token, no ws+token structure
        let m = conffile_match("/etc/foo.conf", "");
        // Assert
        assert_eq!(m, None);
    }

    #[test]
    fn conffile_state_without_hash_no_match() {
        // Arrange & Act — hash token is required before STATE
        let m = conffile_match("/etc/foo obsolete", "obsolete");
        // Assert
        assert_eq!(m, None);
    }

    #[test]
    fn conffile_leading_space_prefix() {
        // Arrange & Act — (.*) keeps the leading space verbatim
        let m = conffile_match(" /etc/foo.conf abc", "");
        // Assert — last \S+ is the hash; (.*) is everything before its \s+
        assert_eq!(m, Some((" /etc/foo.conf".into(), "abc".into())));
    }

    // --- status_re_installed ---

    #[test]
    fn status_installed_ok() {
        assert!(status_re_installed("install ok installed"));
        assert!(status_re_installed("hold ok installed"));
        assert!(!status_re_installed("deinstall ok config-files"));
        assert!(!status_re_installed("install ok half-installed"));
        assert!(!status_re_installed(""));
        assert!(!status_re_installed("install ok installed extra"));
    }

    // --- split_commas / split_slashes ---

    #[test]
    fn commas_trailing_empties_dropped() {
        assert_eq!(split_commas("a,b,"), vec!["a", "b"]);
        assert_eq!(split_commas(",a"), vec!["", "a"]);
        assert_eq!(split_commas(","), Vec::<&str>::new());
        assert_eq!(split_commas(""), Vec::<&str>::new());
    }

    #[test]
    fn slashes_collapse() {
        assert_eq!(split_slashes("/a/b"), vec!["", "a", "b"]);
        assert_eq!(split_slashes("/a//b/"), vec!["", "a", "b"]);
        assert_eq!(split_slashes("a/b"), vec!["a", "b"]);
    }

    // --- field_capitalize ---

    #[test]
    fn capitalize_known_and_unknown() {
        assert_eq!(field_capitalize("package"), "Package");
        assert_eq!(field_capitalize("pre-depends"), "Pre-Depends");
        assert_eq!(field_capitalize("x-custom-thing"), "X-Custom-Thing");
    }
}
