use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::cli::UpdateArgs;
use crate::commands::repo::REPO_URL;
use crate::commands::update_attestation::read_json_bounded;

pub(crate) mod auto;

pub(crate) const GITHUB_API_URL: &str = "https://api.github.com";
pub(crate) const GITHUB_OWNER: &str = "ChronoAIProject";
pub(crate) const GITHUB_REPO: &str = "NyxID";
const RELEASE_WORKFLOW_PATH: &str = ".github/workflows/release.yml";
const DIST_PACKAGE_NAME: &str = "nyxid-cli";
const INSTALL_ROOT_ENV: &str = "NYXID_INSTALL_ROOT";
const ACTIVE_SYMLINK_ENV: &str = "NYXID_ACTIVE_SYMLINK";
const RETAINED_VERSION_COUNT: usize = 3;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const SOURCE_BUILD_MARKER: &str = ".local-source.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackageManager {
    Homebrew,
    Npm,
    Pnpm,
    Yarn,
    Cargo,
}

impl PackageManager {
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::Homebrew => "homebrew",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Cargo => "cargo",
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Homebrew => "Homebrew",
            Self::Cargo => "Cargo",
            _ => self.slug(),
        }
    }

    fn default_package(self) -> &'static str {
        match self {
            Self::Homebrew => "nyxid",
            _ => "nyxid-cli",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ManagedInstall {
    pub(crate) manager: PackageManager,
    pub(crate) binary_path: PathBuf,
    pub(crate) resolved_path: Option<PathBuf>,
    pub(crate) package_name: String,
    pub(crate) upgrade_command: String,
}

#[derive(Debug)]
pub(crate) struct ManagedInstallRefusal {
    pub(crate) managed: ManagedInstall,
    pub(crate) json: bool,
}

impl std::fmt::Display for ManagedInstallRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Refusing in-place self-update because nyxid is managed by {} ({}).\n\
             Upgrade with your package manager instead:\n  {}\n\
             To refresh installed AI skills only, run:\n  nyxid update --skills-only\n\
             To force a standalone self-update anyway, re-run with:\n  nyxid update --force",
            self.managed.manager.display_name(),
            self.managed.binary_path.display(),
            self.managed.upgrade_command,
        )
    }
}

impl std::error::Error for ManagedInstallRefusal {}

impl ManagedInstallRefusal {
    pub(crate) fn json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "error": "managed_install",
            "status": "refused",
            "package_manager": self.managed.manager.slug(),
            "package_manager_display": self.managed.manager.display_name(),
            "package_name": self.managed.package_name,
            "binary_path": self.managed.binary_path,
            "resolved_path": self.managed.resolved_path,
            "upgrade_command": self.managed.upgrade_command,
            "skills_only_command": "nyxid update --skills-only",
            "force_command": "nyxid update --force",
            "message": self.to_string(),
        })
    }
}

enum InstallManagerOverride {
    Automatic,
    Unmanaged,
    Managed(PackageManager),
}

fn install_manager_override(
    env: &impl Fn(&str) -> Option<String>,
) -> Result<InstallManagerOverride> {
    if env("NYXID_CLI_UNMANAGED_INSTALL").is_some_and(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    }) {
        return Ok(InstallManagerOverride::Unmanaged);
    }
    let value = env("NYXID_INSTALL_MANAGER").unwrap_or_default();
    Ok(match value.trim().to_ascii_lowercase().as_str() {
        "" => InstallManagerOverride::Automatic,
        "none" | "unmanaged" | "standalone" => InstallManagerOverride::Unmanaged,
        "homebrew" | "brew" => InstallManagerOverride::Managed(PackageManager::Homebrew),
        "npm" => InstallManagerOverride::Managed(PackageManager::Npm),
        "pnpm" => InstallManagerOverride::Managed(PackageManager::Pnpm),
        "yarn" => InstallManagerOverride::Managed(PackageManager::Yarn),
        "cargo" => InstallManagerOverride::Managed(PackageManager::Cargo),
        _ => anyhow::bail!(
            "Unrecognized NYXID_INSTALL_MANAGER; use homebrew, brew, npm, pnpm, yarn, cargo, none, unmanaged, or standalone"
        ),
    })
}

fn install_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// Lexical paths deliberately do not use host-OS Path components: Windows
/// installations must classify identically in tests running on Unix, and vice versa.
struct InstallPath {
    segments: Vec<String>,
    windows: bool,
    absolute: bool,
}

impl InstallPath {
    fn new(path: &Path) -> Self {
        let text = path.to_string_lossy().replace('\\', "/");
        let text = if text
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("//?/UNC/"))
        {
            format!("//{}", &text[8..])
        } else {
            text.strip_prefix("//?/").unwrap_or(&text).to_owned()
        };
        let windows =
            path.to_string_lossy().contains('\\') || text.as_bytes().get(1) == Some(&b':');
        let absolute = text.starts_with('/') || text.as_bytes().get(1) == Some(&b':');
        let root_segments = if text.starts_with("//") {
            2
        } else if text.as_bytes().get(1) == Some(&b':') {
            1
        } else {
            0
        };
        let mut segments = Vec::new();
        for segment in text.split('/').filter(|s| !s.is_empty() && *s != ".") {
            if segment == ".." {
                if segments.len() > root_segments && segments.last().is_some_and(|s| s != "..") {
                    segments.pop();
                } else if !absolute {
                    segments.push(segment.to_owned());
                }
            } else {
                segments.push(segment.to_owned());
            }
        }
        Self {
            segments,
            windows,
            absolute,
        }
    }

    fn eq(&self, left: &str, right: &str) -> bool {
        if self.windows {
            left.eq_ignore_ascii_case(right)
        } else {
            left == right
        }
    }

    fn starts_with(&self, prefix: &Self) -> bool {
        self.absolute == prefix.absolute
            && !prefix.segments.is_empty()
            && self.segments.len() >= prefix.segments.len()
            && self
                .segments
                .iter()
                .zip(&prefix.segments)
                .all(|(a, b)| self.eq(a, b))
    }

    fn contains(&self, pattern: &[&str]) -> bool {
        self.segments
            .windows(pattern.len())
            .any(|window| window.iter().zip(pattern).all(|(a, b)| self.eq(a, b)))
    }

    fn contains_ignore_ascii_case(&self, pattern: &[&str]) -> bool {
        self.segments.windows(pattern.len()).any(|window| {
            window
                .iter()
                .zip(pattern)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        })
    }

    fn under_env(&self, env: &impl Fn(&str) -> Option<String>, name: &str) -> bool {
        env(name)
            .filter(|s| !s.trim().is_empty())
            .is_some_and(|root| self.starts_with(&Self::new(Path::new(&root))))
    }

    fn manager(&self, env: &impl Fn(&str) -> Option<String>) -> Option<PackageManager> {
        if self.contains(&[".pnpm"])
            || self.contains(&["pnpm", "global"])
            || self.contains(&["Library", "pnpm"])
            || self.contains(&[".local", "share", "pnpm"])
            || self.contains(&["AppData", "Local", "pnpm"])
            || self.under_env(env, "PNPM_HOME")
        {
            return Some(PackageManager::Pnpm);
        }
        if self.contains_ignore_ascii_case(&[".config", "yarn", "global"])
            || self.contains_ignore_ascii_case(&["Yarn", "Data", "global"])
            || self.contains_ignore_ascii_case(&[".yarn", "berry"])
        {
            return Some(PackageManager::Yarn);
        }
        // npm installed through Homebrew still owns its global packages.
        if self.contains(&["node_modules"]) || self.contains(&["AppData", "Roaming", "npm"]) {
            return Some(PackageManager::Npm);
        }
        if self.starts_with(&Self::new(Path::new("/opt/homebrew")))
            || self.starts_with(&Self::new(Path::new("/usr/local/Cellar")))
            || self.starts_with(&Self::new(Path::new("/usr/local/Homebrew")))
            || (self.starts_with(&Self::new(Path::new("/usr/local/opt")))
                && self
                    .segments
                    .get(3)
                    .is_some_and(|s| s.to_ascii_lowercase().starts_with("nyxid")))
            || self.contains(&[".linuxbrew"])
            || self
                .segments
                .windows(2)
                .any(|s| self.eq(&s[0], "Cellar") && s[1].to_ascii_lowercase().starts_with("nyxid"))
            || self.under_env(env, "HOMEBREW_CELLAR")
        {
            return Some(PackageManager::Homebrew);
        }
        let cargo_bin = env("CARGO_HOME")
            .filter(|s| !s.trim().is_empty())
            .map(|root| Self::new(Path::new(&format!("{root}/bin"))));
        if cargo_bin.is_some_and(|root| self.starts_with(&root))
            || self.segments.windows(3).last().is_some_and(|s| {
                self.eq(&s[0], ".cargo")
                    && self.eq(&s[1], "bin")
                    && (self.eq(&s[2], "nyxid") || self.eq(&s[2], "nyxid.exe"))
            })
        {
            return Some(PackageManager::Cargo);
        }
        None
    }

    fn package(
        &self,
        manager: PackageManager,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        if manager == PackageManager::Homebrew {
            let formula = self
                .segments
                .windows(2)
                .find(|s| self.eq(&s[0], "Cellar"))
                .map(|s| s[1].clone())
                .or_else(|| {
                    self.segments
                        .windows(2)
                        .enumerate()
                        .find(|(i, s)| *i > 0 && self.eq(&s[0], "opt"))
                        .map(|(_, s)| s[1].clone())
                });
            return formula.or_else(|| {
                let root = InstallPath::new(Path::new(&env("HOMEBREW_CELLAR")?));
                self.starts_with(&root)
                    .then(|| self.segments.get(root.segments.len()).cloned())
                    .flatten()
            });
        }
        // Skip pnpm's outer node_modules/.pnpm store wrapper; the first actual
        // package is the public package, not a nested optional platform package.
        self.segments
            .windows(2)
            .enumerate()
            .find(|(_, s)| self.eq(&s[0], "node_modules") && !self.eq(&s[1], ".pnpm"))
            .and_then(|(i, s)| {
                if s[1].starts_with('@') {
                    Some(format!("{}/{}", s[1], self.segments.get(i + 2)?))
                } else {
                    Some(s[1].clone())
                }
            })
    }
}

fn safe_package(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && !value.contains("..")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._@/-".contains(&c))
        && value.split('/').all(|segment| !segment.is_empty())
}

/// Pure classifier: all environment and symlink resolution is supplied by the
/// caller. No filesystem probes, network requests, or process-global mutations.
fn classify_managed_install(
    current_exe: &Path,
    resolved_exe: Option<&Path>,
    versions_root: &Path,
    env: &impl Fn(&str) -> Option<String>,
) -> Option<ManagedInstall> {
    let override_manager = match install_manager_override(env).ok()? {
        InstallManagerOverride::Unmanaged => return None,
        InstallManagerOverride::Managed(manager) => Some(manager),
        InstallManagerOverride::Automatic => None,
    };
    let paths = resolved_exe
        .into_iter()
        .chain(std::iter::once(current_exe))
        .map(InstallPath::new)
        .collect::<Vec<_>>();
    if override_manager.is_none()
        && paths.iter().any(|path| {
            path.segments
                .last()
                .is_some_and(|s| path.eq(s, ".update-controller"))
                || path.starts_with(&InstallPath::new(versions_root))
        })
    {
        return None;
    }
    let manager = override_manager.or_else(|| paths.iter().find_map(|p| p.manager(env)))?;
    let package_name = env("NYXID_INSTALL_PACKAGE")
        .or_else(|| paths.iter().find_map(|p| p.package(manager, env)))
        .filter(|package| safe_package(package))
        .unwrap_or_else(|| manager.default_package().to_owned());
    let upgrade_command = match manager {
        PackageManager::Homebrew => format!("brew upgrade {package_name}"),
        PackageManager::Npm => format!("npm update -g {package_name}"),
        PackageManager::Pnpm => format!("pnpm update -g {package_name}"),
        PackageManager::Yarn => format!("yarn global upgrade {package_name}"),
        PackageManager::Cargo => {
            format!("cargo install --git {REPO_URL} nyxid-cli --locked --force")
        }
    };
    Some(ManagedInstall {
        manager,
        binary_path: current_exe.to_path_buf(),
        resolved_path: resolved_exe.map(Path::to_path_buf),
        package_name,
        upgrade_command,
    })
}

/// Infallible for startup notices; mutating paths separately validate overrides.
pub(crate) fn detect_managed_install() -> Option<ManagedInstall> {
    let current = std::env::current_exe().ok()?;
    let resolved = fs::canonicalize(&current).ok();
    let root = install_versions_root().ok()?;
    let canonical_root = fs::canonicalize(&root).unwrap_or(root);
    classify_managed_install(&current, resolved.as_deref(), &canonical_root, &install_env)
}

