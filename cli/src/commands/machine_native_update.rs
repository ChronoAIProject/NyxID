//! A distinct launchd/systemd service survives node replacement and rolls back.
use crate::machine_updater as mailbox;
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use nyxid_machine::update::{self, Phase, Progress};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Command as Process,
    time::Duration,
};

#[derive(Subcommand)]
pub enum Command {
    #[command(hide = true)]
    Health,
    /// Install updates for an existing native node (run as its supervisor user).
    Install {
        #[arg(long)]
        config: Option<String>,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        system: bool,
    },
    #[command(hide = true)]
    Watch {
        #[arg(long)]
        config: PathBuf,
    },
    /// Migrate an official container; run on its Docker host, never inside it.
    MigrateContainer {
        container: String,
        #[arg(long)]
        version: String,
    },
    #[command(hide = true)]
    WatchContainer { container: String },
}
#[derive(Serialize, Deserialize)]
struct Native {
    profile: Option<String>,
    system: bool,
    version: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Journal {
    previous: PathBuf,
    progress: Progress,
    #[serde(default)]
    browser_reinstalled: bool,
}

pub async fn run(command: Command) -> Result<()> {
    match command {
        Command::Health => {
            let root = Path::new(update::UPDATE_VOLUME);
            let connected: update::Connected =
                serde_json::from_slice(&mailbox::read(root, "connected.json", 4096)?)?;
            ensure!(
                connected.version == env!("CARGO_PKG_VERSION")
                    && mailbox::now_ms().saturating_sub(connected.at_ms) < 90000,
                "Machine is not connected"
            );
            Ok(())
        }

        Command::Install {
            config,
            profile,
            system,
        } => {
            let config = if system && config.is_none() {
                PathBuf::from("/var/lib/nyxid-machine")
                    .join(safe_profile(profile.as_deref())?)
                    .join("node")
            } else {
                crate::node::config::resolve_config_dir_with_profile(
                    config.as_deref(),
                    profile.as_deref(),
                )?
            };
            crate::node::config::NodeConfig::load(&config.join("config.toml"))?;
            prepare(&config, profile.as_deref(), system)?;
            if system {
                bind_system_node(&config, profile.as_deref())?;
            } else {
                crate::node::daemon::install(config.to_str(), profile.as_deref(), None, true)?;
            }
            install(&config, profile.as_deref(), system)?;
            if system {
                restart(&Native {
                    profile,
                    system,
                    version: env!("CARGO_PKG_VERSION").into(),
                })?;
            } else {
                crate::node::daemon::restart(config.to_str(), profile.as_deref())?;
            }
            Ok(())
        }
        Command::Watch { config } => watch(config).await,
        Command::MigrateContainer { container, version } => {
            let digest = mailbox::docker::Docker::new()?
                .verified_digest(update::UPDATER_IMAGE, &version, None)
                .await?;
            let image = format!("{}@{digest}", update::UPDATER_IMAGE);
            let args =
                update::migration_args(&container, &version, &image).map_err(anyhow::Error::msg)?;
            ensure!(
                tokio::process::Command::new("docker")
                    .args(args)
                    .status()
                    .await?
                    .success(),
                "Machine migration failed; the previous container was retained for recovery"
            );
            Ok(())
        }
        Command::WatchContainer { container } => {
            mailbox::run(update::UPDATE_VOLUME.into(), container).await
        }
    }
}

fn bind_system_node(config: &Path, profile: Option<&str>) -> Result<()> {
    let name = safe_profile(profile)?;
    let path = PathBuf::from(format!("/etc/systemd/system/nyxid-machine-{name}.service"));
    let source = std::fs::read_to_string(&path)?;
    let config = config.canonicalize()?;
    let config = config.to_str().context("Invalid config path")?;
    ensure!(
        !config.contains(['\n', '\r', '%', '$', '"', '\\']),
        "Unsupported service path"
    );
    let mut changed = 0;
    let contents = source
        .lines()
        .map(|line| {
            if line.starts_with("ExecStart=") {
                changed += 1;
                format!(
                    "ExecStart=\"{config}/machine-update/active\" node start --config \"{config}\""
                )
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(
        changed == 1,
        "Could not identify supervisor service entry point"
    );
    std::fs::write(path, contents + "\n")?;
    Ok(())
}

fn safe_profile(profile: Option<&str>) -> Result<&str> {
    let name = profile.unwrap_or("default");
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "Invalid node profile"
    );
    Ok(name)
}

pub fn prepare(config: &Path, profile: Option<&str>, system: bool) -> Result<PathBuf> {
    safe_profile(profile)?;
    let root = config.join("machine-update");
    mailbox::private_directory(&root)?;
    let executable = std::env::current_exe()?;
    let controller = root.join("controller");
    if !controller.exists() {
        std::fs::copy(&executable, &controller)?;
    }
    let active = root.join("active");
    if !active.exists() {
        let initial = root
            .join("versions")
            .join(format!("v{}", env!("CARGO_PKG_VERSION")))
            .join("nyxid");
        std::fs::create_dir_all(initial.parent().unwrap())?;
        std::fs::copy(executable, &initial)?;
        super::update::activate_machine_binary(&active, &initial)?;
    }
    if !root.join("native.json").exists() {
        mailbox::write(
            &root,
            "native.json",
            &serde_json::to_vec(&Native {
                profile: profile.map(str::to_owned),
                system,
                version: env!("CARGO_PKG_VERSION").into(),
            })?,
        )?;
    }
    Ok(active)
}

pub fn install(config: &Path, profile: Option<&str>, system: bool) -> Result<()> {
    let config = config.canonicalize()?;
    prepare(&config, profile, system)?;
    let root = config.join("machine-update");
    let name = safe_profile(profile)?;
    if cfg!(target_os = "macos") {
        ensure!(!system, "Separated system machines use Linux systemd");
        let label = format!("dev.nyxid.machine-updater.{name}");
        let folder = dirs::home_dir()
            .context("Home unavailable")?
            .join("Library/LaunchAgents");
        std::fs::create_dir_all(&folder)?;
        let path = folder.join(format!("{label}.plist"));
        let mut data = plist::Dictionary::new();
        data.insert("Label".into(), label.clone().into());
        data.insert(
            "ProgramArguments".into(),
            plist::Value::Array(
                [
                    root.join("controller").to_string_lossy().into_owned(),
                    "node".into(),
                    "machine-updater".into(),
                    "watch".into(),
                    "--config".into(),
                    config.to_string_lossy().into_owned(),
                ]
                .into_iter()
                .map(Into::into)
                .collect(),
            ),
        );
        data.insert("RunAtLoad".into(), true.into());
        data.insert("KeepAlive".into(), true.into());
        plist::Value::Dictionary(data).to_file_xml(&path)?;
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        let _ = Process::new("launchctl")
            .args(["bootout", &format!("{domain}/{label}")])
            .status();
        ensure!(
            Process::new("launchctl")
                .arg("bootstrap")
                .arg(domain)
                .arg(path)
                .status()?
                .success(),
            "Could not start updater service"
        );
    } else {
        let folder = if system {
            PathBuf::from("/etc/systemd/system")
        } else {
            dirs::home_dir()
                .context("Home unavailable")?
                .join(".config/systemd/user")
        };
        std::fs::create_dir_all(&folder)?;
        let unit = format!("nyxid-machine-updater-{name}.service");
        let quote = |p: &Path| -> Result<String> {
            let p = p.to_str().context("Invalid service path")?;
            ensure!(
                !p.contains(['\n', '\r', '%', '$']),
                "Unsupported service path"
            );
            Ok(format!(
                "\"{}\"",
                p.replace('\\', "\\\\").replace('"', "\\\"")
            ))
        };
        std::fs::write(
            folder.join(&unit),
            format!(
                "[Unit]\nDescription=NyxID verified machine updater\nAfter=network-online.target\n[Service]\nExecStart={} node machine-updater watch --config {}\nRestart=always\nUMask=0077\nLimitCORE=0\n[Install]\nWantedBy={}\n",
                quote(&root.join("controller"))?,
                quote(&config)?,
                if system {
                    "multi-user.target"
                } else {
                    "default.target"
                }
            ),
        )?;
        for args in [vec!["daemon-reload"], vec!["enable", "--now", &unit]] {
            let mut cmd = Process::new("systemctl");
            if !system {
                cmd.arg("--user");
            }
            ensure!(
                cmd.args(args).status()?.success(),
                "Could not start updater service"
            );
        }
    }
    Ok(())
}

fn service_unit(native: &Native) -> Result<String> {
    let name = safe_profile(native.profile.as_deref())?;
    Ok(if native.system {
        format!("nyxid-machine-{name}.service")
    } else if name == "default" {
        "nyxid-node.service".into()
    } else {
        format!("nyxid-node-{name}.service")
    })
}

fn stop_service(native: &Native) -> Result<()> {
    if cfg!(target_os = "macos") || !native.system {
        return Ok(());
    }
    let unit = service_unit(native)?;
    ensure!(
        Process::new("systemctl")
            .args(["stop", &unit])
            .status()?
            .success(),
        "Node service stop failed"
    );
    Ok(())
}

fn restart(native: &Native) -> Result<()> {
    let name = safe_profile(native.profile.as_deref())?;
    let mut command = if cfg!(target_os = "macos") {
        let label = if name == "default" {
            "dev.nyxid.node".into()
        } else {
            format!("dev.nyxid.node.{name}")
        };
        let mut cmd = Process::new("launchctl");
        cmd.args([
            "kickstart",
            "-k",
            &format!("gui/{}/{label}", unsafe { libc::geteuid() }),
        ]);
        cmd
    } else {
        let mut cmd = Process::new("systemctl");
        if !native.system {
            cmd.arg("--user");
        }
        let unit = service_unit(native)?;
        cmd.args(["restart", &unit]);
        cmd
    };
    ensure!(command.status()?.success(), "Node service restart failed");
    Ok(())
}

fn load_machine_config(root: &Path) -> Option<nyxid_machine::config::Config> {
    let config_dir = root.parent()?;
    crate::node::config::NodeConfig::load(&config_dir.join("config.toml"))
        .ok()
        .map(|cfg| cfg.machine)
}

fn query_binary_pin(binary: &Path) -> Option<crate::node::machine::browser::ExtensionPin> {
    let output = Process::new(binary)
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
        )
        .args(["node", "machine-browser-pin"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.len() > 4096 {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn needs_browser_reinstall(
    binary: &Path,
    managed: &nyxid_machine::config::ManagedBrowserConfig,
) -> Result<bool> {
    if unsafe { libc::geteuid() } != 0 || managed.container {
        return Ok(false);
    }
    let Some(pin) = query_binary_pin(binary) else {
        // Older binaries predating `machine-browser-pin` cannot be compared
        // before activation; reinstall their browser policy to stay in sync.
        return Ok(true);
    };
    Ok(matches!(
        crate::node::machine::browser::inspect_policy(managed, &pin),
        Some(
            crate::node::machine::browser::PolicyStatus::ExtensionIdMismatch { .. }
                | crate::node::machine::browser::PolicyStatus::PackageHashMismatch { .. }
        )
    ))
}

fn browser_profile_targets(
    config_dir: &Path,
    config: &nyxid_machine::config::Config,
    managed: &nyxid_machine::config::ManagedBrowserConfig,
) -> Vec<(String, PathBuf)> {
    let mut targets = Vec::new();
    if let Some(user) = config.browser_user.as_deref() {
        let profile = managed.data_dir.join("browser-profile");
        if profile.is_dir() {
            targets.push((user.to_owned(), profile));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = config_dir;
    #[cfg(target_os = "linux")]
    if let Some(profile_root) = config_dir.parent() {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(config_dir.join("machine-contexts.json"))
            && let Ok(meta) = file.metadata()
            && meta.is_file()
            && meta.uid() == 0
            && meta.mode() & 0o077 == 0
            && meta.len() <= 2 * 1024 * 1024
        {
            let mut bytes = Vec::new();
            if file
                .take(2 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .is_ok()
                && bytes.len() <= 2 * 1024 * 1024
                && let Ok(registry) =
                    serde_json::from_slice::<nyxid_machine::context::Registry>(&bytes)
            {
                let contexts_root = profile_root.join("contexts");
                for allocation in registry.contexts.values() {
                    if let Some(browsers) = allocation.browsers.get(&allocation.generation) {
                        let profile = contexts_root
                            .join(allocation.command_uid.to_string())
                            .join(format!("b{}", allocation.generation))
                            .join("s/browser-profile");
                        if profile.is_dir() {
                            targets.push((format!("nyxc{}", browsers.secure_uid), profile));
                        }
                    }
                }
            }
        }
    }
    targets
}

fn run_browser_refresh_as_user(
    helper: &Path,
    identity: &crate::node::machine::process::Identity,
    profile: &Path,
    clear_ids: &[String],
) -> Result<()> {
    use std::os::unix::process::CommandExt;
    ensure!(identity.uid != 0, "Browser refresh user must be non-root");
    let mut cmd = Process::new(helper);
    cmd.env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
        )
        .env("HOME", &identity.home)
        .env("USER", &identity.name)
        .env("LOGNAME", &identity.name)
        .args(["node", "machine-browser-refresh"])
        .arg(profile)
        .arg("--force");
    for id in clear_ids {
        cmd.args(["--clear-id", id]);
    }
    let uid = identity.uid;
    let gid = identity.gid;
    unsafe {
        cmd.pre_exec(move || {
            if libc::setgroups(0, std::ptr::null()) != 0
                || libc::setgid(gid) != 0
                || libc::setuid(uid) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let status = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    ensure!(status.success(), "Managed extension profile refresh failed");
    Ok(())
}

fn clear_browser_profiles(
    config_dir: &Path,
    config: &nyxid_machine::config::Config,
    managed: &nyxid_machine::config::ManagedBrowserConfig,
    clear_ids: &[String],
) -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    let targets = browser_profile_targets(config_dir, config, managed);
    if targets.is_empty() {
        return Ok(());
    }
    let system_helper =
        crate::node::machine::browser::verified_system_helper(Path::new("/opt/nyxid/bin/nyxid"));
    for (user, profile) in targets {
        let identity = crate::node::machine::process::Identity::resolve(Some(&user))?;
        let helper = match &system_helper {
            Some(path) => path.clone(),
            None => crate::node::machine::browser::helper_executable(&identity)?,
        };
        run_browser_refresh_as_user(&helper, &identity, &profile, clear_ids)?;
    }
    Ok(())
}

fn installed_extension_ids(managed: &nyxid_machine::config::ManagedBrowserConfig) -> Vec<String> {
    crate::node::machine::browser::installed_policy_extension_ids(managed)
}

fn install_browser_with_binary(
    binary: &Path,
    managed: &nyxid_machine::config::ManagedBrowserConfig,
) -> Result<()> {
    let mut cmd = Process::new(binary);
    cmd.env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
        )
        .env("NYXID_MACHINE_BROWSER", &managed.binary)
        .args([
            "node",
            "machine-browser-install",
            "--port",
            &managed.update_port.to_string(),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    ensure!(
        cmd.status()?.success(),
        "Managed browser policy reinstall failed"
    );
    Ok(())
}

struct BrowserTransitionOps<'a> {
    inspect: &'a dyn Fn(&Path, &nyxid_machine::config::ManagedBrowserConfig) -> Result<bool>,
    stop_service: &'a mut dyn FnMut() -> Result<()>,
    clear_profiles: &'a mut dyn FnMut(&nyxid_machine::config::ManagedBrowserConfig) -> Result<()>,
    install_browser:
        &'a mut dyn FnMut(&Path, &nyxid_machine::config::ManagedBrowserConfig) -> Result<()>,
    restart_service: &'a mut dyn FnMut() -> Result<()>,
}

fn activate_with_browser_transition(
    root: &Path,
    binary: &Path,
    native: &Native,
    managed: Option<&nyxid_machine::config::ManagedBrowserConfig>,
    journal: &mut Journal,
    ops: &mut BrowserTransitionOps<'_>,
) -> Result<()> {
    if let Some(managed) = managed.filter(|m| native.system && !m.container)
        && (ops.inspect)(binary, managed)?
    {
        journal.browser_reinstalled = true;
        mailbox::write(root, "native-journal.json", &serde_json::to_vec(journal)?)?;
        (ops.stop_service)()?;
        (ops.clear_profiles)(managed)?;
        (ops.install_browser)(binary, managed)?;
    }
    super::update::activate_machine_binary(&root.join("active"), binary)?;
    (ops.restart_service)()
}

fn restore_with_browser_transition(
    root: &Path,
    native: &Native,
    managed: Option<&nyxid_machine::config::ManagedBrowserConfig>,
    journal: &Journal,
    ops: &mut BrowserTransitionOps<'_>,
) -> Result<()> {
    super::update::activate_machine_binary(&root.join("active"), &journal.previous)?;
    if journal.browser_reinstalled
        && let Some(managed) = managed.filter(|m| native.system && !m.container)
    {
        (ops.stop_service)()?;
        (ops.clear_profiles)(managed)?;
        (ops.install_browser)(&journal.previous, managed)?;
    }
    (ops.restart_service)()?;
    let mut journal = journal.clone();
    journal.progress.phase = Phase::RolledBack;
    journal.progress.code = Some("native_reconnect_timeout".into());
    mailbox::write(root, "native-journal.json", &serde_json::to_vec(&journal)?)?;
    mailbox::report(root, &journal.progress)?;
    mailbox::finish_request(root, "native-journal.json")
}

fn restore(root: &Path, native: &Native, journal: &Journal) -> Result<()> {
    let config = load_machine_config(root);
    let managed = config.as_ref().and_then(|c| c.managed_browser.clone());
    let config_dir = root.parent().map(Path::to_path_buf);
    let mut stop_fn = || stop_service(native);
    let mut clear_fn = |managed: &nyxid_machine::config::ManagedBrowserConfig| {
        if let (Some(dir), Some(cfg)) = (config_dir.as_deref(), config.as_ref()) {
            // Best-effort pre-install clear with the currently staged helper.
            let _ = clear_browser_profiles(dir, cfg, managed, &[]);
        }
        Ok(())
    };
    let mut install_fn = |binary: &Path, managed: &nyxid_machine::config::ManagedBrowserConfig| {
        let previous_ids = installed_extension_ids(managed);
        install_browser_with_binary(binary, managed)?;
        if let (Some(dir), Some(cfg)) = (config_dir.as_deref(), config.as_ref()) {
            let clear_ids = if query_binary_pin(binary).is_some() {
                previous_ids
            } else {
                Vec::new()
            };
            clear_browser_profiles(dir, cfg, managed, &clear_ids)?;
        }
        Ok(())
    };
    let mut restart_fn = || restart(native);
    let mut ops = BrowserTransitionOps {
        inspect: &needs_browser_reinstall,
        stop_service: &mut stop_fn,
        clear_profiles: &mut clear_fn,
        install_browser: &mut install_fn,
        restart_service: &mut restart_fn,
    };
    restore_with_browser_transition(root, native, managed.as_ref(), journal, &mut ops)
}

#[cfg(test)]
fn restore_with(
    root: &Path,
    journal: &Journal,
    restart: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut restart = Some(restart);
    let native = Native {
        profile: None,
        system: false,
        version: String::new(),
    };
    let mut stop_fn = || Ok(());
    let mut clear_fn = |_: &nyxid_machine::config::ManagedBrowserConfig| Ok(());
    let mut install_fn = |_: &Path, _: &nyxid_machine::config::ManagedBrowserConfig| Ok(());
    let mut restart_fn = || restart.take().expect("restart called once")();
    let mut ops = BrowserTransitionOps {
        inspect: &|_, _| Ok(false),
        stop_service: &mut stop_fn,
        clear_profiles: &mut clear_fn,
        install_browser: &mut install_fn,
        restart_service: &mut restart_fn,
    };
    restore_with_browser_transition(root, &native, None, journal, &mut ops)
}

fn finish_committed(root: &Path, native: &mut Native, journal: &Journal) -> Result<()> {
    native.version.clone_from(&journal.progress.target);
    mailbox::write(root, "native.json", &serde_json::to_vec(native)?)?;
    mailbox::report(root, &journal.progress)?;
    mailbox::finish_request(root, "native-journal.json")
}

fn refresh_controller(root: &Path) -> Result<()> {
    let staged = tempfile::NamedTempFile::new_in(root)?;
    std::fs::copy(root.join("active"), staged.path())?;
    staged.as_file().sync_all()?;
    staged.persist(root.join("controller"))?;
    std::fs::File::open(root)?.sync_all()?;
    Ok(())
}

async fn attempt(root: &Path, native: &mut Native, target: &str, rollback: bool) -> Result<()> {
    update::validate_target(&native.version, target, rollback).map_err(anyhow::Error::msg)?;
    let mut progress = Progress {
        updater: None,
        target: target.into(),
        phase: Phase::Verifying,
        started_at_ms: mailbox::now_ms(),
        code: None,
    };
    mailbox::report(root, &progress)?;
    let binary = super::update::download_machine_release(target, &root.join("versions")).await?;
    let mut journal = Journal {
        previous: root.join("active").canonicalize()?,
        progress: progress.clone(),
        browser_reinstalled: false,
    };
    mailbox::write(root, "native-journal.json", &serde_json::to_vec(&journal)?)?;
    progress.phase = Phase::Restarting;
    mailbox::report(root, &progress)?;
    let config = load_machine_config(root);
    let managed = config.as_ref().and_then(|c| c.managed_browser.clone());
    let config_dir = root.parent().map(Path::to_path_buf);
    let previous_ids = managed
        .as_ref()
        .map(installed_extension_ids)
        .unwrap_or_default();
    let activation = {
        let mut stop_fn = || stop_service(native);
        let mut clear_fn = |managed: &nyxid_machine::config::ManagedBrowserConfig| {
            if let (Some(dir), Some(cfg)) = (config_dir.as_deref(), config.as_ref()) {
                // Pre-install clear with currently staged helper before new policy is written.
                // Ignore failure only when no helper was staged yet; the post-install pass below
                // guarantees cleanup with the newly staged helper before the browser starts.
                let _ = clear_browser_profiles(dir, cfg, managed, &[]);
            }
            Ok(())
        };
        let mut install_fn =
            |target_binary: &Path, managed: &nyxid_machine::config::ManagedBrowserConfig| {
                install_browser_with_binary(target_binary, managed)?;
                if let (Some(dir), Some(cfg)) = (config_dir.as_deref(), config.as_ref()) {
                    let clear_ids = if query_binary_pin(target_binary).is_some() {
                        previous_ids.clone()
                    } else {
                        Vec::new()
                    };
                    clear_browser_profiles(dir, cfg, managed, &clear_ids)?;
                }
                Ok(())
            };
        let mut restart_fn = || restart(native);
        let mut ops = BrowserTransitionOps {
            inspect: &needs_browser_reinstall,
            stop_service: &mut stop_fn,
            clear_profiles: &mut clear_fn,
            install_browser: &mut install_fn,
            restart_service: &mut restart_fn,
        };
        activate_with_browser_transition(
            root,
            &binary,
            native,
            managed.as_ref(),
            &mut journal,
            &mut ops,
        )
    };
    if activation.is_err() {
        return restore(root, native, &journal);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(update::RECONNECT_SECONDS);
    while tokio::time::Instant::now() < deadline {
        mailbox::heartbeat(root)?;
        if mailbox::connected(root, target, progress.started_at_ms) {
            journal.progress.phase = Phase::Connected;
            mailbox::write(root, "native-journal.json", &serde_json::to_vec(&journal)?)?;
            return finish_committed(root, native, &journal);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    restore(root, native, &journal)
}

async fn watch(config: PathBuf) -> Result<()> {
    let root = config.join("machine-update");
    mailbox::private_directory(&root)?;
    let _lock = mailbox::lock(&root)?;
    let _heartbeat = mailbox::heartbeat_task(&root);
    let mut native: Native = serde_json::from_slice(&mailbox::read(&root, "native.json", 4096)?)?;
    if root.join("native-journal.json").exists() {
        let journal: Journal =
            serde_json::from_slice(&mailbox::read(&root, "native-journal.json", 16384)?)?;
        match journal.progress.phase {
            Phase::Connected => finish_committed(&root, &mut native, &journal)?,
            Phase::RolledBack => {
                mailbox::report(&root, &journal.progress)?;
                mailbox::finish_request(&root, "native-journal.json")?;
            }
            _ => restore(&root, &native, &journal)?,
        }
    }
    // A crash after committing the node but before replacing this independent
    // controller must also finish the controller update on service restart.
    if native.version != env!("CARGO_PKG_VERSION") {
        refresh_controller(&root)?;
        return Ok(());
    }
    loop {
        mailbox::heartbeat(&root)?;
        if let Some((target, rollback)) = mailbox::request(&root)? {
            if attempt(&root, &mut native, &target, rollback)
                .await
                .is_err()
            {
                ensure!(
                    !root.join("native-journal.json").exists(),
                    "Native update recovery pending"
                );
                mailbox::report(
                    &root,
                    &Progress {
                        updater: None,
                        target,
                        phase: Phase::Failed,
                        started_at_ms: mailbox::now_ms(),
                        code: Some("native_verification_or_update_failed".into()),
                    },
                )?;
            }
            for name in ["request", "rollback-request"] {
                let _ = std::fs::remove_file(root.join(name));
            }
            let progress: Progress =
                serde_json::from_slice(&mailbox::read(&root, "progress.json", 4096)?)?;
            if progress.phase == Phase::Connected {
                refresh_controller(&root)?;
                // launchd KeepAlive / systemd Restart=always starts the verified
                // controller after all progress and request bookkeeping is durable.
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_native_recovery_preserves_new_binary_and_updates_version_once() {
        let root = tempfile::tempdir().unwrap();
        let active = root.path().join("active");
        std::fs::write(&active, b"new verified binary").unwrap();
        let journal = Journal {
            previous: root.path().join("previous"),
            progress: Progress {
                updater: None,
                target: "0.41.0".into(),
                phase: Phase::Connected,
                started_at_ms: 1,
                code: None,
            },
            browser_reinstalled: false,
        };
        for recorded_version in ["0.40.0", "0.41.0"] {
            let mut native = Native {
                profile: None,
                system: false,
                version: recorded_version.into(),
            };
            mailbox::write(
                root.path(),
                "native-journal.json",
                &serde_json::to_vec(&journal).unwrap(),
            )
            .unwrap();
            mailbox::write(root.path(), "request", b"0.41.0").unwrap();
            finish_committed(root.path(), &mut native, &journal).unwrap();
            assert_eq!(native.version, "0.41.0");
            assert_eq!(std::fs::read(&active).unwrap(), b"new verified binary");
            assert!(mailbox::request(root.path()).unwrap().is_none());
            assert!(!root.path().join("native-journal.json").exists());
        }
    }

    #[test]
    fn native_rollback_restores_previous_binary_before_service_restart_and_survives_retry() {
        let root = tempfile::tempdir().unwrap();
        let previous = root.path().join("previous");
        let replacement = root.path().join("replacement");
        std::fs::write(&previous, b"old verified binary").unwrap();
        std::fs::write(&replacement, b"new verified binary").unwrap();
        let active = root.path().join("active");
        super::super::update::activate_machine_binary(&active, &replacement).unwrap();
        let journal = Journal {
            previous: previous.clone(),
            progress: Progress {
                updater: None,
                target: "0.41.0".into(),
                phase: Phase::Restarting,
                started_at_ms: 1,
                code: None,
            },
            browser_reinstalled: false,
        };
        mailbox::write(
            root.path(),
            "native-journal.json",
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        assert!(
            restore_with(root.path(), &journal, || {
                assert_eq!(std::fs::read(&active).unwrap(), b"old verified binary");
                anyhow::bail!("service temporarily unavailable")
            })
            .is_err()
        );
        assert!(root.path().join("native-journal.json").exists());
        restore_with(root.path(), &journal, || Ok(())).unwrap();
        let progress: Progress =
            serde_json::from_slice(&mailbox::read(root.path(), "progress.json", 4096).unwrap())
                .unwrap();
        assert_eq!(progress.phase, Phase::RolledBack);
        assert!(!root.path().join("native-journal.json").exists());
    }

    #[test]
    fn privileged_update_reinstalls_browser_policy_and_clears_old_preferences_before_start() {
        use nyxid_machine::config::ManagedBrowserConfig;
        let root = tempfile::tempdir().unwrap();
        let previous = root.path().join("previous");
        let replacement = root.path().join("replacement");
        std::fs::write(&previous, b"old verified binary").unwrap();
        std::fs::write(&replacement, b"new verified binary").unwrap();
        super::super::update::activate_machine_binary(&root.path().join("active"), &previous)
            .unwrap();
        let native = Native {
            profile: Some("prod".into()),
            system: true,
            version: "0.41.0".into(),
        };
        let managed = ManagedBrowserConfig {
            binary: PathBuf::from("/usr/bin/google-chrome"),
            data_dir: root.path().join("desktop"),
            update_port: 34567,
            container: false,
        };
        let mut journal = Journal {
            previous: previous.clone(),
            progress: Progress {
                updater: None,
                target: "0.42.0".into(),
                phase: Phase::Restarting,
                started_at_ms: 1,
                code: None,
            },
            browser_reinstalled: false,
        };
        let events = std::cell::RefCell::new(Vec::<String>::new());
        let mut ops = BrowserTransitionOps {
            inspect: &|_, _| Ok(true),
            stop_service: &mut || {
                events.borrow_mut().push("stop".into());
                Ok(())
            },
            clear_profiles: &mut |cfg| {
                assert_eq!(cfg.data_dir, managed.data_dir);
                events.borrow_mut().push("clear_profiles".into());
                Ok(())
            },
            install_browser: &mut |bin, cfg| {
                assert_eq!(bin, replacement);
                assert_eq!(cfg.binary, PathBuf::from("/usr/bin/google-chrome"));
                assert_eq!(cfg.update_port, 34567);
                events.borrow_mut().push("install_browser".into());
                Ok(())
            },
            restart_service: &mut || {
                events.borrow_mut().push("restart".into());
                Ok(())
            },
        };
        activate_with_browser_transition(
            root.path(),
            &replacement,
            &native,
            Some(&managed),
            &mut journal,
            &mut ops,
        )
        .unwrap();
        assert!(
            journal.browser_reinstalled,
            "journal must record browser_reinstalled for crash/rollback safety"
        );
        let events = events.into_inner();
        let stop_pos = events
            .iter()
            .position(|e| e == "stop")
            .expect("must stop service");
        let clear_pos = events
            .iter()
            .position(|e| e == "clear_profiles")
            .expect("must clear old extension preferences");
        let install_pos = events
            .iter()
            .position(|e| e == "install_browser")
            .expect("must reinstall managed browser policy");
        let restart_pos = events
            .iter()
            .position(|e| e == "restart")
            .expect("must restart service");
        assert!(
            stop_pos < clear_pos,
            "must stop Chromium before clearing preferences: {events:?}"
        );
        assert!(
            clear_pos < install_pos,
            "must clear old preferences before new policy takes effect: {events:?}"
        );
        assert!(
            install_pos < restart_pos,
            "must reinstall policy before restarting service: {events:?}"
        );
    }

    #[test]
    fn privileged_rollback_restores_previous_browser_policy_and_preserves_settings() {
        use nyxid_machine::config::ManagedBrowserConfig;
        let root = tempfile::tempdir().unwrap();
        let previous = root.path().join("previous");
        let replacement = root.path().join("replacement");
        std::fs::write(&previous, b"old verified binary").unwrap();
        std::fs::write(&replacement, b"new verified binary").unwrap();
        super::super::update::activate_machine_binary(&root.path().join("active"), &replacement)
            .unwrap();
        let native = Native {
            profile: Some("prod".into()),
            system: true,
            version: "0.41.0".into(),
        };
        let managed = ManagedBrowserConfig {
            binary: PathBuf::from("/usr/bin/google-chrome"),
            data_dir: root.path().join("desktop"),
            update_port: 34567,
            container: false,
        };
        let journal = Journal {
            previous: previous.clone(),
            progress: Progress {
                updater: None,
                target: "0.42.0".into(),
                phase: Phase::Restarting,
                started_at_ms: 1,
                code: None,
            },
            browser_reinstalled: true,
        };
        mailbox::write(
            root.path(),
            "native-journal.json",
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        let events = std::cell::RefCell::new(Vec::<String>::new());
        let mut ops = BrowserTransitionOps {
            inspect: &|_, _| Ok(false),
            stop_service: &mut || {
                events.borrow_mut().push("stop".into());
                Ok(())
            },
            clear_profiles: &mut |_| {
                events.borrow_mut().push("clear_profiles".into());
                Ok(())
            },
            install_browser: &mut |bin, cfg| {
                assert_eq!(bin, previous);
                assert_eq!(cfg.binary, PathBuf::from("/usr/bin/google-chrome"));
                assert_eq!(cfg.update_port, 34567);
                events.borrow_mut().push("restore_browser".into());
                Ok(())
            },
            restart_service: &mut || {
                events.borrow_mut().push("restart".into());
                Ok(())
            },
        };
        restore_with_browser_transition(root.path(), &native, Some(&managed), &journal, &mut ops)
            .unwrap();
        let events = events.into_inner();
        assert!(
            events.contains(&"restore_browser".to_owned()),
            "rollback must restore previous binary's managed browser policy: {events:?}"
        );
        assert!(
            events.contains(&"clear_profiles".to_owned()),
            "rollback must clear aborted extension preferences: {events:?}"
        );
        assert_eq!(
            std::fs::read(root.path().join("active")).unwrap(),
            b"old verified binary"
        );
    }

    #[test]
    fn unprivileged_and_unchanged_updates_skip_browser_reinstall() {
        use nyxid_machine::config::ManagedBrowserConfig;
        for (system, changed) in [(false, true), (true, false)] {
            let root = tempfile::tempdir().unwrap();
            let previous = root.path().join("previous");
            let replacement = root.path().join("replacement");
            std::fs::write(&previous, b"old verified binary").unwrap();
            std::fs::write(&replacement, b"new verified binary").unwrap();
            super::super::update::activate_machine_binary(&root.path().join("active"), &previous)
                .unwrap();
            let native = Native {
                profile: None,
                system,
                version: "0.41.0".into(),
            };
            let managed = ManagedBrowserConfig {
                binary: PathBuf::from("/usr/bin/chromium"),
                data_dir: root.path().join("desktop"),
                update_port: 32248,
                container: false,
            };
            let mut journal = Journal {
                previous: previous.clone(),
                progress: Progress {
                    updater: None,
                    target: "0.42.0".into(),
                    phase: Phase::Restarting,
                    started_at_ms: 1,
                    code: None,
                },
                browser_reinstalled: false,
            };
            let events = std::cell::RefCell::new(Vec::<String>::new());
            let mut ops = BrowserTransitionOps {
                inspect: &|_, _| Ok(changed),
                stop_service: &mut || {
                    events.borrow_mut().push("stop".into());
                    Ok(())
                },
                clear_profiles: &mut |_| {
                    events.borrow_mut().push("clear".into());
                    Ok(())
                },
                install_browser: &mut |_, _| {
                    events.borrow_mut().push("install".into());
                    Ok(())
                },
                restart_service: &mut || {
                    events.borrow_mut().push("restart".into());
                    Ok(())
                },
            };
            activate_with_browser_transition(
                root.path(),
                &replacement,
                &native,
                Some(&managed),
                &mut journal,
                &mut ops,
            )
            .unwrap();
            assert!(!journal.browser_reinstalled);
            assert_eq!(events.into_inner(), vec!["restart".to_owned()]);
            assert_eq!(
                std::fs::read(root.path().join("active")).unwrap(),
                b"new verified binary"
            );
        }
    }
}
