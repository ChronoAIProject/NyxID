//! Supervisor-owned policies, signed filler package and native messaging. No CDP.
use super::process::Identity;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::Command,
    sync::{Mutex, Notify},
};
use zeroize::Zeroizing;

const PACKAGE: &[u8] = include_bytes!("../../../resources/machine-browser/filler.crx");
const PIN: &str = include_str!("../../../resources/machine-browser/package.json");
const EXTENSION_FILES: &[(&str, &[u8])] = &[
    (
        "manifest.json",
        include_bytes!("../../../resources/machine-browser/manifest.json"),
    ),
    (
        "background.js",
        include_bytes!("../../../resources/machine-browser/background.js"),
    ),
    (
        "browser-background.js",
        include_bytes!("../../../resources/machine-browser/browser-background.js"),
    ),
    (
        "browser-actions.js",
        include_bytes!("../../../resources/machine-browser/browser-actions.js"),
    ),
    (
        "browser-content.js",
        include_bytes!("../../../resources/machine-browser/browser-content.js"),
    ),
    (
        "content.js",
        include_bytes!("../../../resources/machine-browser/content.js"),
    ),
    (
        "policy.js",
        include_bytes!("../../../resources/machine-browser/policy.js"),
    ),
];
const MAX_NATIVE: usize = 128 * 1024;
pub const NATIVE_HOST: &str = "dev.nyxid.machine_filler";
pub const POLICY_MISMATCH_REASON: &str = nyxid_machine::BROWSER_POLICY_MISMATCH_REASON;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct ExtensionPin {
    pub version: String,
    pub extension_id: String,
    pub sha256: String,
}

pub fn extension_pin() -> ExtensionPin {
    serde_json::from_str(PIN).expect("embedded extension pin")
}

pub fn is_extension_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| matches!(b, b'a'..=b'p'))
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("browser_policy_extension_mismatch")]
pub struct PolicyMismatchError {
    pub setup_command: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyStatus {
    Current,
    ExtensionIdMismatch {
        expected: String,
        policy: Option<String>,
        manifest: Option<String>,
    },
    PackageHashMismatch {
        expected_sha256: String,
        installed_sha256: Option<String>,
    },
    Missing,
}

fn read_bounded_nofollow(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn pick_extension_id<'a>(
    candidates: impl IntoIterator<Item = &'a str>,
    expected: &str,
) -> Option<String> {
    let mut matched = false;
    for candidate in candidates {
        if !is_extension_id(candidate) {
            continue;
        }
        if candidate != expected {
            return Some(candidate.to_owned());
        }
        matched = true;
    }
    matched.then(|| expected.to_owned())
}

fn policy_extension_id_from_json(value: &Value, expected: &str) -> Option<String> {
    let forcelist = value
        .get("ExtensionInstallForcelist")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|entry| entry.split_once(';').map(|(id, _)| id));
    let settings = value
        .get("ExtensionSettings")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, entry)| {
            key.as_str() != "*"
                && entry.get("installation_mode").and_then(Value::as_str) == Some("force_installed")
        })
        .map(|(key, _)| key.as_str());
    pick_extension_id(forcelist.chain(settings), expected)
}

fn policy_extension_id_from_plist(value: &plist::Value, expected: &str) -> Option<String> {
    let dict = value.as_dictionary()?;
    let forcelist = dict
        .get("ExtensionInstallForcelist")
        .and_then(plist::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(plist::Value::as_string)
        .filter_map(|entry| entry.split_once(';').map(|(id, _)| id));
    let settings = dict
        .get("ExtensionSettings")
        .and_then(plist::Value::as_dictionary)
        .into_iter()
        .flatten()
        .filter(|(key, entry)| {
            key.as_str() != "*"
                && entry
                    .as_dictionary()
                    .and_then(|d| d.get("installation_mode"))
                    .and_then(plist::Value::as_string)
                    == Some("force_installed")
        })
        .map(|(key, _)| key.as_str());
    pick_extension_id(forcelist.chain(settings), expected)
}

fn manifest_extension_id_from_json(value: &Value, expected: &str) -> Option<String> {
    let origins = value
        .get("allowed_origins")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|origin| {
            origin
                .strip_prefix("chrome-extension://")
                .and_then(|rest| rest.strip_suffix('/'))
        });
    pick_extension_id(origins, expected)
}

pub fn inspect_policy_at(
    system_root: &Path,
    macos: bool,
    layout: super::browser_layout::Layout,
    expected: &ExtensionPin,
) -> PolicyStatus {
    let policy_id = if macos {
        read_bounded_nofollow(
            &system_root.join("Library/Managed Preferences/com.google.Chrome.plist"),
            256 * 1024,
        )
        .and_then(|bytes| plist::from_bytes::<plist::Value>(&bytes).ok())
        .and_then(|value| policy_extension_id_from_plist(&value, &expected.extension_id))
    } else {
        read_bounded_nofollow(
            &system_root.join(layout.policies()).join("nyxid.json"),
            256 * 1024,
        )
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| policy_extension_id_from_json(&value, &expected.extension_id))
    };
    let manifest_path = if macos {
        system_root.join("Library/Google/Chrome/NativeMessagingHosts/dev.nyxid.machine_filler.json")
    } else {
        system_root
            .join(layout.native_hosts())
            .join("dev.nyxid.machine_filler.json")
    };
    let manifest_id = read_bounded_nofollow(&manifest_path, 256 * 1024)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| manifest_extension_id_from_json(&value, &expected.extension_id));

    if policy_id
        .as_deref()
        .is_some_and(|id| id != expected.extension_id)
        || manifest_id
            .as_deref()
            .is_some_and(|id| id != expected.extension_id)
    {
        return PolicyStatus::ExtensionIdMismatch {
            expected: expected.extension_id.clone(),
            policy: policy_id,
            manifest: manifest_id,
        };
    }
    if policy_id.is_none() || manifest_id.is_none() {
        return PolicyStatus::Missing;
    }
    let installed_sha256 = read_bounded_nofollow(
        &system_root.join("opt/nyxid/machine-browser/filler.crx"),
        8 * 1024 * 1024,
    )
    .map(|bytes| hex::encode(Sha256::digest(&bytes)));
    if installed_sha256.as_deref() != Some(expected.sha256.as_str()) {
        return PolicyStatus::PackageHashMismatch {
            expected_sha256: expected.sha256.clone(),
            installed_sha256,
        };
    }
    PolicyStatus::Current
}

pub fn inspect_policy_in(
    system_root: &Path,
    managed: &nyxid_machine::config::ManagedBrowserConfig,
    expected: &ExtensionPin,
) -> Option<PolicyStatus> {
    if managed.container {
        return None;
    }
    if cfg!(target_os = "macos") {
        return Some(inspect_policy_at(
            system_root,
            true,
            super::browser_layout::Layout::GoogleChrome,
            expected,
        ));
    }
    let layout = super::browser_layout::Layout::detect_at(system_root, &managed.binary).ok()?;
    Some(inspect_policy_at(system_root, false, layout, expected))
}

pub fn inspect_policy(
    managed: &nyxid_machine::config::ManagedBrowserConfig,
    expected: &ExtensionPin,
) -> Option<PolicyStatus> {
    inspect_policy_in(Path::new("/"), managed, expected)
}

/// Return any valid extension IDs currently named by the installed managed
/// browser policy or native-host manifest, independent of this binary's pin.
pub fn installed_policy_extension_ids(
    managed: &nyxid_machine::config::ManagedBrowserConfig,
) -> Vec<String> {
    // Compare against a sentinel that can never be a valid extension ID so
    // `inspect_policy` extracts any installed IDs unconditionally.
    let sentinel = ExtensionPin {
        version: String::new(),
        extension_id: String::new(),
        sha256: String::new(),
    };
    let mut ids = Vec::new();
    if let Some(PolicyStatus::ExtensionIdMismatch {
        policy, manifest, ..
    }) = inspect_policy(managed, &sentinel)
    {
        for id in [policy, manifest].into_iter().flatten() {
            if is_extension_id(&id) && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

#[derive(serde::Deserialize)]
struct NativeMeta {
    profile: Option<String>,
    #[serde(default)]
    system: bool,
}

fn read_native_meta(config_dir: &Path) -> Option<NativeMeta> {
    let bytes = read_bounded_nofollow(&config_dir.join("machine-update/native.json"), 4096)?;
    serde_json::from_slice(&bytes).ok()
}

fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn shell_quote_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    match shlex::try_quote(&text) {
        Ok(quoted) => quoted.into_owned(),
        Err(_) => text.into_owned(),
    }
}

pub fn install_supervisor_binary() -> Result<PathBuf> {
    let directory = Path::new("/opt/nyxid/bin");
    std::fs::create_dir_all(directory)?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755))?;
    let path = directory.join("nyxid");
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    std::io::copy(
        &mut std::fs::File::open(std::env::current_exe()?)?,
        &mut temp,
    )?;
    temp.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))?;
    temp.persist(&path)?;
    Ok(path)
}

pub fn install_system_browser_for(browser_bin: &Path, port: u16) -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        bail!("Managed browser installation needs administrator access");
    }
    if port == 0 {
        bail!("Managed extension update port must be fixed");
    }
    let layout = if cfg!(target_os = "linux") {
        super::browser_layout::Layout::detect(browser_bin)?
    } else {
        super::browser_layout::Layout::GoogleChrome
    };
    let installed = install_supervisor_binary()?;
    install(
        Path::new("/"),
        &installed,
        &format!("http://127.0.0.1:{port}/update.xml"),
        cfg!(target_os = "macos"),
        layout,
    )?;
    if cfg!(target_os = "linux") && std::env::var_os("NYXID_MACHINE_CONTAINER").is_some() {
        let secure = Identity::resolve(Some("browser"))?;
        let dev = Identity::resolve(Some("devbrowser"))?;
        install_container_policies(Path::new("/"), layout, secure.gid, dev.gid)?;
    }
    Ok(())
}

pub fn recovery_setup_command(config: &nyxid_machine::config::Config, config_dir: &Path) -> String {
    recovery_setup_command_for(config, config_dir, dirs::home_dir().as_deref(), None)
}

pub fn recovery_setup_command_for(
    config: &nyxid_machine::config::Config,
    config_dir: &Path,
    home: Option<&Path>,
    explicit_config: Option<&Path>,
) -> String {
    let is_container = config.managed_browser.as_ref().is_some_and(|b| b.container);
    let config_separate =
        !is_container && config.agent_user.is_some() && config.browser_user.is_some();
    let active_exists = config_dir.join("machine-update/active").exists();

    let (separate, profile_arg, binary, custom_config_arg) = if config_dir.file_name()
        == Some(std::ffi::OsStr::new("node"))
        && config_dir
            .parent()
            .and_then(Path::parent)
            .is_some_and(|root| root == Path::new("/var/lib/nyxid-machine"))
        && let Some(name) = config_dir
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .filter(|n| valid_profile_name(n))
    {
        let binary = if active_exists {
            format!("/var/lib/nyxid-machine/{name}/node/machine-update/active")
        } else {
            "nyxid".into()
        };
        (
            true,
            (name != "default").then(|| name.to_owned()),
            binary,
            None,
        )
    } else if let Some(home) = home
        && config_dir == home.join(".nyxid-node")
    {
        let binary = if active_exists {
            "~/.nyxid-node/machine-update/active".into()
        } else {
            "nyxid".into()
        };
        (config_separate, None, binary, None)
    } else if let Some(home) = home
        && config_dir
            .parent()
            .is_some_and(|parent| parent == home.join(".nyxid-node/profiles"))
        && let Some(name) = config_dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| valid_profile_name(n))
    {
        let binary = if active_exists {
            format!("~/.nyxid-node/profiles/{name}/machine-update/active")
        } else {
            "nyxid".into()
        };
        (
            config_separate,
            (name != "default").then(|| name.to_owned()),
            binary,
            None,
        )
    } else {
        let meta = read_native_meta(config_dir);
        let separate = config_separate || meta.as_ref().is_some_and(|m| m.system);
        let profile = meta
            .and_then(|m| m.profile)
            .filter(|p| p != "default" && valid_profile_name(p));
        if let Some(explicit) = explicit_config {
            let binary = if explicit.join("machine-update/active").exists() {
                shell_quote_path(&explicit.join("machine-update/active"))
            } else {
                "nyxid".into()
            };
            (separate, profile, binary, Some(shell_quote_path(explicit)))
        } else {
            (separate, profile, "nyxid".into(), None)
        }
    };

    let mut parts: Vec<String> = Vec::new();
    if separate {
        parts.push("sudo".into());
    }
    parts.push(binary);
    parts.push("node".into());
    parts.push("setup".into());
    if config.shell && config.files {
        parts.push("--machine".into());
    } else {
        if config.shell {
            parts.push("--shell".into());
        }
        if config.files {
            parts.push("--files".into());
        }
    }
    if config.computer {
        parts.push("--computer".into());
    }
    if config.browser == Some(true) || !config.computer {
        parts.push("--browser".into());
    }
    if separate {
        parts.push("--separate-users".into());
    }
    if let Some(profile) = profile_arg {
        parts.push("--profile".into());
        parts.push(profile);
    }
    if let Some(custom) = custom_config_arg {
        parts.push("--config".into());
        parts.push(custom);
    }
    parts.join(" ")
}

fn embedded_extension_name() -> String {
    EXTENSION_FILES
        .iter()
        .find_map(|(name, bytes)| (*name == "manifest.json").then_some(*bytes))
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|manifest| manifest["name"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "NyxID saved login filler".into())
}

fn executable_accessible_to(path: &Path, identity: &Identity) -> bool {
    let Ok(resolved) = path.canonicalize() else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&resolved) else {
        return false;
    };
    let mode = meta.mode();
    let file_exec = if meta.uid() == identity.uid {
        mode & 0o100 != 0
    } else if meta.gid() == identity.gid {
        mode & 0o010 != 0
    } else {
        mode & 0o001 != 0
    };
    if !file_exec {
        return false;
    }
    for ancestor in resolved.ancestors().skip(1) {
        let Ok(meta) = std::fs::metadata(ancestor) else {
            return false;
        };
        let mode = meta.mode();
        let dir_exec = if meta.uid() == identity.uid {
            mode & 0o100 != 0
        } else if meta.gid() == identity.gid {
            mode & 0o010 != 0
        } else {
            mode & 0o001 != 0
        };
        if !dir_exec {
            return false;
        }
    }
    true
}

