//! OIDC and authenticated caller primitives shared by the platform services.
#![allow(
    clippy::missing_errors_doc,
    reason = "typed validation helpers expose their boundary errors"
)]
pub mod caller;
/// Fail-fast relying-party and transport configuration.
pub mod config;
pub mod crypto;
/// Synchronizer CSRF tokens for browser sessions.
pub mod csrf;
pub mod device;
pub mod jwt;
/// OIDC Authorization Code and PKCE transaction values.
pub mod oidc;
pub mod provider;
pub mod service_auth;

pub use config::{AuthConfig, AuthConfigError, TransportSecurityMode};
pub use crypto::{CryptoError, EncryptedValue, KeyRing};
pub use csrf::{CsrfError, CsrfToken, verify_csrf_token};
pub use jwt::{
    BackchannelLogoutClaims, BearerClaims, JwtVerifierError, build_backchannel_logout_authorizer,
    build_bearer_authorizer,
};
pub use oidc::{OidcTransaction, OidcTransactionError};
pub use provider::{
    OidcProvider, OidcProviderError, VerifiedOidcIdentity, no_redirect_http_client,
};
pub use service_auth::{
    ServiceAuthConfig, ServiceAuthConfigError, ServiceAuthError, ServiceIdentity,
    ServiceTokenClaims, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenClientError,
    ServiceTokenExchangeFailure, ServiceTokenFailureKind, ServiceTokenVerifier,
};
