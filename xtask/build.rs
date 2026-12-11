use std::{env, process::Command};

fn main() {
    // Resolve stable once per controller build, not independently in every image.
    println!("cargo::rerun-if-changed=build.rs");
    let output = Command::new(env::var_os("RUSTC").expect("Cargo sets RUSTC"))
        .arg("--version")
        .output()
        .expect("read the controller's rustc version");
    assert!(output.status.success(), "rustc --version failed");
    let version = std::str::from_utf8(&output.stdout).expect("rustc version is UTF-8");
    let release = version.split_whitespace().nth(1).expect("rustc release");
    println!("cargo::rustc-env=LW_RUST_RELEASE={release}");
}
