use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::api::CLI_USER_AGENT;
use crate::cli::{AiSetupCommands, AiToolTarget};

/// GitHub raw base URL for the NyxID repository.
const RELEASE_TAG: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const GITHUB_RAW: &str = concat!(
    "https://raw.githubusercontent.com/ChronoAIProject/NyxID/v",
    env!("CARGO_PKG_VERSION")
);

/// Path within the repo to the canonical skill files.
const SKILL_DIR: &str = "skills/nyxid";

/// Reference files split out of SKILL.md per the Anthropic Agent Skills spec.
/// These are fetched from GitHub and written under the skill's `references/`
/// directory at install time. Keep in sync with the "Reference map" table in
/// `skills/nyxid/SKILL.md`.
const REFERENCE_FILES: &[&str] = &[
    "services",
    "proxy",
    "service-pools",
    "managing",
    "organizations",
    "nodes",
    "device-login",
    "devices",
    "notifications",
    "channels",
    "triggers",
    "openclaw",
    "admin",
    "billing",
];

/// Claude Code plugin marketplace source: the NyxID repository itself
/// (`.claude-plugin/marketplace.json` at the repo root).
const PLUGIN_MARKETPLACE_SOURCE: &str =
    concat!("ChronoAIProject/NyxID#v", env!("CARGO_PKG_VERSION"));

/// Marketplace name declared in `.claude-plugin/marketplace.json`.
const PLUGIN_MARKETPLACE_NAME: &str = "nyxid";

/// `<plugin>@<marketplace>` spec for the CLI edition of the NyxID plugin,
/// which ships every skill package under `skills/`.
/// The marketplace's `nyxid` plugin is the hosted-MCP package submitted to the
/// Claude directory; this command installs the CLI skills instead.
const PLUGIN_SPEC: &str = "nyxid-cli@nyxid";

/// Before the rename, `nyxid ai-setup` installed the CLI edition as
/// `nyxid@nyxid`. That name now belongs to the hosted-MCP package, whose first
/// version is 0.9.0, so an installed `nyxid@nyxid` below it is the old CLI
/// bundle and is replaced by [`PLUGIN_SPEC`].
const LEGACY_CLI_PLUGIN_SPEC: &str = "nyxid@nyxid";
const FIRST_MCP_PLUGIN_VERSION: (u64, u64, u64) = (0, 9, 0);

/// Status label of the Claude Code CLI-edition plugin row. Its presence comes
/// from Claude Code's plugin registry, not the cache directory, which Claude
/// Code keeps for a while after an uninstall.
const CLAUDE_PLUGIN_STATUS_LABEL: &str = "plugin (all skills)";

/// The default hosted NyxID URL used in the repo's SKILL.md.
/// Replaced with the user's actual server URL at install time.
const DEFAULT_HOSTED_URL: &str = "https://api.nyxid.ai";

/// The hosted service's earlier address. Sessions saved there still work and
/// belong to the same service.
const EARLIER_HOSTED_URL: &str = "https://nyx-api.chrono-ai.fun";

fn is_hosted(base_url: &str) -> bool {
    [DEFAULT_HOSTED_URL, EARLIER_HOSTED_URL].contains(&base_url.trim_end_matches('/'))
}

/// The default hosted dashboard URL.
const DEFAULT_HOSTED_DASHBOARD: &str = "https://nyx.chrono-ai.fun";

pub async fn run(command: AiSetupCommands) -> Result<()> {
    match command {
        AiSetupCommands::Install { tool, base_url } => install(tool, &base_url).await,
        AiSetupCommands::Update { tool, base_url } => update(tool, &base_url).await,
        AiSetupCommands::Status => status(),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn resolve_base_url(base_url: &Option<String>) -> Result<String> {
    let url = if let Some(url) = base_url {
        url.trim_end_matches('/').to_string()
    } else if let Some(url) = crate::auth::read_saved_base_url() {
        url.trim_end_matches('/').to_string()
    } else {
        bail!(
            "No base URL configured. Run `nyxid login --base-url <URL>` first, \
             or pass --base-url, or set NYXID_URL"
        )
    };

    if !url.starts_with("http://") && !url.starts_with("https://") {
        bail!("Base URL must use http:// or https:// scheme, got: {url}");
    }

    Ok(url)
}

/// Max response size for fetched files (2 MiB).
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

fn http_client() -> Result<reqwest::Client> {
    crate::tls::client_builder()?
        .user_agent(CLI_USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("Failed to build HTTP client")
}

/// Fetch a URL, validating status code and response size.
async fn fetch_url(url: &str) -> Result<String> {
    let resp = http_client()?
        .get(url)
        .send()
        .await
        .with_context(|| format!("Failed to fetch {url}"))?;

    if !resp.status().is_success() {
        bail!("HTTP {} from {url}", resp.status());
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES)
    {
        bail!("Response too large (max {MAX_RESPONSE_BYTES} bytes) from {url}");
    }

    resp.text()
        .await
        .with_context(|| format!("Failed to read body from {url}"))
}

/// Fetch a file from the GitHub repository.
async fn fetch_github(path: &str) -> Result<String> {
    fetch_url(&format!("{GITHUB_RAW}/{path}")).await
}

/// Fetch the playbook from the user's NyxID server (already has URL substitution).
async fn fetch_playbook(base_url: &str) -> Result<String> {
    fetch_url(&format!("{base_url}/llms.txt")).await
}

/// Replace default hosted URLs in content with the user's actual server URL.
fn substitute_urls(content: &str, base_url: &str, dashboard_url: &str) -> String {
    content
        .replace(DEFAULT_HOSTED_URL, base_url)
        .replace(DEFAULT_HOSTED_DASHBOARD, dashboard_url)
        .replace("http://localhost:3001", base_url)
        .replace("http://localhost:3000", dashboard_url)
}

async fn resolve_dashboard_url(base_url: &str) -> String {
    // ai-setup is a pre-flight informational command — no profile is
    // in scope here. Using `None` falls back to the default profile's
    // consent, which is the right behavior for a non-profile command.
    crate::auth::fetch_frontend_url(base_url, None)
        .await
        .unwrap_or_else(|_| base_url.to_string())
}

fn write_file(path: &PathBuf, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }
    std::fs::write(path, content).with_context(|| format!("Failed to write {}", path.display()))?;
    eprintln!("  Wrote {}", path.display());
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &PathBuf) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to set permissions on {}", path.display()))?;
    }
    Ok(())
}

fn home_dir() -> Result<PathBuf> {
    dirs::home_dir().context("Could not determine home directory")
}

/// Write every reference file from `content.references` under `<dir>/references/<name>`.
fn write_references(dir: &Path, content: &SkillContent) -> Result<()> {
    for (name, body) in &content.references {
        write_file(&dir.join("references").join(name), body)?;
    }
    Ok(())
}