pub async fn run(args: UpdateArgs) -> Result<()> {
    if let Some(command) = args.command.clone() {
        anyhow::ensure!(
            !args.skills_only
                && !args.check
                && !args.rollback
                && !args.list_versions
                && !args.from_source
                && !args.force
                && !args.json
                && matches!(args.output, crate::cli::OutputFormat::Table)
                && args.version.is_none(),
            "Automatic update policy cannot be combined with manual update flags"
        );
        let crate::cli::UpdateCommands::Auto { command } = command;
        return auto::run(command).await;
    }
    if args.list_versions {
        return list_versions(&args);
    }

    if args.check {
        return check_cli_update(&args).await;
    }
    if !args.skills_only {
        install_manager_override(&install_env)?;
        if !args.force
            && let Some(managed) = detect_managed_install()
        {
            return Err(ManagedInstallRefusal {
                managed,
                json: args.wants_json(),
            }
            .into());
        }
    }
    let _lock = auto::lock_update()?;
    if args.rollback {
        // Persist the hold before activation, so even a crash cannot undo a
        // deliberate rollback on the next scheduled run.
        let target = rollback_cli()?;
        eprintln!("Rolled back nyxid to {}.", target.display());
        return Ok(());
    }

    if args.skills_only {
        return update_skills(&args.base_url).await;
    }

    let replaced_binary = update_cli(&args).await?;

    // Hand off the skills phase to the freshly-installed binary so it always
    // runs against the latest fetch / install logic, even when the running
    // process was launched from an older binary that predates new skill paths.
    if let Some(new_bin) = find_new_binary(replaced_binary.as_deref()) {
        eprintln!("Handing off to {} for skill update...", new_bin.display());
        #[cfg(unix)]
        let retention = if replaced_binary.is_some() {
            cleanup_old_versions(
                &install_versions_root()?,
                Some(&new_bin),
                RETAINED_VERSION_COUNT,
            )
        } else {
            Ok(())
        };
        #[cfg(not(unix))]
        let retention: Result<()> = Ok(());
        let skills = exec_skills_update(&new_bin, &args.base_url).await;
        let mut failures = Vec::new();
        if replaced_binary.is_some()
            && !args.from_source
            && let Err(error) = auto::install_controller(&install_versions_root()?, &new_bin)
        {
            failures.push(format!(
                "updater controller refresh: {error}; retry a verified nyxid update"
            ));
        }
        if let Err(error) = retention {
            failures.push(format!("retention cleanup: {error}"));
        }
        if let Err(error) = skills {
            failures.push(format!("skills refresh: {error}"));
        }
        anyhow::ensure!(
            failures.is_empty(),
            "CLI activation at {} succeeded, but {}. Run `nyxid update --skills-only` to retry skills; inspect node daemon definitions before retrying retention with `nyxid update`.",
            new_bin.display(),
            failures.join("; ")
        );
        return Ok(());
    }

    eprintln!(
        "Warning: could not locate the freshly-installed nyxid binary; \
         continuing with the in-process skill update."
    );
    update_skills(&args.base_url).await?;

    eprintln!();
    eprintln!("All up to date.");
    Ok(())
}

async fn check_cli_update(args: &UpdateArgs) -> Result<()> {
    let client = github_client()?;
    let release = resolve_release(&client, args.version.as_deref()).await?;
    println!(
        "{}",
        format_update_check(args, release.as_ref(), detect_managed_install().as_ref())?
    );
    Ok(())
}

fn format_update_check(
    args: &UpdateArgs,
    release: Option<&GitHubRelease>,
    managed: Option<&ManagedInstall>,
) -> Result<String> {
    let installed = format!("v{}", env!("CARGO_PKG_VERSION"));
    let target = current_target();
    let asset_name = asset_name_for_target(target)?;
    let asset_available = release.is_some_and(|r| release_asset(r, &asset_name).is_some());
    let status = release.map_or("no NyxID GitHub releases were found yet", |r| {
        cli_update_status(&installed, &r.tag_name, asset_available)
    });
    if args.wants_json() {
        let tag = release.map(|r| r.tag_name.as_str());
        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "installed": installed,
            "latest": if args.version.is_none() { tag } else { None },
            "requested": if args.version.is_some() { tag } else { None },
            "target": target,
            "binary_asset": asset_name,
            "asset_available": asset_available,
            "status": status,
            "managed": managed.is_some(),
            "install_source": managed.map_or("standalone", |m| m.manager.slug()),
            "package_manager": managed.map(|m| m.manager.slug()),
            "upgrade_command": managed.map_or("nyxid update", |m| m.upgrade_command.as_str()),
        }))?);
    }

    let mut lines = vec![format!("Installed: {installed}")];
    if let Some(release) = release {
        let label = if args.version.is_some() {
            "Requested"
        } else {
            "Latest"
        };
        lines.push(format!("{label}: {}", release.tag_name));
        lines.push(format!("Target: {target}"));
        lines.push(format!(
            "Binary asset: {asset_name}{}",
            if asset_available { "" } else { " (not found)" }
        ));
    } else {
        lines.push("Latest: unavailable".into());
    }
    lines.push(format!("Status: {status}"));
    if let Some(managed) = managed {
        lines.push(format!(
            "Managed by: {} (upgrade with `{}`)",
            managed.manager.display_name(),
            managed.upgrade_command
        ));
    }
    Ok(lines.join("\n"))
}

fn cli_update_status(installed: &str, release_tag: &str, asset_available: bool) -> &'static str {
    if release_tag == installed && !asset_available {
        "up to date (no prebuilt asset for this target; source builds require explicit --from-source)"
    } else if release_tag == installed {
        "up to date"
    } else if asset_available {
        "update available"
    } else {
        "prebuilt binary unavailable; use explicit --from-source to build this release"
    }
}

async fn update_cli(args: &UpdateArgs) -> Result<Option<PathBuf>> {
    eprintln!("Updating NyxID CLI...");

    let client = github_client()?;
    let release = resolve_release(&client, args.version.as_deref())
        .await?
        .context("No NyxID release found; refusing to install default-branch source")?;
    if args.from_source {
        return update_cli_from_source(&client, &release.tag_name)
            .await
            .map(Some);
    }

    let target = current_target();
    let asset_name = asset_name_for_target(target)?;
    let asset = release_asset(&release, &asset_name).with_context(|| format!(
        "No prebuilt binary {asset_name} on {}; use explicit --from-source to build that release", release.tag_name))?;

    let tmp = tempfile::tempdir().context("Failed to create temporary update directory")?;
    let archive_path = tmp.path().join(&asset.name);

    eprintln!("Downloading {}...", asset.name);
    download_asset(&client, asset, &archive_path).await?;

    verify_release_attestation(&client, &archive_path, &release.tag_name)
        .await
        .context("Release attestation verification failed; refusing to install this binary")?;
    eprintln!("Release attestation verified.");

    let installed_path = install_release_binary(&archive_path, &release.tag_name)?;

    eprintln!("CLI updated to {}.", release.tag_name);
    Ok(Some(installed_path))
}

/// Unattended machine updates never fall back to source or skip verification.
pub(super) async fn download_machine_release(version: &str, root: &Path) -> Result<PathBuf> {
    nyxid_machine::update::version(version).map_err(anyhow::Error::msg)?;
    let client = github_client()?;
    let release = resolve_release(&client, Some(version))
        .await?
        .context("Release unavailable")?;
    anyhow::ensure!(
        release.tag_name == format!("v{version}"),
        "Unexpected release tag"
    );
    let name = asset_name_for_target(current_target())?;
    let asset = release_asset(&release, &name).context("No supported prebuilt release")?;
    let tmp = tempfile::tempdir()?;
    let archive = tmp.path().join(&name);
    download_asset(&client, asset, &archive).await?;
    verify_release_attestation(&client, &archive, &release.tag_name).await?;
    extract_binary_to_version_root(&archive, &release.tag_name, root)
}

pub(super) fn activate_machine_binary(active: &Path, binary: &Path) -> Result<()> {
    retarget_active_symlink(active, binary)
}

async fn update_cli_from_source(client: &reqwest::Client, tag: &str) -> Result<PathBuf> {
    let commit = resolve_source_commit(client, GITHUB_API_URL, tag).await?;
    let manifest: serde_json::Value = read_json_bounded(
        client
            .get(format!(
                "{GITHUB_API_URL}/repos/{GITHUB_OWNER}/{GITHUB_REPO}/contents/cli/Cargo.toml"
            ))
            .query(&[("ref", &commit)])
            .send()
            .await?
            .error_for_status()?,
        1024 * 1024,
    )
    .await?;
    use base64::Engine;
    anyhow::ensure!(
        manifest["encoding"] == "base64",
        "Unsupported source manifest encoding"
    );
    let content = manifest["content"]
        .as_str()
        .context("Source manifest is missing")?
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect::<String>();
    let bytes = base64::engine::general_purpose::STANDARD.decode(content)?;
    let expected = normalize_release_tag(tag)?;
    validate_source_manifest(&bytes, &expected)?;
    eprintln!("Building {expected} from immutable commit {commit}; this is a local source build.");
    let staging = tempfile::tempdir().context("Failed to create source build directory")?;

    let mut command = source_install_command("cargo", &commit, staging.path())?;

    if let Some(cc) = source_build_cc_override()? {
        eprintln!(
            "Using CC={cc} for Linux arm64 source build to avoid the aws-lc-sys GCC compiler guard."
        );
        command.env("CC", cc);
    }

    let output = command
        .output()
        .await
        .context("Failed to run cargo install. Is cargo available?")?;

    std::io::stdout()
        .write_all(&output.stdout)
        .context("Failed to write cargo stdout")?;
    std::io::stderr()
        .write_all(&output.stderr)
        .context("Failed to write cargo stderr")?;

    if !output.status.success() {
        if source_build_output_mentions_aws_lc_gcc_guard(&output.stdout, &output.stderr) {
            anyhow::bail!("{}", source_build_clang_help());
        }
        anyhow::bail!("cargo install failed with exit code {}", output.status);
    }

    let binary = staging.path().join("bin").join(archive_binary_name());
    let mut version_command = tokio::process::Command::new(&binary);
    version_command.arg("--version").kill_on_drop(true);
    let reported = tokio::time::timeout(Duration::from_secs(10), version_command.output())
        .await
        .context("Source binary version check timed out")??;
    validate_source_binary_version(&reported, &expected)?;
    #[cfg(unix)]
    {
        // Keep local source builds distinct from the attested release path and
        // never install them as the unattended updater's trusted controller.
        let root = install_versions_root()?;
        let target = publish_source_binary(&binary, &expected, &commit, &root)?;
        // Persist a hold before activation so an existing trusted scheduler
        // cannot silently replace this deliberate local source selection.
        auto::hold_for_source_build(&source_install_tag(&expected, &commit))?;
        let active = active_binary_path()?;
        retarget_active_symlink(&active, &target)?;
        retarget_secondary_symlinks(&root, &target, &active);
        Ok(target)
    }
    #[cfg(windows)]
    replace_current_binary(&binary)
}

fn validate_source_manifest(bytes: &[u8], expected: &str) -> Result<()> {
    let parsed: toml::Value = toml::from_str(std::str::from_utf8(bytes)?)?;
    anyhow::ensure!(
        parsed
            .get("package")
            .and_then(|p| p.get("version"))
            .and_then(toml::Value::as_str)
            == Some(&expected[1..]),
        "Requested release does not match source package version"
    );
    Ok(())
}

fn source_install_tag(tag: &str, commit: &str) -> String {
    let separator = if tag.contains('+') { '.' } else { '+' };
    format!("{tag}{separator}source.{commit}")
}

#[cfg(unix)]
fn publish_source_binary(binary: &Path, tag: &str, commit: &str, root: &Path) -> Result<PathBuf> {
    fs::create_dir_all(root)?;
    let staging = tempfile::Builder::new()
        .prefix(".source-staging-")
        .tempdir_in(root)?;
    let staged = staging.path().join(archive_binary_name());
    // Cargo's temporary root can be on a different filesystem. Copy into the
    // destination filesystem, sync, then atomically replace the directory entry.
    anyhow::ensure!(
        fs::symlink_metadata(binary)?.file_type().is_file(),
        "Source binary must be a regular file"
    );
    fs::copy(binary, &staged)?;
    fs::File::open(&staged)?.sync_all()?;
    let dir = root.join(source_install_tag(tag, commit));
    fs::create_dir_all(&dir)?;
    let mut marker = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(
        &mut marker,
        &serde_json::json!({"release": tag, "commit": commit, "attested": false}),
    )?;
    marker.as_file().sync_all()?;
    marker.persist(dir.join(SOURCE_BUILD_MARKER))?;
    let target = dir.join(archive_binary_name());
    fs::rename(staged, &target)?;
    fs::File::open(&dir)?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    Ok(target)
}

fn source_install_command(
    cargo: &str,
    commit: &str,
    root: &Path,
) -> Result<tokio::process::Command> {
    anyhow::ensure!(
        commit.len() == 40 && commit.bytes().all(|c| c.is_ascii_hexdigit()),
        "Source revision must be a full immutable commit"
    );
    let mut command = tokio::process::Command::new(cargo);
    command
        .args([
            "install", "--git", REPO_URL, "--rev", commit, "--locked", "--force", "--root",
        ])
        .arg(root)
        .arg("nyxid-cli");
    Ok(command)
}

fn validate_source_binary_version(output: &std::process::Output, tag: &str) -> Result<()> {
    anyhow::ensure!(
        output.status.success()
            && std::str::from_utf8(&output.stdout)?.trim() == format!("nyxid {}", &tag[1..]),
        "Compiled source binary version does not match requested release"
    );
    Ok(())
}

