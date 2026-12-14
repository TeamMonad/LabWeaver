//! Vendored jwt-authorizer with shared trust-store HTTP client on JWKS refresh.

#[cfg(feature = "axum-layer")]
use axum::{async_trait, extract::FromRequestParts, http::request::Parts};
#[cfg(feature = "axum-layer")]
use jsonwebtoken::TokenData;
#[cfg(feature = "axum-layer")]
use serde::de::DeserializeOwned;

pub use self::error::AuthError;
pub use authorizer::{Authorizer, JwtSource};
#[cfg(feature = "axum-layer")]
pub use authorizer::IntoLayer;
pub use builder::{AuthorizerBuilder, JwtAuthorizer};
pub use claims::{NumericDate, OneOrArray, RegisteredClaims};
pub use jwks::key_store_manager::{Refresh, RefreshStrategy};
pub use validation::Validation;

pub mod authorizer;
pub mod builder;
pub mod claims;
pub mod error;
pub mod jwks;
#[cfg(feature = "axum-layer")]
pub mod layer;
mod oidc;
pub mod validation;

/// Claims serialized using T
#[derive(Debug, Clone, Copy, Default)]
pub struct JwtClaims<T>(pub T);

#[cfg(feature = "axum-layer")]
#[async_trait]
impl<T, S> FromRequestParts<S> for JwtClaims<T>
where
    T: DeserializeOwned + Send + Sync + Clone + 'static,
    S: Send + Sync,
{
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        if let Some(claims) = parts.extensions.get::<TokenData<T>>() {
            Ok(JwtClaims(claims.claims.clone()))
        } else {
            Err(AuthError::NoAuthorizerLayer())
        }
    }
}