/// Remove legacy skill-layout artifacts left behind by older CLI binaries.
///
/// Pre-spec layout dropped `tools/{install,services,proxy}.sh` next to
/// `SKILL.md`. The current spec uses `scripts/` for the same files. We only
/// remove files we know we previously wrote, then attempt to remove the
/// directory if it ends up empty -- this avoids nuking anything a user
/// hand-placed under `tools/`.
fn cleanup_legacy_layout(dir: &Path) {
    let tools_dir = dir.join("tools");
    if !tools_dir.exists() || tools_dir.is_symlink() {
        return;
    }

    let legacy_files = ["install.sh", "services.sh", "proxy.sh"];
    let mut any_removed = false;
    for name in legacy_files {
        let path = tools_dir.join(name);
        if !path.exists() {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                eprintln!("  Removed legacy {}", path.display());
                any_removed = true;
            }
            Err(e) => {
                eprintln!(
                    "  Warning: could not remove legacy {} ({e})",
                    path.display()
                );
            }
        }
    }

    if any_removed {
        // Best-effort: only succeeds if the directory is now empty. If the
        // user hand-placed extra files we leave the directory in place.
        let _ = std::fs::remove_dir(&tools_dir);
    }
}

fn cargo_home_dir(home: &Path) -> PathBuf {
    std::env::var("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home.join(".cargo"))
}

fn current_shell_name() -> String {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    PathBuf::from(shell)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "sh".into())
}

fn shell_rc_path(home: &Path, shell_name: &str) -> PathBuf {
    match shell_name {
        "zsh" => home.join(".zshrc"),
        "bash" => {
            if cfg!(target_os = "macos") {
                home.join(".bash_profile")
            } else {
                home.join(".bashrc")
            }
        }
        "fish" => std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join(".config"))
            .join("fish/config.fish"),
        _ => home.join(".profile"),
    }
}

