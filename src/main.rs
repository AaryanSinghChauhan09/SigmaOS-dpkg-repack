//! dpkg-repack — SigmaOS dpkg-repack(1)-compatible repackager.

use sigmaos_dpkg_repack_lib as dr;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut packages = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut root = dr::DpkgRoot::from_env();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--root" | "-R" => {
                i += 1;
                match args.get(i) {
                    Some(v) => root.root = PathBuf::from(v),
                    None => {
                        eprintln!("dpkg-repack: --root requires an argument");
                        return ExitCode::from(1);
                    }
                }
            }
            "-o" | "--output" => {
                i += 1;
                match args.get(i) {
                    Some(v) => output = Some(PathBuf::from(v)),
                    None => {
                        eprintln!("dpkg-repack: -o requires an argument");
                        return ExitCode::from(1);
                    }
                }
            }
            "--version" => {
                println!("dpkg-repack (SigmaOS) 0.1.0");
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" | "--usage" => {
                eprintln!(
                    "Usage: dpkg-repack [OPTION]... PACKAGE...\n\
                     -o FILE, --output=FILE   output .deb path\n\
                     --root=DIR, -R DIR       dpkg root (default: / or \
                     SIGMAOS_DPKG_ROOT)"
                );
                return ExitCode::SUCCESS;
            }
            _ if a.starts_with("--output=") => {
                output = Some(PathBuf::from(&a["--output=".len()..]));
            }
            _ if a.starts_with("--root=") => {
                root.root = PathBuf::from(&a["--root=".len()..]);
            }
            _ if a.starts_with('-') => {
                eprintln!("dpkg-repack: unknown option {a}");
                return ExitCode::from(1);
            }
            _ => packages.push(a.clone()),
        }
        i += 1;
    }
    if packages.is_empty() {
        eprintln!("dpkg-repack: no package specified");
        return ExitCode::from(1);
    }
    let mut rc = ExitCode::SUCCESS;
    for pkg in &packages {
        let out = match &output {
            Some(o) if packages.len() == 1 => o.clone(),
            _ => PathBuf::from(format!("{pkg}_repack.deb")),
        };
        match dr::repack(&root, pkg, &out) {
            Ok(()) => println!("dpkg-repack: wrote {}", out.display()),
            Err(e) => {
                eprintln!("dpkg-repack: {pkg}: {e}");
                rc = ExitCode::from(1);
            }
        }
    }
    rc
}
