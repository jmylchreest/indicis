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

#[test]
fn query_many_is_strict_and_omits_content() {
    let dir = tempfile::tempdir().expect("private");
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let invoke = |op: &str, paths: &[&std::path::Path], data: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .arg(op)
            .args(paths)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cli");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(data.as_bytes())
            .expect("payload");
        child.wait_with_output().expect("exit")
    };
    for (path, ns) in [(&a, "a"), (&b, "b")] {
        let data = serde_json::json!({"version":1,"records":[{"namespace":ns,"id":"1","text":"logs private-canary"}]});
        assert!(invoke("build", &[path], &data.to_string()).status.success());
    }
    let query =
        r#"{"text":"logs","highlight":true,"distinct":true,"context":{"namespaces":{"b":5}}}"#;
    let out = invoke("query-many", &[&a, &b], query);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("response");
    assert_eq!(json["hits"][0]["namespace"], "b");
    assert_eq!(json["hits"][0]["spans"][0]["end"], 4);
    assert_eq!(json["hits"][0]["frequency"], 2);
    assert!(!json.to_string().contains("canary"));
    let out = invoke("query-many", &[&a, &a], query);
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("canary"));
}

#[test]
fn durable_shell_and_migration() {
    let tmp = tempfile::tempdir().expect("dir");
    let path = tmp.path().join("db");
    let db = |op: &str, args: &[&str], input: &[u8]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .args(["db", op])
            .arg(&path)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("run");
        cmd.stdin
            .take()
            .expect("stdin")
            .write_all(input)
            .expect("input");
        let out = cmd.wait_with_output().expect("wait");
        assert!(out.status.success());
        out.stdout
    };
    assert_eq!(
        db(
            "import",
            &[],
            br#"{"version":1,"records":[{"namespace":"a","id":"1","text":"sample"}]}"#
        ),
        b"1\n"
    );
    assert_eq!(
        db(
            "commit",
            &["1"],
            br#"{"delete":[{"namespace":"a","id":"1"}]}"#
        ),
        b"2\n"
    );
    assert_eq!(db("rollback", &["2", "1"], b""), b"3\n");
    let out = String::from_utf8(db("shell", &[], b"bad input\n{\"text\":\"sample\"}\n"))
        .expect("json lines");
    assert_eq!(out.lines().count(), 2);
    assert!(out.contains("Invalid") && out.contains("\"total\":1") && !out.contains("sample"));
    assert!(
        String::from_utf8(db("export", &[], b""))
            .expect("json")
            .contains("sample")
    );
}

#[test]
fn per_index_compression() {
    let tmp = tempfile::tempdir().expect("private");
    let path = tmp.path().join("db");
    let run = |op: &str, args: &[&str], options: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .args(["db", op])
            .arg(&path)
            .args(args)
            .env("INDICIS_OPTIONS", options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run");
        if op == "create" && options.contains("raw") {
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(br#"{"version":1,"records":[]}"#)
                .expect("input");
        }
        child.wait_with_output().expect("result")
    };
    assert!(
        !run("create", &[], r#"{"compression":"bad"}"#)
            .status
            .success()
    );
    assert!(!path.exists());
    assert!(
        run("create", &[], r#"{"compression":"raw"}"#)
            .status
            .success()
    );
    let inspect = || {
        serde_json::from_slice::<serde_json::Value>(&run("compression", &[], "{}").stdout)
            .expect("settings")
    };
    assert_eq!(inspect()["codec"], "raw");
    if cfg!(feature = "lz4") {
        assert!(
            run("compact", &["1"], r#"{"compression":"lz4"}"#)
                .status
                .success()
        );
        assert_eq!(inspect()["codec"], "lz4");
    }
}

#[test]
fn quick_help_and_version() {
    for (args, expected) in [
        (vec![], "db --help"),
        (vec!["db", "--help"], "query DIR"),
        (vec!["--version"], env!("CARGO_PKG_VERSION")),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_indicis"))
            .args(args)
            .output()
            .expect("run");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains(expected));
    }
}
