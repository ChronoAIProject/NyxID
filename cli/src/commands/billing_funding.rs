use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, Write};

use super::billing_support::{self as support, credits, decimal_pico};
use crate::{
    cli::{AuthArgs, BillingCommands, FundingLinkCommands, OutputFormat},
    org_resolver::resolve_org_id,
};

fn exact(raw: &str, positive: bool) -> Result<String> {
    let value = decimal_pico(raw)?;
    if positive && value == 0 {
        bail!("Credit amount must be positive");
    }
    Ok(credits(value))
}

fn confirm(message: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    let mut output = std::io::stderr().lock();
    write!(output, "{message} [y/N] ")?;
    output.flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        bail!("Operation cancelled");
    }
    Ok(())
}

fn print(value: &Value, output: OutputFormat) -> Result<()> {
    support::print(value, output, || {
        if let Some(rows) = value.get("links").and_then(Value::as_array) {
            support::table(
                &[
                    "ID",
                    "Organization",
                    "Donor",
                    "Status",
                    "Amount",
                    "Limit",
                    "Revision",
                    "Consent Revision",
                ],
                rows.iter().map(|row| {
                    [
                        "id",
                        "org_id",
                        "donor_user_id",
                        "status",
                        "replenish_amount",
                        "total_limit",
                        "revision",
                        "consent_revision",
                    ]
                    .into_iter()
                    .map(|key| support::text(&row[key]))
                    .collect()
                }),
            )
        } else if let Some(rows) = value.get("transfers").and_then(Value::as_array) {
            support::table(
                &["ID", "Destination", "Source", "Status", "Amount", "Created"],
                rows.iter().map(|row| {
                    [
                        "id",
                        "destination_owner_id",
                        "source_kind",
                        "status",
                        "amount",
                        "created_at",
                    ]
                    .into_iter()
                    .map(|key| support::text(&row[key]))
                    .collect()
                }),
            )
        } else if let Some(object) = value.as_object() {
            support::table(
                &["Field", "Value"],
                object
                    .iter()
                    .map(|(key, value)| vec![key.clone(), support::text(value)]),
            )
        } else {
            support::text(value)
        }
    })
}

pub async fn run(command: BillingCommands) -> Result<()> {
    match command {
        BillingCommands::TransferSources { org, auth } => {
            let mut api = support::human_api(&auth).await?;
            let id = resolve_org_id(&mut api, &org).await?;
            print(
                &api.get_value(&format!(
                    "/billing/transfers/sources?destination_org_id={id}"
                ))
                .await?,
                auth.output,
            )
        }
        BillingCommands::Transfer {
            to_org,
            source,
            grant_id,
            amount,
            idempotency_key,
            note,
            yes,
            auth,
        } => {
            let mut api = support::human_api(&auth).await?;
            let id = resolve_org_id(&mut api, &to_org).await?;
            let amount = exact(&amount, true)?;
            if source == "wallet" && decimal_pico(&amount)? % 10_000_000_000 != 0 {
                bail!("Purchased transfers require cent-aligned amounts");
            }
            if (source == "grant") != grant_id.is_some() {
                bail!("--grant-id is required only for grant transfers");
            }
            let key = idempotency_key.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            confirm(
                &format!(
                    "Contribute {amount} credits to {to_org}? Completed contributions belong to the organization."
                ),
                yes,
            )?;
            eprintln!("Transfer request key: {key}");
            let result: Value = api
                .post(
                    "/billing/transfers",
                    &json!({"destination_org_id":id,"source_kind":source,
                "source_grant_id":grant_id,"amount":amount,"idempotency_key":key,"note":note}),
                )
                .await?;
            print(&result, auth.output)
        }
        BillingCommands::TransferShow { id, auth } => {
            let mut api = support::human_api(&auth).await?;
            print(
                &api.get_value(&format!("/billing/transfers/{}", support::uuid(&id)?))
                    .await?,
                auth.output,
            )
        }
        BillingCommands::Transfers {
            owner_id,
            mine_only,
            period,
            page,
            per_page,
            auth,
        } => {
            let mut api = support::human_api(&auth).await?;
            let mut path =
                format!("/billing/transfers?period={period}&page={page}&per_page={per_page}");
            if let Some(owner) = owner_id {
                let id = resolve_org_id(&mut api, &owner).await?;
                if mine_only {
                    path.push_str(&format!("&destination_org_id={id}&mine_only=true"));
                } else {
                    path.push_str(&format!("&owner_id={id}"));
                }
            }
            print(&api.get_value(&path).await?, auth.output)
        }
        BillingCommands::FundingLink { command } => run_link(command).await,
        _ => bail!("Unsupported billing funding command"),
    }
}

async fn transition(
    auth: AuthArgs,
    id: String,
    action: &str,
    field: &str,
    revision: i64,
) -> Result<()> {
    let mut api = support::human_api(&auth).await?;
    let id = support::uuid(&id)?;
    let mut body = serde_json::Map::new();
    body.insert(field.into(), json!(revision));
    let result: Value = api
        .post(
            &format!("/billing/funding-links/{id}/{action}"),
            &Value::Object(body),
        )
        .await?;
    print(&result, auth.output)
}