fn file_sha256(path: &Path) -> Option<[u8; 32]> {
    use std::io::Read;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buf).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    Some(hasher.finalize().into())
}

pub(crate) fn verified_system_helper(path: &Path) -> Option<PathBuf> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 || meta.mode() & 0o001 == 0 {
        return None;
    }
    Some(path.to_path_buf())
}

/// Prefer `current_exe()`, falling back to the root-owned `/opt/nyxid/bin/nyxid`
/// copy when a root supervisor runs from a `0700` update directory that a
/// dropped non-root browser identity cannot traverse, provided its SHA-256
/// matches the running binary.
pub(crate) fn helper_executable(identity: &Identity) -> Result<PathBuf> {
    let current = std::env::current_exe()?;
    if unsafe { libc::geteuid() } == 0
        && identity.uid != 0
        && !executable_accessible_to(&current, identity)
        && let Some(system_copy) = verified_system_helper(Path::new("/opt/nyxid/bin/nyxid"))
        && let (Some(current_hash), Some(system_hash)) =
            (file_sha256(&current), file_sha256(&system_copy))
        && current_hash == system_hash
    {
        return Ok(system_copy);
    }
    Ok(current)
}

pub fn pin() -> Value {
    serde_json::from_str(PIN).expect("embedded extension pin")
}
pub fn policy(update_url: &str) -> Value {
    let id = pin()["extension_id"]
        .as_str()
        .expect("extension id")
        .to_owned();
    json!({"DeveloperToolsAvailability":2,"RemoteDebuggingAllowed":false,"URLBlocklist":["javascript:*", "file://*"],"PasswordManagerEnabled":false,"AutofillAddressEnabled":false,"AutofillCreditCardEnabled":false,"BrowserSignin":0,"SyncDisabled":true,"ExtensionInstallForcelist":[format!("{id};{update_url}")],"ExtensionSettings":{"*":{"installation_mode":"blocked"},id:{"installation_mode":"force_installed","update_url":update_url,"override_update_url":true}},"NativeMessagingBlocklist":["*"],"NativeMessagingAllowlist":[NATIVE_HOST],"NativeMessagingUserLevelHosts":false})
}

pub fn dev_policy() -> Value {
    json!({
        "DeveloperToolsAvailability": 1,
        "RemoteDebuggingAllowed": true,
        "URLBlocklist": ["file://*"],
        "PasswordManagerEnabled": false,
        "AutofillAddressEnabled": false,
        "AutofillCreditCardEnabled": false,
        "BrowserSignin": 0,
        "SyncDisabled": true,
        "ExtensionSettings": {"*": {"installation_mode": "blocked"}},
        "NativeMessagingBlocklist": ["*"],
        "NativeMessagingUserLevelHosts": false
    })
}

pub fn macos_policy(update_url: &str) -> Result<Vec<u8>> {
    let value: plist::Value =
        serde_json::from_value(policy(update_url)).context("could not encode browser policy")?;
    let mut bytes = Vec::new();
    value.to_writer_xml(&mut bytes)?;
    Ok(bytes)
}

pub fn manifest(launcher: &Path) -> Value {
    json!({"name":NATIVE_HOST,"description":"NyxID supervised saved-login filler","path":launcher,"type":"stdio","allowed_origins":[format!("chrome-extension://{}/",pin()["extension_id"].as_str().unwrap_or_default())]})
}

/// Refuse writable or symlinked ancestors before installing supervisor files.
/// `root` is the system root (or an isolated root used by installation tests).
fn owned_directory(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.canonicalize()?;
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            bail!("invalid managed browser directory");
        };
        path.push(component);
        match std::fs::create_dir(&path) {
            Ok(()) => std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o022 != 0
        {
            bail!(
                "managed browser directories must be supervisor-owned and not writable by other users"
            );
        }
    }
    Ok(path)
}

fn write_owned(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("invalid managed policy path")?;
    std::fs::create_dir_all(parent)?;
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("managed browser file must not be a symlink");
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    file.write_all(bytes)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))?;
    preserve_access_acl(path, file.as_file())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn preserve_access_acl(path: &Path, replacement: &std::fs::File) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = (path, replacement);
    #[cfg(target_os = "linux")]
    if std::fs::symlink_metadata(path).is_ok() {
        // Reinstallation must retain named developer denials for live contexts.
        // Replacing the inode without its ACL would silently restore access.
        use std::os::fd::AsRawFd;
        let previous = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let meta = previous.metadata()?;
        anyhow::ensure!(
            meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
            "managed_browser_existing_file_untrusted"
        );
        let mut acl = vec![0u8; 32768];
        let count = unsafe {
            libc::fgetxattr(
                previous.as_raw_fd(),
                c"system.posix_acl_access".as_ptr(),
                acl.as_mut_ptr().cast(),
                acl.len(),
            )
        };
        if count >= 0 {
            anyhow::ensure!(
                unsafe {
                    libc::fsetxattr(
                        replacement.as_raw_fd(),
                        c"system.posix_acl_access".as_ptr(),
                        acl.as_ptr().cast(),
                        count as usize,
                        0,
                    )
                } == 0,
                "managed_browser_acl_preservation_failed"
            );
        } else {
            anyhow::ensure!(
                std::io::Error::last_os_error().raw_os_error() == Some(libc::ENODATA),
                "managed_browser_acl_unavailable"
            );
        }
    }
    Ok(())
}

/// Docker's AppArmor profile forbids bwrap policy mounts. Chromium reads only
/// its own group's policy file; both files remain supervisor-owned and immutable
/// to either browser. Native Linux continues using the private bwrap policy mount.
pub fn install_container_policies(
    root: &Path,
    layout: super::browser_layout::Layout,
    secure_gid: u32,
    dev_gid: u32,
) -> Result<()> {
    anyhow::ensure!(
        secure_gid != dev_gid,
        "Browser policy groups must be distinct"
    );
    let policies = owned_directory(root, Path::new(layout.policies()))?;
    write_owned(
        &policies.join("nyxid-dev.json"),
        &serde_json::to_vec(&dev_policy())?,
        0o640,
    )?;
    for (path, gid, mode) in [
        (policies.join("nyxid.json"), secure_gid, 0o640),
        (policies.join("nyxid-dev.json"), dev_gid, 0o640),
        (
            root.join(layout.native_hosts())
                .join("dev.nyxid.machine_filler.json"),
            secure_gid,
            0o640,
        ),
        (
            root.join("opt/nyxid/machine-browser/native-host"),
            secure_gid,
            0o750,
        ),
        (
            root.join("opt/nyxid/machine-browser/nyxid-native-host"),
            secure_gid,
            0o750,
        ),
    ] {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        anyhow::ensure!(
            file.metadata()?.is_file(),
            "Managed policy must be a regular file"
        );
        // File descriptor ownership avoids following a replaced path.
        use std::os::fd::AsRawFd;
        if unsafe { libc::fchown(file.as_raw_fd(), libc::geteuid(), gid) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

pub(super) fn runtime_directory(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<()> {
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() || ![uid, unsafe { libc::geteuid() }].contains(&metadata.uid()) {
        bail!("managed browser runtime directory has an unsafe owner or is a symlink");
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    if unsafe { libc::geteuid() } == 0 {
        chown(path, uid, gid)?;
    }
    Ok(())
}

pub(super) fn current_hostname() -> Result<String> {
    let mut buf = [0u8; 512];
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len() - 1);
    String::from_utf8(buf[..len].to_vec()).context("current hostname is not valid UTF-8")
}

fn parse_singleton_lock(raw: &[u8]) -> Option<(&str, u32)> {
    let text = std::str::from_utf8(raw).ok()?;
    let (host, pid) = text.rsplit_once('-')?;
    if host.is_empty()
        || host.contains('/')
        || host.bytes().any(|b| b.is_ascii_control())
        || pid.is_empty()
        || pid.starts_with('0')
        || !pid.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let pid: u32 = pid.parse().ok()?;
    if pid > i32::MAX as u32 {
        return None;
    }
    Some((host, pid))
}

/// Remove Chromium profile singleton symlinks/sockets only when `SingletonLock`
/// belongs to another hostname (for example after container recreation) or its
/// target is malformed. Same-host locks are kept so Chromium reclaims dead-PID
/// locks itself and never races an orphaned live Chromium that outlived a
/// crashed supervisor.
pub(super) fn remove_stale_singleton_locks(profile: &Path) -> Result<()> {
    let host = current_hostname()?;
    remove_stale_singleton_locks_for_host(profile, &host)
}

fn remove_stale_singleton_locks_for_host(profile: &Path, current_host: &str) -> Result<()> {
    use std::os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    };
    let c_profile = std::ffi::CString::new(profile.as_os_str().as_bytes())?;
    let dir_fd = unsafe {
        libc::open(
            c_profile.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        return Err(error.into());
    }
    let dir_fd = unsafe { OwnedFd::from_raw_fd(dir_fd) };
    let mut target = [0u8; 4096];
    let n = unsafe {
        libc::readlinkat(
            dir_fd.as_raw_fd(),
            c"SingletonLock".as_ptr(),
            target.as_mut_ptr().cast(),
            target.len(),
        )
    };
    if n < 0 {
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOENT) => return Ok(()),
            // Non-symlink SingletonLock is not a valid Chromium lock; clear it below.
            Some(libc::EINVAL) => {}
            _ => return Err(error.into()),
        }
    } else {
        let len = n as usize;
        if len < target.len()
            && let Some((lock_host, _pid)) = parse_singleton_lock(&target[..len])
            && lock_host == current_host
        {
            return Ok(());
        }
    }
    for name in [c"SingletonLock", c"SingletonCookie", c"SingletonSocket"] {
        if unsafe { libc::unlinkat(dir_fd.as_raw_fd(), name.as_ptr(), 0) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENOENT) {
                return Err(error.into());
            }
        }
    }
    Ok(())
}

pub(super) fn protected_runtime_parent(directory: &Path) -> Result<()> {
    let supervisor = unsafe { libc::geteuid() };
    std::fs::create_dir_all(directory)?;
    if std::fs::symlink_metadata(directory)?
        .file_type()
        .is_symlink()
    {
        bail!("managed browser data directory must not be a symlink");
    }
    let canonical = directory.canonicalize()?;
    for ancestor in canonical.ancestors() {
        let metadata = std::fs::metadata(ancestor)?;
        let sticky_root = metadata.uid() == 0 && metadata.mode() & 0o1000 != 0;
        if ![0, supervisor].contains(&metadata.uid())
            || (metadata.mode() & 0o022 != 0 && !sticky_root)
        {
            bail!("managed browser data directory must be protected from other OS users");
        }
    }
    Ok(())
}

/// Called only by the privileged setup helper. Installs no credentials.
pub fn install(
    system_root: &Path,
    binary: &Path,
    update_url: &str,
    macos: bool,
    layout: super::browser_layout::Layout,
) -> Result<()> {
    if hex::encode(Sha256::digest(PACKAGE)) != pin()["sha256"].as_str().unwrap_or_default() {
        bail!("filler package checksum mismatch");
    }
    let resources = owned_directory(system_root, Path::new("opt/nyxid/machine-browser"))?;
    // Do not execute a user-writable CLI from a privileged native-host manifest.
    // Stage a private copy at setup; subsequent CLI updates require policy setup.
    let executable_path = resources.join("nyxid-native-host");
    let mut input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(binary)?;
    if !input.metadata()?.is_file() {
        bail!("native-host executable must be a regular file");
    }
    let mut executable_file = tempfile::NamedTempFile::new_in(&resources)?;
    std::io::copy(&mut input, &mut executable_file)?;
    executable_file
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))?;
    preserve_access_acl(&executable_path, executable_file.as_file())?;
    executable_file.as_file().sync_all()?;
    executable_file.persist(&executable_path)?;
    write_owned(&resources.join("filler.crx"), PACKAGE, 0o644)?;
    let dev_policies = owned_directory(
        system_root,
        Path::new("opt/nyxid/machine-browser/dev-policies"),
    )?;
    write_owned(
        &dev_policies.join("nyxid.json"),
        &serde_json::to_vec(&dev_policy())?,
        0o644,
    )?;
    let launcher = resources.join("native-host");
    let executable = shlex::try_quote(
        executable_path
            .to_str()
            .context("invalid executable path")?,
    )
    .map_err(|_| anyhow::anyhow!("invalid executable path"))?;
    write_owned(
        &launcher,
        format!("#!/bin/sh\nexec {executable} node machine-native-host \"$@\"\n").as_bytes(),
        0o755,
    )?;
    if macos {
        owned_directory(system_root, Path::new("Library/Managed Preferences"))?;
        owned_directory(
            system_root,
            Path::new("Library/Google/Chrome/NativeMessagingHosts"),
        )?;
        write_owned(
            &system_root.join("Library/Managed Preferences/com.google.Chrome.plist"),
            &macos_policy(update_url)?,
            0o644,
        )?;
        let dev: plist::Value = serde_json::from_value(dev_policy())?;
        let mut dev_bytes = Vec::new();
        dev.to_writer_xml(&mut dev_bytes)?;
        write_owned(
            &system_root.join("Library/Managed Preferences/com.google.Chrome.beta.plist"),
            &dev_bytes,
            0o644,
        )?;
        write_owned(
            &system_root
                .join("Library/Google/Chrome/NativeMessagingHosts/dev.nyxid.machine_filler.json"),
            &serde_json::to_vec(&manifest(&launcher))?,
            0o644,
        )?;
    } else {
        owned_directory(system_root, Path::new(layout.policies()))?;
        owned_directory(system_root, Path::new(layout.native_hosts()))?;
        write_owned(
            &system_root.join(layout.policies()).join("nyxid.json"),
            &serde_json::to_vec(&policy(update_url))?,
            0o644,
        )?;
        write_owned(
            &system_root
                .join(layout.native_hosts())
                .join("dev.nyxid.machine_filler.json"),
            &serde_json::to_vec(&manifest(&launcher))?,
            0o644,
        )?;
    }
    Ok(())
}

