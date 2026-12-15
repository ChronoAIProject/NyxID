mod machine_updater;
use commands::update_attestation;
mod api;
mod auth;
mod browser;
mod cli;
mod clipboard;
mod commands;
mod credential_guidance;
mod error_format;
mod net_diagnostics;
pub mod node;
pub mod org_resolver;
mod output;
mod skill_self_heal;
mod telemetry;
#[cfg(test)]
mod test_support;
mod tls;
#[cfg(unix)]
#[path = "commands/update_attestation/trusted_directory.rs"]
mod trusted_directory;
mod update_check;
mod wizard;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches};

use crate::cli::{Cli, Commands};

fn main() {
    // rustls-native-certs 0.8 treats empty SSL_CERT_FILE as a selected path.
    // Normalize empty CA variables before Tokio or any other worker starts.
    for name in ["NYXID_CA_CERT", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if std::env::var_os(name).is_some_and(|value| value.is_empty()) {
            // SAFETY: this is the single-threaded process entry point, before
            // runtime construction, tracing, TLS, or any other initialization.
            unsafe {
                std::env::remove_var(name);
            }
        }
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("create CLI runtime")
        .block_on(run_main());
}

async fn run_main() {
    // Pick a rustls CryptoProvider explicitly. With both `aws_lc_rs` and `ring`
    // enabled via feature unification (sigstore vs quinn/etc.), rustls cannot
    // auto-select and panics on first TLS use. See issue #696.
    install_rustls_crypto_provider();

    // `--output` is flattened into many subcommands, so this best-effort
    // pre-parse only controls final error formatting. Clap remains the source
    // of truth for command parsing and success-path output.
    let json_output_from_argv = error_format::detect_json_output_from_argv();

    // Wrap all work so we can emit one telemetry event with exit code
    // and duration after dispatch returns, regardless of success.
    let start = std::time::Instant::now();
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    // Local observation must precede telemetry, update checks and skill repair.
    if matches!(
        cli.command,
        Commands::Node {
            command: cli::NodeCommands::CustodyProbe
        }
    ) {
        node::custody::worker();
    }
    let profile = selected_profile(&matches);

    // Only an explicit choice for this saved account/deployment can admit an
    // event. Account permission is fetched afresh after the command finishes.
    let mut tele_client = if matches!(cli.command, Commands::Telemetry { .. }) {
        None
    } else {
        telemetry::TelemetryClient::init(profile.as_deref())
    };

    let (group, sub) = command_names(&cli.command);

    // Best-effort: detect partially-installed skills (caused by older CLI
    // binaries that predate per-topic references) and refresh them before the
    // user's command runs. Failures here never block the command.
    skill_self_heal::maybe_self_heal(&cli.command).await;

    let update_notice = update_check::start_update_notice(&cli.command);
    let result = run(cli).await;

    if let Some(client) = tele_client.as_mut() {
        client
            .track(telemetry::CliEvent::CommandInvoked {
                command_group: group,
                subcommand: sub,
                exit_code: match &result {
                    Ok(()) => 0,
                    Err(error) => error
                        .downcast_ref::<commands::nyxbot::OutcomeExit>()
                        .map(|outcome| outcome.0)
                        .unwrap_or(1),
                },
                duration_ms: start.elapsed().as_millis() as u64,
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
            })
            .await;
    }

    if result.is_ok() {
        update_check::maybe_print_update_notice(update_notice).await;
    }

    if let Err(e) = result {
        if let Some(outcome) = e.downcast_ref::<commands::nyxbot::OutcomeExit>() {
            std::process::exit(outcome.0);
        }
        if let Some(refusal) = e.downcast_ref::<commands::update::ManagedInstallRefusal>() {
            if refusal.json || json_output_from_argv {
                println!("{}", error_format::render_error(&e, true));
            } else {
                eprintln!("{}", error_format::render_error(&e, false));
            }
            std::process::exit(1);
        }
        if let Some(error) = e.downcast_ref::<auth::login_exchange::LoginFailure>() {
            if json_output_from_argv {
                println!("{}", error.json());
            } else {
                eprintln!("{}", error.text());
            }
            std::process::exit(error.kind.exit_code());
        }
        if let Some(error) = e.downcast_ref::<auth::login_exchange::LoginError>() {
            if json_output_from_argv {
                println!("{}", error.json());
            } else {
                eprintln!("{error}");
            }
            std::process::exit(error.exit_code());
        }
        if let Some(readiness) = e.downcast_ref::<commands::admin_tools::PendingReadiness>() {
            // The command already emitted the complete structured readiness report.
            std::process::exit(readiness.exit_code);
        }
        eprintln!("{}", error_format::render_error(&e, json_output_from_argv));
        // 3: a human must log in again; 4: renewal outcome unknown, retry later.
        let code = if e.downcast_ref::<auth::ReauthRequired>().is_some()
            || e.downcast_ref::<commands::whoami::SavedAgentKeyRejected>()
                .is_some()
        {
            3
        } else if e.downcast_ref::<auth::RefreshUnavailable>().is_some() {
            4
        } else {
            1
        };
        std::process::exit(code);
    }
}

fn install_rustls_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return;
    }
    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_err()
    {
        // Another thread won the race. Either way, a default is now installed.
        debug_assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }
}