async fn run_link(command: FundingLinkCommands) -> Result<()> {
    match command {
        FundingLinkCommands::Show {
            org,
            include_revoked,
            auth,
        } => {
            let mut api = support::human_api(&auth).await?;
            let mut path = if let Some(org) = org {
                format!(
                    "/billing/funding-links?owner_id={}",
                    resolve_org_id(&mut api, &org).await?
                )
            } else {
                "/billing/funding-links".into()
            };
            if include_revoked {
                path.push_str(if path.contains('?') {
                    "&include_revoked=true"
                } else {
                    "?include_revoked=true"
                });
            }
            print(&api.get_value(&path).await?, auth.output)
        }
        FundingLinkCommands::Set {
            org,
            link_id,
            expected_revision,
            sources,
            threshold,
            amount,
            total_limit,
            period,
            period_limit,
            expires_at,
            cooldown_secs,
            attach_now,
            yes,
            auth,
        } => {
            let mut api = support::human_api(&auth).await?;
            let org_id = resolve_org_id(&mut api, &org).await?;
            let amount = exact(&amount, true)?;
            let threshold = exact(&threshold, false)?;
            let total_limit = exact(&total_limit, true)?;
            let period_limit = period_limit.map(|limit| exact(&limit, true)).transpose()?;
            if sources.iter().any(|kind| kind == "wallet")
                && decimal_pico(&amount)? % 10_000_000_000 != 0
            {
                bail!("Purchased contributions require increments of 0.01 credits");
            }
            if sources.is_empty() {
                bail!("Select one or more funding sources");
            }
            confirm(
                &format!(
                    "Authorize contributions of {amount} credits to {org}, subject to a lifetime maximum of {total_limit} credits?"
                ),
                yes,
            )?;
            let body = json!({"org_id":org_id,"expected_revision":expected_revision,"allowed_source_kinds":sources,
                "threshold":threshold,"replenish_amount":amount,"total_limit":total_limit,"period_kind":period,
                "period_limit":period_limit,"expires_at":expires_at,"cooldown_secs":cooldown_secs,"attach_now":attach_now,"consent_confirmed":true});
            let result: Value = if let Some(id) = link_id {
                api.put(
                    &format!("/billing/funding-links/{}", support::uuid(&id)?),
                    &body,
                )
                .await?
            } else {
                api.post("/billing/funding-links", &body).await?
            };
            print(&result, auth.output)
        }
        FundingLinkCommands::Attach {
            id,
            expected_consent_revision,
            yes,
            auth,
        } => {
            confirm("Accept this version of the personal funding offer?", yes)?;
            transition(
                auth,
                id,
                "attach",
                "expected_consent_revision",
                expected_consent_revision,
            )
            .await
        }
        FundingLinkCommands::Pause {
            id,
            expected_revision,
            auth,
        } => transition(auth, id, "pause", "expected_revision", expected_revision).await,
        FundingLinkCommands::Resume {
            id,
            expected_revision,
            yes,
            auth,
        } => {
            confirm(
                "Resume automatic personal contributions under the saved terms?",
                yes,
            )?;
            transition(auth, id, "resume", "expected_revision", expected_revision).await
        }
        FundingLinkCommands::Revoke {
            id,
            expected_revision,
            auth,
        } => {
            transition(
                auth,
                id,
                "disconnect",
                "expected_revision",
                expected_revision,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn exact_credits_preserve_picocredit_precision() {
        assert_eq!(exact("1.000000000001", true).unwrap(), "1.000000000001");
        assert!(exact("1.0000000000001", true).is_err());
        assert!(exact("0", true).is_err());
        assert_eq!(decimal_pico("1.01").unwrap() % 10_000_000_000, 0);
        assert_ne!(decimal_pico("1.001").unwrap() % 10_000_000_000, 0);
    }

    #[test]
    fn funding_cli_carries_consent_revision_and_scope() {
        let parsed = Cli::try_parse_from([
            "nyxid",
            "billing",
            "funding-link",
            "attach",
            "link",
            "--expected-consent-revision",
            "7",
            "--yes",
            "--output",
            "json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Commands::Billing {
                command: BillingCommands::FundingLink {
                    command: FundingLinkCommands::Attach {
                        expected_consent_revision: 7,
                        yes: true,
                        ..
                    }
                }
            }
        ));
        assert!(
            Cli::try_parse_from(["nyxid", "billing", "funding-link", "attach", "link"]).is_err()
        );
        assert!(Cli::try_parse_from(["nyxid", "billing", "transfers", "--mine-only"]).is_err());
        assert!(
            Cli::try_parse_from([
                "nyxid",
                "billing",
                "transfer-show",
                "12345678-1234-1234-1234-123456789abc",
                "--output",
                "json"
            ])
            .is_ok()
        );

        assert!(
            Cli::try_parse_from([
                "nyxid",
                "billing",
                "funding-link",
                "list",
                "--include-revoked"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "nyxid",
                "billing",
                "funding-link",
                "update",
                "--org",
                "org",
                "--id",
                "link",
                "--sources",
                "grant,wallet",
                "--threshold",
                "10",
                "--amount",
                "20",
                "--total-limit",
                "100",
                "--yes"
            ])
            .is_err()
        );
    }
}
