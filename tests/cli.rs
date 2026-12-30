use std::process::Command;
fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_apfs-purge-jumpstart"))
}
#[test]
fn no_implicit_write_target() {
    let out = cli().output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout).unwrap().contains("Dry run"));
    for args in [
        &["remove"][..],
        &["remove", "--apply"],
        &["resume"],
        &["resume", "--image", "Cargo.toml"],
        &["resume", "--image", "Cargo.toml", "--backup", "Cargo.toml"],
        &["remove", "disk0"],
        &["remove", "--image", "/dev/null"],
        &["verify", "../../etc/passwd"],
    ] {
        assert!(!cli().args(args).output().unwrap().status.success());
    }
}
