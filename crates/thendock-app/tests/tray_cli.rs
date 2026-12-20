use std::process::Command;

#[test]
fn tray_entry_is_documented_and_never_allows_no_runtime() {
    let binary = env!("CARGO_BIN_EXE_thendock");

    let help = Command::new(binary)
        .arg("--help")
        .output()
        .expect("run thendock --help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        stdout.contains("thendock [--data-dir DIR] tray"),
        "{stdout}"
    );
    assert!(!stdout.contains("tray [--no-runtime]"));

    let rejected = Command::new(binary)
        .args(["tray", "--no-runtime"])
        .output()
        .expect("run unsupported tray mode");
    assert!(!rejected.status.success());
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        stderr.contains("tray requires the production runtime"),
        "{stderr}"
    );
}