fn selected_profile(matches: &clap::ArgMatches) -> Option<String> {
    matches
        .try_get_one::<String>("profile")
        .ok()
        .flatten()
        .cloned()
        .or_else(|| {
            matches
                .subcommand()
                .and_then(|(_, child)| selected_profile(child))
        })
}

fn command_names(command: &Commands) -> (&'static str, &'static str) {
    match command {
        Commands::Nyxbot { .. } => ("nyxbot", "subcommand"),
        Commands::Login(_) => ("auth", "login"),
        Commands::Logout(_) => ("auth", "logout"),
        Commands::Register(_) => ("auth", "register"),
        Commands::VerifyEmail(_) => ("auth", "verify_email"),
        Commands::ForgotPassword(_) => ("auth", "forgot_password"),
        Commands::ResetPassword(_) => ("auth", "reset_password"),
        Commands::Whoami(_) => ("user", "whoami"),
        Commands::Status(_) => ("user", "status"),
        Commands::Connect(_) => ("service", "connect"),
        Commands::Doctor(_) => ("cli", "doctor"),
        Commands::Profile { .. } => ("user", "profile"),
        Commands::Mfa { .. } => ("user", "mfa"),
        Commands::Session { .. } => ("user", "session"),
        Commands::Catalog { .. } => ("catalog", "subcommand"),
        Commands::Tools { .. } => ("tools", "subcommand"),
        Commands::Keys(_) => ("service", "list"),
        Commands::Service { .. } => ("service", "subcommand"),
        Commands::Pool { .. } => ("pool", "subcommand"),
        Commands::Monitoring { .. } => ("monitoring", "subcommand"),
        Commands::Trigger { .. } => ("trigger", "subcommand"),
        Commands::Models { .. } => ("models", "subcommand"),
        Commands::Billing { .. } => ("billing", "subcommand"),
        Commands::Provider { .. } => ("provider", "subcommand"),
        Commands::ApiKey { .. } => ("api_key", "subcommand"),
        Commands::Org { .. } => ("org", "subcommand"),
        Commands::Node { .. } => ("node", "subcommand"),
        Commands::Device { .. } => ("device", "subcommand"),
        Commands::NodeCredential { .. } => ("node_credential", "subcommand"),
        Commands::Proxy { .. } => ("proxy", "subcommand"),
        Commands::Public { .. } => ("public", "subcommand"),
        Commands::Ssh(_) => ("ssh", "subcommand"),
        Commands::Openclaw { .. } => ("openclaw", "subcommand"),
        Commands::Mcp { .. } => ("mcp", "subcommand"),
        Commands::Notification { .. } => ("notification", "subcommand"),
        Commands::Oauth { .. } => ("oauth", "subcommand"),
        Commands::Approval { .. } => ("approval", "subcommand"),
        Commands::Endpoint { .. } => ("endpoint", "subcommand"),
        Commands::ExternalKey { .. } => ("external_key", "subcommand"),
        Commands::ServiceAccount { .. } => ("service_account", "subcommand"),
        Commands::DeveloperApp { .. } => ("developer_app", "subcommand"),
        Commands::AiSetup { .. } => ("ai_setup", "subcommand"),
        Commands::Update(_) => ("cli", "update"),
        Commands::ChannelBot { .. } => ("channel_bot", "subcommand"),
        Commands::ChannelEvent { .. } => ("channel_event", "subcommand"),
        Commands::Admin { .. } => ("admin", "subcommand"),
        Commands::Telemetry { .. } => ("telemetry", "subcommand"),
        Commands::Oracle { .. } => ("oracle", "subcommand"),
        Commands::Repo(_) => ("repo", "repo"),
        Commands::Pairing { .. } => ("pairing", "subcommand"),
        Commands::Info => ("repo", "info"),
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Login(args) => auth::run_login(args).await,
        Commands::Logout(args) => {
            auth::run_logout(&args.resolved_base_url()?, args.profile.as_deref()).await
        }

        // C1-C4: Auth flows (unauthenticated)
        Commands::Register(args) => commands::auth_flows::run_register(args).await,
        Commands::VerifyEmail(args) => commands::auth_flows::run_verify_email(args).await,
        Commands::ForgotPassword(args) => commands::auth_flows::run_forgot_password(args).await,
        Commands::ResetPassword(args) => commands::auth_flows::run_reset_password(args).await,

        Commands::Whoami(auth) => {
            let mut api = api::ApiClient::from_auth_checked(&auth).await?;
            commands::whoami::run(&mut api, auth.output).await
        }
        Commands::Status(auth) => {
            let mut api = api::ApiClient::from_auth_checked(&auth).await?;
            commands::status::run(&mut api, auth.output).await
        }
        Commands::Connect(args) => commands::connect::run(args).await,
        Commands::Doctor(args) => commands::doctor::run(args).await,

        // C5, I1-I3: Profile
        Commands::Profile { command } => commands::profile::run(command).await,

        // C6: MFA
        Commands::Mfa { command } => commands::mfa::run(command).await,

        // C7: Sessions
        Commands::Session { command } => commands::session::run(command).await,

        Commands::Catalog { command } => commands::catalog::run(command).await,
        Commands::Tools { command } => commands::catalog_tools::run_tools(command).await,
        Commands::Keys(auth) => commands::service::run(cli::ServiceCommands::List { auth }).await,
        Commands::Service { command } => commands::service::run(command).await,
        Commands::Pool { command } => commands::pool::run(command).await,
        Commands::Monitoring { command } => commands::monitoring::run(command).await,
        Commands::Nyxbot { command } => commands::nyxbot::run(command).await,
        Commands::Trigger { command } => commands::trigger::run(command).await,
        Commands::Models { command } => commands::models::run(command).await,
        Commands::Billing { command } => commands::billing::run(command).await,
        Commands::Provider { command } => commands::provider::run(command).await,
        Commands::ApiKey { command } => commands::api_key::run(command).await,
        Commands::Org { command } => commands::org::run(command).await,
        Commands::Node { command } => commands::node::run(command).await,
        Commands::Device { command } => commands::device::run(command).await,
        Commands::NodeCredential { command } => commands::node_credential::run(command).await,

        // C8-C10: Proxy
        Commands::Proxy { command } => commands::proxy::run(command).await,
        Commands::Public { command } => commands::public::run(command).await,

        Commands::Ssh(ssh) => commands::ssh::run(ssh).await,
        Commands::Openclaw { command } => commands::openclaw::run(command).await,
        Commands::Mcp { command } => commands::mcp::run(command).await,

        // I11-I14: Notifications
        Commands::Notification { command } => commands::notification::run(command).await,

        Commands::Oauth { command } => commands::oauth::run(command).await,

        // I15-I20: Approvals
        Commands::Approval { command } => commands::approval::run(command).await,

        // I24: Endpoints
        Commands::Endpoint { command } => commands::endpoint::run(command).await,

        // I25-I26: External keys
        Commands::ExternalKey { command } => commands::external_key::run(command).await,

        // SUP-030: Service accounts (admin + org-admin)
        Commands::ServiceAccount { command } => commands::service_account::run(command).await,

        // SUP-030: Developer OAuth apps (personal + org-admin)
        Commands::DeveloperApp { command } => commands::developer_app::run(command).await,

        // AI skill setup
        Commands::AiSetup { command } => commands::ai_setup::run(command).await,

        // Self-update CLI + skills
        Commands::Update(args) => commands::update::run(args).await,

        // Channel bot relay
        Commands::ChannelBot { command } => commands::channel_bot::run(command).await,

        // HTTP Event Gateway (device events)
        Commands::ChannelEvent { command } => commands::channel_event::run(command).await,

        // Admin-only operations
        Commands::Admin { command } => commands::admin::run(command).await,

        // Telemetry (consent editor; also docs/TELEMETRY.md §3)
        Commands::Telemetry { command, profile } => {
            commands::telemetry::run(command, profile.as_deref()).await
        }

        Commands::Oracle { command } => commands::oracle::run(command).await,

        // Project links
        Commands::Repo(args) => commands::repo::run_repo(args).await,
        Commands::Pairing { command } => commands::pairing::run(command).await,
        Commands::Info => commands::repo::run_info().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn command_names_maps_auth_commands() {
        let login = Cli::parse_from(["nyxid", "login"]);
        assert_eq!(command_names(&login.command), ("auth", "login"));

        let logout = Cli::parse_from(["nyxid", "logout"]);
        assert_eq!(command_names(&logout.command), ("auth", "logout"));

        let whoami = Cli::parse_from(["nyxid", "whoami"]);
        assert_eq!(command_names(&whoami.command), ("user", "whoami"));
    }

    #[test]
    fn command_names_maps_utility_commands() {
        let update = Cli::parse_from(["nyxid", "update", "--check"]);
        assert_eq!(command_names(&update.command), ("cli", "update"));

        let info = Cli::parse_from(["nyxid", "info"]);
        assert_eq!(command_names(&info.command), ("repo", "info"));

        let doctor = Cli::parse_from(["nyxid", "doctor"]);
        assert_eq!(command_names(&doctor.command), ("cli", "doctor"));
    }

    #[test]
    fn selected_profile_uses_real_nested_command_matches() {
        let _guard = crate::test_support::env_lock().lock().unwrap();
        let previous = std::env::var_os("NYXID_PROFILE");
        // SAFETY: all environment-mutating tests hold the shared mutex.
        unsafe {
            std::env::remove_var("NYXID_PROFILE");
        }
        for args in [
            vec!["nyxid", "whoami", "--profile", "work"],
            vec!["nyxid", "service", "list", "--profile", "work"],
            vec!["nyxid", "mfa", "status", "--profile", "work"],
            vec!["nyxid", "telemetry", "--profile", "work", "status"],
            vec!["nyxid", "telemetry", "status", "--profile", "work"],
        ] {
            let matches = Cli::command().try_get_matches_from(args.clone()).unwrap();
            assert_eq!(
                selected_profile(&matches).as_deref(),
                Some("work"),
                "{args:?}"
            );
        }
        let matches = Cli::command()
            .try_get_matches_from(["nyxid", "whoami"])
            .unwrap();
        assert_eq!(selected_profile(&matches), None);
        unsafe {
            std::env::set_var("NYXID_PROFILE", "environment");
        }
        for args in [
            vec!["nyxid", "whoami"],
            vec!["nyxid", "service", "list"],
            vec!["nyxid", "telemetry", "status"],
        ] {
            let matches = Cli::command().try_get_matches_from(args).unwrap();
            assert_eq!(selected_profile(&matches).as_deref(), Some("environment"));
        }
        let matches = Cli::command()
            .try_get_matches_from(["nyxid", "telemetry", "status", "--profile", "explicit"])
            .unwrap();
        assert_eq!(selected_profile(&matches).as_deref(), Some("explicit"));
        unsafe {
            match previous {
                Some(value) => std::env::set_var("NYXID_PROFILE", value),
                None => std::env::remove_var("NYXID_PROFILE"),
            }
        }
    }

    #[test]
    fn login_callback_conflicts_with_other_login_modes() {
        for mode in [
            "--password",
            "--device",
            "--agent-key",
            "--code",
            "--no-wait",
        ] {
            let err = match Cli::try_parse_from(["nyxid", "login", "--callback", mode]) {
                Ok(_) => panic!("--callback must conflict with {mode}"),
                Err(err) => err,
            };
            assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn login_accepts_callback_and_clipboard_flags() {
        for flag in ["-c", "--clipboard"] {
            let cli = Cli::parse_from(["nyxid", "login", "--callback", flag]);
            let Commands::Login(args) = cli.command else {
                panic!("login");
            };
            assert!(args.callback);
            assert!(args.clipboard);
        }
    }

    #[tokio::test]
    async fn login_callback_rejects_json_output_and_resume_before_dispatch() {
        for args in [
            vec!["nyxid", "login", "--callback", "--output", "json"],
            vec!["nyxid", "login", "--callback", "resume", "request-id"],
        ] {
            let cli = Cli::parse_from(args);
            let Commands::Login(args) = cli.command else {
                panic!("login");
            };
            let error = auth::run_login(args)
                .await
                .expect_err("incompatible callback mode");
            assert_eq!(
                error.to_string(),
                "--callback cannot be combined with --output json or login resume."
            );
        }
    }

    #[test]
    fn login_clipboard_conflicts_with_password_and_code() {
        for flag in ["-c", "--clipboard"] {
            for mode in ["--password", "--code"] {
                let error = match Cli::try_parse_from(["nyxid", "login", flag, mode]) {
                    Ok(_) => panic!("{flag} must conflict with {mode}"),
                    Err(error) => error,
                };
                assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
            }
        }
    }

    #[test]
    fn login_device_and_password_conflict() {
        let err = match Cli::try_parse_from(["nyxid", "login", "--password", "--device"]) {
            Ok(_) => panic!("--device and --password must conflict"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}
