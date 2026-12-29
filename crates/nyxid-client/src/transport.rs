use std::{future::Future, pin::Pin};

use http::{Request, Response};

use crate::{NoAnswer, SettingsError};

/// The result of one HTTP request.
pub type ResponseFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Response<Vec<u8>>, NoAnswer>> + Send + 'a>>;

/// Sends requests to the configured NyxID addresses, including the one for public keys.
///
/// Send each request once, with the headers that it has. Never follow redirects or log headers or
/// bodies. Check TLS certificates. Return the HTTP status even for errors.
///
/// Return [`NoAnswer::Name`], [`NoAnswer::Connection`] or [`NoAnswer::Tls`] only if the request
/// certainly never went out, because an app then sends the same code or refresh token again. In doubt,
/// return [`NoAnswer::Lost`]. If the body exceeds `limit` bytes, stop reading and return
/// [`NoAnswer::Status`]. The library checks the length again.
///
/// In a web page use `on_page` to wrap Fetch. Keep JavaScript values inside the local
/// future so the transport itself stays `Send + Sync`.
pub trait Transport: Send + Sync {
    /// Capture tracing metadata from the caller that starts a shared key refresh.
    /// The extensions are local to the HTTP request. The background task calls
    /// [`Self::send`] even if the initiating caller stops waiting.
    fn key_request_context(&self) -> http::Extensions {
        http::Extensions::new()
    }

    /// Send without blocking. Dropping the future on timeout must cancel the request.
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_>;
}

/// Run a Fetch future on the JavaScript thread and return a [`Send`] future to the caller.
///
/// Dropping the returned future wakes the local task to drop `work`. Keep an
/// `AbortController` guard in `work` to abort Fetch on drop. If the task ends without
/// an answer, the caller gets [`NoAnswer::Lost`].
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn on_page(
    work: impl Future<Output = Result<Response<Vec<u8>>, NoAnswer>> + 'static,
) -> ResponseFuture<'static> {
    let answer = crate::platform::run_local(work);
    Box::pin(async move { answer.await.unwrap_or(Err(NoAnswer::Lost)) })
}

#[cfg(not(feature = "reqwest"))]
pub(crate) fn default_transport() -> Result<Box<dyn Transport>, SettingsError> {
    Err(SettingsError::Http)
}

#[cfg(feature = "reqwest")]
pub(crate) fn default_transport() -> Result<Box<dyn Transport>, SettingsError> {
    let transport = built_in::BuiltIn::new(built_in::IDLE).map_err(|_| SettingsError::Http)?;
    Ok(Box::new(transport))
}

#[cfg(feature = "reqwest")]
mod built_in {
    use std::{error::Error, io, net::SocketAddr, sync::Arc, time::Duration};

    use reqwest::dns::{Addrs, Name, Resolve, Resolving};

    use super::*;

    /// How long an idle connection stays open. If the other side closes it first, a question that is
    /// just on its way gets no answer. Servers and load balancers usually wait for 60 seconds or longer,
    /// so half of that leaves room.
    pub const IDLE: Duration = Duration::from_secs(30);

    pub struct BuiltIn(reqwest::Client);

    impl BuiltIn {
        pub fn new(idle: Duration) -> reqwest::Result<Self> {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .no_proxy()
                .pool_idle_timeout(idle)
                .dns_resolver(Arc::new(Names))
                .build()?;
            Ok(Self(client))
        }
    }

    impl Transport for BuiltIn {
        fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
            Box::pin(async move {
                let request = request.try_into().map_err(|_| NoAnswer::Connection)?;
                let mut reply = self.0.execute(request).await.map_err(|error| why(&error))?;
                let mut body = Vec::new();
                while let Some(chunk) = reply.chunk().await.map_err(|_| NoAnswer::Lost)? {
                    if chunk.len() > limit - body.len() {
                        return Err(NoAnswer::Status(reply.status()));
                    }
                    body.extend_from_slice(&chunk);
                }
                let mut response = Response::new(body);
                *response.status_mut() = reply.status();
                #[cfg(feature = "device-sign-in")]
                if let Some(delay) = reply.headers().get(http::header::RETRY_AFTER) {
                    response
                        .headers_mut()
                        .insert(http::header::RETRY_AFTER, delay.clone());
                }
                Ok(response)
            })
        }
    }

    /// Looks names up in the way of the operating system, and says if that failed.
    struct Names;

    #[derive(Debug, thiserror::Error)]
    #[error("the name has no address")]
    struct NoAddress;

    impl Resolve for Names {
        fn resolve(&self, name: Name) -> Resolving {
            Box::pin(async move {
                let found = tokio::net::lookup_host((name.as_str(), 0)).await;
                let found: Vec<SocketAddr> = found.map_err(|_| NoAddress)?.collect();
                if found.is_empty() {
                    return Err(NoAddress.into());
                }
                Ok(Box::new(found.into_iter()) as Addrs)
            })
        }
    }

    fn why(error: &reqwest::Error) -> NoAnswer {
        if !error.is_connect() {
            return NoAnswer::Lost;
        }
        let mut cause = error.source();
        while let Some(error) = cause {
            if error.is::<NoAddress>() {
                return NoAnswer::Name;
            }
            if let Some(error) = error.downcast_ref::<io::Error>() {
                // The operating system numbers what stops a connection. A handshake that fails has no
                // such number.
                return match error.raw_os_error() {
                    Some(_) => NoAnswer::Connection,
                    None => NoAnswer::Tls,
                };
            }
            cause = error.source();
        }
        NoAnswer::Connection
    }

    #[cfg(test)]
    mod tests {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        use super::*;

        #[tokio::test]
        async fn a_name_without_an_address_is_known() {
            // No name may have a part that long, so this asks nobody.
            let address = format!("http://{}.test/", "a".repeat(64));
            let request = Request::get(address).body(Vec::new()).unwrap();
            let answer = BuiltIn::new(IDLE).unwrap().send(request, 100).await;
            assert_eq!(answer.unwrap_err(), NoAnswer::Name);
        }

        #[tokio::test]
        async fn a_connection_that_was_idle_for_too_long_is_not_used_again() {
            const ANSWER: &[u8] = b"HTTP/1.1 204 No Content\r\n\r\n";
            for (idle, expected) in [(Duration::from_millis(50), 2), (IDLE, 1)] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = format!("http://{}/", listener.local_addr().unwrap());
                let connections = Arc::new(AtomicUsize::new(0));
                let count = connections.clone();
                tokio::spawn(async move {
                    while let Ok((mut stream, _)) = listener.accept().await {
                        count.fetch_add(1, Ordering::SeqCst);
                        tokio::spawn(async move {
                            while stream.read(&mut [0; 1024]).await.is_ok_and(|read| read > 0) {
                                stream.write_all(ANSWER).await.unwrap();
                            }
                        });
                    }
                });
                let client = BuiltIn::new(idle).unwrap();
                for _ in 0..2 {
                    let request = Request::get(&address).body(Vec::new()).unwrap();
                    client.send(request, 100).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                assert_eq!(connections.load(Ordering::SeqCst), expected, "{idle:?}");
            }
        }
    }
}
