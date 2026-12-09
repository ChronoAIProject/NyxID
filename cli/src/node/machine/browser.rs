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
/// the same version. Clear only this extension's registration and integrity MAC
/// in both preference stores, so force-install starts a fresh signed download.
/// Cookies, website storage and every unrelated preference remain untouched.
pub fn refresh_extension(profile: &Path, force: bool) -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        bail!("Extension cache refresh must run as the browser user");
    }
    let id = pin()["extension_id"]
        .as_str()
        .context("extension id")?
        .to_owned();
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
        if !force && present {
            continue;
        }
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
            let mut preferences: Value =
                serde_json::from_slice(&bytes).context("Invalid browser preferences")?;
            for pointer in [
                "/extensions/settings",
                "/protection/macs/extensions/settings",
            ] {
                if let Some(settings) = preferences
                    .pointer_mut(pointer)
                    .and_then(Value::as_object_mut)
                {
                    settings.remove(&id);
                }
            }
            let bytes = Zeroizing::new(serde_json::to_vec(&preferences)?);
            write_owned(&path, &bytes, 0o600)?;
        }
        match std::fs::remove_dir_all(&installed) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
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
        let force =
            repair || std::fs::read_to_string(&marker).ok().as_deref() != Some(&package_hash);
        // Always check for a missing installed directory, even with a current
        // package marker (including profiles damaged by the old refresh path).
        let mut refresh = Command::new(std::env::current_exe()?);
        identity.prepare(&mut refresh)?;
        refresh
            .args(["node", "machine-browser-refresh"])
            .arg(&profile);
        if force {
            refresh.arg("--force");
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
        Self {
            connection: Arc::new(Mutex::new(None)),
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

    /// Ask Chromium to flush its profile and exit cleanly on SIGTERM before
    /// escalating to SIGKILL on the browser process group.
    pub async fn shutdown_gracefully(&self, timeout: Duration) {
        let Some(mut child) = self.child.lock().await.take() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = child.id();
        // Signal only the browser main process so Chromium coordinates flushing
        // DOM storage with its StorageService/renderer children before exiting.
        if let Some(pid) = pid
            && pid > 1
        {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        if tokio::time::timeout(timeout, child.wait()).await.is_err() {
            tracing::warn!(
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
    let cookie = Zeroizing::new(hex::encode(rand::random::<[u8; 16]>()));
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
        let helper_term = root.path().join("helper-term");
        let script = root.path().join("fake-browser.py");
        std::fs::write(
            &script,
            r#"import os, signal, subprocess, sys, time
ready, flushed, helper_term = sys.argv[1:4]
helper = subprocess.Popen([
    sys.executable, "-c",
    "import pathlib, signal, sys, time\n"
    "def on_term(_s, _f): pathlib.Path(sys.argv[1]).write_text('helper-sigterm'); sys.exit(0)\n"
    "signal.signal(signal.SIGTERM, on_term)\n"
    "time.sleep(30)\n",
    helper_term,
])
def on_term(_s, _f):
    time.sleep(0.1)
    with open(flushed, "w") as f:
        f.write("flushed")
    helper.kill()
    helper.wait()
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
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
            .arg(&helper_term);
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

        assert_eq!(std::fs::read_to_string(&flushed).unwrap(), "flushed");
        assert!(
            !helper_term.exists(),
            "helper child must not receive SIGTERM directly when signaling main browser PID"
        );
        assert!(!browser.alive().await);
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
            .arg("trap '' TERM; printf ready > \"$1\"; sleep 30")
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
}