async fn resolve_source_commit(client: &reqwest::Client, api: &str, tag: &str) -> Result<String> {
    let tag = normalize_release_tag(tag)?;
    let base = format!("{api}/repos/{GITHUB_OWNER}/{GITHUB_REPO}");
    let response: serde_json::Value = read_json_bounded(
        client
            .get(format!("{base}/git/ref/tags/{tag}"))
            .send()
            .await?
            .error_for_status()?,
        64 * 1024,
    )
    .await?;
    let mut object = response["object"].clone();
    for _ in 0..8 {
        let sha = object["sha"]
            .as_str()
            .context("Source ref missing object SHA")?
            .to_owned();
        anyhow::ensure!(
            sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit()),
            "Source ref is not a full immutable object SHA"
        );
        match object["type"].as_str() {
            Some("commit") => return Ok(sha),
            Some("tag") => {
                let annotated: serde_json::Value = read_json_bounded(
                    client
                        .get(format!("{base}/git/tags/{sha}"))
                        .send()
                        .await?
                        .error_for_status()?,
                    64 * 1024,
                )
                .await?;
                object = annotated["object"].clone();
            }
            _ => anyhow::bail!("Source release ref does not resolve to a commit"),
        }
    }
    anyhow::bail!("Source release has too many nested annotated tags")
}

fn source_build_cc_override() -> Result<Option<&'static str>> {
    if !cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        return Ok(None);
    }

    if let Ok(cc) = std::env::var("CC")
        && !cc.trim().is_empty()
    {
        let cc = cc.trim();
        if compiler_is_affected_gcc(cc) {
            anyhow::bail!("{}", source_build_clang_help());
        }
        return Ok(None);
    }

    if command_exists("clang") {
        return Ok(Some("clang"));
    }

    for compiler in ["gcc", "cc"] {
        if command_exists(compiler) && compiler_is_affected_gcc(compiler) {
            anyhow::bail!("{}", source_build_clang_help());
        }
    }

    eprintln!(
        "Warning: clang was not found. If aws-lc-sys fails with the gcc#95189 memcmp compiler-bug guard, install clang and retry with CC=clang."
    );
    Ok(None)
}

fn command_exists(command: &str) -> bool {
    std::process::Command::new(command)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn compiler_is_affected_gcc(command: &str) -> bool {
    if compiler_is_clang(command) {
        return false;
    }

    compiler_major_version(command).is_some_and(|major| major == 9)
}

fn compiler_is_clang(command: &str) -> bool {
    command.contains("clang")
        || compiler_version_output(command, &["--version"])
            .is_some_and(|version| version.to_ascii_lowercase().contains("clang"))
}

fn compiler_major_version(command: &str) -> Option<u32> {
    let version = compiler_version_output(command, &["-dumpfullversion", "-dumpversion"])?;
    parse_compiler_major_version(&version)
}

fn compiler_version_output(command: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(command)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn parse_compiler_major_version(version: &str) -> Option<u32> {
    version
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())?
        .split('.')
        .next()?
        .parse()
        .ok()
}

fn source_build_output_mentions_aws_lc_gcc_guard(stdout: &[u8], stderr: &[u8]) -> bool {
    let mut output = String::with_capacity(stdout.len() + stderr.len() + 1);
    output.push_str(&String::from_utf8_lossy(stdout));
    output.push('\n');
    output.push_str(&String::from_utf8_lossy(stderr));
    let output = output.to_ascii_lowercase();

    output.contains("aws-lc-sys")
        && (output.contains("gcc#95189")
            || output.contains("memcmp")
            || output.contains("compiler-bug")
            || output.contains("compiler bug"))
}

fn source_build_clang_help() -> String {
    format!(
        "Linux arm64 source builds can fail while compiling aws-lc-sys with affected GCC 9.x versions (gcc#95189). Install clang and retry, or run `CC=clang cargo install --git {REPO_URL} nyxid-cli --force --locked`."
    )
}

async fn update_skills(base_url: &Option<String>) -> Result<()> {
    // When invoked via the exec hand-off from `update_cli`, the running binary
    // *is* the freshly-installed versioned binary -- which means we're
    // executing inside the install versions root. That's our cue to clean up
    // any legacy symlinks that older binaries (which lacked the in-process
    // cleanup) left dangling at previous versions. Downgrade-safe via tag
    // comparison, so a manual invocation against an older versioned binary
    // can't accidentally move PATH symlinks backwards.
    #[cfg(unix)]
    if let Ok(current_exe) = std::env::current_exe()
        && let Ok(versions_root) = install_versions_root()
        && let Ok(canonical_root) = versions_root.canonicalize()
        && let Ok(canonical_exe) = current_exe.canonicalize()
        && canonical_exe.starts_with(&canonical_root)
    {
        retarget_secondary_symlinks(&versions_root, &canonical_exe, Path::new(""));
    }

    // Reuse the ai-setup update logic (updates all installed tools)
    super::ai_setup::run(crate::cli::AiSetupCommands::Update {
        tool: None,
        base_url: base_url.clone(),
    })
    .await
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitHubRelease {
    pub(crate) tag_name: String,
    pub(crate) assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GitHubAsset {
    pub(crate) name: String,
    pub(crate) browser_download_url: String,
}

pub(crate) fn github_client() -> Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(&format!(
            "nyxid/{} ({GITHUB_OWNER}/{GITHUB_REPO})",
            env!("CARGO_PKG_VERSION")
        ))
        .context("Failed to build GitHub User-Agent header")?,
    );
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/vnd.github+json"),
    );
    headers.insert(
        "x-github-api-version",
        HeaderValue::from_static("2022-11-28"),
    );

    if let Some(token) = github_token() {
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}"))
                .context("Failed to build GitHub Authorization header")?,
        );
    }

    crate::tls::client_builder()?
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()
        .context("Failed to build GitHub HTTP client")
}

fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.trim().is_empty())
}

pub(crate) async fn resolve_release(
    client: &reqwest::Client,
    version: Option<&str>,
) -> Result<Option<GitHubRelease>> {
    resolve_release_from(client, GITHUB_API_URL, version).await
}

async fn resolve_release_from(
    client: &reqwest::Client,
    api: &str,
    version: Option<&str>,
) -> Result<Option<GitHubRelease>> {
    let url = if let Some(version) = version {
        let tag = normalize_release_tag(version)?;
        format!("{api}/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tags/{tag}")
    } else {
        format!("{api}/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest")
    };

    let response = client
        .get(&url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .with_context(|| format!("Failed to query GitHub release API: {url}"))?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        if version.is_some() {
            anyhow::bail!("Requested NyxID release was not found: {url}");
        }
        return Ok(None);
    }

    let response = response
        .error_for_status()
        .with_context(|| format!("GitHub release API returned an error for {url}"))?;

    let release = read_json_bounded::<GitHubRelease>(response, 1024 * 1024)
        .await
        .context("Failed to parse GitHub release response")?;
    normalize_release_tag(&release.tag_name)?;
    if let Some(requested) = version {
        anyhow::ensure!(
            release.tag_name == normalize_release_tag(requested)?,
            "Unexpected release tag"
        );
    }
    Ok(Some(release))
}

fn release_asset<'a>(release: &'a GitHubRelease, asset_name: &str) -> Option<&'a GitHubAsset> {
    release.assets.iter().find(|asset| asset.name == asset_name)
}

async fn download_asset(
    client: &reqwest::Client,
    asset: &GitHubAsset,
    destination: &Path,
) -> Result<()> {
    let mut response = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .with_context(|| format!("Failed to download {}", asset.name))?
        .error_for_status()
        .with_context(|| format!("GitHub returned an error while downloading {}", asset.name))?;

    let mut file = tokio::fs::File::create(destination)
        .await
        .with_context(|| format!("Failed to create {}", destination.display()))?;

    let mut bytes = 0_u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("Failed while reading {}", asset.name))?
    {
        bytes = bytes.saturating_add(chunk.len() as u64);
        anyhow::ensure!(
            bytes <= MAX_ARCHIVE_BYTES,
            "Release archive exceeds the supported size limit"
        );
        file.write_all(&chunk)
            .await
            .with_context(|| format!("Failed while writing {}", destination.display()))?;
    }

    file.flush()
        .await
        .with_context(|| format!("Failed to flush {}", destination.display()))?;
    Ok(())
}

async fn verify_release_attestation(
    client: &reqwest::Client,
    archive_path: &Path,
    tag: &str,
) -> Result<()> {
    eprintln!("Verifying GitHub artifact attestation...");

    let digest = sha256_file_hex(archive_path)
        .with_context(|| format!("Failed to hash {}", archive_path.display()))?;
    let expected_identity = expected_workflow_identity(tag);
    super::update_attestation::verify_release_attestation(
        client,
        GITHUB_OWNER,
        GITHUB_REPO,
        &digest,
        &expected_identity,
    )
    .await
    .context("Sigstore bundle verification failed")
}

fn install_release_binary(archive_path: &Path, tag: &str) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let extract_dir = tempfile::tempdir().context("Failed to create extraction directory")?;
        let new_bin = extract_binary(archive_path, extract_dir.path())?;
        return replace_current_binary(&new_bin);
    }

    #[cfg(unix)]
    {
        let versions_root = install_versions_root()?;
        let versioned_bin = extract_binary_to_version_root(archive_path, tag, &versions_root)?;
        let active_path = active_binary_path()?;
        retarget_active_symlink(&active_path, &versioned_bin)?;
        retarget_secondary_symlinks(&versions_root, &versioned_bin, &active_path);
        Ok(versioned_bin)
    }
}

#[cfg(unix)]
fn extract_binary_to_version_root(archive_path: &Path, tag: &str, root: &Path) -> Result<PathBuf> {
    let tag = normalize_release_tag(tag)?;
    fs::create_dir_all(root)?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(root)?;
    let extracted = extract_binary(archive_path, staging.path())?;
    anyhow::ensure!(
        fs::symlink_metadata(&extracted)?.file_type().is_file(),
        "Release binary must be a regular file"
    );
    let file = fs::File::open(&extracted)?;
    anyhow::ensure!(file.metadata()?.len() > 0, "Release binary is empty");
    file.sync_all()?;
    let version_dir = root.join(&tag);
    fs::create_dir_all(&version_dir)
        .with_context(|| format!("Failed to create {}", version_dir.display()))?;
    let destination = version_dir.join(archive_binary_name());
    // Rename replaces the directory entry, never truncates the running inode.
    fs::rename(extracted, &destination).context("Failed to publish staged release binary")?;
    fs::File::open(&version_dir)?.sync_all()?;
    Ok(destination)
}

fn extract_binary(archive_path: &Path, extract_dir: &Path) -> Result<PathBuf> {
    let bin_name = archive_binary_name();
    // cargo-dist nests the binary inside a directory named after the package
    // and target triple, e.g. `nyxid-cli-aarch64-apple-darwin/nyxid`.
    // self_update::Extract::extract_file matches the in-archive path
    // exactly, so we have to ask for the nested path.
    let archive_dir = archive_root_dir(current_target());
    let in_archive_path = format!("{archive_dir}/{bin_name}");
    #[cfg(windows)]
    self_update::Extract::from_source(archive_path)
        .extract_file(extract_dir, &in_archive_path)
        .with_context(|| {
            format!(
                "Failed to extract {in_archive_path} from {}",
                archive_path.display()
            )
        })?;

    #[cfg(unix)]
    {
        use std::io::Read;
        let decoder =
            flate2::read::GzDecoder::new(fs::File::open(archive_path)?).take(MAX_ARCHIVE_BYTES);
        let mut archive = tar::Archive::new(decoder);
        let mut found = false;
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.path()?.as_ref() != Path::new(&in_archive_path) {
                continue;
            }
            anyhow::ensure!(
                !found && entry.header().entry_type().is_file(),
                "Expected one regular release binary"
            );
            let expected_size = entry.header().size()?;
            anyhow::ensure!(
                expected_size > 0 && expected_size <= MAX_ARCHIVE_BYTES,
                "Unsupported release binary size"
            );
            found = true;
            let destination = extract_dir.join(&in_archive_path);
            fs::create_dir_all(
                destination
                    .parent()
                    .context("Invalid release binary path")?,
            )?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)?;
            anyhow::ensure!(
                std::io::copy(&mut entry, &mut output)? == expected_size,
                "Truncated release binary"
            );
            output.sync_all()?;
        }
        anyhow::ensure!(
            found,
            "Release archive does not contain the expected binary"
        );
    }

    let new_bin = extract_dir.join(&archive_dir).join(bin_name);
    if !new_bin.exists() {
        anyhow::bail!(
            "Release archive did not contain expected binary path {}",
            new_bin.display()
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&new_bin, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to set executable mode on {}", new_bin.display()))?;
    }

    Ok(new_bin)
}

fn archive_root_dir(target: &str) -> String {
    format!("{DIST_PACKAGE_NAME}-{target}")
}

#[cfg(windows)]
fn replace_current_binary(new_bin: &Path) -> Result<PathBuf> {
    let current_exe = std::env::current_exe().context("Failed to locate current nyxid binary")?;
    self_replace::self_replace(new_bin)
        .with_context(|| format!("Failed to replace {}", current_exe.display()))?;
    Ok(current_exe)
}

