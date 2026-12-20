//! Smoke tests for the JSON transport.
use std::{
    io::Write,
    process::{Command, Stdio},
};
#[test]
fn pipe() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
        .arg("run")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run");
    child.stdin.take().expect("pipe").write_all(br#"{"version":1,"records":[{"namespace":"test","id":"1","text":"private canary"}],"queries":[{"text":"can"},{"text":"other"}]}"#).expect("request");
    let out = child.wait_with_output().expect("result");
    assert!(out.status.success());
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(result[0]["hits"][0]["id"], "1");
    assert_eq!(result[1]["total"], 0);
    assert!(!result.to_string().contains("canary"));
}
#[test]
fn snapshot() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("snap");
    let run = |mode: &str, input: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(mode)
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input)
            .expect("send");
        child.wait_with_output().expect("wait")
    };
    let records = br#"{"version":1,"records":[{"namespace":"a","id":"1","text":"sample"}]}"#;
    assert!(run("build", records).status.success());
    assert!(!run("build", records).status.success());
    assert!(run("verify", b"").status.success());
    assert!(run("query", br#"{"text":"amp"}"#).status.success());
    std::fs::write(path.as_path(), b"bad").expect("corrupt");
    assert!(!run("verify", b"").status.success());
}

#[cfg(unix)]
#[test]
fn refuses_escaping_symlinks() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().expect("dir");
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../indicis/tests/colophon/fixture");
    std::fs::copy(
        fixture.join("manifest.json"),
        root.path().join("manifest.json"),
    )
    .expect("manifest");
    for directory in ["index", "fragment"] {
        symlink(fixture.join(directory), root.path().join(directory)).expect("symlink");
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
        .arg("colophon")
        .arg(root.path())
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cli");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(br#"{"text":"rust","limit":1}"#)
        .expect("request");
    assert!(!child.wait().expect("status").success());
}

#[test]
fn compact_discards_replaced_values() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("snap");
    let compact = dir.path().join("compact");
    let run = |mode: &str| {
        Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(mode)
            .arg(&path)
            .arg(&compact)
            .output()
            .expect("run")
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
        .arg("build")
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("build");
    child.stdin.take().expect("stdin").write_all(br#"{"version":1,"records":[{"namespace":"a","id":"1","text":"old"},{"namespace":"a","id":"1","text":"current"}]}"#).expect("send");
    assert!(child.wait().expect("built").success());
    assert!(run("compact").status.success());
    let out = Command::new(env!("CARGO_BIN_EXE_indicis"))
        .arg("inspect")
        .arg(&compact)
        .output()
        .expect("compact");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).expect("metadata");
    assert_eq!(meta["records"], 1);
    assert!(!run("compact").status.success());
}

#[test]
fn help_is_discoverable() {
    let out = Command::new(env!("CARGO_BIN_EXE_indicis"))
        .arg("--help")
        .output()
        .expect("help");
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).expect("help text");
    for marker in ["colophon", "compact", "stdin", "plaintext"] {
        assert!(help.contains(marker));
    }
}
