//! Real executable paths exercise refusal before TLS, the update lock, or activation.
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::process::Command;

struct Install {
    temp: tempfile::TempDir,
    binary: PathBuf,
}

impl Install {
    fn new(relative: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp
            .path()
            .join(relative)
            .with_extension(std::env::consts::EXE_EXTENSION);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_nyxid"), &binary).unwrap();
        fs::create_dir(temp.path().join("home")).unwrap();
        Self { temp, binary }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .arg("update")
            .args(args)
            .current_dir(self.temp.path())
            .env("HOME", self.temp.path().join("home"))
            .env("USERPROFILE", self.temp.path().join("home"))
            .env("NYXID_INSTALL_ROOT", self.root())
            .env("NYXID_ACTIVE_SYMLINK", &self.binary)
            .env("XDG_CONFIG_HOME", self.temp.path().join("config"))
            .env("XDG_DATA_HOME", self.temp.path().join("data"))
            .env("DO_NOT_TRACK", "1")
            .env("NYXID_NO_UPDATE_CHECK", "1")
            .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env_remove("https_proxy")
            .env_remove("http_proxy")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("NYXID_INSTALL_MANAGER")
            .env_remove("NYXID_INSTALL_PACKAGE")
            .env_remove("NYXID_CLI_UNMANAGED_INSTALL")
            .env_remove("NYXID_URL")
            .env_remove("CODEX_HOME")
            .env_remove("PNPM_HOME")
            .env_remove("CARGO_HOME")
            .env_remove("HOMEBREW_CELLAR")
            .env_remove("NYXID_CA_CERT")
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSL_CERT_DIR")
            .kill_on_drop(true);
        command
    }

    fn root(&self) -> PathBuf {
        self.temp.path().join("versions")
    }

    fn digest(&self) -> Vec<u8> {
        Sha256::digest(fs::read(&self.binary).unwrap()).to_vec()
    }
}

async fn output(command: &mut Command) -> Output {
    // On Linux, a parallel test's fork can hold the freshly copied binary open
    // for writing until its exec, so the spawn briefly fails with ETXTBSY.
    for _ in 0..100 {
        match tokio::time::timeout(Duration::from_secs(20), command.output())
            .await
            .unwrap()
        {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            result => return result.unwrap(),
        }
    }
    panic!("the copied binary stayed busy");
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_refused(output: &Output, manager: &str, upgrade: &str, json: bool) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    if json {
        assert!(output.stderr.is_empty(), "{}", stderr(output));
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["error"], "managed_install");
        assert_eq!(value["status"], "refused");
        assert_eq!(value["package_manager"], manager);
        assert_eq!(value["upgrade_command"], upgrade);
        assert_eq!(value["skills_only_command"], "nyxid update --skills-only");
        assert_eq!(value["force_command"], "nyxid update --force");
        assert!(value["binary_path"].is_string());
    } else {
        assert!(output.stdout.is_empty(), "{output:?}");
        let text = stderr(output);
        assert!(
            text.starts_with("Error: Refusing in-place self-update"),
            "{text}"
        );
        assert!(text.contains(&format!("\n  {upgrade}\n")), "{text}");
        assert!(text.contains("nyxid update --skills-only"));
        assert!(text.contains("nyxid update --force"));
    }
}

#[tokio::test]
async fn managed_binaries_refuse_all_binary_updates_but_allow_skills_and_listing() {
    for (relative, manager, upgrade) in [
        (
            "Cellar/nyxid/0.79.0/bin/nyxid",
            "homebrew",
            "brew upgrade nyxid",
        ),
        (
            "node_modules/@nyxids/cli/bin/nyxid",
            "npm",
            "npm update -g @nyxids/cli",
        ),
        (
            ".cargo/bin/nyxid",
            "cargo",
            "cargo install --git https://github.com/ChronoAIProject/NyxID nyxid-cli --locked --force",
        ),
    ] {
        let install = Install::new(relative);
        let original = install.digest();
        for args in [
            &[][..],
            &["--json"][..],
            &["--output", "json"][..],
            &["--rollback"][..],
            &["--rollback", "--json"][..],
            &["--version", "0.79.0"][..],
            &["--from-source"][..],
        ] {
            let result = output(&mut install.command(args)).await;
            assert_refused(
                &result,
                manager,
                upgrade,
                args.contains(&"json") || args.contains(&"--json"),
            );
            assert!(
                !install.root().exists(),
                "refusal must not acquire the update lock"
            );
        }
        // Invalid TLS configuration would fail if even a client were constructed.
        let result = output(
            install
                .command(&[])
                .env("NYXID_CA_CERT", install.temp.path().join("missing.pem")),
        )
        .await;
        assert_refused(&result, manager, upgrade, false);
        assert_eq!(install.digest(), original, "refusal changed binary bytes");

        let listing = output(&mut install.command(&["--list-versions", "--json"])).await;
        assert!(listing.status.success(), "{}", stderr(&listing));
        let value: Value = serde_json::from_slice(&listing.stdout).unwrap();
        assert_eq!(
            value["install_root"],
            install.root().to_string_lossy().as_ref()
        );
        assert_eq!(value["versions"], serde_json::json!([]));
        assert!(!install.root().exists());

        let skills = output(&mut install.command(&["--skills-only"])).await;
        assert!(skills.status.success(), "{}", stderr(&skills));
        assert_eq!(
            install.digest(),
            original,
            "skills refresh changed binary bytes"
        );

        let retained = install
            .root()
            .join("v0.78.0")
            .join(install.binary.file_name().unwrap());
        fs::create_dir_all(retained.parent().unwrap()).unwrap();
        fs::write(&retained, b"retained binary fixture").unwrap();
        let listing = output(&mut install.command(&["--list-versions", "--output", "json"])).await;
        assert!(listing.status.success(), "{}", stderr(&listing));
        let value: Value = serde_json::from_slice(&listing.stdout).unwrap();
        assert_eq!(
            value["versions"],
            serde_json::json!([
                {"tag": "v0.78.0", "binary": retained, "active": false}
            ])
        );
    }
}

