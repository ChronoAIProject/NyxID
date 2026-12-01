use crate::{
    api::ApiClient,
    cli::{ArchiveZohoSelection, AuthArgs, OutputFormat},
};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, IsTerminal, Write};

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Review {
    ConfirmationRequired {
        id: uuid::Uuid,
        confirmation: uuid::Uuid,
        filename: String,
        size: usize,
    },
    #[serde(untagged)]
    Receipt(Receipt),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Receipt {
    Succeeded { file_token: String },
    Uncertain,
    InProgress,
    Cancelled,
    ConfirmationRequired,
}

fn ask(
    selection: &ArchiveZohoSelection,
    filename: &str,
    size: usize,
    mut input: impl BufRead,
    mut terminal: impl Write,
) -> Result<bool> {
    // Escape even display-only provider metadata before it reaches a terminal.
    writeln!(
        terminal,
        "Source connection {:?}, account {:?}, folder {:?}, message {:?}, attachment {:?}",
        selection.source_connection_id,
        selection.account_id,
        selection.folder_id,
        selection.message_id,
        selection.attachment_id
    )?;
    writeln!(terminal, "File {filename:?} ({size} bytes)")?;
    writeln!(
        terminal,
        "Destination connection {:?}, Lark Drive folder {:?}",
        selection.destination_connection_id, selection.destination_folder_token
    )?;
    write!(terminal, "Archive this file in this folder? [y/N] ")?;
    terminal.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

pub(super) async fn run(selection: ArchiveZohoSelection, auth: AuthArgs) -> Result<()> {
    let mut api = ApiClient::from_auth_checked(&auth).await?;
    let review: Review = api.post("/zoho-lark-transfers/review", &selection).await?;
    let receipt = match review {
        Review::Receipt(receipt) => receipt,
        Review::ConfirmationRequired {
            id,
            confirmation,
            filename,
            size,
        } => {
            if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
                bail!(
                    "Open an interactive terminal to review the selected attachment and Drive folder"
                );
            }
            if ask(
                &selection,
                &filename,
                size,
                std::io::stdin().lock(),
                std::io::stderr().lock(),
            )? {
                api.post(
                    &format!("/zoho-lark-transfers/{id}/confirm"),
                    &serde_json::json!({ "confirmation": confirmation }),
                )
                .await?
            } else {
                Receipt::Cancelled
            }
        }
    };
    match auth.output {
        OutputFormat::Json => println!("{}", serde_json::to_string(&receipt)?),
        OutputFormat::Table => match receipt {
            Receipt::Succeeded { file_token } => {
                println!("Archived. Drive file token: {file_token}")
            }
            Receipt::Uncertain => println!(
                "Upload outcome uncertain. Inspect the destination folder before taking further action."
            ),
            Receipt::InProgress => println!(
                "Transfer in progress. Run the same command again to retrieve the receipt."
            ),
            Receipt::Cancelled => println!("Cancelled."),
            Receipt::ConfirmationRequired => println!("Transfer requires a new review."),
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_reviews_exact_resources_and_must_affirm() {
        let s = ArchiveZohoSelection {
            source_connection_id: "zoho-personal".into(),
            account_id: "100".into(),
            folder_id: "200".into(),
            message_id: "300".into(),
            attachment_id: "400".into(),
            destination_connection_id: "lark-personal".into(),
            destination_folder_token: "fldSelected".into(),
        };
        for (input, expected) in [("", false), ("no\n", false), ("yes\n", true)] {
            let mut terminal = Vec::new();
            assert_eq!(
                ask(&s, "test.pdf", 17, input.as_bytes(), &mut terminal).unwrap(),
                expected
            );
            let prompt = String::from_utf8(terminal).unwrap();
            for value in [
                "zoho-personal",
                "100",
                "200",
                "300",
                "400",
                "lark-personal",
                "fldSelected",
                "test.pdf",
                "17 bytes",
            ] {
                assert!(prompt.contains(value));
            }
        }
    }

    #[test]
    fn cli_serializes_only_known_receipt_fields() {
        for status in ["in_progress", "uncertain", "succeeded"] {
            let mut value = serde_json::json!({"status":status,"untrusted_extra":"discard"});
            if status == "succeeded" {
                value["file_token"] = "opaque".into();
            }
            let Review::Receipt(parsed) = serde_json::from_value(value).unwrap() else {
                panic!("expected receipt")
            };
            let projection = serde_json::to_value(parsed).unwrap();
            assert_eq!(
                projection.as_object().unwrap().len(),
                if status == "succeeded" { 2 } else { 1 }
            );
            assert_eq!(projection["status"], status);
        }
        let value = serde_json::json!({"status":"confirmation_required","id":uuid::Uuid::new_v4(),"confirmation":uuid::Uuid::new_v4(),"filename":"test.pdf","size":17});
        assert!(matches!(
            serde_json::from_value(value),
            Ok(Review::ConfirmationRequired { .. })
        ));
    }
}
