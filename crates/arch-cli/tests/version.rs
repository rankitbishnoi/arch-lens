use std::process::Command;

#[test]
fn prints_name_and_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_arch-lens"))
        .arg("--version")
        .output()
        .expect("the arch-lens binary runs");

    assert!(output.status.success(), "exit status: {}", output.status);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("arch-lens {}\n", env!("CARGO_PKG_VERSION"))
    );
}
