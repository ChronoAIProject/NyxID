use std::time::Duration;

use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    transport::smtp::authentication::Credentials,
};
use url::Url;
use zeroize::Zeroizing;

use crate::config::AppConfig;

const SEND_DEADLINE: Duration = Duration::from_secs(10);

fn settings(config: &AppConfig) -> Option<(&str, &str)> {
    if config.auto_verify_email {
        return None;
    }
    let host = config.smtp_host.as_deref()?.trim();
    let sender = config.smtp_from_address.as_deref()?.trim();
    (!host.is_empty() && !sender.is_empty()).then_some((host, sender))
}

pub(crate) fn enabled(config: &AppConfig) -> bool {
    settings(config).is_some()
}

fn verification_link(
    frontend: &str,
    token: &str,
    from_mobile: bool,
    offer_id: Option<uuid::Uuid>,
) -> Option<Url> {
    let mut url = Url::parse(frontend)
        .ok()?
        .join("/verify-email/confirm")
        .ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    // Keep the credential out of request URLs and server access logs.
    let mut fragment = url::form_urlencoded::Serializer::new(String::new());
    fragment.append_pair("token", token);
    if let Some(id) = offer_id {
        fragment.append_pair("offer_id", &id.to_string());
    }
    if from_mobile {
        fragment.append_pair("from", "mobile");
    }
    url.set_fragment(Some(&fragment.finish()));
    Some(url)
}

pub(crate) fn dispatch(
    shutdown: &super::shutdown::Runtime,
    config: &AppConfig,
    recipient: String,
    token: Zeroizing<String>,
    from_mobile: bool,
    offer_id: Option<uuid::Uuid>,
) {
    let Some((host, sender)) = settings(config) else {
        return;
    };
    let Some(link) = verification_link(&config.frontend_url, &token, from_mobile, offer_id) else {
        tracing::warn!("Invalid frontend URL for registration verification delivery");
        return;
    };
    let message = (|| {
        Message::builder()
            .from(sender.parse().ok()?)
            .to(recipient.parse().ok()?)
            .subject("Verify your NyxID email address")
            .body(format!("Confirm your NyxID email address using the following link. It expires in 24 hours.\n\n{link}\n\nIf you did not create a NyxID account, you can ignore this message."))
            .ok()
    })();
    let Some(message) = message else {
        tracing::warn!("Could not construct registration verification email");
        return;
    };

    let port = config.smtp_port.unwrap_or(587);
    let transport = match port {
        // Development Mailpit listener. Never send credentials over this path.
        1025 if config.is_development() => Ok(
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
        ),
        465 => AsyncSmtpTransport::<Tokio1Executor>::relay(host),
        _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host),
    };
    let Ok(mut transport) = transport else {
        tracing::warn!("Invalid SMTP configuration for registration verification delivery");
        return;
    };
    if !(port == 1025 && config.is_development()) {
        match (
            config.smtp_username.as_deref().filter(|s| !s.is_empty()),
            config.smtp_password.as_deref().filter(|s| !s.is_empty()),
        ) {
            (Some(username), Some(password)) => {
                transport = transport
                    .credentials(Credentials::new(username.to_owned(), password.to_owned()));
            }
            (None, None) => {}
            _ => {
                tracing::warn!(
                    "Incomplete SMTP credentials for registration verification delivery"
                );
                return;
            }
        }
    }
    let transport = transport.port(port).timeout(Some(SEND_DEADLINE)).build();
    shutdown.spawn(async move {
        if !deliver(&transport, message).await {
            // Relay responses can include mailbox addresses. Log an event only.
            tracing::warn!("Registration verification email delivery failed");
        }
    });
}

pub(super) async fn deliver(
    transport: &AsyncSmtpTransport<Tokio1Executor>,
    message: Message,
) -> bool {
    matches!(
        tokio::time::timeout(SEND_DEADLINE, transport.send(message)).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::verification_link;

    #[test]
    fn offer_return_uses_only_the_verification_fragment() {
        let id = uuid::Uuid::new_v4();
        let url =
            verification_link("https://studio.example.test/", "fixture", false, Some(id)).unwrap();
        assert_eq!(url.path(), "/verify-email/confirm");
        assert!(url.query().is_none());
        assert_eq!(
            url.fragment().unwrap(),
            format!("token=fixture&offer_id={id}")
        );
    }

    #[test]
    fn puts_verifier_in_the_fragment_on_the_configured_origin() {
        let url = verification_link("https://studio.example.test/", "fixture", true, None).unwrap();
        assert_eq!(
            url.as_str(),
            "https://studio.example.test/verify-email/confirm#token=fixture&from=mobile"
        );
        assert!(url.query().is_none());
        assert!(
            verification_link("https://user@studio.example.test/", "fixture", false, None)
                .is_none()
        );
    }
}
