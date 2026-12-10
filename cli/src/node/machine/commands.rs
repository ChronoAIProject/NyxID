use anyhow::{Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use nyxid_machine::ComputerMode;
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
pub enum Mode {
    Standard,
    Unrestricted,
}

#[derive(Args)]
pub struct Enable {
    #[arg(long)]
    pub shell: bool,
    #[arg(long)]
    pub files: bool,
    #[arg(long)]
    pub computer: bool,
    /// Explicit browser ceiling; omitted inherits the computer setting.
    #[arg(long, num_args=0..=1, default_missing_value="true")]
    pub browser: Option<bool>,
    #[arg(long = "root")]
    pub roots: Vec<PathBuf>,
    #[arg(long, value_enum, default_value = "standard")]
    pub computer_mode: Mode,
    #[arg(long)]
    pub allow_root: bool,
    #[arg(long)]
    pub cua_driver: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Give agents machine access; with no capability flags, enable shell and files.
    Enable(Enable),
    /// Disable capabilities locally. Restart the daemon to apply.
    Disable {
        #[arg(long)]
        shell: bool,
        #[arg(long)]
        files: bool,
        #[arg(long)]
        computer: bool,
        #[arg(long)]
        browser: bool,
        #[arg(long)]
        all: bool,
    },
    /// Show capabilities, roots, driver readiness and machine safety guidance.
    Status,
}

pub async fn run(command: Commands, config: Option<&str>, profile: Option<&str>) -> Result<()> {
    let explicit_config = config.map(PathBuf::from);
    let directory = crate::node::config::resolve_config_dir_with_profile(config, profile)?;
    let path = directory.join("config.toml");
    let mut config = crate::node::config::NodeConfig::load(&path)?;
    match command {
        Commands::Enable(args) => {
            let defaults = !args.shell && !args.files && !args.computer && args.browser.is_none();
            let identity = super::process::Identity::resolve(config.machine.agent_user.as_deref())?;
            let browser =
                super::process::Identity::resolve(config.machine.browser_user.as_deref())?;
            if !args.allow_root
                && (((args.shell || defaults) && identity.uid == 0)
                    || ((args.computer || args.browser == Some(true)) && browser.uid == 0))
            {
                bail!(
                    "Commands or computer input would run as root. Prefer the machine container or a separated VM; pass --allow-root to explicitly accept full root access."
                );
            }
            config.machine.shell |= args.shell || defaults;
            config.machine.files |= args.files || defaults;
            config.machine.computer |= args.computer;
            if let Some(browser) = args.browser {
                config.machine.browser = Some(browser);
            }
            config.machine.allow_root |= args.allow_root;
            if !args.roots.is_empty() {
                config.machine.roots = args.roots;
            }
            if config.machine.roots.is_empty() {
                config
                    .machine
                    .roots
                    .push(identity.home.join("nyxid-workspace"));
            }
            for root in &mut config.machine.roots {
                std::fs::create_dir_all(&*root)?;
                *root = root.canonicalize()?;
            }
            if args.computer || args.browser == Some(true) {
                config.machine.computer_mode = match args.computer_mode {
                    Mode::Standard => ComputerMode::Standard,
                    Mode::Unrestricted => ComputerMode::Unrestricted,
                };
                if matches!(args.computer_mode, Mode::Unrestricted) {
                    eprintln!(
                        "WARNING: unrestricted cua mode bypasses driver approval prompts and permits full desktop control. Use a disposable machine."
                    );
                }
                let binary = if let Some(path) = args.cua_driver {
                    super::cua::verify_version(&path).await?;
                    path.canonicalize()?
                } else {
                    super::cua::install(&directory).await?
                };
                config.machine.cua_driver = Some(binary);
            }
            config.machine.validate().map_err(anyhow::Error::msg)?;
            config.save(&path)?;
            eprintln!(
                "Machine access enabled. Agents have the command user's full permissions; roots constrain file tools and working directories, not the shell. A VM or container is recommended because prompt injection is possible. Restart the node daemon to apply."
            );
        }
        Commands::Disable {
            shell,
            files,
            computer,
            browser,
            all,
        } => {
            if !shell && !files && !computer && !browser && !all {
                bail!("choose --shell, --files, --browser, --computer or --all");
            }
            if shell || all {
                config.machine.shell = false;
            }
            if files || all {
                config.machine.files = false;
            }
            if browser || all {
                config.machine.browser = Some(false);
            }
            if computer || all {
                config.machine.computer = false;
            }
            config.save(&path)?;
            eprintln!("Capabilities disabled locally. Restart the node daemon to apply.");
        }
        Commands::Status => {
            let (status, notices) = status_report(
                &config.machine,
                &directory,
                std::path::Path::new("/"),
                explicit_config.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            for line in notices {
                eprintln!("{line}");
            }
        }
    }
    Ok(())
}

fn status_report(
    config: &nyxid_machine::config::Config,
    directory: &std::path::Path,
    policy_root: &std::path::Path,
    explicit_config: Option<&std::path::Path>,
) -> Result<(serde_json::Value, Vec<String>)> {
    // Never construct a Runtime or probe drivers here: a separate
    // process must not bind the daemon's socket or launch Chromium.
    let mut cached = read_status(directory);
    let fresh = cached.as_ref().is_some_and(|row| {
        let age = chrono::Utc::now()
            .timestamp_millis()
            .saturating_sub(row.observed_at_ms);
        (0..=100_000).contains(&age)
    });
    let custody = cached
        .as_ref()
        .filter(|_| fresh)
        .and_then(|row| row.credential_custody)
        .unwrap_or_default();
    let custody_diagnostic = cached
        .as_ref()
        .filter(|_| fresh)
        .and_then(|row| row.credential_custody_diagnostic)
        .filter(|_| !custody.all_denied());
    if let Some(row) = cached.as_mut() {
        row.apply_custody(custody);
        row.credential_custody_diagnostic = custody_diagnostic;
    }
    let commands_isolated = custody.command == crate::node::custody::Observation::Denied;
    let mut status = match cached.as_ref() {
        Some(row) => serde_json::to_value(row)?,
        None => serde_json::json!({
            "shell": config.shell, "files": config.files,
            "computer": config.computer, "browser": config.browser_enabled(), "roots": config.roots,
            "readiness": "unknown; start the node daemon to publish live status",
        }),
    };
    status["commands_isolated"] = serde_json::json!(commands_isolated);
    status["credential_custody"] = serde_json::to_value(custody)?;
    if let Some(diagnostic) = custody_diagnostic {
        status["credential_custody_diagnostic"] = serde_json::to_value(diagnostic)?;
    }
    if !fresh {
        if let Some(object) = status.as_object_mut() {
            object.remove("credential_custody_diagnostic");
        }
        status["browser_isolated"] = serde_json::json!(false);
        status["readiness"] = serde_json::json!("unknown; cached custody observation expired");
    }
    status["separation_choice"] = serde_json::json!(config.separation_choice);

    let mut notices = vec![
        "Read-only status: cached daemon observation; no browsers or live probes started.".into(),
    ];
    if let Some(diagnostic) = custody_diagnostic {
        notices.push(diagnostic.public_message());
    }

    // Read-only policy check: detects extension ID mismatch directly even if
    // the daemon has not refreshed machine-status.json, and also honors a fresh
    // mismatch recorded by a newer daemon binary (e.g. under machine-update/active).
    let live_policy = if config.browser_enabled() {
        match config.managed_browser.as_ref() {
            Some(managed) if managed.container => Some(("container", None, None)),
            Some(managed) => {
                let pin = super::browser::extension_pin();
                match super::browser::inspect_policy_in(policy_root, managed, &pin) {
                    Some(super::browser::PolicyStatus::Current) => Some(("current", None, None)),
                    Some(super::browser::PolicyStatus::ExtensionIdMismatch {
                        expected,
                        policy,
                        manifest,
                    }) => {
                        let setup_command = super::browser::recovery_setup_command_for(
                            config,
                            directory,
                            dirs::home_dir().as_deref(),
                            explicit_config,
                        );
                        Some((
                            "extension_id_mismatch",
                            Some(nyxid_machine::BrowserPolicyMismatch {
                                reason: super::browser::POLICY_MISMATCH_REASON.into(),
                                setup_command,
                            }),
                            Some((expected, policy, manifest)),
                        ))
                    }
                    Some(super::browser::PolicyStatus::PackageHashMismatch { .. }) => {
                        Some(("package_hash_mismatch", None, None))
                    }
                    Some(super::browser::PolicyStatus::Missing) => Some(("missing", None, None)),
                    None => Some(("unknown", None, None)),
                }
            }
            None => Some(("not_configured", None, None)),
        }
    } else {
        None
    };

    let cached_mismatch = cached
        .as_ref()
        .filter(|_| fresh)
        .and_then(|row| row.profile.browser_policy_mismatch.clone());
    if let Some((policy_state, live_mismatch, ids)) = live_policy {
        let mismatch = live_mismatch.or(cached_mismatch);
        if let Some(mismatch) = mismatch {
            status["saved_login_ready"] = serde_json::json!(false);
            status["browser_policy_status"] = serde_json::json!("extension_id_mismatch");
            status["browser_policy_mismatch"] = serde_json::to_value(&mismatch)?;
            if let Some((expected, policy, manifest)) = ids {
                notices.push(format!(
                    "{}: installed managed browser policy ({}) or native-messaging manifest ({}) does not match this node's pinned extension ({}). Rerun setup to update managed browser policies:\n  {}",
                    mismatch.reason,
                    policy.as_deref().unwrap_or("missing"),
                    manifest.as_deref().unwrap_or("missing"),
                    expected,
                    mismatch.setup_command
                ));
            } else {
                notices.push(format!(
                    "{}: installed managed browser policy or native-messaging manifest does not match the running node's pinned extension. Rerun setup to update managed browser policies:\n  {}",
                    mismatch.reason, mismatch.setup_command
                ));
            }
        } else {
            status["browser_policy_status"] = serde_json::json!(policy_state);
            if let Some(object) = status.as_object_mut() {
                object.remove("browser_policy_mismatch");
            }
        }
    } else if let Some(mismatch) = cached_mismatch {
        status["saved_login_ready"] = serde_json::json!(false);
        status["browser_policy_status"] = serde_json::json!("extension_id_mismatch");
        status["browser_policy_mismatch"] = serde_json::to_value(&mismatch)?;
        notices.push(format!(
            "{}: installed managed browser policy or native-messaging manifest does not match the running node's pinned extension. Rerun setup to update managed browser policies:\n  {}",
            mismatch.reason, mismatch.setup_command
        ));
    }
    if let Some(reason) = cached
        .as_ref()
        .and_then(|row| row.profile.separated.as_ref())
        .and_then(|support| support.reason.as_deref())
    {
        notices.push(format!(
            "{reason}: {}",
            nyxid_machine::context::unavailable_message(reason)
        ));
    }
    if config.separation_choice.is_none() {
        notices.push(
            "No intent recorded for new assignments. Existing assignments keep their stored mode. Rerun node setup with --separation automatic, require-separated or shared-legacy to choose.".into(),
        );
    }
    if config.agent_user.is_none() {
        notices.push(
            "Saved logins require managed browser policies and owner opt-in on the Assistant → Machines page. Commands run as the browser user, so a misbehaving or prompt-injected agent could read typed values. Prefer the machine container or a separated VM.".into(),
        );
    }
    if config.shell && !commands_isolated {
        notices.push(
            "Not isolated: agent commands can read this node's stored credentials, signing secret and node token, including its config and local credential store. Prefer the container or --separate-users; you may continue on this machine.".into(),
        );
    }
    if config.shell {
        notices.push(
            "Shell commands have this OS user's full access. Workspace roots constrain only file tools and working directories.".into(),
        );
    }
    if config.allow_root {
        notices.push("WARNING: root access is explicitly allowed.".into());
    }
    if (config.computer || config.browser_enabled()) && cfg!(target_os = "macos") {
        notices.push(
            "The computer_permissions fields report Screen Recording and Accessibility for the running driver. With direct MCP, macOS attributes these grants to the app launching the node (for example Terminal), so enable that app in System Settings and restart the node. Saved-login filling also needs admin-installed managed browser policies.".into(),
        );
    }
    Ok((status, notices))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedStatus {
    observed_at_ms: i64,
    #[serde(default)]
    credential_custody: Option<crate::node::custody::Status>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_diagnostic",
        skip_serializing_if = "Option::is_none"
    )]
    credential_custody_diagnostic: Option<crate::node::custody::Diagnostic>,
    #[serde(flatten)]
    profile: nyxid_machine::MachineProfile,
}

fn deserialize_optional_diagnostic<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<crate::node::custody::Diagnostic>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}
impl CachedStatus {
    fn apply_custody(&mut self, custody: crate::node::custody::Status) {
        use crate::node::custody::Observation::Denied;
        self.profile.commands_isolated = Some(custody.command == Denied);
        self.profile.browser_isolated &= custody.browser == Denied && custody.developer == Denied;
        if let Some(evidence) = self.profile.separation_evidence.as_mut() {
            evidence.credential_custody = Some(custody.all_denied());
            self.profile.separated = Some(evidence.support());
        } else {
            self.profile.separated = Some(nyxid_machine::context::Support {
                available: false,
                landlock_abi: self.profile.separated.as_ref().and_then(|s| s.landlock_abi),
                reason: Some("separated_capabilities_not_reported".into()),
            });
        }
    }
}
fn read_status(directory: &std::path::Path) -> Option<CachedStatus> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut bytes = Vec::new();
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join("machine-status.json"))
        .ok()?
        .take(128 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::custody::{Observation, Status};

    #[test]
    fn status_never_retains_browser_or_separation_claims_without_current_custody() {
        for custody in [
            Status::default(),
            Status {
                command: Observation::Denied,
                browser: Observation::Denied,
                developer: Observation::Accessible,
            },
        ] {
            let mut row = CachedStatus {
                observed_at_ms: 0,
                credential_custody: None,
                credential_custody_diagnostic: None,
                profile: nyxid_machine::MachineProfile {
                    commands_isolated: Some(true),
                    browser_isolated: true,
                    separation_evidence: Some(nyxid_machine::context::Evidence {
                        version: nyxid_machine::context::EVIDENCE_VERSION,
                        credential_custody: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            };
            row.apply_custody(custody);
            assert!(!row.profile.browser_isolated);
            assert!(!row.profile.separated.as_ref().unwrap().available);
            assert_eq!(
                row.profile.separation_evidence.unwrap().credential_custody,
                Some(false)
            );
            assert_eq!(
                row.profile.commands_isolated,
                Some(custody.command == Observation::Denied)
            );
        }
    }

    #[test]
    fn status_without_evidence_cannot_retain_an_old_support_advertisement() {
        let mut row = CachedStatus {
            observed_at_ms: 0,
            credential_custody: None,
            credential_custody_diagnostic: None,
            profile: nyxid_machine::MachineProfile {
                separated: Some(nyxid_machine::context::Support {
                    available: true,
                    landlock_abi: Some(6),
                    reason: None,
                }),
                ..Default::default()
            },
        };
        row.apply_custody(Status::default());
        let support = row.profile.separated.unwrap();
        assert!(!support.available);
        assert_eq!(
            support.reason.as_deref(),
            Some("separated_capabilities_not_reported")
        );
    }

    #[test]
    fn cached_status_diagnostic_is_additive_and_optional() {
        let legacy_json = serde_json::json!({
            "observed_at_ms": 12345,
            "credential_custody": {
                "command": "denied",
                "browser": "denied",
                "developer": "denied"
            },
            "version": nyxid_machine::PROTOCOL_VERSION,
            "shell": true,
            "files": true
        });
        let legacy: CachedStatus = serde_json::from_value(legacy_json).unwrap();
        assert!(legacy.credential_custody_diagnostic.is_none());
        let serialized_legacy = serde_json::to_value(&legacy).unwrap();
        assert!(
            serialized_legacy
                .get("credential_custody_diagnostic")
                .is_none()
        );

        let diag = crate::node::custody::Diagnostic {
            check: crate::node::custody::FailureKind::ProbeTimeout,
            role: Some(crate::node::custody::Role::Command),
        };
        let with_diag = CachedStatus {
            observed_at_ms: 12345,
            credential_custody: Some(Status::default()),
            credential_custody_diagnostic: Some(diag),
            profile: nyxid_machine::MachineProfile::default(),
        };
        let encoded = serde_json::to_value(&with_diag).unwrap();
        assert_eq!(
            encoded["credential_custody_diagnostic"]["check"],
            "probe_timeout"
        );
        assert_eq!(encoded["credential_custody_diagnostic"]["role"], "command");
        let decoded: CachedStatus = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.credential_custody_diagnostic, Some(diag));
    }

    #[test]
    fn read_status_tolerates_unknown_diagnostic_enum_values_from_newer_daemons() {
        let dir = tempfile::tempdir().unwrap();
        for bad_diag in [
            serde_json::json!({"check": "future_custody_check_v2", "role": "command"}),
            serde_json::json!({"check": "probe_timeout", "role": "future_worker_role"}),
            serde_json::json!("unexpected_string_shape"),
        ] {
            let payload = serde_json::json!({
                "observed_at_ms": 987654,
                "credential_custody": {
                    "command": "denied",
                    "browser": "denied",
                    "developer": "denied"
                },
                "credential_custody_diagnostic": bad_diag,
                "version": nyxid_machine::PROTOCOL_VERSION,
                "shell": true,
                "files": true
            });
            std::fs::write(
                dir.path().join("machine-status.json"),
                serde_json::to_vec(&payload).unwrap(),
            )
            .unwrap();
            let parsed = read_status(dir.path())
                .expect("unknown diagnostic values must not break machine-status.json parsing");
            assert_eq!(parsed.observed_at_ms, 987654);
            assert!(parsed.credential_custody.unwrap().all_denied());
            assert!(parsed.profile.shell);
            assert!(parsed.credential_custody_diagnostic.is_none());
        }
    }

    #[test]
    fn status_reports_browser_policy_extension_mismatch_and_exact_setup_command() {
        use nyxid_machine::config::{Config, ManagedBrowserConfig};
        let root = tempfile::tempdir().unwrap();
        let policy_root = tempfile::tempdir().unwrap();
        let node_dir = root.path().join("node");
        std::fs::create_dir_all(&node_dir).unwrap();
        let old_id = "a".repeat(32);

        let browser_bin = if cfg!(target_os = "macos") {
            let p_dir = policy_root.path().join("Library/Managed Preferences");
            let m_dir = policy_root
                .path()
                .join("Library/Google/Chrome/NativeMessagingHosts");
            std::fs::create_dir_all(&p_dir).unwrap();
            std::fs::create_dir_all(&m_dir).unwrap();
            let plist_val: plist::Value = serde_json::from_value(serde_json::json!({
                "ExtensionInstallForcelist": [format!("{old_id};http://127.0.0.1:32248/update.xml")],
            }))
            .unwrap();
            let mut bytes = Vec::new();
            plist_val.to_writer_xml(&mut bytes).unwrap();
            std::fs::write(p_dir.join("com.google.Chrome.plist"), bytes).unwrap();
            std::fs::write(
                m_dir.join("dev.nyxid.machine_filler.json"),
                serde_json::to_vec(&serde_json::json!({
                    "name": super::super::browser::NATIVE_HOST,
                    "path": "/opt/nyxid/machine-browser/native-host",
                    "type": "stdio",
                    "allowed_origins": [format!("chrome-extension://{old_id}/")]
                }))
                .unwrap(),
            )
            .unwrap();
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        } else {
            let p_dir = policy_root.path().join("etc/chromium/policies/managed");
            let m_dir = policy_root
                .path()
                .join("etc/chromium/native-messaging-hosts");
            let dpkg = policy_root.path().join("var/lib/dpkg/info");
            let bin_dir = policy_root.path().join("usr/lib/chromium");
            std::fs::create_dir_all(&p_dir).unwrap();
            std::fs::create_dir_all(&m_dir).unwrap();
            std::fs::create_dir_all(&dpkg).unwrap();
            std::fs::create_dir_all(&bin_dir).unwrap();
            let fake_browser = bin_dir.join("chromium");
            std::fs::write(&fake_browser, b"fake").unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fake_browser, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
                let list = dpkg.join("chromium.list");
                std::fs::write(&list, "/usr/lib/chromium/chromium\n").unwrap();
                std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            std::fs::write(
                p_dir.join("nyxid.json"),
                serde_json::to_vec(&serde_json::json!({
                    "ExtensionInstallForcelist": [format!("{old_id};http://127.0.0.1:32248/update.xml")],
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                m_dir.join("dev.nyxid.machine_filler.json"),
                serde_json::to_vec(&serde_json::json!({
                    "name": super::super::browser::NATIVE_HOST,
                    "path": "/opt/nyxid/machine-browser/native-host",
                    "type": "stdio",
                    "allowed_origins": [format!("chrome-extension://{old_id}/")]
                }))
                .unwrap(),
            )
            .unwrap();
            PathBuf::from("/usr/lib/chromium/chromium")
        };

        let config = Config {
            shell: true,
            files: true,
            browser: Some(true),
            managed_browser: Some(ManagedBrowserConfig {
                binary: browser_bin,
                data_dir: node_dir.join("managed-desktop"),
                update_port: 32248,
                container: false,
            }),
            ..Default::default()
        };
        let (status, notices) =
            status_report(&config, &node_dir, policy_root.path(), None).unwrap();
        assert_eq!(status["saved_login_ready"], serde_json::json!(false));
        assert_eq!(
            status["browser_policy_status"],
            serde_json::json!("extension_id_mismatch")
        );
        assert_eq!(
            status["browser_policy_mismatch"]["reason"],
            serde_json::json!(super::super::browser::POLICY_MISMATCH_REASON)
        );
        let setup_cmd = status["browser_policy_mismatch"]["setup_command"]
            .as_str()
            .expect("setup_command must be present");
        assert!(setup_cmd.contains("node setup --machine --browser"));
        assert!(
            notices.iter().any(
                |line| line.contains(super::super::browser::POLICY_MISMATCH_REASON)
                    && line.contains(setup_cmd)
            ),
            "stderr notices must report browser_policy_extension_mismatch and setup command: {notices:?}"
        );
    }

    #[test]
    fn status_surfaces_fresh_daemon_mismatch_even_when_cli_pin_matches() {
        use nyxid_machine::config::{Config, ManagedBrowserConfig};
        let root = tempfile::tempdir().unwrap();
        let policy_root = tempfile::tempdir().unwrap();
        let node_dir = root.path().join("node");
        std::fs::create_dir_all(&node_dir).unwrap();
        let expected_cmd = "~/.nyxid-node/machine-update/active node setup --machine --browser";
        let cached = CachedStatus {
            observed_at_ms: chrono::Utc::now().timestamp_millis(),
            credential_custody: None,
            credential_custody_diagnostic: None,
            profile: nyxid_machine::MachineProfile {
                version: nyxid_machine::PROTOCOL_VERSION,
                shell: true,
                files: true,
                browser: Some(true),
                saved_login_ready: false,
                browser_tools: true,
                browser_policy_mismatch: Some(nyxid_machine::BrowserPolicyMismatch {
                    reason: super::super::browser::POLICY_MISMATCH_REASON.into(),
                    setup_command: expected_cmd.into(),
                }),
                ..Default::default()
            },
        };
        std::fs::write(
            node_dir.join("machine-status.json"),
            serde_json::to_vec(&cached).unwrap(),
        )
        .unwrap();
        let config = Config {
            shell: true,
            files: true,
            browser: Some(true),
            managed_browser: Some(ManagedBrowserConfig {
                binary: PathBuf::from("/usr/bin/chromium"),
                data_dir: node_dir.join("managed-desktop"),
                update_port: 32248,
                container: false,
            }),
            ..Default::default()
        };
        let (status, notices) =
            status_report(&config, &node_dir, policy_root.path(), None).unwrap();
        assert_eq!(status["saved_login_ready"], serde_json::json!(false));
        assert_eq!(
            status["browser_policy_status"],
            serde_json::json!("extension_id_mismatch")
        );
        assert_eq!(
            status["browser_policy_mismatch"]["setup_command"],
            serde_json::json!(expected_cmd)
        );
        assert!(notices.iter().any(|line| line.contains(expected_cmd)));
    }

    #[test]
    fn status_report_surfaces_custody_diagnostic_and_browser_policy_mismatch_and_expires_cleanly() {
        use nyxid_machine::config::{Config, ManagedBrowserConfig};
        let root = tempfile::tempdir().unwrap();
        let policy_root = tempfile::tempdir().unwrap();
        let node_dir = root.path().join("node");
        std::fs::create_dir_all(&node_dir).unwrap();
        let expected_cmd = "~/.nyxid-node/machine-update/active node setup --machine --browser";
        let diag = crate::node::custody::Diagnostic {
            check: crate::node::custody::FailureKind::FileAccessible,
            role: Some(crate::node::custody::Role::Command),
        };
        let config = Config {
            shell: true,
            files: true,
            browser: Some(true),
            managed_browser: Some(ManagedBrowserConfig {
                binary: PathBuf::from("/usr/bin/chromium"),
                data_dir: node_dir.join("managed-desktop"),
                update_port: 32248,
                container: false,
            }),
            ..Default::default()
        };

        // 1. Fresh unverified custody + browser policy mismatch: both appear in JSON and notices.
        let fresh_unverified = CachedStatus {
            observed_at_ms: chrono::Utc::now().timestamp_millis(),
            credential_custody: Some(Status {
                command: Observation::Accessible,
                browser: Observation::Denied,
                developer: Observation::Denied,
            }),
            credential_custody_diagnostic: Some(diag),
            profile: nyxid_machine::MachineProfile {
                version: nyxid_machine::PROTOCOL_VERSION,
                shell: true,
                files: true,
                browser: Some(true),
                browser_isolated: true,
                saved_login_ready: false,
                browser_tools: true,
                browser_policy_mismatch: Some(nyxid_machine::BrowserPolicyMismatch {
                    reason: super::super::browser::POLICY_MISMATCH_REASON.into(),
                    setup_command: expected_cmd.into(),
                }),
                ..Default::default()
            },
        };
        std::fs::write(
            node_dir.join("machine-status.json"),
            serde_json::to_vec(&fresh_unverified).unwrap(),
        )
        .unwrap();
        let (status, notices) =
            status_report(&config, &node_dir, policy_root.path(), None).unwrap();
        assert_eq!(
            status["credential_custody_diagnostic"]["check"],
            serde_json::json!("file_accessible")
        );
        assert_eq!(
            status["credential_custody_diagnostic"]["role"],
            serde_json::json!("command")
        );
        assert_eq!(
            status["browser_policy_status"],
            serde_json::json!("extension_id_mismatch")
        );
        assert_eq!(
            status["browser_policy_mismatch"]["setup_command"],
            serde_json::json!(expected_cmd)
        );
        assert!(notices.iter().any(|line| line == &diag.public_message()));
        assert!(notices.iter().any(|line| line.contains(expected_cmd)));

        // 2. Fresh all-Denied custody suppresses any stale diagnostic while keeping policy mismatch.
        let fresh_verified = CachedStatus {
            credential_custody: Some(Status {
                command: Observation::Denied,
                browser: Observation::Denied,
                developer: Observation::Denied,
            }),
            ..fresh_unverified
        };
        std::fs::write(
            node_dir.join("machine-status.json"),
            serde_json::to_vec(&fresh_verified).unwrap(),
        )
        .unwrap();
        let (status, notices) =
            status_report(&config, &node_dir, policy_root.path(), None).unwrap();
        assert!(status.get("credential_custody_diagnostic").is_none());
        assert!(!notices.iter().any(|line| line == &diag.public_message()));
        assert_eq!(
            status["browser_policy_status"],
            serde_json::json!("extension_id_mismatch")
        );

        // 3. Expired observation (>100_000 ms) clears diagnostic, sets browser_isolated=false and readiness.
        let expired = CachedStatus {
            observed_at_ms: chrono::Utc::now().timestamp_millis() - 150_000,
            credential_custody: Some(Status {
                command: Observation::Accessible,
                browser: Observation::Denied,
                developer: Observation::Denied,
            }),
            credential_custody_diagnostic: Some(diag),
            ..fresh_verified
        };
        std::fs::write(
            node_dir.join("machine-status.json"),
            serde_json::to_vec(&expired).unwrap(),
        )
        .unwrap();
        let (status, notices) =
            status_report(&config, &node_dir, policy_root.path(), None).unwrap();
        assert!(status.get("credential_custody_diagnostic").is_none());
        assert_eq!(status["browser_isolated"], serde_json::json!(false));
        assert_eq!(
            status["readiness"],
            serde_json::json!("unknown; cached custody observation expired")
        );
        assert!(!notices.iter().any(|line| line == &diag.public_message()));
    }
}
