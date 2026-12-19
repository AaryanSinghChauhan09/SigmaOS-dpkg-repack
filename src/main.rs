// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! dpkg-repack — SigmaOS dpkg-repack(1)-compatible repackager.

use sigmaos_dpkg_repack_lib as dr;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // Stderr/Stdout are line-buffered already; child processes inherit the
    // raw fds, so buffering here would reorder diagnostics vs subprocess
    // output (perl prints unbuffered).
    let mut out = io::stdout();
    let mut err = io::stderr();
    let rc = dr::execute(&args, &mut out, &mut err);
    let _ = out.flush();
    let _ = err.flush();
    ExitCode::from(rc as u8)
}
