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
        let input = p.stdin.take().expect("pipe").write_all(data.as_bytes());
        let output = p.wait_with_output().expect("output");
        // A rejected operation can exit before reading stdin.
        if let Err(error) = input {
            assert!(
                !output.status.success() && error.kind() == std::io::ErrorKind::BrokenPipe,
                "{error}"
            );
        }
        output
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

#[test]
fn raw_text_and_maintenance() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path().join("docs");
    let run = |op: &str, args: &[&str], data: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(op)
            .arg(&root)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(data)
            .expect("send");
        child.wait_with_output().expect("wait")
    };
    assert!(
        run("init", &["--text", "notes.md"], b"hello\nworld")
            .status
            .success()
    );
    assert!(
        run("append", &["--text", "lib.rs"], b"pub fn demo() {}")
            .status
            .success()
    );
    assert!(!run("append", &["--text", "bad"], b"\xff").status.success());
    let query = br#"{"order":"recent","text":"hello world"}"#;
    assert!(String::from_utf8_lossy(&run("recent", &[], query).stdout).contains("notes.md"));
    assert!(
        run("append", &["--text", "notes.md"], b"replacement")
            .status
            .success()
    );
    assert!(run("squash", &[], b"").status.success());
    assert_eq!(run("recent", &[], query).stdout, b"[]\n");
    assert!(run("prune", &[], b"").status.success());
    assert!(run("prune", &["--apply"], b"").status.success());
    assert!(run("check", &[], b"").status.success());
    assert_eq!(run("recent", &[], query).stdout, b"[]\n");
}

#[test]
fn recover_previous_generation_after_damage() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path().join("store");
    let restored = tmp.path().join("restored");
    for (op, id) in [("init", "first"), ("append", "second")] {
        let mut p = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(op)
            .arg(&root)
            .args(["--text", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("cli");
        p.stdin
            .take()
            .expect("stdin")
            .write_all(b"canary")
            .expect("send");
        assert!(p.wait().expect("wait").success());
    }
    std::fs::write(root.join("manifest-2"), b"invalid").expect("simulate damage");
    let recover = || {
        Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg("recover")
            .arg(&root)
            .arg("1")
            .arg(&restored)
            .output()
            .expect("recover")
    };
    assert!(recover().status.success());
    assert!(!recover().status.success());
    let output = Command::new(env!("CARGO_BIN_EXE_indicis"))
        .arg("check")
        .arg(restored)
        .output()
        .expect("check");
    let meta: serde_json::Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(meta["live"], 1);
    assert_eq!(
        std::fs::read(root.join("manifest-2")).expect("original"),
        b"invalid"
    );
}

#[test]
fn many_checks_every_partition_and_keeps_newer_deltas() {
    let tmp = tempfile::tempdir().expect("private stores");
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    let run = |op: &str, paths: &[&std::path::Path], data: &str| {
        let mut p = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(op)
            .args(paths)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cli");
        p.stdin
            .take()
            .expect("stdin")
            .write_all(data.as_bytes())
            .expect("request");
        p.wait_with_output().expect("result")
    };
    let query = r#"{"text":"log","order":"recent","limit":1}"#;
    assert!(
        run(
            "init",
            &[&a],
            r#"{"records":[{"namespace":"a","id":"1","text":"log","time":10}]}"#
        )
        .status
        .success()
    );
    assert!(
        run(
            "init",
            &[&b],
            r#"{"records":[{"namespace":"b","id":"2","text":"log","time":1}]}"#
        )
        .status
        .success()
    );
    assert_eq!(
        run("recent-many", &[&a, &b], query).stdout,
        b"[{\"namespace\":\"a\",\"id\":\"1\"}]\n"
    );
    assert!(
        run(
            "append",
            &[&b],
            r#"{"records":[{"namespace":"b","id":"3","text":"log","time":11}]}"#
        )
        .status
        .success()
    );
    assert_eq!(
        run("recent-many", &[&a, &b], query).stdout,
        b"[{\"namespace\":\"b\",\"id\":\"3\"}]\n"
    );
    assert!(!run("recent-many", &[&a, &a], query).status.success());
    std::fs::write(b.join("manifest-2"), b"broken").expect("corrupt");
    let result = run("recent-many", &[&a, &b], query);
    assert!(!result.status.success());
    assert_eq!(result.stdout, b"");
}
