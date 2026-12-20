//! Immutable publication and compaction.
use std::{
    io::Write,
    process::{Command, Stdio},
};
#[test]
fn generations() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path().join("store");
    let run = |op: &str, data: &str| {
        let mut p = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(op)
            .arg(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cli");
        p.stdin
            .take()
            .expect("pipe")
            .write_all(data.as_bytes())
            .expect("input");
        p.wait_with_output().expect("output")
    };
    let batch = r#"{"records":[{"namespace":"w","id":"1","text":"git log"}]}"#;
    assert!(run("init", batch).status.success());
    assert!(!run("init", batch).status.success());
    let query = r#"{"text":"git","order":"recent"}"#;
    assert!(String::from_utf8_lossy(&run("recent", query).stdout).contains("\"1\""));
    assert!(
        run("append", r#"{"delete":[{"namespace":"w","id":"1"}]}"#)
            .status
            .success()
    );
    assert!(!run("append", "{").status.success());
    assert_eq!(run("recent", query).stdout, b"[]\n");
    assert!(run("vacuum", "").status.success());
    assert!(run("check", "").status.success());
    assert!(run("append", batch).status.success());
    assert!(String::from_utf8_lossy(&run("recent", query).stdout).contains("\"1\""));

    assert!(
        !run("append", r#"{"expected_generation":1,"records":[]}"#)
            .status
            .success()
    );
    std::fs::write(root.join("segment-orphan"), b"incomplete").expect("unpublished");
    assert!(run("check", "").status.success());
    std::fs::write(root.join("manifest-4"), b"damaged").expect("tamper");
    assert!(!run("check", "").status.success());
    assert!(!run("recent", query).status.success());
}

#[test]
fn exactly_one_successor() {
    let tmp = tempfile::tempdir().expect("private staging");
    let root = tmp.path().join("timeline");
    let launch = |op: &str| {
        Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(op)
            .arg(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cli")
    };
    let mut init = launch("init");
    init.stdin
        .take()
        .expect("pipe")
        .write_all(b"{}")
        .expect("write");
    assert!(init.wait().expect("init").success());
    let mut a = launch("append");
    let mut b = launch("append");
    for (p, id) in [(&mut a, "a"), (&mut b, "b")] {
        let delta = serde_json::json!({"expected_generation":1,"records":[{"namespace":"writer","id":id,"text":"event"}]});
        p.stdin
            .take()
            .expect("pipe")
            .write_all(delta.to_string().as_bytes())
            .expect("write");
    }
    let left = a.wait().expect("a").success();
    let right = b.wait().expect("b").success();
    assert_ne!(left, right);
    let result = launch("check").wait_with_output().expect("check");
    assert!(result.status.success());
    let meta: serde_json::Value = serde_json::from_slice(&result.stdout).expect("json");
    assert_eq!(meta["generation"], 2);
    assert_eq!(meta["live"], 1);
}