fn shell_escape_double_quoted(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn cargo_path_is_configured(contents: &str, cargo_bin: &Path, cargo_env: &Path) -> bool {
    let cargo_bin = cargo_bin.to_string_lossy();
    let cargo_env = cargo_env.to_string_lossy();

    [
        cargo_bin.as_ref(),
        cargo_env.as_ref(),
        "$HOME/.cargo/bin",
        "$HOME/.cargo/env",
        "${HOME}/.cargo/bin",
        "${HOME}/.cargo/env",
        ".cargo/bin",
        ".cargo/env",
        "fish_add_path",
    ]
    .iter()
    .any(|needle| contents.contains(needle))
}

fn cargo_setup_command(shell_name: &str, cargo_bin: &Path, cargo_env: &Path) -> String {
    if shell_name == "fish" {
        format!(
            "fish_add_path \"{}\"",
            shell_escape_double_quoted(cargo_bin)
        )
    } else if cargo_env.exists() {
        format!(". \"{}\"", shell_escape_double_quoted(cargo_env))
    } else {
        format!(
            "export PATH=\"{}:$PATH\"",
            shell_escape_double_quoted(cargo_bin)
        )
    }
}

fn cargo_setup_rc_snippet(shell_name: &str, cargo_bin: &Path, cargo_env: &Path) -> String {
    format!(
        "\n# Cargo (Rust package manager) -- added by NyxID installer\n{}\n",
        cargo_setup_command(shell_name, cargo_bin, cargo_env)
    )
}

pub(crate) fn codex_skill_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![home.join(".agents/skills")];
    if let Some(codex_home) = std::env::var_os("CODEX_HOME").filter(|value| !value.is_empty()) {
        let root = PathBuf::from(codex_home).join("skills");
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    let legacy = home.join(".codex/skills");
    if !roots.contains(&legacy) {
        roots.push(legacy);
    }
    roots
}

fn skill_paths(tool: AiToolTarget) -> Result<Vec<(String, PathBuf)>> {
    let home = home_dir()?;
    match tool {
        AiToolTarget::ClaudeCode => Ok(vec![
            (
                CLAUDE_PLUGIN_STATUS_LABEL.into(),
                home.join(".claude/plugins/cache")
                    .join(PLUGIN_MARKETPLACE_NAME)
                    .join(PLUGIN_SPEC.split('@').next().unwrap_or(PLUGIN_SPEC)),
            ),
            (
                "skill (legacy)".into(),
                home.join(".claude/skills/nyxid/SKILL.md"),
            ),
        ]),
        AiToolTarget::Cursor => Ok(vec![(
            "rule".into(),
            PathBuf::from(".cursor/rules/nyxid.mdc"),
        )]),
        AiToolTarget::Codex => Ok(codex_skill_roots(&home)
            .into_iter()
            .enumerate()
            .map(|(index, root)| {
                (
                    if index == 0 {
                        "skill"
                    } else {
                        "skill (legacy)"
                    }
                    .into(),
                    root.join("nyxid/SKILL.md"),
                )
            })
            .collect()),
        AiToolTarget::Openclaw => Ok(vec![(
            "skill".into(),
            home.join(".openclaw/skills/nyxid/SKILL.md"),
        )]),
        AiToolTarget::Generic => Ok(vec![]),
    }
}

// ---------------------------------------------------------------------------
// Shared fetch: get SKILL.md from GitHub, playbook from server
// ---------------------------------------------------------------------------

struct SkillContent {
    skill_md: String,
    playbook: String,
    post_install: String,
    /// `(filename, body)` pairs for every reference file under `references/`,
    /// excluding `playbook.md` (fetched from the live server) and
    /// `post-install.md` (printed inline, not written to the references dir).
    references: Vec<(String, String)>,
    install_sh: String,
}

async fn fetch_skill_content(base_url: &str) -> Result<SkillContent> {
    let dashboard = resolve_dashboard_url(base_url).await;

    eprintln!("  Fetching skill from GitHub...");
    let skill_md_raw = fetch_github(&format!("{SKILL_DIR}/SKILL.md")).await?;
    let skill_md = substitute_urls(&skill_md_raw, base_url, &dashboard);

    let post_install = fetch_github(&format!("{SKILL_DIR}/references/post-install.md"))
        .await
        .unwrap_or_default();

    let mut references = Vec::with_capacity(REFERENCE_FILES.len());
    for name in REFERENCE_FILES {
        let body = fetch_github(&format!("{SKILL_DIR}/references/{name}.md")).await?;
        references.push((format!("{name}.md"), body));
    }

    eprintln!("  Fetching playbook from {base_url}/llms.txt...");
    let playbook = fetch_playbook(base_url).await?;

    let install_sh = fetch_github(&format!("{SKILL_DIR}/scripts/install.sh")).await?;

    Ok(SkillContent {
        skill_md,
        playbook,
        post_install,
        references,
        install_sh,
    })
}

// ---------------------------------------------------------------------------
// PATH setup
// ---------------------------------------------------------------------------

/// Detect the user's shell RC file and ensure the active cargo bin directory is
/// in PATH. This is critical for non-technical users whose shell does not
/// source cargo env by default (e.g. after a fresh `cargo install`).
fn ensure_cargo_in_path() {
    let home = match home_dir() {
        Ok(h) => h,
        Err(_) => return,
    };

    let cargo_home = cargo_home_dir(&home);
    let cargo_bin = cargo_home.join("bin");
    let cargo_env = cargo_home.join("env");

    if let Some(path_var) = std::env::var_os("PATH")
        && std::env::split_paths(&path_var).any(|path| path == cargo_bin)
    {
        return;
    }

    // If the binary doesn't exist at all, skip PATH setup.
    if !cargo_bin.join("nyxid").exists() {
        return;
    }

    let shell_name = current_shell_name();
    let rc_file = shell_rc_path(&home, &shell_name);

    if let Ok(contents) = std::fs::read_to_string(&rc_file)
        && cargo_path_is_configured(&contents, &cargo_bin, &cargo_env)
    {
        return;
    }

    let line = cargo_setup_rc_snippet(&shell_name, &cargo_bin, &cargo_env);

    if let Some(parent) = rc_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&rc_file)
    {
        Ok(mut f) => {
            use std::io::Write;
            if f.write_all(line.as_bytes()).is_ok() {
                eprintln!(
                    "  Added {} to PATH in {}",
                    cargo_bin.display(),
                    rc_file.display()
                );
                eprintln!("  Open a new terminal or run: source {}", rc_file.display());
            }
        }
        Err(e) => {
            eprintln!("  [warn] Could not update {}: {e}", rc_file.display());
            eprintln!(
                "  Add this to your shell config manually: {}",
                cargo_setup_command(&shell_name, &cargo_bin, &cargo_env)
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Install
// ---------------------------------------------------------------------------

async fn install(tool: AiToolTarget, base_url: &Option<String>) -> Result<()> {
    let base = resolve_base_url(base_url)?;
    eprintln!("Installing NyxID skill for {tool}...");

    let content = fetch_skill_content(&base).await?;

    let result = match tool {
        AiToolTarget::ClaudeCode => install_claude_code(&content, &base).await,
        AiToolTarget::Cursor => install_cursor(&content),
        AiToolTarget::Codex => install_codex(&content, &base).await,
        AiToolTarget::Openclaw => install_openclaw(&content, &base).await,
        AiToolTarget::Generic => {
            bail!(
                "Generic tool has no skill files. Use `nyxid ai-setup agent create` to create an agent identity instead."
            )
        }
    };

    if result.is_ok() {
        // After installing the skill, ensure the active cargo bin directory is
        // in PATH so that `skills check` can find the nyxid binary.
        ensure_cargo_in_path();
    }

    result
}

/// Print the post-install summary plus tool-specific notes.
fn print_post_install(tool: AiToolTarget, content: &SkillContent) {
    // Tool-specific restart / activation notes
    match tool {
        AiToolTarget::ClaudeCode => {
            eprintln!(
                "Use /nyxid in Claude Code, or just ask about NyxID and it activates automatically."
            );
            if claude_cli_plugin_present() {
                eprintln!(
                    "Installed the NyxID skill bundle via the plugin marketplace. Run `nyxid ai-setup update --tool claude-code` to select the bundle for this CLI release."
                );
            }
        }
        AiToolTarget::Cursor => {
            eprintln!(
                "Cursor rules are project-level. Run this command in each project you want NyxID in."
            );
        }
        AiToolTarget::Codex => {
            eprintln!("Start a new Codex session to load the skill.");
        }
        AiToolTarget::Openclaw => {
            eprintln!("To activate, start a new chat in OpenClaw.");
            eprintln!();

            // Check if the gateway is installed as a service
            let gateway_installed = std::process::Command::new("openclaw")
                .args(["gateway", "status"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());

            if !gateway_installed {
                eprintln!("Tip: Install the OpenClaw gateway as a background service so it");
                eprintln!("stays running and restarts automatically:");
                eprintln!();
                eprintln!("  openclaw gateway install");
                eprintln!("  openclaw gateway start");
                eprintln!();
                eprintln!("You can verify it's running with: openclaw gateway status");
                eprintln!();
            }

            eprintln!("Verify skill: `openclaw skills check` (should show NyxID as ready).");
        }
        AiToolTarget::Generic => {}
    }

    eprintln!();
    eprintln!("To update the skill later: nyxid ai-setup update");
    eprintln!(
        "To update the CLI itself: cargo install --git https://github.com/ChronoAIProject/NyxID nyxid-cli"
    );

    if !content.post_install.is_empty() {
        eprintln!();
        for line in content.post_install.lines() {
            eprintln!("{line}");
        }
    }
}

/// True when the `claude` CLI is available on PATH.
fn claude_cli_available() -> bool {
    std::process::Command::new("claude")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Run a Claude plugin command and propagate failures from the plugin manager.
fn run_claude(args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("claude")
        .args(args)
        .output()
        .with_context(|| format!("failed to run `claude {}`", args.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    bail!(
        "`claude {}` failed: {}",
        args.join(" "),
        stderr.trim().lines().last().unwrap_or("unknown error")
    );
}

/// Whether a `skill_paths` entry is installed. The Claude Code plugin row is
/// read from the plugin registry; every other entry is a file on disk.
fn skill_entry_installed(tool: AiToolTarget, label: &str, path: &Path) -> bool {
    if tool == AiToolTarget::ClaudeCode && label == CLAUDE_PLUGIN_STATUS_LABEL {
        claude_cli_plugin_present()
    } else {
        path.exists()
    }
}

/// Claude Code's registry of installed plugins
/// (`~/.claude/plugins/installed_plugins.json`), if present and readable.
fn claude_plugin_registry() -> Option<serde_json::Value> {
    let path = home_dir()
        .ok()?
        .join(".claude/plugins/installed_plugins.json");
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Installed versions of `spec` (`<plugin>@<marketplace>`) in the registry.
fn installed_plugin_versions(registry: &serde_json::Value, spec: &str) -> Vec<String> {
    registry["plugins"][spec]
        .as_array()
        .map(|installs| {
            installs
                .iter()
                .filter_map(|install| install["version"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version
        .split(['-', '+'])
        .next()?
        .split('.')
        .map(|part| part.parse::<u64>().ok());
    Some((
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ))
}

/// True when the registry holds the CLI edition under its current name.
fn cli_plugin_installed(registry: &serde_json::Value) -> bool {
    !installed_plugin_versions(registry, PLUGIN_SPEC).is_empty()
}

/// True when the registry holds the pre-rename CLI edition as `nyxid@nyxid`.
fn legacy_cli_plugin_installed(registry: &serde_json::Value) -> bool {
    installed_plugin_versions(registry, LEGACY_CLI_PLUGIN_SPEC)
        .iter()
        .any(|version| parse_version(version).is_some_and(|v| v < FIRST_MCP_PLUGIN_VERSION))
}

/// True when the CLI edition is installed under either name.
fn claude_cli_plugin_present() -> bool {
    claude_plugin_registry().is_some_and(|registry| {
        cli_plugin_installed(&registry) || legacy_cli_plugin_installed(&registry)
    })
}

/// Replace a pre-rename `nyxid@nyxid` CLI install once [`PLUGIN_SPEC`] is
/// installed, so the old bundle does not linger beside it (and a later
/// `claude plugin update nyxid@nyxid` cannot silently swap it for the MCP
/// package).
fn remove_legacy_cli_plugin() {
    if !claude_plugin_registry().is_some_and(|registry| legacy_cli_plugin_installed(&registry)) {
        return;
    }
    match run_claude(&["plugin", "uninstall", LEGACY_CLI_PLUGIN_SPEC]) {
        Ok(()) => eprintln!(
            "  Replaced the earlier {LEGACY_CLI_PLUGIN_SPEC} CLI bundle with {PLUGIN_SPEC}. For the hosted MCP connection, run `claude plugin install {LEGACY_CLI_PLUGIN_SPEC}`."
        ),
        Err(error) => eprintln!(
            "  Warning: could not uninstall the earlier {LEGACY_CLI_PLUGIN_SPEC} CLI bundle ({error}); run `claude plugin uninstall {LEGACY_CLI_PLUGIN_SPEC}` to remove it."
        ),
    }
}

fn official_marketplace_ref(entries: &[serde_json::Value]) -> Result<Option<&str>> {
    let Some(entry) = entries
        .iter()
        .find(|entry| entry["name"] == PLUGIN_MARKETPLACE_NAME)
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        entry["source"] == "github"
            && entry["repo"]
                .as_str()
                .is_some_and(|repo| repo.eq_ignore_ascii_case("ChronoAIProject/NyxID")),
        "The existing nyxid marketplace uses a different source"
    );
    Ok(Some(entry["ref"].as_str().unwrap_or("")))
}

fn list_claude_marketplaces() -> Result<Vec<serde_json::Value>> {
    let output = std::process::Command::new("claude")
        .args(["plugin", "marketplace", "list", "--json"])
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "Could not read Claude marketplace sources"
    );
    serde_json::from_slice(&output.stdout).context("Could not read Claude marketplace sources")
}

fn select_release_marketplace() -> Result<()> {
    let entries = list_claude_marketplaces()?;
    match official_marketplace_ref(&entries)? {
        Some(RELEASE_TAG) => return Ok(()),
        Some(_) => {
            // Claude requires a matching source declaration when changing a registered ref.
            // Re-adding preserves installed plugins, including the hosted MCP edition.
            let settings = serde_json::json!({"extraKnownMarketplaces": {
                "nyxid": {"source": {"source":"github","repo":"ChronoAIProject/NyxID","ref":RELEASE_TAG}}
            }}).to_string();
            run_claude(&[
                "--settings",
                &settings,
                "plugin",
                "marketplace",
                "add",
                PLUGIN_MARKETPLACE_SOURCE,
            ])?;
        }
        None => run_claude(&["plugin", "marketplace", "add", PLUGIN_MARKETPLACE_SOURCE])?,
    }
    anyhow::ensure!(
        official_marketplace_ref(&list_claude_marketplaces()?)? == Some(RELEASE_TAG),
        "Claude could not select the NyxID CLI release marketplace"
    );
    Ok(())
}

fn install_release_plugin() -> Result<()> {
    select_release_marketplace()?;
    let action = if claude_plugin_registry().is_some_and(|registry| cli_plugin_installed(&registry))
    {
        "update"
    } else {
        "install"
    };
    run_claude(&["plugin", action, PLUGIN_SPEC])?;
    remove_legacy_cli_plugin();
    Ok(())
}

/// Install every bundled NyxID skill through the Claude Code plugin
/// marketplace. Returns Ok(false) when the `claude` CLI is unavailable so
/// the caller can fall back to the legacy single-skill copy.
fn try_install_claude_plugin() -> Result<bool> {
    if !claude_cli_available() {
        return Ok(false);
    }

    eprintln!("  Adding NyxID plugin marketplace ({PLUGIN_MARKETPLACE_SOURCE})...");
    install_release_plugin()?;

    // The legacy per-skill copy shadows the plugin's `nyxid` skill (personal
    // skills take precedence), so a stale copy would pin users to the old
    // content forever. Remove it once the plugin owns the skill.
    if let Ok(home) = home_dir() {
        let legacy = home.join(".claude/skills/nyxid");
        if legacy.exists() {
            match std::fs::remove_dir_all(&legacy) {
                Ok(()) => eprintln!(
                    "  Removed legacy copy at {} (now managed by the plugin).",
                    legacy.display()
                ),
                Err(error) => eprintln!(
                    "  Warning: could not remove legacy copy at {} ({error}); it will shadow the plugin's nyxid skill until deleted.",
                    legacy.display()
                ),
            }
        }
    }
    Ok(true)
}

async fn install_claude_code(content: &SkillContent, base_url: &str) -> Result<()> {
    // The plugin ships skills with the default hosted URL baked in; the
    // legacy installer rewrites URLs to the user's own server. Self-hosted
    // deployments therefore stay on the legacy per-skill install so their
    // skill content points at the right server.
    let self_hosted = !is_hosted(base_url);
    if self_hosted {
        eprintln!(
            "  Self-hosted NyxID ({base_url}): using the URL-substituted single-skill install (the plugin bundle targets the hosted service)."
        );
    }
    match if self_hosted {
        Ok(false)
    } else {
        try_install_claude_plugin()
    } {
        Ok(true) => {
            eprintln!();
            print_post_install(AiToolTarget::ClaudeCode, content);
            return Ok(());
        }
        Ok(false) => {
            if !self_hosted {
                eprintln!(
                    "  `claude` CLI not found; falling back to the legacy single-skill install (only the nyxid skill)."
                );
            }
        }
        Err(error) => {
            eprintln!(
                "  Plugin install failed ({error}); falling back to the legacy single-skill install (only the nyxid skill)."
            );
        }
    }

    let dir = home_dir()?.join(".claude/skills/nyxid");

    write_file(&dir.join("SKILL.md"), &content.skill_md)?;
    write_file(&dir.join("references/playbook.md"), &content.playbook)?;
    write_references(&dir, content)?;
    cleanup_legacy_layout(&dir);

    eprintln!();
    print_post_install(AiToolTarget::ClaudeCode, content);
    Ok(())
}

fn install_cursor(content: &SkillContent) -> Result<()> {
    let mdc = format!(
        "---\ndescription: NyxID auth/SSO platform -- credential brokering, services, API keys, nodes, SSH, MCP\nglobs:\nalwaysApply: true\n---\n\n{}\n",
        content.skill_md
    );
    write_file(&PathBuf::from(".cursor/rules/nyxid.mdc"), &mdc)?;

    eprintln!();
    print_post_install(AiToolTarget::Cursor, content);
    Ok(())
}

/// Marker file written next to installed skills so updates can prune
/// skills we installed that were later removed from the repo, without ever
/// touching user-authored skill directories.
const SKILLS_MANIFEST_FILE: &str = ".nyxid-managed.json";

/// One file inside a repo skill package (path relative to the skill dir).
struct RepoSkillFile {
    rel_path: String,
    content: String,
}

/// A full skill package from the repo's `skills/` tree.
struct RepoSkill {
    name: String,
    files: Vec<RepoSkillFile>,
}

/// Fetch every skill package under the repo's `skills/` directory: one
/// git-trees API call for the layout, then raw fetches per file, with the
/// same URL substitution the single-skill installer applies.
async fn fetch_all_skills(base_url: &str, dashboard_url: &str) -> Result<Vec<RepoSkill>> {
    let tree_json = fetch_url(&format!(
        "https://api.github.com/repos/ChronoAIProject/NyxID/git/trees/{RELEASE_TAG}?recursive=1"
    ))
    .await?;
    let tree: serde_json::Value =
        serde_json::from_str(&tree_json).context("Failed to parse GitHub tree response")?;

    let mut by_skill: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for entry in tree["tree"].as_array().unwrap_or(&Vec::new()) {
        if entry["type"].as_str() != Some("blob") {
            continue;
        }
        let Some(path) = entry["path"].as_str() else {
            continue;
        };
        let Some(rest) = path.strip_prefix("skills/") else {
            continue;
        };
        // Skip files directly under skills/ (e.g. INSTALL.md).
        let Some((skill, rel)) = rest.split_once('/') else {
            continue;
        };
        by_skill
            .entry(skill.to_string())
            .or_default()
            .push(rel.to_string());
    }
    if by_skill.is_empty() {
        bail!("GitHub tree listed no skill packages under skills/");
    }

    let mut skills = Vec::new();
    for (name, rel_paths) in by_skill {
        let mut files = Vec::new();
        for rel in rel_paths {
            let raw = fetch_github(&format!("skills/{name}/{rel}")).await?;
            files.push(RepoSkillFile {
                rel_path: rel,
                content: substitute_urls(&raw, base_url, dashboard_url),
            });
        }
        skills.push(RepoSkill { name, files });
    }
    Ok(skills)
}

/// Install every repo skill under `skills_root`, pruning previously managed
/// skills that disappeared from the repo (per the manifest) and leaving any
/// user-authored skill directories alone.
fn install_all_skills(
    skills_root: &Path,
    skills: &[RepoSkill],
    content: &SkillContent,
) -> Result<()> {
    let manifest_path = skills_root.join(SKILLS_MANIFEST_FILE);
    let previous: Vec<String> = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|value| {
            value
                .get("skills")
                .and_then(|skills| serde_json::from_value(skills.clone()).ok())
        })
        .unwrap_or_default();
    let current: Vec<String> = skills.iter().map(|skill| skill.name.clone()).collect();

    for stale in previous.iter().filter(|name| !current.contains(name)) {
        let dir = skills_root.join(stale);
        if dir.exists() {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => eprintln!(
                    "  Removed managed skill no longer in repo: {}",
                    dir.display()
                ),
                Err(error) => eprintln!(
                    "  Warning: could not remove stale managed skill {} ({error})",
                    dir.display()
                ),
            }
        }
    }

    for skill in skills {
        let dir = skills_root.join(&skill.name);
        for file in &skill.files {
            let path = dir.join(&file.rel_path);
            write_file(&path, &file.content)?;
            #[cfg(unix)]
            if file.rel_path.starts_with("scripts/") && file.rel_path.ends_with(".sh") {
                make_executable(&path)?;
            }
        }
        if skill.name == "nyxid" {
            // The playbook reference is generated from the user's server, not
            // stored in the repo -- keep injecting it like the legacy install.
            write_file(&dir.join("references/playbook.md"), &content.playbook)?;
            cleanup_legacy_layout(&dir);
        }
    }

    let manifest = serde_json::json!({
        "skills": current,
        "installed_at": chrono::Utc::now().to_rfc3339(),
    });
    write_file(
        &manifest_path,
        &serde_json::to_string_pretty(&manifest).context("serialize skills manifest")?,
    )?;
    Ok(())
}

/// Install all bundled skills for a `skills/<name>/SKILL.md`-convention tool
/// (Codex, OpenClaw). Falls back to the legacy single-skill copy when the
/// multi-skill fetch fails so installs never regress below the old behavior.
async fn install_skill_dir_tool(
    tool: AiToolTarget,
    skills_root: PathBuf,
    content: &SkillContent,
    base_url: &str,
) -> Result<()> {
    let dashboard_url = resolve_dashboard_url(base_url).await;
    match fetch_all_skills(base_url, &dashboard_url).await {
        Ok(skills) => {
            eprintln!(
                "  Installing {} bundled skills to {}...",
                skills.len(),
                skills_root.display()
            );
            install_all_skills(&skills_root, &skills, content)?;
        }
        Err(error) => {
            eprintln!(
                "  Multi-skill fetch failed ({error}); falling back to the legacy single-skill install (only the nyxid skill)."
            );
            let dir = skills_root.join("nyxid");
            write_file(&dir.join("SKILL.md"), &content.skill_md)?;
            write_file(&dir.join("references/playbook.md"), &content.playbook)?;
            write_references(&dir, content)?;
            if matches!(tool, AiToolTarget::Openclaw) {
                write_file(&dir.join("scripts/install.sh"), &content.install_sh)?;
                #[cfg(unix)]
                make_executable(&dir.join("scripts/install.sh"))?;
            }
            cleanup_legacy_layout(&dir);
        }
    }

    eprintln!();
    print_post_install(tool, content);
    Ok(())
}

async fn install_codex(content: &SkillContent, base_url: &str) -> Result<()> {
    for (index, root) in codex_skill_roots(&home_dir()?).into_iter().enumerate() {
        if index == 0 || root.join("nyxid/SKILL.md").is_file() {
            install_skill_dir_tool(AiToolTarget::Codex, root, content, base_url).await?;
        }
    }
    Ok(())
}

async fn install_openclaw(content: &SkillContent, base_url: &str) -> Result<()> {
    let root = home_dir()?.join(".openclaw/skills");
    install_skill_dir_tool(AiToolTarget::Openclaw, root, content, base_url).await
}

// ---------------------------------------------------------------------------
// Update
// ---------------------------------------------------------------------------

async fn update(tool: Option<AiToolTarget>, base_url: &Option<String>) -> Result<()> {
    let all_tools = [
        AiToolTarget::ClaudeCode,
        AiToolTarget::Cursor,
        AiToolTarget::Codex,
        AiToolTarget::Openclaw,
    ];

    let tools: Vec<AiToolTarget> = match tool {
        Some(AiToolTarget::Generic) => {
            bail!("Generic tool has no skill files to update.")
        }
        Some(t) => vec![t],
        None => all_tools.to_vec(),
    };

    let mut installed_tools = Vec::new();

    // Check which tools are installed before fetching
    for &t in &tools {
        let paths = skill_paths(t)?;
        let installed = paths
            .iter()
            .any(|(label, p)| skill_entry_installed(t, label, p));
        if installed {
            installed_tools.push(t);
        } else if tool.is_some() {
            bail!(
                "No NyxID skill installed for {t}. Run `nyxid ai-setup install --tool {t}` first."
            );
        }
    }

    if installed_tools.is_empty() {
        eprintln!("No installed skills found. Run `nyxid ai-setup install --tool <tool>` first.");
        return Ok(());
    }

    // Fetch once, install to all
    let base = resolve_base_url(base_url)?;
    let content = fetch_skill_content(&base).await?;

    for t in installed_tools {
        eprintln!("Updating {t}...");
        match t {
            AiToolTarget::ClaudeCode => {
                let plugin_managed =
                    is_hosted(&base) && claude_cli_plugin_present() && claude_cli_available();
                if plugin_managed {
                    install_release_plugin()?;
                    eprintln!("  Plugin {PLUGIN_SPEC} updated.");
                } else {
                    install_claude_code(&content, &base).await?;
                }
            }
            AiToolTarget::Cursor => install_cursor(&content)?,
            AiToolTarget::Codex => install_codex(&content, &base).await?,
            AiToolTarget::Openclaw => install_openclaw(&content, &base).await?,
            AiToolTarget::Generic => unreachable!(),
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

fn status() -> Result<()> {
    use comfy_table::{Table, presets::UTF8_FULL_CONDENSED};

    let all_tools = [
        AiToolTarget::ClaudeCode,
        AiToolTarget::Cursor,
        AiToolTarget::Codex,
        AiToolTarget::Openclaw,
    ];

    let home = home_dir().unwrap_or_default();
    let home_str = home.to_string_lossy();

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(["Agent", "Type", "Path", "Status"]);

    for tool in all_tools {
        let paths = skill_paths(tool)?;

        for (label, path) in &paths {
            let status_str = if skill_entry_installed(tool, label, path) {
                let date = std::fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .map(|t| {
                        let dt: chrono::DateTime<Utc> = t.into();
                        dt.format("%Y-%m-%d").to_string()
                    })
                    .unwrap_or_else(|| "unknown".into());
                format!("installed ({date})")
            } else {
                "not installed".into()
            };

            let display_path = path.to_string_lossy().replace(&*home_str, "~");

            table.add_row([
                &tool.to_string(),
                label.as_str(),
                &display_path,
                &status_str,
            ]);
        }
    }

    eprintln!("{table}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        cargo_path_is_configured, cargo_setup_command, cli_plugin_installed,
        legacy_cli_plugin_installed, parse_version, shell_escape_double_quoted, shell_rc_path,
    };
    use std::{
        fs,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn release_contract_skill_sources_follow_cli_version() {
        let release = format!("v{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(super::GITHUB_RAW.rsplit('/').next(), Some(release.as_str()));
        assert_eq!(
            super::PLUGIN_MARKETPLACE_SOURCE.rsplit('#').next(),
            Some(release.as_str())
        );
    }

    #[test]
    fn marketplace_selection_preserves_other_sources() {
        use serde_json::json;
        assert_eq!(super::official_marketplace_ref(&[]).unwrap(), None);
        let mut entry = json!({"name":"nyxid","source":"github","repo":"ChronoAIProject/NyxID"});
        assert_eq!(
            super::official_marketplace_ref(&[entry.clone()]).unwrap(),
            Some("")
        );
        entry["ref"] = super::RELEASE_TAG.into();
        assert_eq!(
            super::official_marketplace_ref(&[entry.clone()]).unwrap(),
            Some(super::RELEASE_TAG)
        );
        entry["repo"] = "private/nyxid".into();
        assert!(super::official_marketplace_ref(&[entry]).is_err());
    }

    fn registry(entries: &[(&str, &str)]) -> serde_json::Value {
        let mut plugins = serde_json::Map::new();
        for (spec, version) in entries {
            plugins
                .entry(spec.to_string())
                .or_insert_with(|| serde_json::json!([]))
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({ "scope": "user", "version": version }));
        }
        serde_json::json!({ "version": 2, "plugins": plugins })
    }

    #[test]
    fn pre_rename_nyxid_install_is_the_legacy_cli_bundle() {
        assert!(legacy_cli_plugin_installed(&registry(&[(
            "nyxid@nyxid",
            "0.8.7"
        )])));
        // 0.9.0+ under `nyxid@nyxid` is the hosted-MCP package, not the CLI bundle.
        assert!(!legacy_cli_plugin_installed(&registry(&[(
            "nyxid@nyxid",
            "0.9.0"
        )])));
        assert!(!legacy_cli_plugin_installed(&registry(&[(
            "nyxid@nyxid",
            "1.2.3"
        )])));
        assert!(!legacy_cli_plugin_installed(&registry(&[])));
        assert!(!legacy_cli_plugin_installed(&serde_json::json!({})));
    }

    #[test]
    fn cli_edition_is_detected_by_its_current_name_only() {
        assert!(cli_plugin_installed(&registry(&[(
            "nyxid-cli@nyxid",
            "0.8.8"
        )])));
        assert!(!cli_plugin_installed(&registry(&[(
            "nyxid@nyxid",
            "0.9.0"
        )])));
        assert!(!cli_plugin_installed(&registry(&[(
            "nyxid-cli@other",
            "0.8.8"
        )])));
    }

    #[test]
    fn parse_version_handles_prerelease_and_short_forms() {
        assert_eq!(parse_version("0.8.7"), Some((0, 8, 7)));
        assert_eq!(parse_version("0.9.0-rc.1"), Some((0, 9, 0)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("unknown"), None);
    }

    #[test]
    fn cargo_path_detection_matches_default_home_entries() {
        let cargo_bin = Path::new("/tmp/example/.cargo/bin");
        let cargo_env = Path::new("/tmp/example/.cargo/env");

        assert!(cargo_path_is_configured(
            ". \"$HOME/.cargo/env\"\n",
            cargo_bin,
            cargo_env
        ));
        assert!(cargo_path_is_configured(
            "export PATH=\"$HOME/.cargo/bin:$PATH\"\n",
            cargo_bin,
            cargo_env
        ));
    }

    #[test]
    fn cargo_path_detection_matches_custom_cargo_home_entries() {
        let cargo_bin = Path::new("/opt/nyx cargo/bin");
        let cargo_env = Path::new("/opt/nyx cargo/env");

        assert!(cargo_path_is_configured(
            "export PATH=\"/opt/nyx cargo/bin:$PATH\"\n",
            cargo_bin,
            cargo_env
        ));
        assert!(cargo_path_is_configured(
            ". \"/opt/nyx cargo/env\"\n",
            cargo_bin,
            cargo_env
        ));
    }

    #[test]
    fn bash_rc_path_matches_platform_convention() {
        let home = Path::new("/tmp/home");
        let expected = if cfg!(target_os = "macos") {
            home.join(".bash_profile")
        } else {
            home.join(".bashrc")
        };

        assert_eq!(shell_rc_path(home, "bash"), expected);
    }

    #[test]
    fn cargo_setup_command_uses_absolute_custom_cargo_home() {
        let test_root = temp_test_dir();
        let cargo_home = test_root.join("custom cargo home");
        let cargo_bin = cargo_home.join("bin");
        let cargo_env = cargo_home.join("env");

        fs::create_dir_all(&cargo_bin).unwrap();
        fs::write(&cargo_env, "").unwrap();

        let command = cargo_setup_command("bash", &cargo_bin, &cargo_env);
        let expected_env = shell_escape_double_quoted(&cargo_env);

        assert_eq!(command, format!(". \"{expected_env}\""));

        fs::remove_dir_all(test_root).unwrap();
    }

    fn temp_test_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "nyxid-ai-setup-tests-{}-{suffix}-{n}",
            std::process::id()
        ))
    }

    #[test]
    fn ai_tool_target_display_generic() {
        assert_eq!(super::AiToolTarget::Generic.to_string(), "generic");
    }

    #[test]
    fn skill_paths_generic_returns_empty() {
        let paths = super::skill_paths(super::AiToolTarget::Generic).unwrap();
        assert!(paths.is_empty());
    }

    #[test]
    fn configured_reference_files_exist_in_the_canonical_skill() {
        let references = Path::new(env!("CARGO_MANIFEST_DIR")).join("../skills/nyxid/references");

        assert!(super::REFERENCE_FILES.contains(&"triggers"));
        for name in super::REFERENCE_FILES {
            assert!(
                references.join(format!("{name}.md")).is_file(),
                "missing configured reference: {name}.md"
            );
        }
    }

    #[test]
    fn cleanup_legacy_layout_removes_known_legacy_files_and_empty_dir() {
        let dir = temp_test_dir();
        let tools = dir.join("tools");
        fs::create_dir_all(&tools).unwrap();
        fs::write(tools.join("install.sh"), "#!/bin/sh\n").unwrap();
        fs::write(tools.join("services.sh"), "#!/bin/sh\n").unwrap();
        fs::write(tools.join("proxy.sh"), "#!/bin/sh\n").unwrap();

        super::cleanup_legacy_layout(&dir);

        assert!(!tools.exists(), "empty tools/ dir should be removed");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleanup_legacy_layout_preserves_user_files_and_directory() {
        let dir = temp_test_dir();
        let tools = dir.join("tools");
        fs::create_dir_all(&tools).unwrap();
        fs::write(tools.join("install.sh"), "#!/bin/sh\n").unwrap();
        let user_file = tools.join("my-custom.sh");
        fs::write(&user_file, "#!/bin/sh\n# user content\n").unwrap();

        super::cleanup_legacy_layout(&dir);

        assert!(
            !tools.join("install.sh").exists(),
            "known legacy file should be removed"
        );
        assert!(user_file.exists(), "user-placed file must be preserved");
        assert!(
            tools.exists(),
            "tools/ dir must remain when user files are present"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleanup_legacy_layout_skips_symlinks() {
        let dir = temp_test_dir();
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("scripts");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("install.sh"), "#!/bin/sh\nreal\n").unwrap();

        let tools = dir.join("tools");
        #[cfg(unix)]
        std::os::unix::fs::symlink("scripts", &tools).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir("scripts", &tools).unwrap();

        super::cleanup_legacy_layout(&dir);

        assert!(tools.is_symlink(), "symlinked tools/ must not be touched");
        assert!(real.join("install.sh").exists(), "real target untouched");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleanup_legacy_layout_no_op_when_tools_missing() {
        let dir = temp_test_dir();
        fs::create_dir_all(&dir).unwrap();

        // Should not panic when there is no tools/ to clean up.
        super::cleanup_legacy_layout(&dir);

        assert!(!dir.join("tools").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn codex_canonical_install_and_legacy_update_preserve_unmanaged_skills() {
        let _lock = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (name, value) in &self.0 {
                    unsafe {
                        match value {
                            Some(value) => std::env::set_var(name, value),
                            None => std::env::remove_var(name),
                        }
                    };
                }
            }
        }
        let _restore = Restore(
            ["HOME", "CODEX_HOME"]
                .into_iter()
                .map(|name| (name, std::env::var_os(name)))
                .collect(),
        );
        let home = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::set_var("CODEX_HOME", home.path().join(".agents"));
        }
        let roots = codex_skill_roots(home.path());
        assert_eq!(
            roots,
            vec![
                home.path().join(".agents/skills"),
                home.path().join(".codex/skills")
            ]
        );
        let content = SkillContent {
            skill_md: "fixture".into(),
            playbook: "server fixture".into(),
            post_install: String::new(),
            references: Vec::new(),
            install_sh: String::new(),
        };
        let package = |text: &str| RepoSkill {
            name: "nyxid".into(),
            files: vec![
                RepoSkillFile {
                    rel_path: "SKILL.md".into(),
                    content: text.into(),
                },
                RepoSkillFile {
                    rel_path: "references/post-install.md".into(),
                    content: "fixture reference".into(),
                },
            ],
        };
        for root in &roots {
            write_file(&root.join("personal/SKILL.md"), "user-owned skill").unwrap();
            let retired = RepoSkill {
                name: "retired-skill".into(),
                ..package("previously managed")
            };
            install_all_skills(root, &[package("initial fixture"), retired], &content).unwrap();
            assert!(root.join("retired-skill/SKILL.md").is_file());
        }
        assert!(
            skill_paths(AiToolTarget::Codex)
                .unwrap()
                .iter()
                .all(|(_, path)| path.is_file())
        );
        for root in &roots {
            install_all_skills(root, &[package("updated fixture")], &content).unwrap();
            assert!(!root.join("retired-skill").exists());
            let manifest: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(root.join(SKILLS_MANIFEST_FILE)).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest["skills"], serde_json::json!(["nyxid"]));
            assert_eq!(
                std::fs::read_to_string(root.join("nyxid/SKILL.md")).unwrap(),
                "updated fixture"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("personal/SKILL.md")).unwrap(),
                "user-owned skill"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("nyxid/references/playbook.md")).unwrap(),
                "server fixture"
            );
        }
    }

    #[test]
    fn substitute_urls_rewrites_all_known_hosts() {
        let content = format!(
            "api={DEFAULT_HOSTED_URL} dash={DEFAULT_HOSTED_DASHBOARD} \
             local_api=http://localhost:3001 local_dash=http://localhost:3000"
        );
        let out = substitute_urls(&content, "https://my.api", "https://my.dash");
        assert_eq!(
            out,
            "api=https://my.api dash=https://my.dash \
             local_api=https://my.api local_dash=https://my.dash"
        );
    }

    #[test]
    fn both_addresses_of_the_hosted_service_are_hosted() {
        for base in [
            "https://api.nyxid.ai",
            "https://api.nyxid.ai/",
            "https://nyx-api.chrono-ai.fun",
        ] {
            assert!(is_hosted(base), "{base}");
        }
        for base in ["https://nyxid.example", "https://api.nyxid.ai.example"] {
            assert!(!is_hosted(base), "{base}");
        }
    }

    #[test]
    fn substitute_urls_leaves_unrelated_text_untouched() {
        let out = substitute_urls("nothing to replace here", "https://x", "https://y");
        assert_eq!(out, "nothing to replace here");
    }

    #[test]
    fn resolve_base_url_trims_trailing_slashes_when_provided() {
        let url = resolve_base_url(&Some("https://api.example.com/".to_string())).unwrap();
        assert_eq!(url, "https://api.example.com");
    }

    #[test]
    fn resolve_base_url_accepts_http_scheme() {
        let url = resolve_base_url(&Some("http://localhost:3001".to_string())).unwrap();
        assert_eq!(url, "http://localhost:3001");
    }

    #[test]
    fn resolve_base_url_rejects_non_http_scheme() {
        let err = resolve_base_url(&Some("ftp://example.com".to_string())).unwrap_err();
        assert!(
            err.to_string().contains("http:// or https://"),
            "error was: {err}"
        );
    }

    #[test]
    fn shell_rc_path_maps_known_shells() {
        let home = Path::new("/tmp/home");
        assert_eq!(shell_rc_path(home, "zsh"), home.join(".zshrc"));
        // Unknown shells fall through to ~/.profile.
        assert_eq!(shell_rc_path(home, "tcsh"), home.join(".profile"));
    }

    #[test]
    fn shell_escape_double_quoted_escapes_backslashes_and_quotes() {
        let p = Path::new(r#"/a\b"c"#);
        assert_eq!(shell_escape_double_quoted(p), r#"/a\\b\"c"#);
    }

    #[test]
    fn cargo_path_is_configured_returns_false_when_absent() {
        let cargo_bin = Path::new("/home/u/.cargo/bin");
        let cargo_env = Path::new("/home/u/.cargo/env");
        assert!(!cargo_path_is_configured(
            "export PATH=\"/usr/local/bin:$PATH\"\n",
            cargo_bin,
            cargo_env
        ));
    }

    #[test]
    fn cargo_path_is_configured_matches_fish_add_path_marker() {
        let cargo_bin = Path::new("/home/u/.cargo/bin");
        let cargo_env = Path::new("/home/u/.cargo/env");
        assert!(cargo_path_is_configured(
            "fish_add_path /home/u/.cargo/bin\n",
            cargo_bin,
            cargo_env
        ));
    }

    #[test]
    fn cargo_setup_command_uses_fish_add_path_for_fish() {
        let cargo_bin = Path::new("/home/u/.cargo/bin");
        // For fish, env file existence is irrelevant.
        let cargo_env = Path::new("/home/u/.cargo/env");
        assert_eq!(
            cargo_setup_command("fish", cargo_bin, cargo_env),
            "fish_add_path \"/home/u/.cargo/bin\""
        );
    }

    #[test]
    fn cargo_setup_command_falls_back_to_export_when_env_missing() {
        // A path guaranteed not to exist forces the export-PATH branch
        // (the source-env branch requires cargo_env.exists()).
        let cargo_bin = Path::new("/nonexistent-nyx/.cargo/bin");
        let cargo_env = Path::new("/nonexistent-nyx/.cargo/env");
        assert_eq!(
            cargo_setup_command("bash", cargo_bin, cargo_env),
            "export PATH=\"/nonexistent-nyx/.cargo/bin:$PATH\""
        );
    }

    #[test]
    fn cargo_setup_rc_snippet_wraps_command_with_comment_header() {
        let cargo_bin = Path::new("/nonexistent-nyx/.cargo/bin");
        let cargo_env = Path::new("/nonexistent-nyx/.cargo/env");
        let snippet = cargo_setup_rc_snippet("bash", cargo_bin, cargo_env);
        assert_eq!(
            snippet,
            "\n# Cargo (Rust package manager) -- added by NyxID installer\n\
             export PATH=\"/nonexistent-nyx/.cargo/bin:$PATH\"\n"
        );
    }

    #[test]
    fn skill_paths_cursor_is_relative_project_rule() {
        // Cursor's path is a project-relative .mdc file, so it does not
        // depend on $HOME and is deterministic to assert.
        let paths = skill_paths(AiToolTarget::Cursor).unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].0, "rule");
        assert_eq!(paths[0].1, PathBuf::from(".cursor/rules/nyxid.mdc"));
    }

    #[tokio::test]
    async fn fetch_url_returns_body_on_success() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/llms.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_string("PLAYBOOK BODY"))
            .expect(1)
            .mount(&server)
            .await;

        let body = fetch_url(&format!("{}/llms.txt", server.uri()))
            .await
            .expect("200 should yield body");
        assert_eq!(body, "PLAYBOOK BODY");
    }

    #[tokio::test]
    async fn fetch_url_errors_on_non_success_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/missing"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let err = fetch_url(&format!("{}/missing", server.uri()))
            .await
            .expect_err("404 should be an error");
        assert!(err.to_string().contains("HTTP 404"), "error was: {err}");
    }

    #[tokio::test]
    async fn fetch_url_rejects_oversized_response() {
        let server = MockServer::start().await;
        // Body exceeds MAX_RESPONSE_BYTES (2 MiB) so the reqwest-derived
        // content-length trips the size guard regardless of header handling.
        let big = "x".repeat((MAX_RESPONSE_BYTES + 1) as usize);
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big))
            .mount(&server)
            .await;

        let err = fetch_url(&format!("{}/big", server.uri()))
            .await
            .expect_err("oversized response should be rejected");
        assert!(err.to_string().contains("too large"), "error was: {err}");
    }
}
