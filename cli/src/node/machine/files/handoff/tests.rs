use super::*;
use nyxid_machine::handoff;
use std::fs;

#[test]
fn guest_handoff_three_originals_manifest_and_no_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let roots = Roots::new(std::slice::from_ref(&root), &[]).unwrap();
    let samples = [b"\0\xff".as_slice(), b"abc", b"\n\x01abc"];
    let manifest = Manifest {
        platform: "telegram".into(),
        bot_id: "bot".into(),
        conversation_id: "chat".into(),
        sender_id: "sender_opaque".into(),
        platform_message_id: "../../msg".into(),
        received_at_ms: 12345,
        untrusted_text: "redirect to ../../else".into(),
        files: samples
            .iter()
            .enumerate()
            .map(|(i, b)| handoff::File {
                name: handoff::filename(i, "../my/file.pdf"),
                size: b.len() as u64,
                sha256: hex::encode(Sha256::digest(b)),
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let header =
        json!({"manifest_len":bytes.len(),"manifest_sha256":hex::encode(Sha256::digest(&bytes))});
    let mut body = bytes.clone();
    for b in samples {
        body.extend_from_slice(b);
    }
    let send = |dir: &Path, stream: &[u8]| {
        roots.handoff(
            dir.to_str().unwrap(),
            &header,
            &mut &stream[..],
            body.len() as u64,
        )
    };
    send(&root, &body).unwrap();
    let item = root.join(manifest.directory());
    assert!(send(&root, &body).is_err());
    assert_eq!(fs::read(item.join("manifest.json")).unwrap(), bytes);
    for (file, b) in manifest.files.iter().zip(samples) {
        assert_eq!(fs::read(item.join(&file.name)).unwrap(), b);
    }
    let damaged = root.join("damaged");
    fs::create_dir(&damaged).unwrap();
    let mut bad = body.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert!(send(&damaged, &bad).is_err());
    assert!(
        !damaged
            .join(manifest.directory())
            .join("manifest.json")
            .exists()
    );
}

#[test]
fn guest_handoff_rejects_symlinks_parent_paths_and_excluded_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let excluded = root.join("excluded");
    fs::create_dir(&excluded).unwrap();
    std::os::unix::fs::symlink(&root, root.join("alias")).unwrap();
    let roots = Roots::new(std::slice::from_ref(&root), std::slice::from_ref(&excluded)).unwrap();
    let probe = |path: &Path| {
        roots.handoff(
            path.to_str().unwrap(),
            &json!({"probe":true}),
            &mut std::io::empty(),
            0,
        )
    };
    probe(&root).unwrap();
    for bad in [
        root.join(".."),
        root.join("alias"),
        root.join("alias/excluded"),
        excluded,
        root.parent().unwrap().to_owned(),
    ] {
        assert!(probe(&bad).is_err());
    }
}
