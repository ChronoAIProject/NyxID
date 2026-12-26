use std::{future::Future, pin::Pin};

use http::{Request, Response};

use crate::SettingsError;

/// Whether NyxID could have used a code or refresh token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The transport knows that the request never went out.
    NotSent,
    /// The request may have reached NyxID. Use this whenever in doubt.
    Unknown,
}

/// The result of one HTTP request.
pub type ResponseFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Response<Vec<u8>>, TransportError>> + Send + 'a>>;

/// Sends requests to the configured NyxID addresses, including the one for public keys.
///
/// Send each request once. Never follow redirects or log headers or bodies. Check TLS certificates.
/// Return the HTTP status even for errors. Stop reading and return [`TransportError::Unknown`] if
/// the body exceeds `limit` bytes. The library checks the length again.
pub trait Transport: Send + Sync {
    /// Send without blocking. Dropping the future on timeout must cancel the request.
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_>;
}

#[cfg(not(feature = "reqwest"))]
pub(crate) fn default_transport() -> Result<Box<dyn Transport>, SettingsError> {
    Err(SettingsError::Http)
}

#[cfg(feature = "reqwest")]
pub(crate) fn default_transport() -> Result<Box<dyn Transport>, SettingsError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .user_agent(concat!("nyxid-client/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| SettingsError::Http)?;
    Ok(Box::new(DefaultTransport(client)))
}

#[cfg(feature = "reqwest")]
struct DefaultTransport(reqwest::Client);

#[cfg(feature = "reqwest")]
impl Transport for DefaultTransport {
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        use TransportError::{NotSent, Unknown};
        Box::pin(async move {
            let request = request.try_into().map_err(|_| NotSent)?;
            let mut reply = self
                .0
                .execute(request)
                .await
                .map_err(|error| if error.is_connect() { NotSent } else { Unknown })?;
            let mut body = Vec::new();
            while let Some(chunk) = reply.chunk().await.map_err(|_| Unknown)? {
                if chunk.len() > limit - body.len() {
                    return Err(Unknown);
                }
                body.extend_from_slice(&chunk);
            }
            Response::builder()
                .status(reply.status())
                .body(body)
                .map_err(|_| Unknown)
        })
    }
}