pub(crate) fn install_versions_root() -> Result<PathBuf> {
    if let Ok(executable) = std::env::current_exe()
        && executable
            .file_name()
            .is_some_and(|name| name == ".update-controller")
        && let Some(root) = executable.parent()
    {
        return Ok(root.to_path_buf());
    }
    if let Ok(root) = std::env::var(INSTALL_ROOT_ENV)
        && !root.trim().is_empty()
    {
        return Ok(std::path::absolute(root)?);
    }

    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            return Ok(local_app_data.join("nyxid").join("versions"));
        }
        anyhow::bail!("Could not determine LOCALAPPDATA for nyxid install root");
    }

    #[cfg(not(windows))]
    {
        if let Ok(data_home) = std::env::var("XDG_DATA_HOME")
            && !data_home.trim().is_empty()
        {
            return Ok(std::path::absolute(
                PathBuf::from(data_home).join("nyxid").join("versions"),
            )?);
        }

        let home = dirs::home_dir().context("Could not determine home directory")?;
        Ok(home
            .join(".local")
            .join("share")
            .join("nyxid")
            .join("versions"))
    }
}

pub(crate) fn active_binary_path() -> Result<PathBuf> {
    active_binary_path_with_current(std::env::current_exe().ok().as_deref())
}

fn active_binary_path_with_current(current_exe: Option<&Path>) -> Result<PathBuf> {
    if let Ok(path) = std::env::var(ACTIVE_SYMLINK_ENV)
        && !path.trim().is_empty()
    {
        return Ok(std::path::absolute(path)?);
    }
    if current_exe.is_some_and(|path| {
        path.file_name()
            .is_some_and(|name| name == ".update-controller")
    }) && let Some(binary) = auto::local_policy()?.active_binary
    {
        return Ok(binary);
    }

    if let Some(current_exe) = current_exe
        && current_exe.file_name().and_then(|name| name.to_str()) == Some(archive_binary_name())
        && let Some(parent) = current_exe.parent()
        && path_contains_dir(parent)
        && !parent_dir_is_under(current_exe, &install_versions_root()?)
    {
        return Ok(current_exe.to_path_buf());
    }

    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            return Ok(local_app_data.join("nyxid").join(archive_binary_name()));
        }
        anyhow::bail!("Could not determine LOCALAPPDATA for nyxid active binary path");
    }

    #[cfg(not(windows))]
    {
        let home = dirs::home_dir().context("Could not determine home directory")?;
        Ok(home.join(".local").join("bin").join(archive_binary_name()))
    }
}

pub(crate) fn path_contains_dir(dir: &Path) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|entry| paths_equivalent(&entry, dir))
}

/// True when `path` is *located* inside `parent` (looking at where the file lives,
/// not what it resolves to). A symlink at `~/.cargo/bin/nyxid` whose target is
/// inside the versions root is NOT "under" the versions root for our purposes —
/// it's the legacy PATH entry we want to keep retargeting.
fn parent_dir_is_under(path: &Path, parent: &Path) -> bool {
    let Some(path_parent) = path.parent() else {
        return false;
    };
    path_parent
        .canonicalize()
        .ok()
        .zip(parent.canonicalize().ok())
        .is_some_and(|(p, root)| p.starts_with(root))
}

fn paths_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }

    left.canonicalize()
        .ok()
        .zip(right.canonicalize().ok())
        .is_some_and(|(left, right)| left == right)
}

/// Walk `$PATH` and retarget every `nyxid` symlink that points into our
/// install versions root, except the primary one we just handled. This keeps
/// legacy install locations (e.g. `~/.cargo/bin/nyxid` left behind from an
/// initial `cargo install --path cli`) in sync with the active version
/// instead of letting them rot at whichever release the legacy entry first
/// pointed to.
///
/// Failures on individual entries are logged and skipped — a permission-denied
/// PATH dir should never abort the update.
#[cfg(unix)]
fn retarget_secondary_symlinks(versions_root: &Path, versioned_bin: &Path, primary: &Path) {
    retarget_secondary_symlinks_with_policy(versions_root, versioned_bin, primary, false);
}

#[cfg(unix)]
fn retarget_secondary_symlinks_with_policy(
    versions_root: &Path,
    versioned_bin: &Path,
    primary: &Path,
    allow_downgrade: bool,
) {
    let Ok(canonical_versions) = versions_root.canonicalize() else {
        return;
    };
    let Ok(canonical_binary) = versioned_bin.canonicalize() else {
        return;
    };
    // Both ends of an alias update must belong to this installation.
    if !canonical_binary.starts_with(&canonical_versions) {
        return;
    }
    let Some(path_env) = std::env::var_os("PATH") else {
        return;
    };
    let bin_name = archive_binary_name();

    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join(bin_name);

        if paths_equivalent(&candidate, primary) {
            continue;
        }

        let Ok(meta) = fs::symlink_metadata(&candidate) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }

        let Ok(target) = candidate.canonicalize() else {
            continue;
        };
        if !target.starts_with(&canonical_versions) {
            continue;
        }

        if paths_equivalent(&target, versioned_bin) {
            continue;
        }

        // Downgrade guard: if the existing target points at a strictly newer
        // version than the binary we'd retarget to, leave it alone. Otherwise
        // a stray invocation of an older versioned binary (e.g.
        // `versions/v0.5.2/.../nyxid update --skills-only`) could silently
        // downgrade every legacy symlink in PATH.
        let target_tag = tag_for_path_in_versions(&target, &canonical_versions);
        let new_tag = tag_for_path_in_versions(&canonical_binary, &canonical_versions);
        if !allow_downgrade
            && let (Some(existing), Some(new_tag)) = (target_tag.as_deref(), new_tag.as_deref())
            && matches!(
                compare_release_tags(existing, new_tag),
                Ok(Ordering::Greater)
            )
        {
            continue;
        }

        match retarget_active_symlink(&candidate, versioned_bin) {
            Ok(()) => eprintln!(
                "Updated legacy symlink {} -> {}",
                candidate.display(),
                versioned_bin.display()
            ),
            Err(err) => eprintln!(
                "Warning: failed to update legacy symlink {}: {err:#}",
                candidate.display()
            ),
        }
    }
}

/// Extract the version tag from a path inside the install versions root.
/// `<versions_root>/v0.5.3/nyxid-cli-aarch64-apple-darwin/nyxid` -> `Some("v0.5.3")`.
fn tag_for_path_in_versions(path: &Path, canonical_versions: &Path) -> Option<String> {
    path.strip_prefix(canonical_versions)
        .ok()?
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .map(|s| s.to_string())
}

#[cfg(unix)]
pub(crate) fn retarget_active_symlink(active_path: &Path, versioned_bin: &Path) -> Result<()> {
    use std::os::unix::fs::symlink;

    let parent = active_path
        .parent()
        .context("Active nyxid symlink path has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("Failed to create {}", parent.display()))?;

    let temp_name = format!(
        "{}.tmp.{}.{}",
        archive_binary_name(),
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_nanos()
    );
    let temp_path = parent.join(temp_name);
    if temp_path.exists() {
        fs::remove_file(&temp_path)
            .with_context(|| format!("Failed to remove stale {}", temp_path.display()))?;
    }

    symlink(versioned_bin, &temp_path).with_context(|| {
        format!(
            "Failed to create temporary symlink {} -> {}",
            temp_path.display(),
            versioned_bin.display()
        )
    })?;

    fs::rename(&temp_path, active_path).with_context(|| {
        format!(
            "Failed to retarget {} to {}",
            active_path.display(),
            versioned_bin.display()
        )
    })?;
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct InstalledVersion {
    pub(crate) tag: String,
    pub(crate) dir: PathBuf,
    pub(crate) binary: PathBuf,
    pub(crate) modified: SystemTime,
    pub(crate) active: bool,
}

pub(crate) fn installed_versions() -> Result<Vec<InstalledVersion>> {
    installed_versions_in(
        &install_versions_root()?,
        active_binary_path().ok().as_deref(),
    )
}

pub(crate) fn installed_versions_in(
    root: &Path,
    active_path: Option<&Path>,
) -> Result<Vec<InstalledVersion>> {
    let active_target = active_path
        .and_then(|path| fs::read_link(path).ok())
        .map(|target| {
            if target.is_absolute() {
                target
            } else {
                active_path
                    .and_then(Path::parent)
                    .unwrap_or_else(|| Path::new("."))
                    .join(target)
            }
        });

    installed_versions_with_active_target(root, active_target.as_deref())
}

fn installed_versions_with_active_target(
    root: &Path,
    active_target: Option<&Path>,
) -> Result<Vec<InstalledVersion>> {
    if !root.exists() {
        return Ok(Vec::new());
    }

    let mut versions = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("Failed to read {}", root.display()))? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(tag) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if normalize_release_tag(tag).is_err() {
            continue;
        }

        let flat = path.join(archive_binary_name());
        let legacy = path
            .join(archive_root_dir(current_target()))
            .join(archive_binary_name());
        let binary = if legacy.is_file()
            && active_target.is_some_and(|target| paths_equivalent(target, &legacy))
        {
            legacy
        } else if flat.is_file() {
            flat
        } else {
            legacy
        };
        if !binary.is_file() {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let active = active_target.is_some_and(|target| paths_equivalent(target, &binary));

        versions.push(InstalledVersion {
            tag: tag.to_string(),
            dir: path,
            binary,
            modified,
            active,
        });
    }

    versions.sort_by(compare_installed_versions);
    Ok(versions)
}

fn compare_installed_versions(left: &InstalledVersion, right: &InstalledVersion) -> Ordering {
    right
        .modified
        .cmp(&left.modified)
        .then_with(|| compare_release_tags(&right.tag, &left.tag).unwrap_or(Ordering::Equal))
}

pub(crate) fn format_installed_versions(versions: &[InstalledVersion], root: &Path) -> String {
    if versions.is_empty() {
        return format!("No nyxid versions installed yet at {}.", root.display());
    }

    let mut lines = vec!["Installed nyxid versions:".to_string()];
    for version in versions {
        let marker = if version.active { "*" } else { " " };
        let active = if version.active { " (active)" } else { "" };
        lines.push(format!(
            "{marker} {:<18} {}{active}",
            version.tag,
            version.binary.display()
        ));
    }
    lines.join("\n")
}

fn list_versions(args: &UpdateArgs) -> Result<()> {
    let root = install_versions_root()?;
    let versions = installed_versions()?;
    if args.wants_json() {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "install_root": root,
                "versions": versions.iter().map(|v| serde_json::json!({
                    "tag": v.tag, "binary": v.binary, "active": v.active,
                })).collect::<Vec<_>>(),
            }))?
        );
    } else {
        println!("{}", format_installed_versions(&versions, &root));
    }
    Ok(())
}

#[cfg(unix)]
fn cleanup_old_versions(
    root: &Path,
    active_binary: Option<&Path>,
    keep_total: usize,
) -> Result<()> {
    cleanup_old_versions_with_pins(
        root,
        active_binary,
        keep_total,
        &crate::node::daemon::pinned_binary_paths()?,
    )
}

#[cfg(unix)]
fn cleanup_old_versions_with_pins(
    root: &Path,
    active_binary: Option<&Path>,
    keep_total: usize,
    pins: &[PathBuf],
) -> Result<()> {
    let versions = installed_versions_with_active_target(root, active_binary)?;
    if versions.len() <= keep_total {
        return Ok(());
    }

    let mut keep = HashSet::new();
    if let Some(active) = active_binary {
        for version in &versions {
            if paths_equivalent(&version.binary, active) {
                keep.insert(version.dir.clone());
                break;
            }
        }
    }

    for version in &versions {
        if keep.len() >= keep_total {
            break;
        }
        keep.insert(version.dir.clone());
    }

    // Running nodes retain additional versions without consuming the normal
    // rollback budget.
    for version in &versions {
        let canonical_dir = version.dir.canonicalize()?;
        if pins.iter().any(|pin| {
            pin.starts_with(&version.dir)
                || pin
                    .canonicalize()
                    .ok()
                    .is_some_and(|pin| pin.starts_with(&canonical_dir))
        }) {
            keep.insert(version.dir.clone());
        }
    }

    for version in versions {
        if !keep.contains(&version.dir) {
            fs::remove_dir_all(&version.dir)
                .with_context(|| format!("Failed to prune {}", version.dir.display()))?;
        }
    }

    Ok(())
}

fn rollback_cli() -> Result<PathBuf> {
    #[cfg(not(unix))]
    {
        anyhow::bail!("nyxid update --rollback is only supported for versioned Unix installs");
    }

    #[cfg(unix)]
    {
        let root = install_versions_root()?;
        let active_path = active_binary_path()?;
        let versions = installed_versions_in(&root, Some(&active_path))?;
        if versions.len() <= 1 {
            anyhow::bail!("No previous nyxid version is available to roll back to");
        }

        let active_index = versions
            .iter()
            .position(|version| version.active)
            .context("No active nyxid version symlink was found")?;
        let Some(target) = versions.get(active_index + 1) else {
            anyhow::bail!("No previous nyxid version is available to roll back to");
        };
        auto::hold_for_rollback(&target.tag)?;
        retarget_active_symlink(&active_path, &target.binary)?;
        retarget_secondary_symlinks_with_policy(&root, &target.binary, &active_path, true);
        Ok(target.binary.clone())
    }
}

