// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use std::process::Command;

#[test]
fn help_prints_usage_and_succeeds() {
    // Arrange
    let bin = env!("CARGO_BIN_EXE_dpkg-repack");

    // Act
    let out = Command::new(bin)
        .arg("--help")
        .output()
        .expect("spawn dpkg-repack");

    // Assert
    assert!(
        out.status.success(),
        "expected success for --help, got {:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Usage: dpkg-repack"), "stderr={stderr}");
}

#[test]
fn invalid_tag_fails_fast() {
    // Arrange
    let bin = env!("CARGO_BIN_EXE_dpkg-repack");

    // Act
    let out = Command::new(bin)
        .arg("--tag=bogus")
        .output()
        .expect("spawn dpkg-repack");

    // Assert
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unknown --tag type 'bogus'"),
        "stderr={stderr}"
    );
}

#[test]
fn missing_operand_exits_nonzero_with_usage() {
    // Arrange
    let bin = env!("CARGO_BIN_EXE_dpkg-repack");

    // Act
    let out = Command::new(bin).output().expect("spawn dpkg-repack");

    // Assert
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Usage: dpkg-repack"), "stderr={stderr}");
}
