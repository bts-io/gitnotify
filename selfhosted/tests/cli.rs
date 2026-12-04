use std::process::Command;

#[test]
fn version_exits_before_loading_config() {
    let output = Command::new(env!("CARGO_BIN_EXE_gitnotify"))
        .arg("--version")
        .env("BIND", "invalid")
        .output()
        .expect("run gitnotify --version");

    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        format!("gitnotify {}\n", gitnotify::VERSION).as_bytes()
    );
    assert!(output.stderr.is_empty());
}