#[tokio::test]
async fn overrides_force_and_invalid_manager_are_enforced_before_activation() {
    let install = Install::new("Cellar/nyxid/0.79.0/bin/nyxid");
    let original = install.digest();
    let invalid = output(
        install
            .command(&[])
            .env("NYXID_INSTALL_MANAGER", "standalon"),
    )
    .await;
    assert_eq!(invalid.status.code(), Some(1));
    assert!(stderr(&invalid).contains("Unrecognized NYXID_INSTALL_MANAGER"));
    assert!(!install.root().exists());

    for args in [&["--rollback", "--force"][..], &["--rollback"][..]] {
        let mut command = install.command(args);
        if !args.contains(&"--force") {
            command.env("NYXID_INSTALL_MANAGER", "none");
        }
        let result = output(&mut command).await;
        assert_eq!(result.status.code(), Some(1));
        assert!(
            stderr(&result).contains("No previous nyxid version"),
            "{}",
            stderr(&result)
        );
        assert!(!stderr(&result).contains("Refusing in-place"));
    }
    let unmanaged = output(
        install
            .command(&["--rollback"])
            .env("NYXID_CLI_UNMANAGED_INSTALL", "1"),
    )
    .await;
    assert!(stderr(&unmanaged).contains("No previous nyxid version"));
    assert_eq!(install.digest(), original);
}

#[tokio::test]
async fn refusal_makes_no_proxy_connection_and_auto_enable_preserves_policy() {
    let install = Install::new("node_modules/@nyxids/cli/bin/nyxid");
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let result = output(install.command(&[]).env(
        "HTTPS_PROXY",
        format!("http://{}", proxy.local_addr().unwrap()),
    ))
    .await;
    assert_refused(&result, "npm", "npm update -g @nyxids/cli", false);
    assert_eq!(
        proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!install.root().exists());

    fs::create_dir_all(install.root()).unwrap();
    let policy = install.root().join(".auto-update.json");
    fs::write(&policy, b"existing-policy-sentinel").unwrap();
    let enabled = output(&mut install.command(&["auto", "enable"])).await;
    assert_eq!(enabled.status.code(), Some(1));
    assert!(
        stderr(&enabled).contains("managed by npm"),
        "{}",
        stderr(&enabled)
    );
    assert!(stderr(&enabled).contains("npm update -g @nyxids/cli"));
    assert_eq!(fs::read(&policy).unwrap(), b"existing-policy-sentinel");
    let invalid_ca = output(
        install
            .command(&["auto", "enable"])
            .env("NYXID_CA_CERT", install.temp.path().join("missing.pem")),
    )
    .await;
    assert!(!stderr(&invalid_ca).contains("managed by npm"));
    assert_eq!(fs::read(&policy).unwrap(), b"existing-policy-sentinel");
}

#[cfg(unix)]
#[tokio::test]
async fn migrated_cargo_symlink_and_canonical_version_root_are_standalone() {
    let install = Install::new("versions/v0.79.0/nyxid");
    let legacy = install.temp.path().join(".cargo/bin/nyxid");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&install.binary, &legacy).unwrap();
    let root_alias = install.temp.path().join("versions-alias");
    std::os::unix::fs::symlink(install.root(), &root_alias).unwrap();
    let mut command = install.command(&["--rollback"]);
    command.as_std_mut().env("NYXID_INSTALL_ROOT", &root_alias);
    // Invoke the legacy Cargo path; the running executable resolves into versions.
    let mut legacy_command = Command::new(&legacy);
    legacy_command.args(command.as_std().get_args());
    for (key, value) in command.as_std().get_envs() {
        if let Some(value) = value {
            legacy_command.env(key, value);
        } else {
            legacy_command.env_remove(key);
        }
    }
    legacy_command
        .current_dir(install.temp.path())
        .kill_on_drop(true);
    let result = output(&mut legacy_command).await;
    assert_eq!(result.status.code(), Some(1));
    assert!(
        stderr(&result).contains("No previous nyxid version"),
        "{}",
        stderr(&result)
    );
    assert!(!stderr(&result).contains("managed by Cargo"));
    assert_eq!(
        fs::canonicalize(legacy).unwrap(),
        fs::canonicalize(&install.binary).unwrap()
    );
}

#[test]
fn update_force_conflicts_and_auto_json_scope_are_parsed_correctly() {
    // Exercise Clap without touching an installation or reaching the network.
    for flag in ["--check", "--list-versions", "--skills-only"] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_nyxid"))
            .args(["update", "--force", flag])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
    let help = std::process::Command::new(env!("CARGO_BIN_EXE_nyxid"))
        .args(["update", "auto", "status", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert_eq!(
        String::from_utf8_lossy(&help.stdout)
            .matches("--json")
            .count(),
        1
    );
    assert!(!String::from_utf8_lossy(&help.stdout).contains("--force"));
    for flag in ["--json", "--force", "--output=json"] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_nyxid"))
            .args(["update", flag, "auto", "status"])
            .env("DO_NOT_TRACK", "1")
            .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
            .env("NYXID_NO_UPDATE_CHECK", "1")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(
            stderr(&result)
                .contains("Automatic update policy cannot be combined with manual update flags")
        );
    }
}