fn sha256_file_hex(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(hex::encode(Sha256::digest(&bytes)))
}

fn expected_workflow_identity(tag: &str) -> String {
    format!(
        "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/{RELEASE_WORKFLOW_PATH}@refs/tags/{tag}"
    )
}

pub(crate) fn normalize_release_tag(version: &str) -> Result<String> {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);

    if !is_valid_semver_tag(version) {
        anyhow::bail!(
            "Invalid release version `{version}`; expected SemVer X.Y.Z with optional pre-release/build metadata"
        );
    }

    Ok(format!("v{version}"))
}

fn is_valid_semver_tag(version: &str) -> bool {
    let Some((without_build, build_metadata)) = split_optional_once(version, '+') else {
        return false;
    };
    if let Some(build_metadata) = build_metadata
        && !valid_semver_identifiers(build_metadata, false)
    {
        return false;
    }

    let (core, pre_release) = match without_build.split_once('-') {
        Some((core, pre_release)) => (core, Some(pre_release)),
        None => (without_build, None),
    };
    valid_semver_core(core)
        && pre_release
            .map(|pre_release| valid_semver_identifiers(pre_release, true))
            .unwrap_or(true)
}

fn split_optional_once(input: &str, separator: char) -> Option<(&str, Option<&str>)> {
    match input.split_once(separator) {
        Some((_, right)) if right.contains(separator) => None,
        Some((left, right)) => Some((left, Some(right))),
        None => Some((input, None)),
    }
}

fn valid_semver_core(core: &str) -> bool {
    let parts = core.split('.').collect::<Vec<_>>();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| valid_numeric_identifier(part, true))
}

fn valid_semver_identifiers(identifiers: &str, reject_numeric_leading_zero: bool) -> bool {
    !identifiers.is_empty()
        && identifiers.split('.').all(|identifier| {
            !identifier.is_empty()
                && identifier
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
                && (!reject_numeric_leading_zero
                    || !identifier.chars().all(|ch| ch.is_ascii_digit())
                    || valid_numeric_identifier(identifier, true))
        })
}

fn valid_numeric_identifier(identifier: &str, reject_leading_zero: bool) -> bool {
    !identifier.is_empty()
        && identifier.chars().all(|ch| ch.is_ascii_digit())
        && (!reject_leading_zero || identifier.len() == 1 || !identifier.starts_with('0'))
}

pub(crate) fn compare_release_tags(left: &str, right: &str) -> Result<Ordering> {
    let left = ParsedReleaseTag::parse(left)?;
    let right = ParsedReleaseTag::parse(right)?;
    Ok(left.cmp(&right))
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct ParsedReleaseTag {
    major: u64,
    minor: u64,
    patch: u64,
    pre_release: Vec<PreReleaseIdentifier>,
}

impl ParsedReleaseTag {
    fn parse(tag: &str) -> Result<Self> {
        let normalized = normalize_release_tag(tag)?;
        let version = normalized.trim_start_matches('v');
        let Some((without_build, _)) = split_optional_once(version, '+') else {
            anyhow::bail!("Invalid release version `{tag}`");
        };
        let (core, pre_release) = match without_build.split_once('-') {
            Some((core, pre_release)) => (core, pre_release),
            None => (without_build, ""),
        };
        let parts = core.split('.').collect::<Vec<_>>();
        if parts.len() != 3 {
            anyhow::bail!("Invalid release version `{tag}`");
        }

        let pre_release = if pre_release.is_empty() {
            Vec::new()
        } else {
            pre_release
                .split('.')
                .map(PreReleaseIdentifier::parse)
                .collect::<Result<Vec<_>>>()?
        };

        Ok(Self {
            major: parts[0].parse()?,
            minor: parts[1].parse()?,
            patch: parts[2].parse()?,
            pre_release,
        })
    }
}

impl Ord for ParsedReleaseTag {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| compare_pre_release(&self.pre_release, &other.pre_release))
    }
}

impl PartialOrd for ParsedReleaseTag {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum PreReleaseIdentifier {
    Numeric(u64),
    Alpha(String),
}

impl PreReleaseIdentifier {
    fn parse(value: &str) -> Result<Self> {
        if value.chars().all(|ch| ch.is_ascii_digit()) {
            Ok(Self::Numeric(value.parse()?))
        } else {
            Ok(Self::Alpha(value.to_string()))
        }
    }
}

fn compare_pre_release(left: &[PreReleaseIdentifier], right: &[PreReleaseIdentifier]) -> Ordering {
    match (left.is_empty(), right.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }

    for (left, right) in left.iter().zip(right) {
        let ordering = match (left, right) {
            (PreReleaseIdentifier::Numeric(left), PreReleaseIdentifier::Numeric(right)) => {
                left.cmp(right)
            }
            (PreReleaseIdentifier::Alpha(left), PreReleaseIdentifier::Alpha(right)) => {
                left.cmp(right)
            }
            (PreReleaseIdentifier::Numeric(_), PreReleaseIdentifier::Alpha(_)) => Ordering::Less,
            (PreReleaseIdentifier::Alpha(_), PreReleaseIdentifier::Numeric(_)) => Ordering::Greater,
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }

    left.len().cmp(&right.len())
}

fn asset_name_for_target(target: &str) -> Result<String> {
    if target.is_empty() || target == "unknown" {
        anyhow::bail!("Current build target is unavailable");
    }

    let extension = if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    Ok(format!("{DIST_PACKAGE_NAME}-{target}.{extension}"))
}

fn current_target() -> &'static str {
    env!("TARGET")
}

fn archive_binary_name() -> &'static str {
    if cfg!(windows) { "nyxid.exe" } else { "nyxid" }
}

/// Locate the freshly-installed `nyxid` binary.
///
/// Prefer the explicitly activated prebuilt or local source binary.
fn find_new_binary(preferred: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = preferred
        && path.exists()
    {
        return Some(path.to_path_buf());
    }

    if let Ok(path) = std::env::current_exe()
        && path.exists()
    {
        return Some(path);
    }

    let cargo_home = std::env::var("CARGO_HOME")
        .map(PathBuf::from)
        .ok()
        .or_else(|| dirs::home_dir().map(|h| h.join(".cargo")))?;

    let path = cargo_home.join("bin").join(archive_binary_name());
    path.exists().then_some(path)
}