/// Runs as the browser user, with Chromium stopped. Deleting the package alone
/// leaves Chromium's policy-install registration intact: it will not reinstall
/// the same version. Clear only managed NyxID extension registrations and
/// integrity MACs in both preference stores, so force-install starts a fresh
/// signed download. Cookies, website storage and every unrelated preference
/// remain untouched.
pub fn refresh_extension(profile: &Path, force: bool) -> Result<()> {
    refresh_extension_with_ids(profile, force, &[])
}

pub fn refresh_extension_with_ids(profile: &Path, force: bool, clear_ids: &[String]) -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        bail!("Extension cache refresh must run as the browser user");
    }
    let id = pin()["extension_id"]
        .as_str()
        .context("extension id")?
        .to_owned();
    let expected_name = embedded_extension_name();
    for entry in std::fs::read_dir(profile)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let directory = entry.path();
        let installed = directory.join("Extensions").join(&id);
        let present = std::fs::read_dir(&installed).ok().is_some_and(|entries| {
            entries.filter_map(Result::ok).any(|version| {
                version.file_type().is_ok_and(|kind| kind.is_dir())
                    && EXTENSION_FILES.iter().all(|(name, expected)| {
                        std::fs::read(version.path().join(name))
                            .is_ok_and(|bytes| bytes.as_slice() == *expected)
                    })
            })
        });
        let mut ids_to_clear = std::collections::BTreeSet::new();
        if force || !present {
            ids_to_clear.insert(id.clone());
        }
        for explicit in clear_ids {
            if is_extension_id(explicit) {
                ids_to_clear.insert(explicit.clone());
            }
        }
        // Detect any previous NyxID filler extension directories left behind by
        // an earlier extension ID, leaving unrelated extensions untouched.
        if let Ok(ext_entries) = std::fs::read_dir(directory.join("Extensions")) {
            for ext in ext_entries.take(256).filter_map(Result::ok) {
                if !ext.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let Some(ext_id) = ext.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if ext_id == id || !is_extension_id(&ext_id) {
                    continue;
                }
                let is_previous_nyxid =
                    std::fs::read_dir(ext.path()).ok().is_some_and(|versions| {
                        versions.take(16).filter_map(Result::ok).any(|version| {
                            version.file_type().is_ok_and(|kind| kind.is_dir())
                                && read_bounded_nofollow(
                                    &version.path().join("manifest.json"),
                                    64 * 1024,
                                )
                                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                                .and_then(|manifest| manifest["name"].as_str().map(str::to_owned))
                                .as_deref()
                                    == Some(expected_name.as_str())
                        })
                    });
                if is_previous_nyxid {
                    ids_to_clear.insert(ext_id);
                }
            }
        }

        let mut loaded_prefs: Vec<(PathBuf, Value)> = Vec::new();
        for filename in ["Preferences", "Secure Preferences"] {
            let path = directory.join(filename);
            let mut input = match std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            anyhow::ensure!(
                input.metadata()?.len() <= 32 * 1024 * 1024,
                "Browser preferences exceed limit"
            );
            let mut bytes = Zeroizing::new(Vec::new());
            use std::io::Read;
            input.read_to_end(&mut bytes)?;
            let preferences: Value =
                serde_json::from_slice(&bytes).context("Invalid browser preferences")?;
            if let Some(settings) = preferences
                .pointer("/extensions/settings")
                .and_then(Value::as_object)
            {
                for (ext_id, entry) in settings {
                    if ext_id != &id
                        && is_extension_id(ext_id)
                        && entry.get("location").and_then(Value::as_i64) == Some(7)
                        && entry.pointer("/manifest/name").and_then(Value::as_str)
                            == Some(expected_name.as_str())
                    {
                        ids_to_clear.insert(ext_id.clone());
                    }
                }
            }
            loaded_prefs.push((path, preferences));
        }
        if ids_to_clear.is_empty() {
            continue;
        }
        for (path, mut preferences) in loaded_prefs {
            for pointer in [
                "/extensions/settings",
                "/protection/macs/extensions/settings",
            ] {
                if let Some(settings) = preferences
                    .pointer_mut(pointer)
                    .and_then(Value::as_object_mut)
                {
                    for ext_id in &ids_to_clear {
                        settings.remove(ext_id);
                    }
                }
            }
            let bytes = Zeroizing::new(serde_json::to_vec(&preferences)?);
            write_owned(&path, &bytes, 0o600)?;
        }
        for ext_id in &ids_to_clear {
            match std::fs::remove_dir_all(directory.join("Extensions").join(ext_id)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
pub enum Failure {
    #[error("secure_browser_extension_unavailable")]
    ExtensionUnavailable,
    #[error("secure_browser_already_running")]
    AlreadyRunning,
    #[error("secure_browser_transport_write")]
    TransportWrite,
    #[error("secure_browser_transport_read")]
    TransportRead,
    #[error("secure_browser_transport_timeout")]
    TransportTimeout,
    #[error("secure_browser_response_invalid")]
    ResponseInvalid,
}
impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            Self::ExtensionUnavailable => {
                "machine_browser_unavailable: secure browser extension did not connect after automatic repair; retry once, then offer a machine update or reinstall managed browser policies"
            }
            Self::AlreadyRunning => {
                "machine_browser_unavailable: another supervisor owns this secure browser; use the running daemon instead of starting a second node"
            }
            Self::TransportWrite => {
                "machine_browser_unavailable: secure browser connection closed while sending; observe before retrying"
            }
            Self::TransportRead => {
                "machine_browser_unavailable: secure browser connection closed while receiving; observe before retrying"
            }
            Self::TransportTimeout => {
                "machine_browser_unavailable: secure browser response timed out; observe before retrying"
            }
            Self::ResponseInvalid => {
                "machine_browser_unavailable: secure browser response invalid; retry once, then update the machine"
            }
        }
    }

    fn record(self) -> Self {
        // Fixed classification only: never include native messages or page data.
        tracing::warn!(reason = %self, "secure browser exchange unavailable");
        self
    }
}

// Context browsers share the public signed-package endpoint, never profiles or
// native sockets. Its lifetime must not depend on the legacy browser being alive.
struct PackageServer(tokio::task::JoinHandle<()>);
impl Drop for PackageServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}
static PACKAGE_SERVERS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<u16, std::sync::Weak<PackageServer>>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

impl PackageServer {
    async fn acquire(port: u16) -> Result<Arc<Self>> {
        let mut servers = PACKAGE_SERVERS.lock().await;
        servers.retain(|_, server| server.strong_count() > 0);
        if port != 0
            && let Some(server) = servers.get(&port).and_then(std::sync::Weak::upgrade)
        {
            return Ok(server);
        }
        anyhow::ensure!(servers.len() < 128, "browser_package_server_capacity");
        let tcp = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let actual_port = tcp.local_addr()?.port();
        let id = pin()["extension_id"]
            .as_str()
            .context("invalid extension pin")?
            .to_owned();
        let version = pin()["version"]
            .as_str()
            .context("extension version")?
            .to_owned();
        let xml = format!(
            "<?xml version=\"1.0\"?><gupdate xmlns=\"http://www.google.com/update2/response\" protocol=\"2.0\"><app appid=\"{id}\"><updatecheck codebase=\"http://127.0.0.1:{actual_port}/filler.crx\" version=\"{version}\"/></app></gupdate>"
        );
        let router = axum::Router::new()
            .route(
                "/update.xml",
                axum::routing::get(move || async move {
                    ([(axum::http::header::CONTENT_TYPE, "application/xml")], xml)
                }),
            )
            .route(
                "/filler.crx",
                axum::routing::get(|| async {
                    (
                        [(
                            axum::http::header::CONTENT_TYPE,
                            "application/x-chrome-extension",
                        )],
                        PACKAGE,
                    )
                }),
            );
        let server = Arc::new(Self(tokio::spawn(async move {
            let _ = axum::serve(tcp, router).await;
        })));
        servers.insert(actual_port, Arc::downgrade(&server));
        Ok(server)
    }
}

pub(super) const FLUSH_SENTINEL: &str = "nyxid-storage-flushed";

pub(super) fn is_flushable_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Reserve enough of the browser shutdown budget for Chromium's own exit so a
/// stalled flush barrier never prevents clean signaling before SIGKILL.
pub(super) fn flush_deadline(
    started: tokio::time::Instant,
    timeout: Duration,
) -> Option<tokio::time::Instant> {
    let exit_reserve = Duration::from_secs(2).min(timeout / 2);
    let flush_budget = timeout
        .saturating_sub(exit_reserve)
        .min(Duration::from_secs(3));
    (flush_budget >= Duration::from_millis(250)).then(|| started + flush_budget)
}

/// Ephemeral loopback HTTP server used during graceful browser shutdown to keep
/// Chromium alive while open web tabs close (triggering Chromium's immediate
/// `StorageAreaImpl::OnNoBindings` commit) and then force a read-only round-trip
/// through Chromium's out-of-process `StorageService` LevelDB task runner.
pub(super) struct FlushBarrier {
    port: u16,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for FlushBarrier {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl FlushBarrier {
    pub(super) async fn start() -> Result<Self> {
        let tcp = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let port = tcp.local_addr()?.port();
        let router = axum::Router::new()
            .route(
                "/keepalive",
                axum::routing::get(|| async {
                    (
                        [
                            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                            (axum::http::header::CACHE_CONTROL, "no-store"),
                        ],
                        "<!doctype html><title>NyxID shutdown</title><body>keepalive</body>",
                    )
                }),
            )
            .route(
                "/flush",
                axum::routing::get(|| async {
                    (
                        [
                            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                            (axum::http::header::CACHE_CONTROL, "no-store"),
                        ],
                        "<!doctype html><title>NyxID flush</title><body><script>try{localStorage.getItem('nyxid_flush');}catch{}document.body.textContent='nyxid-storage-flushed';</script></body>",
                    )
                }),
            );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(tcp, router).await;
        });
        Ok(Self { port, handle })
    }

    pub(super) fn keepalive_url(&self) -> String {
        format!("http://127.0.0.1:{}/keepalive", self.port)
    }

    pub(super) fn flush_url(&self) -> String {
        format!("http://127.0.0.1:{}/flush", self.port)
    }
}

const CONTEXT_STARTUP_BUDGET: Duration = Duration::from_secs(45);
const CONTEXT_STARTUP_PROBE: Duration = Duration::from_millis(1500);

/// Per-process budget: reconnects cannot reset it, but a repair spawn gets a
/// fresh clock. Nothing here contains page, profile, socket or credential data.
struct Startup {
    spawned: tokio::time::Instant,
    id: uuid::Uuid,
    completed: AtomicBool,
    installed: AtomicBool,
}

impl Startup {
    fn new() -> Self {
        Self {
            spawned: tokio::time::Instant::now(),
            id: uuid::Uuid::new_v4(),
            completed: AtomicBool::new(false),
            installed: AtomicBool::new(false),
        }
    }

    fn phase(&self, phase: &'static str) {
        tracing::info!(startup_id = %self.id, phase,
            elapsed_ms = self.spawned.elapsed().as_millis() as u64,
            "secure_browser_startup");
    }

    fn observe_package(&self, profile: &Path) {
        if self.installed.load(Ordering::Acquire) {
            return;
        }
        // This observes installation, not download. Only bounded filesystem
        // metadata is read, never Chromium preferences or profile contents.
        let installed = profile
            .join("Default/Extensions")
            .join(pin()["extension_id"].as_str().unwrap_or_default());
        if std::fs::read_dir(installed).is_ok_and(|entries| {
            entries
                .take(16)
                .filter_map(Result::ok)
                .any(|entry| entry.path().join("manifest.json").is_file())
        }) && !self.installed.swap(true, Ordering::AcqRel)
        {
            self.phase("package_observed");
        }
    }
}

pub struct Browser {
    connection: Arc<Mutex<Option<UnixStream>>>,
    ready: Arc<Notify>,
    /// A separated context must prove one complete extension exchange before
    /// its first user action.  The extension hello only proves that the
    /// native host connected; it does not prove that the MV3 worker can yet
    /// service a request after a fresh profile launch.
    context_browser: bool,
    startup: Arc<Startup>,
    startup_verified: Arc<AtomicBool>,
    connection_generation: Arc<AtomicU64>,
    child: Mutex<Option<tokio::process::Child>>,
    accept: tokio::task::JoinHandle<()>,
    _updates: Arc<PackageServer>,
    socket: PathBuf,
    _lock: std::fs::File,
}

