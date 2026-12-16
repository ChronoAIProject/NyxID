use serde_json::json;
use std::{
    io::Write,
    os::unix::fs::symlink,
    process::{Command, Stdio},
};

#[test]
fn share_worker_identifies_only_missing_workspace_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let excluded = root.join("private");
    std::fs::create_dir_all(&excluded).unwrap();
    std::fs::write(root.join("present"), b"image bytes").unwrap();
    symlink(&root, root.join("inside")).unwrap();
    symlink(tmp.path(), root.join("outside")).unwrap();
    symlink(tmp.path().join("absent"), root.join("dangling")).unwrap();
    for (path, code) in [
        ("present", 0),
        ("missing.png", 44),
        ("missing/sub/image.png", 44),
        ("inside/missing.png", 44),
        ("private/missing.png", 1),
        ("outside/missing.png", 1),
        ("dangling", 1),
        ("../missing.png", 1),
        ("missing/../private/image.png", 1),
    ] {
        let header = serde_json::to_vec(&json!({
            "roots": [&root], "excluded": [&excluded], "operation": "share_file",
            "parameters": {"path":path,"max_bytes":1024}
        }))
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_nyxid"))
            .args(["node", "machine-transfer-worker"])
            .env("NYXID_NO_UPDATE_CHECK", "1")
            .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
            .env("NYXID_TELEMETRY", "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(&(header.len() as u32).to_le_bytes())
            .unwrap();
        stdin.write_all(&header).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{path}");
        assert_eq!(
            output.stdout,
            if code == 0 { &b"image bytes"[..] } else { &[] }
        );
    }
}