/// Keep the parent update lock while the new binary refreshes installed skills.
async fn exec_skills_update(new_bin: &Path, base_url: &Option<String>) -> Result<()> {
    let mut cmd = tokio::process::Command::new(new_bin);
    cmd.arg("ai-setup")
        .arg("update")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .env("NYXID_NO_UPDATE_CHECK", "1")
        .env("NYXID_TELEMETRY", "0");
    if let Some(url) = base_url {
        cmd.arg("--base-url").arg(url);
    }

    let mut child = cmd
        .spawn()
        .context("Failed to start installed-skills refresh")?;
    let status = tokio::time::timeout(Duration::from_secs(300), child.wait())
        .await
        .context("Installed-skills refresh timed out; retry nyxid update --skills-only")??;
    anyhow::ensure!(
        status.success(),
        "Installed-skills refresh failed; retry nyxid update --skills-only"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn managed_at(
        path: &str,
        resolved: Option<&str>,
        vars: &[(&str, &str)],
    ) -> Option<ManagedInstall> {
        classify_managed_install(
            Path::new(path),
            resolved.map(Path::new),
            Path::new("/home/alice/.local/share/nyxid/versions"),
            &|key| {
                vars.iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| (*value).to_owned())
            },
        )
    }

    #[test]
    fn managed_install_cross_platform_layouts() {
        use PackageManager::*;
        let cases = [
            (
                "/opt/homebrew/Cellar/nyxid/0.79.0/bin/nyxid",
                Homebrew,
                "nyxid",
            ),
            ("/opt/homebrew/bin/nyxid", Homebrew, "nyxid"),
            (
                "/opt/homebrew/Cellar/nyxid-cli/0.79.0/bin/nyxid",
                Homebrew,
                "nyxid-cli",
            ),
            (
                "/usr/local/Cellar/nyxid/0.79.0/bin/nyxid",
                Homebrew,
                "nyxid",
            ),
            ("/usr/local/Homebrew/bin/nyxid", Homebrew, "nyxid"),
            ("/usr/local/opt/nyxid-cli/bin/nyxid", Homebrew, "nyxid-cli"),
            (
                "/home/linuxbrew/.linuxbrew/Cellar/nyxid/0.79.0/bin/nyxid",
                Homebrew,
                "nyxid",
            ),
            ("/home/alice/.linuxbrew/bin/nyxid", Homebrew, "nyxid"),
            (
                "/custom/Cellar/nyxid-cli/0.79.0/bin/nyxid",
                Homebrew,
                "nyxid-cli",
            ),
            (
                "/usr/local/lib/node_modules/@nyxids/cli/bin/nyxid",
                Npm,
                "@nyxids/cli",
            ),
            (
                "/opt/homebrew/lib/node_modules/nyxid-cli/bin/nyxid",
                Npm,
                "nyxid-cli",
            ),
            (
                "/home/alice/.nvm/versions/node/v22.1.0/lib/node_modules/nyxid-cli/bin/nyxid",
                Npm,
                "nyxid-cli",
            ),
            (
                r"C:\Users\alice\AppData\Roaming\npm\node_modules\@nyxids\cli\bin\nyxid.exe",
                Npm,
                "@nyxids/cli",
            ),
            (
                r"\\?\C:\Users\alice\AppData\Roaming\npm\nyxid.exe",
                Npm,
                "nyxid-cli",
            ),
            (
                r"c:\users\alice\appdata\roaming\NPM\NODE_MODULES\nyxid-cli\bin\NYXID.EXE",
                Npm,
                "nyxid-cli",
            ),
            (
                "/usr/lib/node_modules/@nyxids/cli/node_modules/@nyxids/cli-darwin-arm64/bin/nyxid",
                Npm,
                "@nyxids/cli",
            ),
            (
                "/Users/alice/Library/pnpm/global/5/node_modules/nyxid-cli/bin/nyxid",
                Pnpm,
                "nyxid-cli",
            ),
            ("/Users/alice/Library/pnpm/nyxid", Pnpm, "nyxid-cli"),
            (
                "/home/alice/.local/share/pnpm/global/5/node_modules/nyxid-cli/bin/nyxid",
                Pnpm,
                "nyxid-cli",
            ),
            (
                "/home/alice/.pnpm/@nyxids+cli@0.79.0/node_modules/@nyxids/cli/bin/nyxid",
                Pnpm,
                "@nyxids/cli",
            ),
            (
                "/pnpm/global/5/node_modules/.pnpm/@nyxids+cli@0.79.0/node_modules/@nyxids/cli/bin/nyxid",
                Pnpm,
                "@nyxids/cli",
            ),
            (
                r"C:\Users\alice\AppData\Local\pnpm\global\5\node_modules\nyxid-cli\bin\nyxid.exe",
                Pnpm,
                "nyxid-cli",
            ),
            (
                "/home/alice/.config/yarn/global/node_modules/nyxid-cli/bin/nyxid",
                Yarn,
                "nyxid-cli",
            ),
            (
                "/Users/alice/.config/yarn/global/node_modules/@nyxids/cli/bin/nyxid",
                Yarn,
                "@nyxids/cli",
            ),
            ("/home/alice/.yarn/berry/cache/nyxid", Yarn, "nyxid-cli"),
            (
                r"C:\Users\alice\AppData\Local\Yarn\Data\global\node_modules\@nyxids\cli\bin\nyxid.exe",
                Yarn,
                "@nyxids/cli",
            ),
            ("/Users/alice/.cargo/bin/nyxid", Cargo, "nyxid-cli"),
            ("/home/alice/.cargo/bin/nyxid", Cargo, "nyxid-cli"),
            (r"C:\Users\alice\.cargo\bin\nyxid.exe", Cargo, "nyxid-cli"),
        ];
        for (path, manager, package) in cases {
            let managed =
                managed_at(path, None, &[]).unwrap_or_else(|| panic!("not detected: {path}"));
            assert_eq!(managed.manager, manager, "{path}");
            assert_eq!(managed.package_name, package, "{path}");
            let expected = match manager {
                Homebrew => format!("brew upgrade {package}"),
                Npm => format!("npm update -g {package}"),
                Pnpm => format!("pnpm update -g {package}"),
                Yarn => format!("yarn global upgrade {package}"),
                Cargo => format!("cargo install --git {REPO_URL} nyxid-cli --locked --force"),
            };
            assert_eq!(managed.upgrade_command, expected, "{path}");
        }
    }

    #[test]
    fn unmanaged_layouts_and_lexical_version_root_exemption() {
        for path in [
            "/usr/local/bin/nyxid",
            "/usr/local/opt/other/bin/nyxid",
            "/home/alice/.local/bin/nyxid",
            "/repo/target/debug/nyxid",
            "/home/alice/.cargo/bin/other",
            "/home/alice/.cargo/bin/nested/nyxid",
            "/opt/homebrew-other/bin/nyxid",
            "/home/alice/.cargo/bin/.update-controller",
            "/home/alice/.local/share/nyxid/versions/v0.79.0/nyxid",
        ] {
            assert!(managed_at(path, None, &[]).is_none(), "{path}");
        }
        assert!(
            managed_at(
                "/home/alice/.cargo/bin/nyxid",
                Some("/home/alice/.local/share/nyxid/versions/./v0.79.0/../v0.79.1/nyxid"),
                &[]
            )
            .is_none()
        );
        assert!(
            classify_managed_install(
                Path::new(r"C:\Users\alice\.cargo\bin\nyxid.exe"),
                Some(Path::new(r"\\?\C:\Users\alice\versions\v0.79.0\nyxid.exe")),
                Path::new("c:/users/alice/versions"),
                &|_| None
            )
            .is_none()
        );
        // Explicit management wins even inside the standalone root.
        assert_eq!(
            managed_at(
                "/home/alice/.local/share/nyxid/versions/v1/nyxid",
                None,
                &[("NYXID_INSTALL_MANAGER", "npm")]
            )
            .unwrap()
            .manager,
            PackageManager::Npm
        );
    }

    #[test]
    fn extended_unc_paths_and_root_parent_segments_normalize_lexically() {
        assert!(
            classify_managed_install(
                Path::new(r"\\server\share\.cargo\bin\nyxid.exe"),
                Some(Path::new(
                    r"\\?\UNC\server\share\versions\v0.79.0\nyxid.exe"
                )),
                Path::new(r"\\server\share\versions"),
                &|_| None,
            )
            .is_none()
        );
        assert!(managed_at("/../opt/homebrew/bin/nyxid", None, &[]).is_some());
        assert!(
            classify_managed_install(
                Path::new(r"C:\..\versions\v0.79.0\nyxid.exe"),
                None,
                Path::new(r"C:\versions"),
                &|_| None,
            )
            .is_none()
        );
    }

    #[test]
    fn resolved_manager_precedes_invoked_manager_and_preserves_paths() {
        let current = "/home/alice/.cargo/bin/nyxid";
        let resolved = "/opt/homebrew/lib/node_modules/@nyxids/cli/bin/nyxid";
        let managed = managed_at(current, Some(resolved), &[]).unwrap();
        assert_eq!(managed.manager, PackageManager::Npm);
        assert_eq!(managed.binary_path, Path::new(current));
        assert_eq!(managed.resolved_path.as_deref(), Some(Path::new(resolved)));
        assert_eq!(
            managed_at(
                "/usr/local/bin/nyxid",
                Some("/usr/local/Cellar/nyxid-cli/1/bin/nyxid"),
                &[]
            )
            .unwrap()
            .package_name,
            "nyxid-cli"
        );
    }

    #[test]
    fn managed_environment_overrides_and_custom_prefixes() {
        for (value, expected) in [
            (" HoMeBrEw ", PackageManager::Homebrew),
            ("brew", PackageManager::Homebrew),
            ("NPM", PackageManager::Npm),
            ("pnpm", PackageManager::Pnpm),
            ("yarn", PackageManager::Yarn),
            ("Cargo", PackageManager::Cargo),
        ] {
            assert_eq!(
                managed_at(
                    "/standalone/nyxid",
                    None,
                    &[("NYXID_INSTALL_MANAGER", value)]
                )
                .unwrap()
                .manager,
                expected
            );
        }
        for value in ["none", "UNMANAGED", " Standalone "] {
            assert!(
                managed_at(
                    "/opt/homebrew/bin/nyxid",
                    None,
                    &[("NYXID_INSTALL_MANAGER", value)]
                )
                .is_none()
            );
        }
        for path in [
            "/opt/homebrew/bin/nyxid",
            "/node_modules/nyxid-cli/bin/nyxid",
        ] {
            for value in ["1", "true", "/private/staging"] {
                assert!(
                    managed_at(
                        path,
                        None,
                        &[
                            ("NYXID_CLI_UNMANAGED_INSTALL", value),
                            ("NYXID_INSTALL_MANAGER", "npm")
                        ]
                    )
                    .is_none()
                );
            }
            for value in ["", "0", "FALSE", "No", " off "] {
                assert!(
                    managed_at(path, None, &[("NYXID_CLI_UNMANAGED_INSTALL", value)]).is_some()
                );
            }
        }
        for value in ["", "   "] {
            assert!(
                managed_at(
                    "/opt/homebrew/bin/nyxid",
                    None,
                    &[("NYXID_INSTALL_MANAGER", value)]
                )
                .is_some()
            );
        }
        assert!(
            install_manager_override(
                &|name| (name == "NYXID_INSTALL_MANAGER").then(|| "standalon".into())
            )
            .is_err()
        );
        assert!(
            managed_at(
                "/opt/homebrew/bin/nyxid",
                None,
                &[("NYXID_INSTALL_MANAGER", "standalon")]
            )
            .is_none()
        );
        for (path, key, root, expected, package) in [
            (
                "/custom/cargo/bin/nyxid",
                "CARGO_HOME",
                "/custom/cargo",
                PackageManager::Cargo,
                "nyxid-cli",
            ),
            (
                r"D:\tools\cargo\bin\nyxid.exe",
                "CARGO_HOME",
                r"d:\tools\cargo",
                PackageManager::Cargo,
                "nyxid-cli",
            ),
            (
                "/custom/pnpm/nyxid",
                "PNPM_HOME",
                "/custom/pnpm",
                PackageManager::Pnpm,
                "nyxid-cli",
            ),
            (
                "/custom/brew/nyxid-custom/1/bin/nyxid",
                "HOMEBREW_CELLAR",
                "/custom/brew",
                PackageManager::Homebrew,
                "nyxid-custom",
            ),
        ] {
            let managed = managed_at(path, None, &[(key, root)]).unwrap();
            assert_eq!(managed.manager, expected);
            assert_eq!(managed.package_name, package);
        }
    }

    #[test]
    fn managed_custom_prefixes_match_complete_segments() {
        for (key, root) in [
            ("CARGO_HOME", "/custom/cargo"),
            ("PNPM_HOME", "/custom/pnpm"),
            ("HOMEBREW_CELLAR", "/custom/brew"),
        ] {
            let path = format!("{root}-other/bin/nyxid");
            assert!(managed_at(&path, None, &[(key, root)]).is_none());
        }
        assert_eq!(
            managed_at(
                "/custom/cargo/bin/nyxid-real",
                None,
                &[("CARGO_HOME", "/custom/cargo")]
            )
            .unwrap()
            .manager,
            PackageManager::Cargo
        );
        let managed = managed_at(
            r"C:\tools\node_modules\.PNPM\store\NODE_MODULES\@nyxids\cli\bin\nyxid.exe",
            None,
            &[],
        )
        .unwrap();
        assert_eq!(managed.manager, PackageManager::Pnpm);
        assert_eq!(managed.package_name, "@nyxids/cli");
        assert_eq!(
            managed_at(
                "/home/alice/.cargo/bin/nyxid",
                Some("/home/alice/.local/share/nyxid/versions-other/v1/nyxid"),
                &[]
            )
            .unwrap()
            .manager,
            PackageManager::Cargo
        );
        assert_eq!(
            managed_at(
                "/opt/homebrew/Cellar/nyxid-cli/1/bin/nyxid",
                None,
                &[("NYXID_INSTALL_PACKAGE", "company/tap/nyxid")]
            )
            .unwrap()
            .upgrade_command,
            "brew upgrade company/tap/nyxid"
        );
    }

    #[test]
    fn managed_packages_are_sanitized_before_commands_are_rendered() {
        for (manager, default) in [
            ("brew", "nyxid"),
            ("npm", "nyxid-cli"),
            ("pnpm", "nyxid-cli"),
            ("yarn", "nyxid-cli"),
        ] {
            for unsafe_name in [
                "",
                "-flag",
                "a//b",
                "../nyxid",
                "x..y",
                "foo;touch x",
                "$(whoami)",
                "name\ncommand",
                &"a".repeat(129),
            ] {
                let managed = managed_at(
                    "/standalone/nyxid",
                    None,
                    &[
                        ("NYXID_INSTALL_MANAGER", manager),
                        ("NYXID_INSTALL_PACKAGE", unsafe_name),
                    ],
                )
                .unwrap();
                assert_eq!(managed.package_name, default, "{unsafe_name}");
            }
            assert_eq!(
                managed_at(
                    "/standalone/nyxid",
                    None,
                    &[
                        ("NYXID_INSTALL_MANAGER", manager),
                        ("NYXID_INSTALL_PACKAGE", "org/nyxid-cli@1.2_3")
                    ]
                )
                .unwrap()
                .package_name,
                "org/nyxid-cli@1.2_3"
            );
        }
        for (path, expected) in [
            ("/opt/homebrew/Cellar/nyxid;touch bad/1/bin/nyxid", "nyxid"),
            ("/node_modules/nyxid;touch bad/bin/nyxid", "nyxid-cli"),
            ("/node_modules/-nyxid/bin/nyxid", "nyxid-cli"),
        ] {
            assert_eq!(managed_at(path, None, &[]).unwrap().package_name, expected);
        }
        assert_eq!(
            managed_at(
                "/node_modules/@nyxids/cli/bin/nyxid",
                None,
                &[("NYXID_INSTALL_PACKAGE", "unsafe name")]
            )
            .unwrap()
            .package_name,
            "nyxid-cli"
        );
    }

    fn update_args(args: &[&str]) -> UpdateArgs {
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from(
            ["nyxid", "update"].into_iter().chain(args.iter().copied()),
        )
        .unwrap();
        let crate::cli::Commands::Update(args) = cli.command else {
            panic!("update args")
        };
        args
    }

    #[test]
    fn managed_refusal_and_check_output_contracts() {
        let managed = managed_at("/opt/homebrew/Cellar/nyxid/0.79.0/bin/nyxid", None, &[]).unwrap();
        let refusal = ManagedInstallRefusal {
            managed: managed.clone(),
            json: false,
        };
        let error: anyhow::Error = refusal.into();
        assert_eq!(
            crate::error_format::render_error(&error, false),
            "Error: Refusing in-place self-update because nyxid is managed by Homebrew (/opt/homebrew/Cellar/nyxid/0.79.0/bin/nyxid).\nUpgrade with your package manager instead:\n  brew upgrade nyxid\nTo refresh installed AI skills only, run:\n  nyxid update --skills-only\nTo force a standalone self-update anyway, re-run with:\n  nyxid update --force"
        );
        let value: serde_json::Value =
            serde_json::from_str(&crate::error_format::render_error(&error, true)).unwrap();
        assert_eq!(value["error"], "managed_install");
        assert_eq!(value["status"], "refused");
        assert_eq!(value["package_manager_display"], "Homebrew");
        assert_eq!(value["upgrade_command"], "brew upgrade nyxid");
        assert!(value["resolved_path"].is_null());

        let release = GitHubRelease {
            tag_name: "v99.0.0".into(),
            assets: vec![GitHubAsset {
                name: asset_name_for_target(current_target()).unwrap(),
                browser_download_url: "https://example.invalid/nyxid".into(),
            }],
        };
        let human = format_update_check(&update_args(&["--check"]), Some(&release), Some(&managed))
            .unwrap();
        assert_eq!(
            human,
            format!(
                "Installed: v{}\nLatest: v99.0.0\nTarget: {}\nBinary asset: {}\nStatus: update available\nManaged by: Homebrew (upgrade with `brew upgrade nyxid`)",
                env!("CARGO_PKG_VERSION"),
                current_target(),
                release.assets[0].name
            )
        );
        for flag in [
            &["--check", "--json"][..],
            &["--check", "--output", "json"][..],
        ] {
            for install in [None, Some(&managed)] {
                let value: serde_json::Value = serde_json::from_str(
                    &format_update_check(&update_args(flag), Some(&release), install).unwrap(),
                )
                .unwrap();
                assert_eq!(value["latest"], "v99.0.0");
                assert!(value["requested"].is_null());
                assert_eq!(value["asset_available"], true);
                assert_eq!(value["managed"], install.is_some());
                assert_eq!(
                    value["install_source"],
                    if install.is_some() {
                        "homebrew"
                    } else {
                        "standalone"
                    }
                );
                assert_eq!(
                    value["upgrade_command"],
                    if install.is_some() {
                        "brew upgrade nyxid"
                    } else {
                        "nyxid update"
                    }
                );
            }
        }
        let args = update_args(&["--check", "--version", "99.0.0", "--json"]);
        let requested: serde_json::Value =
            serde_json::from_str(&format_update_check(&args, Some(&release), None).unwrap())
                .unwrap();
        assert_eq!(requested["requested"], "v99.0.0");
        assert!(requested["latest"].is_null());
        let empty: serde_json::Value =
            serde_json::from_str(&format_update_check(&args, None, None).unwrap()).unwrap();
        assert_eq!(empty["asset_available"], false);
        assert!(empty["latest"].is_null());
        assert_eq!(empty["status"], "no NyxID GitHub releases were found yet");
        assert_eq!(
            format_update_check(&update_args(&["--check"]), None, None).unwrap(),
            format!(
                "Installed: v{}\nLatest: unavailable\nStatus: no NyxID GitHub releases were found yet",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    #[tokio::test]
    async fn source_ref_resolution_peels_annotated_tags_and_rejects_missing_or_mutable_refs() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let server = MockServer::start().await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let prefix = "/repos/ChronoAIProject/NyxID";
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let tag_object = "abcdef0123456789abcdef0123456789abcdef01";
        for (tag, object) in [
            (
                "v1.2.3",
                serde_json::json!({"sha": commit, "type": "commit"}),
            ),
            (
                "v1.2.4",
                serde_json::json!({"sha": tag_object, "type": "tag"}),
            ),
            (
                "v1.2.5",
                serde_json::json!({"sha": "main", "type": "commit"}),
            ),
            ("v1.2.6", serde_json::json!({"sha": commit, "type": "tree"})),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("{prefix}/git/ref/tags/{tag}")))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"object": object})),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(path(format!("{prefix}/git/tags/{tag_object}")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"object": {"sha": commit, "type": "commit"}}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            resolve_source_commit(&client, &server.uri(), "1.2.3")
                .await
                .unwrap(),
            commit
        );
        assert_eq!(
            resolve_source_commit(&client, &server.uri(), "1.2.4")
                .await
                .unwrap(),
            commit
        );
        for tag in ["1.2.5", "1.2.6", "1.2.7", "main"] {
            assert!(
                resolve_source_commit(&client, &server.uri(), tag)
                    .await
                    .is_err()
            );
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn release_resolution_fails_closed_without_a_matching_release() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let server = MockServer::start().await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        Mock::given(path("/repos/ChronoAIProject/NyxID/releases/latest"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/repos/ChronoAIProject/NyxID/releases/tags/v1.2.3"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"tag_name":"v9.9.9","assets":[]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            resolve_release_from(&client, &server.uri(), None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            resolve_release_from(&client, &server.uri(), Some("1.2.3"))
                .await
                .is_err()
        );
        assert!(
            resolve_release_from(&client, &server.uri(), Some("1.2.4"))
                .await
                .is_err()
        );
        // All network requests remain under release endpoints; missing releases
        // never trigger default-branch/ref/source discovery.
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.url.path().contains("/releases/"))
        );
    }

    #[test]
    fn source_command_requires_full_revision_and_locked_dependencies() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let command = source_install_command("cargo", sha, Path::new("/tmp/source root")).unwrap();
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "install",
                "--git",
                REPO_URL,
                "--rev",
                sha,
                "--locked",
                "--force",
                "--root",
                "/tmp/source root",
                "nyxid-cli"
            ]
        );
        for mutable in ["main", "HEAD", "v1.2.3", "0123456"] {
            assert!(source_install_command("cargo", mutable, Path::new("/tmp")).is_err());
        }
    }

    #[test]
    fn source_manifest_missing_wrong_shaped_or_mismatched_version_returns_error() {
        validate_source_manifest(b"[package]\nversion = '1.2.3'", "v1.2.3").unwrap();
        for invalid in [
            "",
            "package = 1",
            "[package]",
            "[package]\nversion = 1",
            "[package]\nversion = '1.2.4'",
        ] {
            assert!(validate_source_manifest(invalid.as_bytes(), "v1.2.3").is_err());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn source_activation_is_atomic_and_cannot_replace_trusted_controller() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let build = tempfile::tempdir().unwrap();
        let binary = build.path().join("nyxid");
        fs::write(&binary, b"#!/bin/sh\nprintf 'nyxid 1.2.3\\n'\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let output = tokio::process::Command::new(&binary)
            .arg("--version")
            .output()
            .await
            .unwrap();
        validate_source_binary_version(&output, "v1.2.3").unwrap();
        assert!(validate_source_binary_version(&output, "v1.2.4").is_err());
        let root = tmp.path().join("versions");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let target = publish_source_binary(&binary, "v1.2.3", sha, &root).unwrap();
        let mut old_inode = fs::File::open(&target).unwrap();
        fs::write(&binary, b"new build").unwrap();
        publish_source_binary(&binary, "v1.2.3", sha, &root).unwrap();
        let mut previous = String::new();
        std::io::Read::read_to_string(&mut old_inode, &mut previous).unwrap();
        assert!(previous.starts_with("#!/bin/sh"));
        assert_eq!(fs::read(&target).unwrap(), b"new build");
        assert!(auto::install_controller(&root, &target).is_err());
        assert!(!root.join(".update-controller").exists());
        assert!(normalize_release_tag(&source_install_tag("v1.2.3+build.1", sha)).is_ok());
    }

    #[test]
    fn explicit_active_path_recovers_controller_with_corrupt_policy() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let _root = EnvGuard::set(INSTALL_ROOT_ENV, tmp.path().as_os_str());
        let active = tmp.path().join("bin/nyxid");
        let _active = EnvGuard::set(ACTIVE_SYMLINK_ENV, active.as_os_str());
        fs::write(tmp.path().join(".auto-update.json"), b"invalid").unwrap();
        assert_eq!(
            active_binary_path_with_current(Some(&tmp.path().join(".update-controller"))).unwrap(),
            active
        );
    }

    #[cfg(unix)]
    pub(super) fn release_tarball(path: &Path, payload: &[u8]) {
        let encoder = flate2::write::GzEncoder::new(
            fs::File::create(path).unwrap(),
            flate2::Compression::default(),
        );
        let mut archive = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(
                &mut header,
                format!("{}/nyxid", archive_root_dir(current_target())),
                payload,
            )
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn staged_real_archive_is_listed_and_rollback_preserves_previous_executable() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("versions");
        let active = tmp.path().join("bin/nyxid");
        let _install = EnvGuard::set(INSTALL_ROOT_ENV, root.as_os_str());
        let _active = EnvGuard::set(ACTIVE_SYMLINK_ENV, active.as_os_str());
        let archive = tmp.path().join("fixture.tar.gz");
        release_tarball(&archive, b"#!/bin/sh\nprintf previous\n");
        let first = extract_binary_to_version_root(&archive, "v0.4.0", &root).unwrap();
        retarget_active_symlink(&active, &first).unwrap();
        assert!(rollback_cli().is_err());
        assert!(auto::local_policy().unwrap().held_version.is_none());
        release_tarball(&archive, b"#!/bin/sh\nprintf current\n");
        let second = extract_binary_to_version_root(&archive, "v0.5.0", &root).unwrap();
        retarget_active_symlink(&active, &second).unwrap();
        assert_eq!(
            installed_versions_in(&root, Some(&active)).unwrap().len(),
            2
        );
        rollback_cli().unwrap();
        assert!(auto::local_policy().unwrap().held_version.is_some());
        assert_eq!(
            std::process::Command::new(&active).output().unwrap().stdout,
            b"previous"
        );
        fs::write(&archive, b"interrupted archive").unwrap();
        assert!(extract_binary_to_version_root(&archive, "v0.4.0", &root).is_err());
        assert_eq!(
            std::process::Command::new(&active).output().unwrap().stdout,
            b"previous"
        );
        assert_eq!(fs::read_link(active).unwrap(), first);
    }

    #[cfg(unix)]
    #[test]
    fn retention_recognizes_legacy_nested_layout_and_keeps_node_pins() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let legacy = root
            .join("v0.1.0")
            .join(archive_root_dir(current_target()))
            .join("nyxid");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, b"legacy running node").unwrap();
        for version in ["v0.2.0", "v0.3.0", "v0.4.0", "v0.5.0"] {
            write_version_binary(root, version);
        }
        let current = root.join("v0.5.0/nyxid");
        assert_eq!(
            installed_versions_with_active_target(root, Some(&legacy))
                .unwrap()
                .iter()
                .filter(|v| v.active)
                .count(),
            1
        );
        cleanup_old_versions_with_pins(root, Some(&current), 3, std::slice::from_ref(&legacy))
            .unwrap();
        assert!(legacy.is_file() && current.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn node_pins_do_not_consume_the_recent_rollback_budget() {
        let tmp = tempfile::tempdir().unwrap();
        for version in ["v0.1.0", "v0.2.0", "v0.3.0", "v0.4.0", "v0.5.0", "v0.6.0"] {
            write_version_binary(tmp.path(), version);
        }
        let active = tmp.path().join("v0.6.0/nyxid");
        let pins = [
            tmp.path().join("v0.1.0/nyxid"),
            tmp.path().join("v0.2.0/nyxid"),
        ];
        cleanup_old_versions_with_pins(tmp.path(), Some(&active), 3, &pins).unwrap();
        for version in ["v0.1.0", "v0.2.0", "v0.4.0", "v0.5.0", "v0.6.0"] {
            assert!(
                tmp.path().join(version).join("nyxid").is_file(),
                "lost retained {version}"
            );
        }
        assert!(!tmp.path().join("v0.3.0").exists());
    }

    #[test]
    fn extracts_nested_binary_from_dist_tarball() {
        // cargo-dist tarballs nest the binary inside `{package}-{target}/`,
        // and self_update::Extract matches paths exactly. Verify the nested
        // path resolution end-to-end against a tarball that mirrors the
        // real release layout.
        let target = "aarch64-apple-darwin";
        let archive_dir = archive_root_dir(target);
        assert_eq!(archive_dir, "nyxid-cli-aarch64-apple-darwin");

        let tmp = tempfile::tempdir().unwrap();
        let archive_path = tmp.path().join("nyxid-cli-aarch64-apple-darwin.tar.gz");
        let extract_dir = tmp.path().join("extract");
        std::fs::create_dir_all(&extract_dir).unwrap();

        let payload = b"#!/bin/sh\necho fake-nyxid\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();

        let tar_gz = std::fs::File::create(&archive_path).unwrap();
        let gz_writer = flate2::write::GzEncoder::new(tar_gz, flate2::Compression::default());
        let mut tar_builder = tar::Builder::new(gz_writer);
        tar_builder
            .append_data(
                &mut header,
                format!("{archive_dir}/nyxid"),
                payload.as_slice(),
            )
            .unwrap();
        // Toss in a sibling so we know the path-match logic is exact, not
        // prefix-based.
        let mut readme = tar::Header::new_gnu();
        readme.set_size(8);
        readme.set_mode(0o644);
        readme.set_cksum();
        tar_builder
            .append_data(
                &mut readme,
                format!("{archive_dir}/README.md"),
                b"readme\n\n".as_slice(),
            )
            .unwrap();
        tar_builder.finish().unwrap();
        drop(tar_builder);

        let archive_dir_clone = archive_dir.clone();
        let in_archive_path = format!("{archive_dir_clone}/nyxid");
        self_update::Extract::from_source(&archive_path)
            .extract_file(&extract_dir, &in_archive_path)
            .unwrap();

        let extracted = extract_dir.join(&archive_dir).join("nyxid");
        assert!(extracted.exists(), "expected {extracted:?} to exist");
        assert_eq!(std::fs::read(&extracted).unwrap(), payload);
    }

    #[test]
    fn builds_dist_asset_names() {
        assert_eq!(
            asset_name_for_target("x86_64-unknown-linux-gnu").unwrap(),
            "nyxid-cli-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            asset_name_for_target("aarch64-unknown-linux-gnu").unwrap(),
            "nyxid-cli-aarch64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            asset_name_for_target("x86_64-apple-darwin").unwrap(),
            "nyxid-cli-x86_64-apple-darwin.tar.gz"
        );
        assert_eq!(
            asset_name_for_target("aarch64-apple-darwin").unwrap(),
            "nyxid-cli-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            asset_name_for_target("x86_64-pc-windows-msvc").unwrap(),
            "nyxid-cli-x86_64-pc-windows-msvc.zip"
        );
    }

    #[test]
    fn parses_release_version_tags() {
        assert_eq!(normalize_release_tag("0.4.0").unwrap(), "v0.4.0");
        assert_eq!(normalize_release_tag("v1.2.3").unwrap(), "v1.2.3");
        assert_eq!(
            normalize_release_tag("0.4.0-beta.1").unwrap(),
            "v0.4.0-beta.1"
        );
        assert_eq!(
            normalize_release_tag("1.2.3-rc.1+build.42").unwrap(),
            "v1.2.3-rc.1+build.42"
        );
        assert!(normalize_release_tag("1.2").is_err());
        assert!(normalize_release_tag("1.2.x").is_err());
        assert!(normalize_release_tag("1.2.3-0123").is_err());
        assert!(normalize_release_tag("1.2.3-").is_err());
        assert!(normalize_release_tag("release-1.2.3").is_err());
    }

    #[test]
    fn compares_release_tags() {
        assert_eq!(
            compare_release_tags("v0.5.0", "v0.4.9").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_release_tags("v1.0.0", "v1.0.0-rc.1").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_release_tags("v1.0.0-rc.2", "v1.0.0-rc.10").unwrap(),
            Ordering::Less
        );
        assert_eq!(
            compare_release_tags("v1.0.0+build.2", "v1.0.0+build.1").unwrap(),
            Ordering::Equal
        );
    }

    #[test]
    fn check_status_mentions_missing_asset_when_installed_release_has_no_binary() {
        assert_eq!(
            cli_update_status("v0.4.0", "v0.4.0", false),
            "up to date (no prebuilt asset for this target; source builds require explicit --from-source)"
        );
        assert_eq!(cli_update_status("v0.4.0", "v0.4.0", true), "up to date");
        assert_eq!(
            cli_update_status("v0.4.0", "v0.5.0", true),
            "update available"
        );
        assert_eq!(
            cli_update_status("v0.4.0", "v0.5.0", false),
            "prebuilt binary unavailable; use explicit --from-source to build this release"
        );
    }

    #[test]
    fn builds_expected_workflow_identity() {
        assert_eq!(
            expected_workflow_identity("v1.2.3"),
            "https://github.com/ChronoAIProject/NyxID/.github/workflows/release.yml@refs/tags/v1.2.3"
        );
    }

    #[test]
    fn verifies_fixture_attestation_subject_digest() {
        let payload =
            include_bytes!("../../tests/fixtures/update-attestation-statement.json").as_slice();
        super::super::update_attestation::verify_payload_subject_digest(
            payload,
            "8c5b8a213a6d3d0c74a1f3a1c9dbd9ed93094b2b2ca8c7a4d00365bd7a9a6a6b",
        )
        .unwrap();
        assert!(
            super::super::update_attestation::verify_payload_subject_digest(payload, "0000")
                .is_err()
        );
    }

    #[test]
    fn creates_dsse_pae() {
        assert_eq!(
            super::super::update_attestation::dsse_pae("application/vnd.in-toto+json", b"hello"),
            b"DSSEv1 28 application/vnd.in-toto+json 5 hello"
        );
    }

    #[test]
    fn install_root_honors_env_and_xdg_then_home() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let root_override = tmp.path().join("override");
        let xdg_home = tmp.path().join("xdg");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();

        let _install = EnvGuard::set(INSTALL_ROOT_ENV, root_override.as_os_str());
        let _xdg = EnvGuard::set("XDG_DATA_HOME", xdg_home.as_os_str());
        let _home = EnvGuard::set("HOME", home.as_os_str());
        assert_eq!(install_versions_root().unwrap(), root_override);

        drop(_install);
        assert_eq!(
            install_versions_root().unwrap(),
            xdg_home.join("nyxid").join("versions")
        );

        drop(_xdg);
        assert_eq!(
            install_versions_root().unwrap(),
            home.join(".local")
                .join("share")
                .join("nyxid")
                .join("versions")
        );
    }

    #[test]
    fn list_versions_format_marks_active_and_handles_empty() {
        let root = PathBuf::from("/tmp/nyxid/versions");
        assert_eq!(
            format_installed_versions(&[], &root),
            "No nyxid versions installed yet at /tmp/nyxid/versions."
        );

        let versions = vec![
            InstalledVersion {
                tag: "v0.5.0".to_string(),
                dir: root.join("v0.5.0"),
                binary: root.join("v0.5.0").join("nyxid"),
                modified: SystemTime::UNIX_EPOCH,
                active: true,
            },
            InstalledVersion {
                tag: "v0.4.1".to_string(),
                dir: root.join("v0.4.1"),
                binary: root.join("v0.4.1").join("nyxid"),
                modified: SystemTime::UNIX_EPOCH,
                active: false,
            },
        ];
        let rendered = format_installed_versions(&versions, &root);
        assert!(rendered.contains("* v0.5.0"));
        assert!(rendered.contains("(active)"));
        assert!(rendered.contains("  v0.4.1"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_retarget_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let active = tmp.path().join("bin").join("nyxid");
        let versioned = write_version_binary(tmp.path().join("versions").as_path(), "v0.5.0");

        retarget_active_symlink(&active, &versioned).unwrap();
        assert_eq!(fs::read_link(&active).unwrap(), versioned);

        let versioned = write_version_binary(tmp.path().join("versions").as_path(), "v0.5.0");
        retarget_active_symlink(&active, &versioned).unwrap();
        assert_eq!(fs::read_link(&active).unwrap(), versioned);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_retarget_migrates_legacy_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let active = tmp.path().join("bin").join("nyxid");
        fs::create_dir_all(active.parent().unwrap()).unwrap();
        fs::write(&active, b"legacy").unwrap();
        let versioned = write_version_binary(tmp.path().join("versions").as_path(), "v0.5.0");

        retarget_active_symlink(&active, &versioned).unwrap();

        assert!(
            fs::symlink_metadata(&active)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&active).unwrap(), versioned);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_keeps_current_and_two_previous_versions_by_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("versions");
        let mut binaries = Vec::new();
        for patch in 0..5 {
            binaries.push(write_version_binary(&root, &format!("v0.1.{patch}")));
            std::thread::sleep(Duration::from_millis(15));
        }
        let active = binaries.last().unwrap().clone();

        cleanup_old_versions(&root, Some(&active), 3).unwrap();

        assert!(!root.join("v0.1.0").exists());
        assert!(!root.join("v0.1.1").exists());
        assert!(root.join("v0.1.2").exists());
        assert!(root.join("v0.1.3").exists());
        assert!(root.join("v0.1.4").exists());
    }

    #[cfg(unix)]
    #[test]
    fn retarget_secondary_symlinks_cannot_cross_installation_roots() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("versions");
        let first = write_version_binary(&root, "v0.1.0");
        let active = tmp.path().join("bin/nyxid");
        let alias = tmp.path().join("legacy/nyxid");
        retarget_active_symlink(&active, &first).unwrap();
        retarget_active_symlink(&alias, &first).unwrap();
        let _install = EnvGuard::set(INSTALL_ROOT_ENV, root.as_os_str());
        let _path = EnvGuard::set("PATH", alias.parent().unwrap().as_os_str());

        // Automatic update owns another root while a rollback owns the env lock.
        let other_root = tmp.path().join("other-versions");
        let other_binary = write_version_binary(&other_root, "v0.2.0");
        let other_active = tmp.path().join("other-bin/nyxid");
        retarget_active_symlink(&other_active, &other_binary).unwrap();
        retarget_secondary_symlinks(&other_root, &other_binary, &other_active);

        assert!(paths_equivalent(&fs::read_link(&alias).unwrap(), &first));
        assert!(paths_equivalent(&fs::read_link(&active).unwrap(), &first));

        retarget_secondary_symlinks(&root, &other_binary, &other_active);

        assert!(paths_equivalent(&fs::read_link(&alias).unwrap(), &first));
        assert!(paths_equivalent(&fs::read_link(&active).unwrap(), &first));
    }

    #[cfg(unix)]
    #[test]
    fn rollback_errors_with_one_version_and_succeeds_with_two() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("versions");
        let active = tmp.path().join("bin").join("nyxid");
        let _install = EnvGuard::set(INSTALL_ROOT_ENV, root.as_os_str());
        let _active = EnvGuard::set(ACTIVE_SYMLINK_ENV, active.as_os_str());

        let first = write_version_binary(&root, "v0.4.0");
        retarget_active_symlink(&active, &first).unwrap();
        assert!(rollback_cli().is_err());

        std::thread::sleep(Duration::from_millis(15));
        let second = write_version_binary(&root, "v0.5.0");
        retarget_active_symlink(&active, &second).unwrap();
        let alias = tmp.path().join("legacy/nyxid");
        retarget_active_symlink(&alias, &second).unwrap();
        let _path = EnvGuard::set("PATH", alias.parent().unwrap().as_os_str());

        let rolled_back = rollback_cli().unwrap();
        assert!(paths_equivalent(&rolled_back, &first));
        assert!(paths_equivalent(&fs::read_link(&active).unwrap(), &first));
        assert!(paths_equivalent(&fs::read_link(&alias).unwrap(), &first));
    }

    #[cfg(unix)]
    #[test]
    fn active_path_resolves_symlink_in_path_pointing_into_versions_root() {
        use std::os::unix::fs::symlink;
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let versions_root = tmp.path().join("versions");
        let bin_dir = tmp.path().join("legacy-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let versioned = write_version_binary(&versions_root, "v0.5.3");
        let legacy_symlink = bin_dir.join(archive_binary_name());
        symlink(&versioned, &legacy_symlink).unwrap();

        let _install = EnvGuard::set(INSTALL_ROOT_ENV, versions_root.as_os_str());
        let mut path_value = OsString::from(bin_dir.as_os_str());
        if let Some(existing) = std::env::var_os("PATH") {
            path_value.push(":");
            path_value.push(&existing);
        }
        let _path = EnvGuard::set("PATH", &path_value);

        let resolved = active_binary_path_with_current(Some(&legacy_symlink)).unwrap();
        assert_eq!(resolved, legacy_symlink);
    }

    #[cfg(unix)]
    #[test]
    fn active_path_skips_real_binary_inside_versions_root() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let versions_root = tmp.path().join("versions");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let versioned = write_version_binary(&versions_root, "v0.5.3");

        let _install = EnvGuard::set(INSTALL_ROOT_ENV, versions_root.as_os_str());
        let _home = EnvGuard::set("HOME", home.as_os_str());

        // Even though the versioned binary's parent is in PATH (we add it
        // below), `parent_dir_is_under` should detect that it lives inside
        // the versions root and fall through to the default install path.
        let mut path_value = OsString::from(versioned.parent().unwrap().as_os_str());
        if let Some(existing) = std::env::var_os("PATH") {
            path_value.push(":");
            path_value.push(&existing);
        }
        let _path = EnvGuard::set("PATH", &path_value);

        let resolved = active_binary_path_with_current(Some(&versioned)).unwrap();
        assert_eq!(
            resolved,
            home.join(".local").join("bin").join(archive_binary_name())
        );
    }

    #[cfg(unix)]
    #[test]
    fn retarget_secondary_symlinks_updates_stale_legacy_symlinks() {
        use std::os::unix::fs::symlink;
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let versions_root = tmp.path().join("versions");
        let old_bin = write_version_binary(&versions_root, "v0.5.2");
        let new_bin = write_version_binary(&versions_root, "v0.5.3");

        let primary_dir = tmp.path().join("primary-bin");
        let legacy_dir = tmp.path().join("legacy-bin");
        let other_dir = tmp.path().join("other-bin");
        fs::create_dir_all(&primary_dir).unwrap();
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();

        let primary = primary_dir.join(archive_binary_name());
        let legacy = legacy_dir.join(archive_binary_name());
        let outside_target = tmp.path().join("outside-target");
        fs::write(&outside_target, b"other").unwrap();
        let unrelated = other_dir.join(archive_binary_name());

        // Primary already points to the new binary (post primary retarget).
        symlink(&new_bin, &primary).unwrap();
        // Legacy symlink still points at the previous version.
        symlink(&old_bin, &legacy).unwrap();
        // A nyxid symlink that points outside the versions root should be left
        // alone -- it might be a deliberate dev-tree symlink, not ours.
        symlink(&outside_target, &unrelated).unwrap();

        let _install = EnvGuard::set(INSTALL_ROOT_ENV, versions_root.as_os_str());
        let path_value = std::env::join_paths([&primary_dir, &legacy_dir, &other_dir]).unwrap();
        let _path = EnvGuard::set("PATH", &path_value);

        retarget_secondary_symlinks(&versions_root, &new_bin, &primary);

        assert_eq!(fs::read_link(&primary).unwrap(), new_bin);
        assert_eq!(fs::read_link(&legacy).unwrap(), new_bin);
        assert_eq!(fs::read_link(&unrelated).unwrap(), outside_target);
    }

    #[cfg(unix)]
    #[test]
    fn retarget_secondary_symlinks_refuses_to_downgrade() {
        use std::os::unix::fs::symlink;
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let versions_root = tmp.path().join("versions");
        let older = write_version_binary(&versions_root, "v0.5.2");
        let newer = write_version_binary(&versions_root, "v0.5.4");

        let legacy_dir = tmp.path().join("legacy-bin");
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy = legacy_dir.join(archive_binary_name());
        // Legacy symlink already at the newer version.
        symlink(&newer, &legacy).unwrap();

        let _install = EnvGuard::set(INSTALL_ROOT_ENV, versions_root.as_os_str());
        let _path = EnvGuard::set("PATH", legacy_dir.as_os_str());

        // Simulate a stray hand-off from the older versioned binary --
        // versioned_bin is the older path, primary is meaningless.
        retarget_secondary_symlinks(&versions_root, &older, Path::new(""));

        // Legacy symlink must still point at the newer binary.
        assert_eq!(fs::read_link(&legacy).unwrap(), newer);
    }

    #[cfg(unix)]
    #[test]
    fn retarget_secondary_symlinks_leaves_regular_files_alone() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let versions_root = tmp.path().join("versions");
        let new_bin = write_version_binary(&versions_root, "v0.5.3");

        let path_dir = tmp.path().join("bin");
        fs::create_dir_all(&path_dir).unwrap();
        let regular = path_dir.join(archive_binary_name());
        fs::write(&regular, b"some-other-tool").unwrap();

        let _install = EnvGuard::set(INSTALL_ROOT_ENV, versions_root.as_os_str());
        let _path = EnvGuard::set("PATH", path_dir.as_os_str());

        let bogus_primary = tmp.path().join("nonexistent-primary");
        retarget_secondary_symlinks(&versions_root, &new_bin, &bogus_primary);

        let meta = fs::symlink_metadata(&regular).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(fs::read(&regular).unwrap(), b"some-other-tool");
    }

    #[cfg(unix)]
    fn write_version_binary(root: &Path, tag: &str) -> PathBuf {
        let dir = root.join(tag);
        fs::create_dir_all(&dir).unwrap();
        let binary = dir.join(archive_binary_name());
        fs::write(&binary, b"nyxid").unwrap();
        binary
    }

    struct EnvGuard {
        key: &'static str,
        old: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::ffi::OsStr) -> Self {
            let old = std::env::var_os(key);
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.old {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }
}