impl Browser {
    pub async fn launch(
        directory: &Path,
        identity: &Identity,
        binary: &Path,
        port: u16,
        container: bool,
        repair: bool,
        clear_ids: &[String],
    ) -> Result<Self> {
        protected_runtime_parent(directory)?;
        // Keep per-context Unix socket paths below sockaddr_un.sun_path even
        // for named VM profiles. Legacy paths remain unchanged.
        let run = directory.join(if identity.desktop.is_some() {
            "r"
        } else {
            "browser-run"
        });
        runtime_directory(&run, unsafe { libc::geteuid() }, identity.gid, 0o750)?;
        use std::os::fd::AsRawFd;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(run.join("supervisor.lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(Failure::AlreadyRunning.into());
        }
        let socket = run.join("filler.sock");
        if socket.exists() {
            std::fs::remove_file(&socket)?;
        }
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;
        if unsafe { libc::geteuid() } == 0 {
            chown(&socket, 0, identity.gid)?;
        }
        let connection = Arc::new(Mutex::new(None));
        let ready = Arc::new(Notify::new());
        let startup_verified = Arc::new(AtomicBool::new(false));
        let connection_generation = Arc::new(AtomicU64::new(0));
        let updates = PackageServer::acquire(port).await?;
        let profile = directory.join("browser-profile");
        runtime_directory(&profile, identity.uid, identity.gid, 0o700)?;
        remove_stale_singleton_locks(&profile)?;
        let package_hash = hex::encode(Sha256::digest(PACKAGE));
        let marker = run.join("extension-package-sha256");
        let id_marker = run.join("extension-id");
        let pin_id = extension_pin().extension_id;
        let previous_id = std::fs::read_to_string(&id_marker)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| is_extension_id(value) && value != &pin_id);
        let force = repair
            || previous_id.is_some()
            || !clear_ids.is_empty()
            || std::fs::read_to_string(&marker).ok().as_deref() != Some(&package_hash);
        // Always check for a missing installed directory, even with a current
        // package marker (including profiles damaged by the old refresh path).
        let mut refresh = Command::new(helper_executable(identity)?);
        identity.prepare(&mut refresh)?;
        refresh
            .args(["node", "machine-browser-refresh"])
            .arg(&profile);
        if force {
            refresh.arg("--force");
        }
        let mut explicit_clear = std::collections::BTreeSet::new();
        if let Some(old_id) = &previous_id {
            explicit_clear.insert(old_id.as_str());
        }
        for old_id in clear_ids {
            if is_extension_id(old_id) && old_id != &pin_id {
                explicit_clear.insert(old_id.as_str());
            }
        }
        for old_id in explicit_clear {
            refresh.args(["--clear-id", old_id]);
        }
        let result = refresh
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await?;
        if !result.success() {
            bail!("Managed extension refresh failed");
        }
        write_owned(&marker, package_hash.as_bytes(), 0o600)?;
        write_owned(&id_marker, pin_id.as_bytes(), 0o600)?;
        let mut command = Command::new(binary);
        identity.prepare(&mut command)?;
        identity.desktop_env(&mut command);
        command
            .env("NYXID_BROWSER_SOCKET", &socket)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
                "--force-renderer-accessibility",
                "--disable-breakpad",
                "--disable-crash-reporter",
                "--password-store=basic",
                "--window-size=1280,800",
                "about:blank",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if container && (!cfg!(target_os = "linux") || identity.uid == 0) {
            bail!("container browser requires the isolated non-root browser user");
        }
        command.kill_on_drop(true);
        let startup = Arc::new(Startup::new());
        let child = command.spawn().context("managed browser unavailable")?;
        let context_browser = identity.desktop.is_some();
        if context_browser {
            startup.phase("spawned");
        }
        let accepted = ready.clone();
        let shared = connection.clone();
        let accepted_startup = startup_verified.clone();
        let accepted_generation = connection_generation.clone();
        let browser_uid = identity.uid;
        let accepted_clock = startup.clone();
        let accept = tokio::spawn(async move {
            let mut installation = tokio::time::interval(Duration::from_millis(250));
            installation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let incoming = tokio::select! {
                    incoming = listener.accept() => incoming,
                    _ = installation.tick(), if context_browser && !accepted_clock.installed.load(Ordering::Acquire) => {
                        accepted_clock.observe_package(&profile);
                        continue;
                    }
                };
                let Ok((mut stream, _)) = incoming else { break };
                if !stream
                    .peer_cred()
                    .is_ok_and(|cred| cred.uid() == browser_uid)
                {
                    continue;
                }
                let hello =
                    tokio::time::timeout(Duration::from_secs(5), read_native(&mut stream)).await;
                if hello
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .is_some_and(|v| {
                        v["type"] == "hello" && v["extension_id"] == pin()["extension_id"]
                    })
                {
                    if context_browser {
                        accepted_clock.observe_package(&profile);
                        accepted_clock.phase("native_hello");
                    }
                    accepted_startup.store(false, Ordering::Release);
                    accepted_generation.fetch_add(1, Ordering::AcqRel);
                    *shared.lock().await = Some(stream);
                    accepted.notify_waiters();
                }
            }
        });
        Ok(Self {
            connection,
            ready,
            context_browser,
            startup,
            startup_verified,
            connection_generation,
            child: Mutex::new(Some(child)),
            accept,
            _updates: updates,
            socket,
            _lock: lock,
        })
    }

    pub async fn ready(&self) -> bool {
        self.wait_ready(Duration::from_secs(12)).await
    }

    pub async fn wait_ready(&self, grace: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            let ready = self.ready.notified();
            if self.connection.lock().await.is_some() {
                return true;
            }
            if tokio::time::timeout_at(deadline, ready).await.is_err() {
                return false;
            }
        }
    }

    pub fn is_context_browser(&self) -> bool {
        self.context_browser
    }

    /// Wait for a fresh separated-context browser to complete a harmless
    /// native exchange.  This is deliberately separate from the normal
    /// response timeout: Chromium/profile/extension startup gets a bounded
    /// 45 s budget measured from spawn (including a repair spawn). Once that
    /// succeeds, reconnects use `grace`; each real operation keeps its 20 s
    /// deadline. A cancelled waiter cannot reset the cold-start clock.
    pub async fn wait_startup(&self, grace: Duration) -> bool {
        if !self.context_browser {
            return self.ready().await;
        }
        if self.startup_verified.load(Ordering::Acquire) {
            if self.connection.lock().await.is_some() {
                return true;
            }
            self.startup_verified.store(false, Ordering::Release);
        }
        let cold = !self.startup.completed.load(Ordering::Acquire);
        let deadline = if cold {
            self.startup.spawned + CONTEXT_STARTUP_BUDGET
        } else {
            tokio::time::Instant::now() + grace
        };
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                self.startup.phase(if cold {
                    "cold_start_timeout"
                } else {
                    "reconnect_timeout"
                });
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            if !self.wait_ready(remaining.min(Duration::from_secs(3))).await {
                continue;
            }
            let nonce = uuid::Uuid::new_v4().to_string();
            let probe = json!({
                "operation": "browser",
                "action": "tabs",
                "nonce": nonce,
                // tabs also collects a page snapshot. Its default 5 s page
                // wait exceeded the old 4 s probe timeout on a cold profile.
                "timeout_ms": 100,
                "expires_at_ms": chrono::Utc::now().timestamp_millis() + 20000,
            });
            let bytes = match serde_json::to_vec(&probe) {
                Ok(bytes) => Zeroizing::new(bytes),
                Err(_) => return false,
            };
            let timeout = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(if cold {
                    CONTEXT_STARTUP_PROBE
                } else {
                    Duration::from_secs(4)
                });
            if timeout.is_zero() {
                return false;
            }
            let generation = self.connection_generation.load(Ordering::Acquire);
            self.startup.phase("probe_sent");
            match self.exchange_with_timeout(&nonce, &bytes, timeout).await {
                Ok(response)
                    if response["status"] == "ok"
                        && self.connection_generation.load(Ordering::Acquire) == generation =>
                {
                    self.startup_verified.store(true, Ordering::Release);
                    if !self.startup.completed.swap(true, Ordering::AcqRel) {
                        self.startup.phase("first_exchange");
                    }
                    return true;
                }
                Ok(_) | Err(_) => {
                    // A transport failure drops only the attempted stream;
                    // accept can install a fresh generation even during I/O.
                    // Retry harmless probes promptly: a lost first exchange
                    // must not consume the whole cold-start budget. A valid
                    // not-ready reply can reuse its live connection.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn from_child_for_test(temp: &Path, child: tokio::process::Child) -> Self {
        Self::from_child_with_connection_for_test(temp, child, None).await
    }

    #[cfg(test)]
    pub(super) async fn from_child_with_connection_for_test(
        temp: &Path,
        child: tokio::process::Child,
        connection: Option<UnixStream>,
    ) -> Self {
        Self {
            connection: Arc::new(Mutex::new(connection)),
            ready: Arc::new(Notify::new()),
            context_browser: false,
            startup: Arc::new(Startup::new()),
            startup_verified: Arc::new(AtomicBool::new(false)),
            connection_generation: Arc::new(AtomicU64::new(0)),
            child: Mutex::new(Some(child)),
            accept: tokio::spawn(std::future::pending()),
            _updates: PackageServer::acquire(0).await.unwrap(),
            socket: temp.join("unused.sock"),
            _lock: std::fs::File::create(temp.join("supervisor.lock")).unwrap(),
        }
    }

    pub async fn stop(&self) {
        if let Some(mut child) = self.child.lock().await.take() {
            if let Some(pid) = child.id()
                && pid > 1
            {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    async fn shutdown_action(
        &self,
        mut parameters: Value,
        deadline: tokio::time::Instant,
    ) -> Result<Value> {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("secure browser shutdown flush budget exhausted");
        }
        let nonce = uuid::Uuid::new_v4().to_string();
        parameters["operation"] = json!("browser");
        parameters["nonce"] = json!(nonce);
        parameters["expires_at_ms"] = json!(chrono::Utc::now().timestamp_millis() + 20000);
        let bytes = Zeroizing::new(serde_json::to_vec(&parameters)?);
        self.exchange_with_timeout(&nonce, &bytes, remaining).await
    }

    /// Flush uncommitted `localStorage` from all open web tabs before signaling
    /// Chromium to exit. Chromium runs `StorageService` out-of-process and
    /// terminates it without awaiting pending LevelDB commits on shutdown; closing
    /// web tabs while keeping one loopback tab alive forces immediate
    /// `StorageAreaImpl::OnNoBindings` commits, and reading `localStorage` on a
    /// fresh uncached loopback origin drains `StorageService`'s FIFO LevelDB
    /// task runner before Chromium exits.
    async fn flush_storage_before_exit(
        &self,
        deadline: tokio::time::Instant,
    ) -> (&'static str, usize) {
        if self.connection.lock().await.is_none() {
            return ("no_connection", 0);
        }
        let extract_tabs = |response: &Value| -> Vec<(String, String)> {
            response["snapshot"]["tabs"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| {
                            Some((
                                row["id"].as_str()?.to_owned(),
                                row["url"].as_str().unwrap_or_default().to_owned(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let step_timeout_ms = |cap_ms: u64| -> u64 {
            deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis()
                .clamp(100, cap_ms as u128) as u64
        };
        let Ok(initial) = self
            .shutdown_action(json!({"action": "tabs", "timeout_ms": 100}), deadline)
            .await
        else {
            return ("tabs_failed", 0);
        };
        if initial["status"] != "ok" && !initial["snapshot"]["tabs"].is_array() {
            return ("tabs_refused", 0);
        }
        let initial_tabs = extract_tabs(&initial);
        // browser-background.js caps snapshot.tabs at 1500 UTF-8 bytes; <= 2 rows
        // can never be truncated, so we only skip when all open tabs are visible
        // and none are http(s).
        if !initial_tabs.iter().any(|(_, url)| is_flushable_url(url)) && initial_tabs.len() <= 2 {
            return ("no_web_tabs", 0);
        }
        let Ok(barrier) = FlushBarrier::start().await else {
            return ("barrier_bind_failed", 0);
        };
        let Ok(created) = self
            .shutdown_action(
                json!({
                    "action": "tabs_new",
                    "url": barrier.keepalive_url(),
                    "timeout_ms": step_timeout_ms(1500),
                }),
                deadline,
            )
            .await
        else {
            return ("keepalive_failed", 0);
        };
        let Some(keep_tab_id) = created["snapshot"]["tab_id"].as_str().map(str::to_owned) else {
            return if created["status"] != "ok" {
                ("keepalive_refused", 0)
            } else {
                ("keepalive_missing_tab", 0)
            };
        };
        let mut tabs = extract_tabs(&created);
        let mut closed_tabs = 0usize;
        let mut attempted = std::collections::HashSet::new();
        for _ in 0..64 {
            if tokio::time::Instant::now() >= deadline {
                return ("close_timeout", closed_tabs);
            }
            let Some((tab_id, _)) = tabs
                .iter()
                .find(|(id, _)| id != &keep_tab_id && !attempted.contains(id))
            else {
                break;
            };
            let tab_id = tab_id.clone();
            attempted.insert(tab_id.clone());
            let Ok(closed) = self
                .shutdown_action(
                    json!({
                        "action": "tabs_close",
                        "tab_id": tab_id,
                        "timeout_ms": step_timeout_ms(200),
                    }),
                    deadline,
                )
                .await
            else {
                return ("close_failed", closed_tabs);
            };
            if closed["reason"] == "tab_not_found" {
                continue;
            }
            if closed["status"] != "ok" && !closed["snapshot"]["tabs"].is_array() {
                return ("close_refused", closed_tabs);
            }
            closed_tabs += 1;
            tabs = extract_tabs(&closed);
        }
        if tokio::time::Instant::now() >= deadline {
            return ("barrier_timeout", closed_tabs);
        }
        let Ok(navigated) = self
            .shutdown_action(
                json!({
                    "action": "navigate",
                    "tab_id": keep_tab_id,
                    "url": barrier.flush_url(),
                    "timeout_ms": step_timeout_ms(3000),
                }),
                deadline,
            )
            .await
        else {
            return ("barrier_navigate_failed", closed_tabs);
        };
        if navigated["snapshot"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains(FLUSH_SENTINEL)
        {
            return ("flushed", closed_tabs);
        }
        if tokio::time::Instant::now() >= deadline {
            return ("barrier_timeout", closed_tabs);
        }
        match self
            .shutdown_action(
                json!({
                    "action": "wait",
                    "tab_id": keep_tab_id,
                    "text": FLUSH_SENTINEL,
                    "timeout_ms": step_timeout_ms(3000),
                }),
                deadline,
            )
            .await
        {
            Ok(waited)
                if waited["snapshot"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(FLUSH_SENTINEL) =>
            {
                ("flushed", closed_tabs)
            }
            Ok(_) => ("barrier_incomplete", closed_tabs),
            Err(_) => ("barrier_wait_failed", closed_tabs),
        }
    }

    /// Flush open web tabs through `StorageService` and ask Chromium for a clean
    /// `Normal` exit on `SIGINT` before escalating to `SIGKILL` on the browser
    /// process group. On Linux Chromium, `SIGTERM` runs the fast `SessionEnded`
    /// path which drops uncommitted cookies and kills `StorageService` early;
    /// `SIGINT` runs `CloseAllBrowsers` (`exit_type=Normal`).
    pub async fn shutdown_gracefully(&self, timeout: Duration) {
        use std::os::unix::process::ExitStatusExt;
        let Some(mut child) = self.child.lock().await.take() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = child.id();
        let started = tokio::time::Instant::now();
        let deadline = started + timeout;
        let kind = if self.context_browser {
            "context_secure"
        } else {
            "secure"
        };
        tracing::info!(
            browser = kind,
            pid = pid.unwrap_or(0),
            timeout_ms = timeout.as_millis() as u64,
            "browser_shutdown_start"
        );
        let (flush_outcome, closed_tabs) = match flush_deadline(started, timeout) {
            Some(limit) => self.flush_storage_before_exit(limit).await,
            None => ("skipped_budget", 0),
        };
        tracing::info!(
            browser = kind,
            pid = pid.unwrap_or(0),
            outcome = flush_outcome,
            closed_tabs,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "browser_shutdown_flush"
        );
        if let Ok(Some(status)) = child.try_wait() {
            tracing::info!(
                browser = kind,
                pid = pid.unwrap_or(0),
                outcome = "exited_during_flush",
                exit_code = status.code(),
                signal = status.signal(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "browser_shutdown_complete"
            );
            return;
        }
        // Signal only the browser main process with SIGINT so Chromium performs
        // a normal profile/cookie shutdown rather than SIGTERM's SessionEnded fast exit.
        if let Some(pid) = pid
            && pid > 1
        {
            unsafe {
                libc::kill(pid as i32, libc::SIGINT);
            }
            tracing::info!(
                browser = kind,
                pid,
                method = "sigint",
                elapsed_ms = started.elapsed().as_millis() as u64,
                "browser_shutdown_signal"
            );
        }
        match tokio::time::timeout_at(deadline, child.wait()).await {
            Ok(Ok(status)) => {
                tracing::info!(
                    browser = kind,
                    pid = pid.unwrap_or(0),
                    outcome = "exited",
                    exit_code = status.code(),
                    signal = status.signal(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "browser_shutdown_complete"
                );
            }
            Ok(Err(_)) | Err(_) => {
                tracing::warn!(
                    browser = kind,
                    pid = pid.unwrap_or(0),
                    outcome = "forced_sigkill",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "secure browser did not exit within graceful shutdown budget; forcing termination"
                );
                if let Some(pid) = pid
                    && pid > 1
                {
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }

    pub async fn alive(&self) -> bool {
        self.child
            .lock()
            .await
            .as_mut()
            .is_some_and(|child| child.try_wait().is_ok_and(|exit| exit.is_none()))
    }

    pub async fn action(&self, mut parameters: Value) -> Result<Value> {
        if !self.ready().await {
            return Err(Failure::ExtensionUnavailable.into());
        }
        let nonce = uuid::Uuid::new_v4().to_string();
        parameters["operation"] = json!("browser");
        parameters["nonce"] = json!(nonce);
        parameters["expires_at_ms"] = json!(chrono::Utc::now().timestamp_millis() + 20000);
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&parameters)?);
        let mut response = self.exchange(&nonce, &bytes).await?;
        if let Some(object) = response.as_object_mut() {
            object.remove("nonce");
        }
        Ok(response)
    }

    async fn exchange(&self, nonce: &str, bytes: &[u8]) -> Result<Value> {
        self.exchange_with_timeout(nonce, bytes, Duration::from_secs(20))
            .await
    }

    async fn exchange_with_timeout(
        &self,
        nonce: &str,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<Value> {
        // Take ownership before I/O. Dropping a cancelled exchange closes the
        // stream, forcing a fresh handshake; a late reply cannot poison a turn.
        let generation = self.connection_generation.load(Ordering::Acquire);
        let mut stream = {
            let mut connection = self.connection.lock().await;
            connection.take().context(Failure::ExtensionUnavailable)?
        };
        let raw = tokio::time::timeout(timeout, async {
            write_native(&mut stream, bytes)
                .await
                .map_err(|_| Failure::TransportWrite.record())?;
            read_native(&mut stream)
                .await
                .map_err(|_| Failure::TransportRead.record())
        })
        .await
        .map_err(|_| Failure::TransportTimeout.record())??;
        let response: Value =
            serde_json::from_slice(&raw).map_err(|_| Failure::ResponseInvalid.record())?;
        if response["nonce"] != nonce {
            return Err(Failure::ResponseInvalid.record().into());
        }
        // Accept can install a replacement while this request is in flight.
        // Never let the old exchange overwrite the new stream, and never hold
        // the mutex across I/O (otherwise reconnect handshakes deadlock behind
        // the response timeout).
        if self.connection_generation.load(Ordering::Acquire) == generation {
            let mut connection = self.connection.lock().await;
            if connection.is_none() {
                *connection = Some(stream);
            }
        }
        Ok(response)
    }

    pub async fn fill(&self, field: &str, origins: &[String], value: &str) -> Result<Value> {
        if self
            .child
            .lock()
            .await
            .as_mut()
            .context("managed browser unavailable")?
            .try_wait()?
            .is_some()
        {
            bail!("managed browser unavailable");
        }
        if !self.ready().await {
            bail!("managed browser extension unavailable; check the installed policies");
        }
        let nonce = uuid::Uuid::new_v4().to_string();
        #[derive(serde::Serialize)]
        struct Fill<'a> {
            nonce: &'a str,
            expires_at_ms: i64,
            allowed_origins: &'a [String],
            field: &'a str,
            value: &'a str,
        }
        let request = Fill {
            nonce: &nonce,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 15000,
            allowed_origins: origins,
            field,
            value,
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&request)?);
        let response = self.exchange(&nonce, &bytes).await?;
        if response["status"] == "filled"
            && response["field"] == field
            && origins.iter().any(|origin| response["origin"] == *origin)
        {
            return Ok(json!({"status":"filled","field":field,"origin":response["origin"]}));
        }
        let reason = match response["reason"].as_str() {
            Some("origin_mismatch") => "origin_mismatch",
            Some("wrong_field" | "no_suitable_focused_field") => "wrong_field",
            Some("focus_changed") => "focus_changed",
            _ => "input_refused",
        };
        Ok(json!({"status":"refused","reason":reason}))
    }
}
impl Drop for Browser {
    fn drop(&mut self) {
        self.accept.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

pub(super) fn chown(path: &Path, uid: u32, gid: u32) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    if unsafe { libc::chown(path.as_ptr(), uid, gid) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
async fn read_native(reader: &mut (impl AsyncRead + Unpin)) -> Result<Zeroizing<Vec<u8>>> {
    let length = reader.read_u32_le().await? as usize;
    if length == 0 || length > MAX_NATIVE {
        bail!("native message limit exceeded");
    }
    let mut bytes = Zeroizing::new(vec![0u8; length]);
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}
async fn write_native(writer: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_NATIVE {
        bail!("native message limit exceeded");
    }
    writer.write_u32_le(bytes.len() as u32).await?;
    writer.write_all(bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Only the signed extension's native host origin is accepted. Messages contain
/// login values; errors and process output deliberately contain no payload.
pub async fn native_host(origin: &str) -> Result<()> {
    if origin
        != format!(
            "chrome-extension://{}/",
            pin()["extension_id"].as_str().unwrap_or_default()
        )
    {
        bail!("native host origin refused");
    }
    let socket =
        std::env::var_os("NYXID_BROWSER_SOCKET").context("managed browser socket unavailable")?;
    let stream = UnixStream::connect(PathBuf::from(socket)).await?;
    use std::os::fd::AsFd;
    native_host_bridge(
        stream,
        std::io::stdin().as_fd().try_clone_to_owned()?,
        std::io::stdout().as_fd().try_clone_to_owned()?,
    )
    .await
}

async fn native_host_bridge(
    stream: UnixStream,
    input: std::os::fd::OwnedFd,
    output: std::os::fd::OwnedFd,
) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    // Chromium gives native hosts pipes. Register them with the reactor instead
    // of Tokio's blocking-pool stdio adapters: a pending stdin read must never
    // starve stdout or keep a disconnected host alive. Checked constructors set
    // O_NONBLOCK and reject non-pipes; each bridge owns its CLOEXEC descriptors.
    let mut stdin = tokio::net::unix::pipe::Receiver::from_owned_fd(input)?;
    let mut stdout = tokio::net::unix::pipe::Sender::from_owned_fd(output)?;
    tokio::select! {
        result=bridge_native(&mut stdin, &mut writer)=>result,
        result=bridge_native(&mut reader, &mut stdout)=>result,
    }
}

async fn bridge_native(
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    loop {
        let bytes = read_native(reader).await?;
        write_native(writer, &bytes).await?;
    }
}

/// The desktop cookie is accessible to the browser user, never the agent user.
pub fn create_xauthority(path: &Path, browser: &str, display: u16) -> Result<()> {
    let identity = Identity::resolve(Some(browser))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut entropy = Zeroizing::new([0u8; 16]);
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, entropy.as_mut());
    let cookie = Zeroizing::new(hex::encode(entropy.as_slice()));
    let mut child = std::process::Command::new("xauth")
        .args([
            "-f",
            path.to_str().context("invalid display path")?,
            "source",
            "-",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    use std::io::Write;
    let command = Zeroizing::new(format!(
        "add :{display} MIT-MAGIC-COOKIE-1 {}\n",
        cookie.as_str()
    ));
    child
        .stdin
        .take()
        .context("xauth input unavailable")?
        .write_all(command.as_bytes())?;
    if !child.wait()?.success() {
        bail!("Could not initialize protected machine display");
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    chown(path, identity.uid, identity.gid)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_host_pipes_exchange_and_disconnect_with_the_blocking_pool_occupied() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        // Model the permanently pending stdin read in the former stdio bridge.
        // Release even on assertion failure, before dropping the runtime.
        struct Release(Option<std::sync::mpsc::Sender<()>>);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.take().unwrap().send(());
            }
        }
        let (release, blocked) = std::sync::mpsc::channel();
        let _release = Release(Some(release));
        let (started, occupied) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = blocked.recv();
        });
        occupied.recv_timeout(Duration::from_secs(2)).unwrap();
        runtime.block_on(async {
            for close_socket in [true, false] {
                let (mut chrome_send, input) = tokio::net::unix::pipe::pipe().unwrap();
                let (output, mut chrome_receive) = tokio::net::unix::pipe::pipe().unwrap();
                let (stream, mut supervisor) = UnixStream::pair().unwrap();
                let host = tokio::spawn(native_host_bridge(
                    stream,
                    input.into_nonblocking_fd().unwrap(),
                    output.into_nonblocking_fd().unwrap(),
                ));
                tokio::time::timeout(Duration::from_secs(2), async {
                    let nonce = uuid::Uuid::new_v4().to_string();
                    let message = serde_json::to_vec(&json!({"nonce": nonce})).unwrap();
                    // Both directions, including subsequent messages, must run
                    // without a single blocking worker becoming available.
                    for _ in 0..20 {
                        write_native(&mut chrome_send, &message).await.unwrap();
                        assert_eq!(&*read_native(&mut supervisor).await.unwrap(), &message);
                        write_native(&mut supervisor, &message).await.unwrap();
                        assert_eq!(&*read_native(&mut chrome_receive).await.unwrap(), &message);
                    }
                    if close_socket {
                        drop(supervisor);
                    } else {
                        drop(chrome_send);
                    }
                    assert!(host.await.unwrap().is_err());
                    let mut byte = [0];
                    assert_eq!(chrome_receive.read(&mut byte).await.unwrap(), 0);
                })
                .await
                .expect("native bridge must exchange and exit without blocking-pool progress");
            }
        });
    }

    #[tokio::test]
    async fn native_transport_failures_are_typed_and_discard_the_connection() {
        for case in ["write", "eof", "decode", "nonce"] {
            let temp = tempfile::tempdir().unwrap();
            let (stream, mut peer) = UnixStream::pair().unwrap();
            let task = if case == "write" {
                drop(peer);
                tokio::spawn(async {})
            } else {
                tokio::spawn(async move {
                    let _request = read_native(&mut peer).await.unwrap();
                    match case {
                        "decode" => write_native(&mut peer, b"invalid-private-content")
                            .await
                            .unwrap(),
                        "nonce" => write_native(&mut peer, br#"{"nonce":"wrong"}"#)
                            .await
                            .unwrap(),
                        _ => {}
                    }
                })
            };
            let browser = Browser {
                connection: Arc::new(Mutex::new(Some(stream))),
                ready: Arc::new(Notify::new()),
                context_browser: false,
                startup: Arc::new(Startup::new()),
                startup_verified: Arc::new(AtomicBool::new(false)),
                connection_generation: Arc::new(AtomicU64::new(0)),
                child: Mutex::new(None),
                accept: tokio::spawn(std::future::pending()),
                _updates: PackageServer::acquire(0).await.unwrap(),
                socket: temp.path().join("unused.sock"),
                _lock: std::fs::File::create(temp.path().join("lock")).unwrap(),
            };
            // Per-run nonce: the "nonce" case replies with a different value.
            let nonce = uuid::Uuid::new_v4().to_string();
            let error = browser.exchange(&nonce, b"{}").await.unwrap_err();
            let failure = error.downcast_ref::<Failure>().unwrap();
            assert!(match case {
                "write" => matches!(failure, Failure::TransportWrite),
                "eof" => matches!(failure, Failure::TransportRead),
                _ => matches!(failure, Failure::ResponseInvalid),
            });
            assert!(!failure.message().contains("private-content"));
            assert!(browser.connection.lock().await.is_none());
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn separated_startup_requires_and_caches_a_real_exchange() {
        let temp = tempfile::tempdir().unwrap();
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let task = tokio::spawn(async move {
            let request = read_native(&mut peer).await.unwrap();
            let request: Value = serde_json::from_slice(&request).unwrap();
            let response = json!({"nonce": request["nonce"], "status": "ok"});
            write_native(&mut peer, &serde_json::to_vec(&response).unwrap())
                .await
                .unwrap();
        });
        let browser = Browser {
            connection: Arc::new(Mutex::new(Some(stream))),
            ready: Arc::new(Notify::new()),
            context_browser: true,
            startup: Arc::new(Startup::new()),
            startup_verified: Arc::new(AtomicBool::new(false)),
            connection_generation: Arc::new(AtomicU64::new(0)),
            child: Mutex::new(None),
            accept: tokio::spawn(std::future::pending()),
            _updates: PackageServer::acquire(0).await.unwrap(),
            socket: temp.path().join("unused.sock"),
            _lock: std::fs::File::create(temp.path().join("lock")).unwrap(),
        };
        assert!(browser.wait_startup(Duration::from_secs(1)).await);
        task.await.unwrap();
        // A successful probe is cached; a later action does not repeat the
        // startup handshake or require another native peer.
        assert!(browser.wait_startup(Duration::from_millis(1)).await);
    }

    async fn context_fixture(temp: &Path, stream: Option<UnixStream>, startup: Startup) -> Browser {
        Browser {
            connection: Arc::new(Mutex::new(stream)),
            ready: Arc::new(Notify::new()),
            context_browser: true,
            startup: Arc::new(startup),
            startup_verified: Arc::new(AtomicBool::new(false)),
            connection_generation: Arc::new(AtomicU64::new(0)),
            child: Mutex::new(None),
            accept: tokio::spawn(std::future::pending()),
            _updates: PackageServer::acquire(0).await.unwrap(),
            socket: temp.join("unused.sock"),
            _lock: std::fs::File::create(temp.join("lock")).unwrap(),
        }
    }

    fn drop_first_startup_probe(
        browser: &Browser,
        mut peer: UnixStream,
        together: Arc<tokio::sync::Barrier>,
    ) -> tokio::task::JoinHandle<()> {
        let connection = browser.connection.clone();
        let generation = browser.connection_generation.clone();
        let ready = browser.ready.clone();
        tokio::spawn(async move {
            let first: Value =
                serde_json::from_slice(&read_native(&mut peer).await.unwrap()).unwrap();
            assert_eq!(first["timeout_ms"], 100);
            together.wait().await;
            // Silently lose the first message after hello. The supervisor must
            // close this pipe, otherwise a native port can stay wedged forever.
            let mut byte = [0];
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(3), peer.read(&mut byte))
                    .await
                    .expect("lost startup probe retained its native pipe")
                    .unwrap(),
                0
            );
            // Model the extension's initial 500 ms reconnect backoff and hello.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let (stream, mut replacement) = UnixStream::pair().unwrap();
            generation.fetch_add(1, Ordering::AcqRel);
            *connection.lock().await = Some(stream);
            ready.notify_waiters();
            let second: Value =
                serde_json::from_slice(&read_native(&mut replacement).await.unwrap()).unwrap();
            assert_ne!(first["nonce"], second["nonce"]);
            write_native(
                &mut replacement,
                &serde_json::to_vec(&json!({"nonce": second["nonce"], "status":"ok"})).unwrap(),
            )
            .await
            .unwrap();
        })
    }

    #[tokio::test]
    async fn context_cold_start_reconnects_after_a_lost_first_probe() {
        let temp = tempfile::tempdir().unwrap();
        let (stream, peer) = UnixStream::pair().unwrap();
        let browser = context_fixture(temp.path(), Some(stream), Startup::new()).await;
        let task = drop_first_startup_probe(&browser, peer, Arc::new(tokio::sync::Barrier::new(1)));
        assert!(
            tokio::time::timeout(
                Duration::from_secs(3),
                browser.wait_startup(Duration::from_millis(10))
            )
            .await
            .expect("lost probe must recover in about two seconds")
        );
        assert!(browser.connection.lock().await.is_some());
        assert_eq!(browser.connection_generation.load(Ordering::Acquire), 1);
        assert!(browser.startup.completed.load(Ordering::Acquire));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn two_context_browsers_recover_lost_first_probes_concurrently() {
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let (first_stream, first_peer) = UnixStream::pair().unwrap();
        let (second_stream, second_peer) = UnixStream::pair().unwrap();
        let first = context_fixture(first_dir.path(), Some(first_stream), Startup::new()).await;
        let second = context_fixture(second_dir.path(), Some(second_stream), Startup::new()).await;
        let together = Arc::new(tokio::sync::Barrier::new(2));
        let first_host = drop_first_startup_probe(&first, first_peer, together.clone());
        let second_host = drop_first_startup_probe(&second, second_peer, together);
        let (first_ready, second_ready) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                first.wait_startup(Duration::from_millis(10)),
                second.wait_startup(Duration::from_millis(10))
            )
        })
        .await
        .expect("independent context handshakes must not serialize or wedge");
        assert!(first_ready && second_ready);
        assert!(first.connection.lock().await.is_some());
        assert!(second.connection.lock().await.is_some());
        first_host.await.unwrap();
        second_host.await.unwrap();
    }

    #[tokio::test]
    async fn context_cold_budget_is_spawn_based_and_repair_gets_its_own_budget() {
        let temp = tempfile::tempdir().unwrap();
        let mut expired = Startup::new();
        expired.spawned -= CONTEXT_STARTUP_BUDGET;
        let browser = context_fixture(temp.path(), None, expired).await;
        // Neither repeated calls nor a longer reconnect grace renew cold time.
        for _ in 0..2 {
            assert!(
                !tokio::time::timeout(
                    Duration::from_millis(100),
                    browser.wait_startup(Duration::from_secs(60))
                )
                .await
                .unwrap()
            );
        }
        let repaired = context_fixture(temp.path(), None, Startup::new()).await;
        let ready = repaired.ready.clone();
        let connection = repaired.connection.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let (stream, mut peer) = UnixStream::pair().unwrap();
            *connection.lock().await = Some(stream);
            ready.notify_waiters();
            let request: Value =
                serde_json::from_slice(&read_native(&mut peer).await.unwrap()).unwrap();
            write_native(
                &mut peer,
                &serde_json::to_vec(&json!({"nonce": request["nonce"], "status":"ok"})).unwrap(),
            )
            .await
            .unwrap();
        });
        assert!(repaired.wait_startup(Duration::from_millis(1)).await);
        task.await.unwrap();
        // Once proven, a disconnect uses the caller's short reconnect budget.
        *repaired.connection.lock().await = None;
        assert!(
            !tokio::time::timeout(
                Duration::from_millis(200),
                repaired.wait_startup(Duration::from_millis(20))
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn exchange_does_not_block_a_replacement_native_connection() {
        let temp = tempfile::tempdir().unwrap();
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let browser = Arc::new(Browser {
            connection: Arc::new(Mutex::new(Some(stream))),
            ready: Arc::new(Notify::new()),
            context_browser: false,
            startup: Arc::new(Startup::new()),
            startup_verified: Arc::new(AtomicBool::new(false)),
            connection_generation: Arc::new(AtomicU64::new(0)),
            child: Mutex::new(None),
            accept: tokio::spawn(std::future::pending()),
            _updates: PackageServer::acquire(0).await.unwrap(),
            socket: temp.path().join("unused.sock"),
            _lock: std::fs::File::create(temp.path().join("lock")).unwrap(),
        });
        let nonce = uuid::Uuid::new_v4().to_string();
        let response_nonce = nonce.clone();
        let exchange = {
            let browser = browser.clone();
            tokio::spawn(async move { browser.exchange(&nonce, b"{}").await })
        };
        let _request = read_native(&mut peer).await.unwrap();
        // A reconnect handler must be able to install a fresh stream while a
        // stale response is still pending.
        let replacement =
            tokio::time::timeout(Duration::from_millis(100), browser.connection.lock())
                .await
                .expect("exchange held the connection mutex across I/O");
        assert!(replacement.is_none());
        drop(replacement);
        write_native(
            &mut peer,
            &serde_json::to_vec(&json!({"nonce": response_nonce, "status": "ok"})).unwrap(),
        )
        .await
        .unwrap();
        assert!(exchange.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn package_server_survives_legacy_browser_release() {
        let first = PackageServer::acquire(0).await.unwrap();
        let port = PACKAGE_SERVERS
            .lock()
            .await
            .iter()
            .find_map(|(port, server)| {
                server
                    .upgrade()
                    .filter(|server| Arc::ptr_eq(server, &first))
                    .map(|_| *port)
            })
            .unwrap();
        let context = PackageServer::acquire(port).await.unwrap();
        assert!(Arc::ptr_eq(&first, &context));
        drop(first);
        let response = reqwest::get(format!("http://127.0.0.1:{port}/filler.crx"))
            .await
            .unwrap();
        assert_eq!(response.bytes().await.unwrap().as_ref(), PACKAGE);
        assert!(Arc::ptr_eq(
            &PackageServer::acquire(port).await.unwrap(),
            &context
        ));
    }
    #[test]
    fn missing_package_and_forced_refresh_clear_only_managed_registration() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        } // real non-root helper covered in container
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("Default");
        std::fs::create_dir(&profile).unwrap();
        let id = pin()["extension_id"].as_str().unwrap().to_owned();
        for force in [false, true] {
            let prefs = json!({
                "extensions":{"settings":{&id:{"location":7},"unrelated":{"keep":true}}},
                "protection":{"macs":{"extensions":{"settings":{&id:"old-mac"}}}},
                "other":{"keep":"website preferences"},
            });
            for file in ["Preferences", "Secure Preferences"] {
                std::fs::write(profile.join(file), serde_json::to_vec(&prefs).unwrap()).unwrap();
            }
            let installed = profile.join("Extensions").join(&id).join("1.0.3_0");
            if force {
                std::fs::create_dir_all(&installed).unwrap();
                for (name, bytes) in EXTENSION_FILES {
                    std::fs::write(installed.join(name), bytes).unwrap();
                }
            }
            refresh_extension(root.path(), force).unwrap();
            for file in ["Preferences", "Secure Preferences"] {
                let repaired: Value =
                    serde_json::from_slice(&std::fs::read(profile.join(file)).unwrap()).unwrap();
                assert!(repaired["extensions"]["settings"].get(&id).is_none());
                assert!(
                    repaired["protection"]["macs"]["extensions"]["settings"]
                        .get(&id)
                        .is_none()
                );
                assert_eq!(
                    repaired["extensions"]["settings"]["unrelated"],
                    prefs["extensions"]["settings"]["unrelated"]
                );
                assert_eq!(repaired["other"], prefs["other"]);
            }
            assert!(!installed.exists());
        }
    }

    #[test]
    fn refresh_extension_detects_stale_action_or_background_scripts() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("Default");
        std::fs::create_dir(&profile).unwrap();
        let id = pin()["extension_id"].as_str().unwrap().to_owned();
        let prefs = json!({
            "extensions":{"settings":{&id:{"location":7},"unrelated":{"keep":true}}},
            "protection":{"macs":{"extensions":{"settings":{&id:"old-mac"}}}},
            "other":{"keep":"website preferences"},
        });
        for file in ["Preferences", "Secure Preferences"] {
            std::fs::write(profile.join(file), serde_json::to_vec(&prefs).unwrap()).unwrap();
        }
        let installed = profile.join("Extensions").join(&id).join("1.0.3_0");
        std::fs::create_dir_all(&installed).unwrap();
        for (name, bytes) in EXTENSION_FILES {
            std::fs::write(installed.join(name), bytes).unwrap();
        }
        // Matching files stay intact when refresh is not forced.
        refresh_extension(root.path(), false).unwrap();
        assert!(installed.exists());
        // A stale browser-actions.js triggers automatic refresh even when force is false.
        std::fs::write(installed.join("browser-actions.js"), b"// stale").unwrap();
        refresh_extension(root.path(), false).unwrap();
        assert!(!installed.exists());
        for file in ["Preferences", "Secure Preferences"] {
            let repaired: Value =
                serde_json::from_slice(&std::fs::read(profile.join(file)).unwrap()).unwrap();
            assert!(repaired["extensions"]["settings"].get(&id).is_none());
            assert_eq!(repaired["other"], prefs["other"]);
        }
    }

    #[test]
    fn runtime_directories_reject_symlinked_profiles_and_shared_parents() {
        let root = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        std::os::unix::fs::symlink(target.path(), &profile).unwrap();
        assert!(
            runtime_directory(
                &profile,
                unsafe { libc::geteuid() },
                unsafe { libc::getegid() },
                0o700
            )
            .is_err()
        );
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(protected_runtime_parent(root.path()).is_err());
    }
    #[test]
    fn linux_and_macos_policy_pin_extension_and_close_debugging() {
        let url = "http://127.0.0.1:47821/update.xml";
        let value = policy(url);
        assert_eq!(value["DeveloperToolsAvailability"], 2);
        assert_eq!(value["RemoteDebuggingAllowed"], false);
        assert_eq!(value["URLBlocklist"], json!(["javascript:*", "file://*"]));
        let id = pin()["extension_id"].as_str().unwrap().to_owned();
        assert_eq!(
            value["ExtensionSettings"][&id]["installation_mode"],
            "force_installed"
        );
        assert_eq!(value["PasswordManagerEnabled"], false);
        let plist = macos_policy(url).unwrap();
        let decoded: plist::Value = plist::from_bytes(&plist).unwrap();
        let dictionary = decoded.as_dictionary().unwrap();
        assert_eq!(
            dictionary["DeveloperToolsAvailability"].as_signed_integer(),
            Some(2)
        );
        assert_eq!(hex::encode(Sha256::digest(PACKAGE)), pin()["sha256"]);
    }
    #[test]
    fn installer_refuses_writable_and_symlinked_policy_directories() {
        let root = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(target.path(), root.path().join("opt")).unwrap();
        assert!(owned_directory(root.path(), Path::new("opt/nyxid")).is_err());
        std::fs::remove_file(root.path().join("opt")).unwrap();
        std::fs::create_dir(root.path().join("opt")).unwrap();
        std::fs::set_permissions(
            root.path().join("opt"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(owned_directory(root.path(), Path::new("opt/nyxid")).is_err());
    }
    #[test]
    fn installed_policy_package_and_host_are_not_writable_by_agent() {
        use super::super::browser_layout::Layout;
        for layout in [
            Layout::DebianChromium,
            Layout::SnapChromium,
            Layout::GoogleChrome,
        ] {
            let root = tempfile::tempdir().unwrap();
            let executable = root.path().join("test-cli");
            std::fs::write(&executable, b"test executable").unwrap();
            install(
                root.path(),
                &executable,
                "http://127.0.0.1:47821/update.xml",
                false,
                layout,
            )
            .unwrap();
            for file in [
                "opt/nyxid/machine-browser/filler.crx".to_owned(),
                "opt/nyxid/machine-browser/native-host".to_owned(),
                "opt/nyxid/machine-browser/nyxid-native-host".to_owned(),
                format!("{}/nyxid.json", layout.policies()),
                format!("{}/dev.nyxid.machine_filler.json", layout.native_hosts()),
            ] {
                assert_eq!(
                    std::fs::metadata(root.path().join(file))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o022,
                    0
                );
            }
            let policy: Value = serde_json::from_slice(
                &std::fs::read(root.path().join(layout.policies()).join("nyxid.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(policy["RemoteDebuggingAllowed"], false);
            assert_eq!(policy["NativeMessagingUserLevelHosts"], false);
        }
    }

    fn seed_singleton_locks(profile: &Path, lock_target: &str) {
        for name in ["SingletonLock", "SingletonCookie", "SingletonSocket"] {
            let _ = std::fs::remove_file(profile.join(name));
        }
        std::os::unix::fs::symlink(lock_target, profile.join("SingletonLock")).unwrap();
        std::os::unix::fs::symlink("5990300499344696187", profile.join("SingletonCookie")).unwrap();
        std::os::unix::fs::symlink(
            "/tmp/org.chromium.Chromium.stale/SingletonSocket",
            profile.join("SingletonSocket"),
        )
        .unwrap();
    }

    fn spawn_and_reap_dead_pid() -> u32 {
        let mut child = std::process::Command::new("/usr/bin/true")
            .spawn()
            .or_else(|_| std::process::Command::new("/bin/true").spawn())
            .unwrap();
        let pid = child.id();
        let _ = child.wait().unwrap();
        pid
    }

    #[test]
    fn singleton_lock_same_host_live_pid_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("browser-profile");
        std::fs::create_dir(&profile).unwrap();
        let host = current_hostname().unwrap();
        let live_target = format!("{host}-{}", std::process::id());
        seed_singleton_locks(&profile, &live_target);
        std::fs::write(profile.join("Preferences"), br#"{"kept":true}"#).unwrap();

        remove_stale_singleton_locks(&profile).unwrap();

        for name in ["SingletonLock", "SingletonCookie", "SingletonSocket"] {
            assert!(
                std::fs::symlink_metadata(profile.join(name)).is_ok(),
                "{name} must be kept for same-host live pid"
            );
        }
        assert_eq!(
            std::fs::read_link(profile.join("SingletonLock")).unwrap(),
            PathBuf::from(&live_target)
        );
    }

    #[test]
    fn singleton_lock_same_host_dead_pid_is_kept_for_chromium() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("browser-profile");
        std::fs::create_dir(&profile).unwrap();
        let host = current_hostname().unwrap();
        let dead_pid = spawn_and_reap_dead_pid();
        let dead_target = format!("{host}-{dead_pid}");
        seed_singleton_locks(&profile, &dead_target);

        remove_stale_singleton_locks(&profile).unwrap();

        for name in ["SingletonLock", "SingletonCookie", "SingletonSocket"] {
            assert!(
                std::fs::symlink_metadata(profile.join(name)).is_ok(),
                "{name} must be kept for same-host dead pid so Chromium reclaims it"
            );
        }
        assert_eq!(
            std::fs::read_link(profile.join("SingletonLock")).unwrap(),
            PathBuf::from(&dead_target)
        );
    }

    #[test]
    fn singleton_lock_other_host_and_malformed_targets_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("browser-profile");
        std::fs::create_dir(&profile).unwrap();
        std::fs::write(profile.join("Preferences"), br#"{"kept":true}"#).unwrap();

        // 1. Another host (including hyphenated hostname) is removed.
        seed_singleton_locks(&profile, "other-container-host-148");
        remove_stale_singleton_locks(&profile).unwrap();
        for name in ["SingletonLock", "SingletonCookie", "SingletonSocket"] {
            assert!(
                std::fs::symlink_metadata(profile.join(name)).is_err(),
                "{name} should be removed for foreign host"
            );
        }

        // 2. Malformed symlink targets are removed.
        for malformed in [
            "no-pid-here",
            "missingdash",
            "-12345",
            "host-0",
            "host-0123",
            "host-+123",
            "host-99999999999",
            "/tmp/path-123",
        ] {
            seed_singleton_locks(&profile, malformed);
            remove_stale_singleton_locks(&profile).unwrap();
            for name in ["SingletonLock", "SingletonCookie", "SingletonSocket"] {
                assert!(
                    std::fs::symlink_metadata(profile.join(name)).is_err(),
                    "{name} should be removed for malformed target {malformed:?}"
                );
            }
        }

        // 3. Non-symlink regular file at SingletonLock is treated as malformed and removed.
        std::fs::write(profile.join("SingletonLock"), b"not-a-symlink").unwrap();
        std::os::unix::fs::symlink("5990300499344696187", profile.join("SingletonCookie")).unwrap();
        remove_stale_singleton_locks(&profile).unwrap();
        assert!(std::fs::symlink_metadata(profile.join("SingletonLock")).is_err());
        assert!(std::fs::symlink_metadata(profile.join("SingletonCookie")).is_err());

        // 4. Hyphenated current hostname is matched accurately on the last hyphen.
        seed_singleton_locks(&profile, "worker-node-01-4242");
        remove_stale_singleton_locks_for_host(&profile, "worker-node-01").unwrap();
        assert!(std::fs::symlink_metadata(profile.join("SingletonLock")).is_ok());
        remove_stale_singleton_locks_for_host(&profile, "worker-node-02").unwrap();
        assert!(std::fs::symlink_metadata(profile.join("SingletonLock")).is_err());

        // 5. Profile data is preserved and symlinked profile directory is refused.
        assert_eq!(
            std::fs::read(profile.join("Preferences")).unwrap(),
            br#"{"kept":true}"#
        );
        let symlinked = root.path().join("linked-profile");
        std::os::unix::fs::symlink(&profile, &symlinked).unwrap();
        assert!(remove_stale_singleton_locks(&symlinked).is_err());
    }

    #[tokio::test]
    async fn graceful_shutdown_signals_main_pid_only_and_waits_for_flush() {
        let root = tempfile::tempdir().unwrap();
        let ready = root.path().join("ready");
        let flushed = root.path().join("flushed");
        let helper_sig = root.path().join("helper-sig");
        let script = root.path().join("fake-browser.py");
        std::fs::write(
            &script,
            r#"import os, signal, subprocess, sys, time
ready, flushed, helper_sig = sys.argv[1:4]
helper = subprocess.Popen([
    sys.executable, "-c",
    "import pathlib, signal, sys, time\n"
    "def on_sig(s, _f): pathlib.Path(sys.argv[1]).write_text(f'helper-sig-{s}'); sys.exit(0)\n"
    "signal.signal(signal.SIGINT, on_sig)\n"
    "signal.signal(signal.SIGTERM, on_sig)\n"
    "time.sleep(30)\n",
    helper_sig,
])
def on_int(_s, _f):
    time.sleep(0.1)
    with open(flushed, "w") as f:
        f.write("flushed-sigint")
    helper.kill()
    helper.wait()
    sys.exit(0)
signal.signal(signal.SIGINT, on_int)
with open(ready, "w") as f:
    f.write("ready")
while True:
    time.sleep(0.1)
"#,
        )
        .unwrap();
        let mut command = Command::new("python3");
        Identity::resolve(None)
            .unwrap()
            .prepare(&mut command)
            .unwrap();
        command
            .arg(&script)
            .arg(&ready)
            .arg(&flushed)
            .arg(&helper_sig);
        let child = command.spawn().unwrap();
        let browser = Browser::from_child_for_test(root.path(), child).await;
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready.exists(), "fake browser did not start");

        browser.shutdown_gracefully(Duration::from_secs(3)).await;

        assert_eq!(std::fs::read_to_string(&flushed).unwrap(), "flushed-sigint");
        assert!(
            !helper_sig.exists(),
            "helper child must not receive SIGINT/SIGTERM directly when signaling main browser PID"
        );
        assert!(!browser.alive().await);
    }

    #[tokio::test]
    async fn graceful_shutdown_flushes_web_tabs_via_loopback_barrier_before_sigint() {
        let root = tempfile::tempdir().unwrap();
        let ready = root.path().join("ready");
        let events = root.path().join("events");
        let script = root.path().join("fake-browser-flush.py");
        std::fs::write(
            &script,
            r#"import signal, sys, time
ready, events = sys.argv[1:3]
def on_int(_s, _f):
    with open(events, "a") as f:
        f.write("sigint\n")
    sys.exit(0)
signal.signal(signal.SIGINT, on_int)
with open(ready, "w") as f:
    f.write("ready")
while True:
    time.sleep(0.05)
"#,
        )
        .unwrap();
        let mut command = Command::new("python3");
        Identity::resolve(None)
            .unwrap()
            .prepare(&mut command)
            .unwrap();
        command.arg(&script).arg(&ready).arg(&events);
        let child = command.spawn().unwrap();
        let (server_stream, mut ext_stream) = UnixStream::pair().unwrap();
        let browser =
            Browser::from_child_with_connection_for_test(root.path(), child, Some(server_stream))
                .await;
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready.exists());

        let events_ext = events.clone();
        let ext_task = tokio::spawn(async move {
            let mut seen_actions = Vec::new();
            let http = reqwest::Client::new();
            let reply = |nonce: &str, body: Value| -> Vec<u8> {
                let mut obj = body;
                obj["nonce"] = json!(nonce);
                serde_json::to_vec(&obj).unwrap()
            };

            // 1. tabs -> reports one open web tab.
            let raw = read_native(&mut ext_stream).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(req["action"], "tabs");
            seen_actions.push("tabs".to_owned());
            let resp = reply(
                req["nonce"].as_str().unwrap(),
                json!({"status": "ok", "snapshot": {"tabs": [{"id": "10", "url": "http://127.0.0.1:9999/storage", "active": true}]}}),
            );
            write_native(&mut ext_stream, &resp).await.unwrap();

            // 2. tabs_new -> loads /keepalive from FlushBarrier (no localStorage script).
            let raw = read_native(&mut ext_stream).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(req["action"], "tabs_new");
            let keep_url = req["url"].as_str().unwrap().to_owned();
            assert!(keep_url.ends_with("/keepalive"), "keep_url={keep_url}");
            let keep_body = http
                .get(&keep_url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(!keep_body.contains("localStorage"));
            seen_actions.push("tabs_new".to_owned());
            let resp = reply(
                req["nonce"].as_str().unwrap(),
                json!({"status": "ok", "snapshot": {"tab_id": "11", "text": "keepalive", "tabs": [
                    {"id": "11", "url": keep_url, "active": true},
                    {"id": "10", "url": "http://127.0.0.1:9999/storage", "active": false}
                ]}}),
            );
            write_native(&mut ext_stream, &resp).await.unwrap();

            // 3. tabs_close -> closes web tab 10 while keepalive tab 11 stays open.
            let raw = read_native(&mut ext_stream).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(req["action"], "tabs_close");
            assert_eq!(req["tab_id"], "10");
            seen_actions.push("tabs_close".to_owned());
            let resp = reply(
                req["nonce"].as_str().unwrap(),
                json!({"status": "ok", "snapshot": {"tab_id": "11", "text": "keepalive", "tabs": [
                    {"id": "11", "url": keep_url, "active": true}
                ]}}),
            );
            write_native(&mut ext_stream, &resp).await.unwrap();

            // 4. navigate -> loads /flush from FlushBarrier (triggers localStorage.getItem + sentinel).
            let raw = read_native(&mut ext_stream).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(req["action"], "navigate");
            assert_eq!(req["tab_id"], "11");
            let flush_url = req["url"].as_str().unwrap().to_owned();
            assert!(flush_url.ends_with("/flush"), "flush_url={flush_url}");
            let flush_body = http
                .get(&flush_url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(flush_body.contains("localStorage.getItem"));
            assert!(flush_body.contains(FLUSH_SENTINEL));
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&events_ext)
                .unwrap();
            writeln!(file, "barrier-flushed").unwrap();
            seen_actions.push("navigate".to_owned());
            let resp = reply(
                req["nonce"].as_str().unwrap(),
                json!({"status": "ok", "snapshot": {"tab_id": "11", "text": FLUSH_SENTINEL, "tabs": [
                    {"id": "11", "url": flush_url, "active": true}
                ]}}),
            );
            write_native(&mut ext_stream, &resp).await.unwrap();
            seen_actions
        });

        browser.shutdown_gracefully(Duration::from_secs(4)).await;
        let seen = ext_task.await.unwrap();
        assert_eq!(seen, vec!["tabs", "tabs_new", "tabs_close", "navigate"]);
        let lines: Vec<String> = std::fs::read_to_string(&events)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            lines,
            vec!["barrier-flushed", "sigint"],
            "flush barrier must complete before SIGINT is sent to Chromium"
        );
        assert!(!browser.alive().await);
    }

    #[tokio::test]
    async fn graceful_shutdown_skips_barrier_when_only_blank_tabs_and_still_signals_if_flush_stalls()
     {
        let root = tempfile::tempdir().unwrap();
        // 1. Blank-only browser skips tabs_new/tabs_close/navigate and sends SIGINT immediately.
        let ready = root.path().join("blank-ready");
        let exited = root.path().join("blank-exited");
        let mut command = Command::new("python3");
        Identity::resolve(None)
            .unwrap()
            .prepare(&mut command)
            .unwrap();
        command
            .args([
                "-c",
                "import signal, sys, time\n\
def on_int(_s, _f): open(sys.argv[2], 'w').write('ok'); sys.exit(0)\n\
signal.signal(signal.SIGINT, on_int)\n\
open(sys.argv[1], 'w').write('ready')\n\
while True: time.sleep(0.05)\n",
            ])
            .arg(&ready)
            .arg(&exited);
        let (server_stream, mut ext_stream) = UnixStream::pair().unwrap();
        let browser = Browser::from_child_with_connection_for_test(
            root.path(),
            command.spawn().unwrap(),
            Some(server_stream),
        )
        .await;
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let ext_task = tokio::spawn(async move {
            let raw = read_native(&mut ext_stream).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(req["action"], "tabs");
            let resp = serde_json::to_vec(&json!({
                "nonce": req["nonce"],
                "status": "ok",
                "snapshot": {"tabs": [{"id": "1", "url": "about:blank", "active": true}]}
            }))
            .unwrap();
            write_native(&mut ext_stream, &resp).await.unwrap();
        });
        browser.shutdown_gracefully(Duration::from_secs(3)).await;
        ext_task.await.unwrap();
        assert_eq!(std::fs::read_to_string(&exited).unwrap(), "ok");

        // 2. Stalled extension during flush still falls through to SIGINT within the reserved exit budget.
        let ready2 = root.path().join("stall-ready");
        let exited2 = root.path().join("stall-exited");
        let mut command2 = Command::new("python3");
        Identity::resolve(None)
            .unwrap()
            .prepare(&mut command2)
            .unwrap();
        command2
            .args([
                "-c",
                "import signal, sys, time\n\
def on_int(_s, _f): open(sys.argv[2], 'w').write('sigint-after-stall'); sys.exit(0)\n\
signal.signal(signal.SIGINT, on_int)\n\
open(sys.argv[1], 'w').write('ready')\n\
while True: time.sleep(0.05)\n",
            ])
            .arg(&ready2)
            .arg(&exited2);
        let (server_stream2, _stalled_ext) = UnixStream::pair().unwrap();
        let browser2 = Browser::from_child_with_connection_for_test(
            root.path(),
            command2.spawn().unwrap(),
            Some(server_stream2),
        )
        .await;
        for _ in 0..100 {
            if ready2.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started = tokio::time::Instant::now();
        browser2
            .shutdown_gracefully(Duration::from_millis(800))
            .await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            std::fs::read_to_string(&exited2).unwrap(),
            "sigint-after-stall"
        );

        // 3. Initial `tabs` returning `page_not_ready` with a populated `snapshot.tabs`
        // (e.g. an active tab still loading) still runs the flush barrier before SIGINT.
        let ready3 = root.path().join("loading-ready");
        let exited3 = root.path().join("loading-exited");
        let mut command3 = Command::new("python3");
        Identity::resolve(None)
            .unwrap()
            .prepare(&mut command3)
            .unwrap();
        command3
            .args([
                "-c",
                "import signal, sys, time\n\
def on_int(_s, _f): open(sys.argv[2], 'w').write('sigint-after-loading'); sys.exit(0)\n\
signal.signal(signal.SIGINT, on_int)\n\
open(sys.argv[1], 'w').write('ready')\n\
while True: time.sleep(0.05)\n",
            ])
            .arg(&ready3)
            .arg(&exited3);
        let (server_stream3, mut ext_stream3) = UnixStream::pair().unwrap();
        let browser3 = Browser::from_child_with_connection_for_test(
            root.path(),
            command3.spawn().unwrap(),
            Some(server_stream3),
        )
        .await;
        for _ in 0..100 {
            if ready3.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let ext_task3 = tokio::spawn(async move {
            let mut actions = Vec::new();
            let reply = |nonce: &str, body: Value| -> Vec<u8> {
                let mut obj = body;
                obj["nonce"] = json!(nonce);
                serde_json::to_vec(&obj).unwrap()
            };
            // tabs returns status=refused (page_not_ready) but includes snapshot.tabs.
            let raw = read_native(&mut ext_stream3).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            actions.push(req["action"].as_str().unwrap().to_owned());
            write_native(
                &mut ext_stream3,
                &reply(
                    req["nonce"].as_str().unwrap(),
                    json!({
                        "status": "refused",
                        "reason": "page_not_ready: retry snapshot after navigation",
                        "snapshot": {"tabs": [
                            {"id": "20", "url": "http://127.0.0.1:9999/loading", "active": true},
                            {"id": "21", "url": "http://127.0.0.1:9999/storage", "active": false}
                        ]}
                    }),
                ),
            )
            .await
            .unwrap();
            // tabs_new -> keepalive tab 22
            let raw = read_native(&mut ext_stream3).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            actions.push(req["action"].as_str().unwrap().to_owned());
            let keep_url = req["url"].as_str().unwrap().to_owned();
            write_native(
                &mut ext_stream3,
                &reply(
                    req["nonce"].as_str().unwrap(),
                    json!({
                        "status": "ok",
                        "snapshot": {"tab_id": "22", "tabs": [
                            {"id": "22", "url": keep_url, "active": true},
                            {"id": "21", "url": "http://127.0.0.1:9999/storage", "active": false}
                        ]}
                    }),
                ),
            )
            .await
            .unwrap();
            // tabs_close -> closes tab 21
            let raw = read_native(&mut ext_stream3).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            actions.push(req["action"].as_str().unwrap().to_owned());
            write_native(
                &mut ext_stream3,
                &reply(
                    req["nonce"].as_str().unwrap(),
                    json!({"status": "ok", "snapshot": {"tab_id": "22", "tabs": [{"id": "22", "url": keep_url, "active": true}]}}),
                ),
            )
            .await
            .unwrap();
            // navigate -> /flush
            let raw = read_native(&mut ext_stream3).await.unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            actions.push(req["action"].as_str().unwrap().to_owned());
            write_native(
                &mut ext_stream3,
                &reply(
                    req["nonce"].as_str().unwrap(),
                    json!({"status": "ok", "snapshot": {"tab_id": "22", "text": FLUSH_SENTINEL, "tabs": [{"id": "22", "url": req["url"], "active": true}]}}),
                ),
            )
            .await
            .unwrap();
            actions
        });
        browser3.shutdown_gracefully(Duration::from_secs(4)).await;
        assert_eq!(
            ext_task3.await.unwrap(),
            vec!["tabs", "tabs_new", "tabs_close", "navigate"]
        );
        assert_eq!(
            std::fs::read_to_string(&exited3).unwrap(),
            "sigint-after-loading"
        );
    }

    #[tokio::test]
    async fn graceful_shutdown_escalates_to_sigkill_after_timeout() {
        let root = tempfile::tempdir().unwrap();
        let ready = root.path().join("ready");
        let mut command = Command::new("/bin/sh");
        Identity::resolve(None)
            .unwrap()
            .prepare(&mut command)
            .unwrap();
        command
            .arg("-c")
            .arg("trap '' INT TERM; printf ready > \"$1\"; sleep 30")
            .arg("fake-hung-browser")
            .arg(&ready);
        let child = command.spawn().unwrap();
        let browser = Browser::from_child_for_test(root.path(), child).await;
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready.exists(), "fake hung browser did not start");

        let started = tokio::time::Instant::now();
        browser
            .shutdown_gracefully(Duration::from_millis(200))
            .await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!browser.alive().await);
    }

    #[test]
    fn refresh_extension_clears_previous_nyxid_extension_and_preserves_unrelated() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("Default");
        std::fs::create_dir(&profile).unwrap();
        let old_id = "a".repeat(32);
        let new_id = extension_pin().extension_id;
        assert_ne!(old_id, new_id);
        let old_manifest = json!({
            "manifest_version": 3,
            "name": "NyxID saved login filler",
            "version": "1.0.1"
        });
        let prefs = json!({
            "extensions": {
                "settings": {
                    &old_id: {"location": 7, "manifest": old_manifest},
                    "unrelated": {"location": 1, "manifest": {"name": "Other Extension"}}
                }
            },
            "protection": {
                "macs": {
                    "extensions": {
                        "settings": {
                            &old_id: "old-mac",
                            "unrelated": "keep-mac"
                        }
                    }
                }
            },
            "other": {"keep": "website preferences"}
        });
        for file in ["Preferences", "Secure Preferences"] {
            std::fs::write(profile.join(file), serde_json::to_vec(&prefs).unwrap()).unwrap();
        }
        let old_dir = profile.join("Extensions").join(&old_id).join("1.0.1_0");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(
            old_dir.join("manifest.json"),
            serde_json::to_vec(&old_manifest).unwrap(),
        )
        .unwrap();

        refresh_extension(root.path(), true).unwrap();

        assert!(
            !profile.join("Extensions").join(&old_id).exists(),
            "previous NyxID extension directory must be removed"
        );
        for file in ["Preferences", "Secure Preferences"] {
            let repaired: Value =
                serde_json::from_slice(&std::fs::read(profile.join(file)).unwrap()).unwrap();
            assert!(
                repaired["extensions"]["settings"].get(&old_id).is_none(),
                "old extension ID must be removed from {file}"
            );
            assert!(
                repaired["protection"]["macs"]["extensions"]["settings"]
                    .get(&old_id)
                    .is_none(),
                "old extension MAC must be removed from {file}"
            );
            assert_eq!(
                repaired["extensions"]["settings"]["unrelated"],
                prefs["extensions"]["settings"]["unrelated"]
            );
            assert_eq!(
                repaired["protection"]["macs"]["extensions"]["settings"]["unrelated"],
                "keep-mac"
            );
            assert_eq!(repaired["other"], prefs["other"]);
        }
    }

    #[test]
    fn inspect_policy_detects_linux_and_macos_extension_id_and_package_hash_mismatches() {
        use super::super::browser_layout::Layout;
        let current = extension_pin();
        let other_id = "a".repeat(32);
        let other_hash = "0".repeat(64);
        assert_ne!(other_id, current.extension_id);

        for (macos, layout) in [
            (false, Layout::DebianChromium),
            (false, Layout::SnapChromium),
            (false, Layout::GoogleChrome),
            (true, Layout::GoogleChrome),
        ] {
            let root = tempfile::tempdir().unwrap();
            let executable = root.path().join("test-cli");
            std::fs::write(&executable, b"test executable").unwrap();
            assert_eq!(
                inspect_policy_at(root.path(), macos, layout, &current),
                PolicyStatus::Missing
            );
            install(
                root.path(),
                &executable,
                "http://127.0.0.1:32248/update.xml",
                macos,
                layout,
            )
            .unwrap();
            assert_eq!(
                inspect_policy_at(root.path(), macos, layout, &current),
                PolicyStatus::Current
            );

            // Simulated newer binary with a different extension ID.
            let next_id_pin = ExtensionPin {
                version: "1.0.3".into(),
                extension_id: other_id.clone(),
                sha256: other_hash.clone(),
            };
            assert_eq!(
                inspect_policy_at(root.path(), macos, layout, &next_id_pin),
                PolicyStatus::ExtensionIdMismatch {
                    expected: other_id.clone(),
                    policy: Some(current.extension_id.clone()),
                    manifest: Some(current.extension_id.clone()),
                }
            );

            // Simulated newer binary with the same extension ID but updated CRX package hash.
            let next_hash_pin = ExtensionPin {
                version: "1.0.3".into(),
                extension_id: current.extension_id.clone(),
                sha256: other_hash.clone(),
            };
            assert_eq!(
                inspect_policy_at(root.path(), macos, layout, &next_hash_pin),
                PolicyStatus::PackageHashMismatch {
                    expected_sha256: other_hash.clone(),
                    installed_sha256: Some(current.sha256.clone()),
                }
            );

            // Only the native-host manifest names a stale extension ID.
            let manifest_path = if macos {
                root.path().join(
                    "Library/Google/Chrome/NativeMessagingHosts/dev.nyxid.machine_filler.json",
                )
            } else {
                root.path()
                    .join(layout.native_hosts())
                    .join("dev.nyxid.machine_filler.json")
            };
            std::fs::write(
                &manifest_path,
                serde_json::to_vec(&json!({
                    "name": NATIVE_HOST,
                    "path": "/opt/nyxid/machine-browser/native-host",
                    "type": "stdio",
                    "allowed_origins": [format!("chrome-extension://{other_id}/")]
                }))
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                inspect_policy_at(root.path(), macos, layout, &current),
                PolicyStatus::ExtensionIdMismatch {
                    expected: current.extension_id.clone(),
                    policy: Some(current.extension_id.clone()),
                    manifest: Some(other_id.clone()),
                }
            );
        }
    }

    #[test]
    fn recovery_setup_command_matches_install_mode_and_profile_without_leaking_paths() {
        use nyxid_machine::config::{Config, ManagedBrowserConfig};
        let home = tempfile::tempdir().unwrap();
        let default_dir = home.path().join(".nyxid-node");
        std::fs::create_dir_all(&default_dir).unwrap();
        let base_config = Config {
            shell: true,
            files: true,
            browser: Some(true),
            managed_browser: Some(ManagedBrowserConfig {
                binary: PathBuf::from("/usr/bin/chromium"),
                data_dir: default_dir.join("managed-desktop"),
                update_port: 32248,
                container: false,
            }),
            ..Default::default()
        };

        // Single-user default without native updater -> no outer sudo.
        let cmd = recovery_setup_command_for(&base_config, &default_dir, Some(home.path()), None);
        assert_eq!(cmd, "nyxid node setup --machine --browser");
        assert!(!cmd.starts_with("sudo "));

        // Single-user default with native updater active binary -> invokes active binary via ~.
        std::fs::create_dir_all(default_dir.join("machine-update")).unwrap();
        std::fs::write(default_dir.join("machine-update/active"), b"bin").unwrap();
        let cmd = recovery_setup_command_for(&base_config, &default_dir, Some(home.path()), None);
        assert_eq!(
            cmd,
            "~/.nyxid-node/machine-update/active node setup --machine --browser"
        );
        assert!(!cmd.contains(home.path().to_str().unwrap()));

        // Single-user named profile with --computer.
        let profile_dir = home.path().join(".nyxid-node/profiles/work");
        std::fs::create_dir_all(profile_dir.join("machine-update")).unwrap();
        std::fs::write(profile_dir.join("machine-update/active"), b"bin").unwrap();
        let computer_config = Config {
            computer: true,
            ..base_config.clone()
        };
        let cmd =
            recovery_setup_command_for(&computer_config, &profile_dir, Some(home.path()), None);
        assert_eq!(
            cmd,
            "~/.nyxid-node/profiles/work/machine-update/active node setup --machine --computer --browser --profile work"
        );

        // Separated Linux VM default and named profile -> outer sudo + --separate-users.
        let sep_config = Config {
            agent_user: Some("nyxagent-prod".into()),
            browser_user: Some("nyxbrowser-prod".into()),
            ..base_config.clone()
        };
        let cmd = recovery_setup_command_for(
            &sep_config,
            Path::new("/var/lib/nyxid-machine/default/node"),
            Some(home.path()),
            None,
        );
        assert_eq!(
            cmd,
            "sudo nyxid node setup --machine --browser --separate-users"
        );

        let cmd = recovery_setup_command_for(
            &sep_config,
            Path::new("/var/lib/nyxid-machine/prod/node"),
            Some(home.path()),
            None,
        );
        assert_eq!(
            cmd,
            "sudo nyxid node setup --machine --browser --separate-users --profile prod"
        );
    }
}
