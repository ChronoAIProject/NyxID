//! Test-only trait assertions check the wrapper itself, without auto-deref.
//!
//! A second applicable implementation makes UFCS type inference ambiguous
//! exactly when the forbidden trait is implemented. The assertions never call
//! a method on the value and therefore cannot dereference a secret wrapper.
macro_rules! assert_not_impl {
    ($ty:ty, $bound:path) => {
        const _: fn() = || {
            trait AmbiguousIfImpl<A> {
                fn check() {}
            }
            impl<T: ?Sized> AmbiguousIfImpl<()> for T {}
            struct Forbidden;
            impl<T: ?Sized + $bound> AmbiguousIfImpl<Forbidden> for T {}
            let _ = <$ty as AmbiguousIfImpl<_>>::check;
        };
    };
}
pub(crate) use assert_not_impl;

/// Assert that application diagnostics and the public response redact submitted material.
pub(crate) async fn assert_error_redacted(error: crate::errors::AppError, dummy: &str) {
    use axum::response::IntoResponse;
    assert!(!format!("{error}").contains(dummy));
    assert!(!format!("{error:?}").contains(dummy));
    let response = error.into_response();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&body).contains(dummy));
}

assert_not_impl!(crate::services::proxy_service::ProxyTarget, std::fmt::Debug);

assert_not_impl!(
    crate::services::proxy_service::ProxyTarget,
    std::fmt::Display
);

assert_not_impl!(
    crate::services::proxy_service::CatalogHeaders,
    std::fmt::Debug
);

assert_not_impl!(
    crate::services::proxy_service::CatalogHeaders,
    std::fmt::Display
);

assert_not_impl!(
    crate::services::delegation_service::DelegatedCredential,
    std::fmt::Debug
);

assert_not_impl!(
    crate::services::delegation_service::DelegatedCredential,
    std::fmt::Display
);

assert_not_impl!(
    crate::services::oauth_revocation::RevocationRequest<'static>,
    std::fmt::Debug
);

assert_not_impl!(
    crate::services::oauth_revocation::RevocationRequest<'static>,
    std::fmt::Display
);

assert_not_impl!(
    crate::services::node_ws_manager::NodeProxyRequest,
    std::fmt::Debug
);

assert_not_impl!(
    crate::services::node_ws_manager::NodeProxyRequest,
    std::fmt::Display
);

assert_not_impl!(
    crate::services::node_ws_manager::NodeWsProxyRequest,
    std::fmt::Debug
);

assert_not_impl!(
    crate::services::node_ws_manager::NodeWsProxyRequest,
    std::fmt::Display
);

assert_not_impl!(
    crate::services::node_ws_manager::CredentialUpdateParams,
    std::fmt::Debug
);

assert_not_impl!(
    crate::services::node_ws_manager::CredentialUpdateParams,
    std::fmt::Display
);

assert_not_impl!(
    crate::models::default_request_header::ResolvedDefaultRequestHeader,
    std::fmt::Display
);

assert_not_impl!(
    crate::models::default_request_header::StoredDefaultRequestHeader,
    std::fmt::Display
);

assert_not_impl!(
    crate::models::default_request_header::SecretHeaders,
    std::fmt::Display
);

assert_not_impl!(
    crate::models::channel_meta::AssetCredential,
    std::fmt::Debug
);

assert_not_impl!(
    crate::models::channel_meta::AssetCredential,
    std::fmt::Display
);
