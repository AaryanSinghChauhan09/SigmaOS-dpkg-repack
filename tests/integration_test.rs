//! Integration tests for SigmaOS-dpkg-repack.

use sigmaos_dpkg_repack_lib as dr;
use std::fs;
use std::path::PathBuf;

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "sig-dpkg-repack-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&d).unwrap();
    d
}

/// Build a fake dpkg root with one installed package `testpkg`.
fn fixture() -> (PathBuf, dr::DpkgRoot) {
    let root = tmpdir();
    let dpkg = root.join("var/lib/dpkg");
    fs::create_dir_all(dpkg.join("info")).unwrap();
    // payload files
    fs::create_dir_all(root.join("usr/bin")).unwrap();
    fs::create_dir_all(root.join("usr/share/testpkg")).unwrap();
    fs::write(root.join("usr/bin/testpkg"), "#!/bin/sh\necho hi\n").unwrap();
    fs::write(root.join("usr/share/testpkg/data.txt"), "payload").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            root.join("usr/bin/testpkg"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    // status stanza
    fs::write(
        dpkg.join("status"),
        "Package: other\nVersion: 1.0\nArchitecture: amd64\n\n\
         Package: testpkg\n\
         Status: install ok installed\n\
         Priority: optional\n\
         Section: utils\n\
         Installed-Size: 10\n\
         Maintainer: A U Thor <a@b.c>\n\
         Architecture: amd64\n\
         Version: 2.3-1\n\
         Depends: libc6 (>= 2.34)\n\
         Description: test package\n long desc\n\n",
    )
    .unwrap();
    // file list
    fs::write(
        dpkg.join("info/testpkg.list"),
        "/usr\n/usr/bin\n/usr/bin/testpkg\n/usr/share\n/usr/share/testpkg\n/usr/share/testpkg/data.txt\n",
    )
    .unwrap();
    fs::write(
        dpkg.join("info/testpkg.md5sums"),
        "abc123  usr/bin/testpkg\n",
    )
    .unwrap();
    (root.clone(), dr::DpkgRoot { root })
}

#[test]
fn parses_status_stanzas() {
    let stanzas =
        dr::parse_status("Package: a\nVersion: 1\n\nPackage: b\nVersion: 2\nDepends: x\n");
    assert_eq!(stanzas.len(), 2);
    assert_eq!(stanzas[0].0, "a");
    assert_eq!(stanzas[1].0, "b");
    assert!(stanzas[1].1.iter().any(|(k, v)| k == "Depends" && v == "x"));
}

#[test]
fn finds_stanza_and_list() {
    let (_root, drroot) = fixture();
    let stanza = dr::find_stanza(&drroot, "testpkg").unwrap();
    assert!(stanza.iter().any(|(k, v)| k == "Version" && v == "2.3-1"));
    let list = dr::read_file_list(&drroot, "testpkg").unwrap();
    assert!(list.contains(&"/usr/bin/testpkg".to_string()));
    assert!(dr::find_stanza(&drroot, "ghost").is_err());
}

#[test]
fn repack_produces_valid_deb() {
    let (root, drroot) = fixture();
    let out = root.join("testpkg.deb");
    dr::repack(&drroot, "testpkg", &out).unwrap();
    let deb = fs::read(&out).unwrap();
    assert!(deb.starts_with(b"!<arch>\n"));
    // member names present
    let text = String::from_utf8_lossy(&deb);
    assert!(text.contains("debian-binary/"));
    assert!(text.contains("control.tar/"));
    assert!(text.contains("data.tar/"));
    assert!(text.contains("2.0\n"));
}

#[test]
fn repack_verified_by_dpkg_deb_when_available() {
    let (root, drroot) = fixture();
    let out = root.join("testpkg.deb");
    dr::repack(&drroot, "testpkg", &out).unwrap();
    let Ok(res) = std::process::Command::new("dpkg-deb")
        .arg("-I")
        .arg(&out)
        .output()
    else {
        return; // dpkg-deb not installed — skip
    };
    assert!(
        res.status.success(),
        "dpkg-deb -I failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let info = String::from_utf8_lossy(&res.stdout);
    assert!(info.contains("Package: testpkg"));
    assert!(info.contains("Version: 2.3-1"));

    let Ok(res) = std::process::Command::new("dpkg-deb")
        .arg("-c")
        .arg(&out)
        .output()
    else {
        return;
    };
    assert!(
        res.status.success(),
        "dpkg-deb -c failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let listing = String::from_utf8_lossy(&res.stdout);
    assert!(listing.contains("usr/bin/testpkg"));
    assert!(listing.contains("usr/share/testpkg/data.txt"));
}

#[test]
fn payload_collects_files_dirs_modes() {
    let (_root, drroot) = fixture();
    let members = dr::collect_payload(&drroot, "testpkg").unwrap();
    let names: Vec<&str> = members.iter().map(|m| m.0.as_str()).collect();
    assert!(names.contains(&"usr/bin/testpkg"));
    assert!(names.contains(&"usr/share/testpkg/data.txt"));
    let bin = members.iter().find(|m| m.0 == "usr/bin/testpkg").unwrap();
    assert_eq!(bin.2 & 0o777, 0o755);
    let dir = members.iter().find(|m| m.0 == "usr/bin").unwrap();
    assert_eq!(dir.1, b'5');
}

#[test]
fn render_control_orders_fields() {
    let stanza = dr::parse_status("Package: p\nVersion: 1\nDescription: d\nMaintainer: m\n")
        .remove(0)
        .1;
    let c = dr::render_control(&stanza, "p");
    let pkg_pos = c.find("Package:").unwrap();
    let ver_pos = c.find("Version:").unwrap();
    let maint_pos = c.find("Maintainer:").unwrap();
    assert!(pkg_pos < ver_pos && ver_pos < maint_pos);
}
