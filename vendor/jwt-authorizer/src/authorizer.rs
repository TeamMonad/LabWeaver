use std::{io::Read, sync::Arc};

use http::HeaderMap;
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, TokenData};
use reqwest::{Client, Url};
use serde::de::DeserializeOwned;

#[cfg(feature = "axum-layer")]
use crate::layer::AuthorizationLayer;
use crate::{
    error::{AuthError, InitError},
    jwks::{key_store_manager::KeyStoreManager, KeyData, KeySource},
    oidc, Refresh, RegisteredClaims,
};

/// Source of the bearer token
#[derive(Clone)]
pub enum JwtSource {
    /// Storing the bearer token in Authorization header
    ///
    /// (default)
    AuthorizationHeader,
    /// Cookies
    ///
    /// (be careful when using cookies, some precautions must be taken, cf. RFC6750)
    Cookie(String),
}

pub type ClaimsCheckerFn<C> = Arc<Box<dyn Fn(&C) -> bool + Send + Sync>>;

pub struct Authorizer<C = RegisteredClaims>
where
    C: Clone + Send,
{
    pub key_source: KeySource,
    pub claims_checker: Option<ClaimsCheckerFn<C>>,
    pub validation: crate::validation::Validation,
    pub jwt_source: JwtSource,
}

fn read_data(path: &str) -> Result<Vec<u8>, InitError> {
    let mut data = Vec::<u8>::new();
    let mut f = std::fs::File::open(path)?;
    f.read_to_end(&mut data)?;
    Ok(data)
}

pub enum KeySourceType {
    RSA(String),
    RSAString(String),
    EC(String),
    ECString(String),
    ED(String),
    EDString(String),
    Secret(String),
    Jwks(String),
    JwksPath(String),
    JwksString(String), // TODO: expose JwksString in JwtAuthorizer or remove it
    Discovery(String),
}

impl<C> Authorizer<C>
where
    C: DeserializeOwned + Clone + Send,
{
    pub(crate) async fn build(
        key_source_type: KeySourceType,
        claims_checker: Option<ClaimsCheckerFn<C>>,
        refresh: Option<Refresh>,
        validation: crate::validation::Validation,
        jwt_source: JwtSource,
        http_client: Option<Client>,
    ) -> Result<Authorizer<C>, InitError> {
        Ok(match key_source_type {
            KeySourceType::RSA(path) => {
                let key = DecodingKey::from_rsa_pem(&read_data(path.as_str())?)?;
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![
                            Algorithm::RS256,
                            Algorithm::RS384,
                            Algorithm::RS512,
                            Algorithm::PS256,
                            Algorithm::PS384,
                            Algorithm::PS512,
                        ],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::RSAString(text) => {
                let key = DecodingKey::from_rsa_pem(text.as_bytes())?;
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![
                            Algorithm::RS256,
                            Algorithm::RS384,
                            Algorithm::RS512,
                            Algorithm::PS256,
                            Algorithm::PS384,
                            Algorithm::PS512,
                        ],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::EC(path) => {
                let key = DecodingKey::from_ec_pem(&read_data(path.as_str())?)?;
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![Algorithm::ES256, Algorithm::ES384],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::ECString(text) => {
                let key = DecodingKey::from_ec_pem(text.as_bytes())?;
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![Algorithm::ES256, Algorithm::ES384],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::ED(path) => {
                let key = DecodingKey::from_ed_pem(&read_data(path.as_str())?)?;
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![Algorithm::EdDSA],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::EDString(text) => {
                let key = DecodingKey::from_ed_pem(text.as_bytes())?;
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![Algorithm::EdDSA],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::Secret(secret) => {
                let key = DecodingKey::from_secret(secret.as_bytes());
                Authorizer {
                    key_source: KeySource::SingleKeySource(Arc::new(KeyData {
                        kid: None,
                        algs: vec![Algorithm::HS256, Algorithm::HS384, Algorithm::HS512],
                        key,
                    })),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::JwksPath(path) => {
                let set: JwkSet = serde_json::from_slice(&read_data(path.as_str())?)?;
                let keys = set
                    .keys
                    .iter()
                    .map(|k| match KeyData::from_jwk(k) {
                        Ok(kdata) => Ok(Arc::new(kdata)),
                        Err(err) => Err(InitError::KeyDecodingError(err)),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Authorizer {
                    key_source: KeySource::MultiKeySource(keys.into()),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::JwksString(jwks_str) => {
                // TODO: expose it in JwtAuthorizer or remove
                let set: JwkSet = serde_json::from_str(jwks_str.as_str())?;
                let keys = set
                    .keys
                    .iter()
                    .map(|k| match KeyData::from_jwk(k) {
                        Ok(kdata) => Ok(Arc::new(kdata)),
                        Err(err) => Err(InitError::KeyDecodingError(err)),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Authorizer {
                    key_source: KeySource::MultiKeySource(keys.into()),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::Jwks(url) => {
                let jwks_url = Url::parse(url.as_str()).map_err(|e| InitError::JwksUrlError(e.to_string()))?;
                let key_store_manager = KeyStoreManager::new(
                    jwks_url,
                    refresh.unwrap_or_default(),
                    http_client.unwrap_or_default(),
                );
                Authorizer {
                    key_source: KeySource::KeyStoreSource(key_store_manager),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
            KeySourceType::Discovery(issuer_url) => {
                let http_client = http_client.unwrap_or_default();
                let jwks_url = Url::parse(&oidc::discover_jwks(issuer_url.as_str(), Some(http_client.clone())).await?)
                    .map_err(|e| InitError::JwksUrlError(e.to_string()))?;

                let key_store_manager =
                    KeyStoreManager::new(jwks_url, refresh.unwrap_or_default(), http_client);
                Authorizer {
                    key_source: KeySource::KeyStoreSource(key_store_manager),
                    claims_checker,
                    validation,
                    jwt_source,
                }
            }
        })
    }

    pub async fn check_auth(&self, token: &str) -> Result<TokenData<C>, AuthError> {
        let header = decode_header(token)?;
        // TODO: (optimisation) build & store jwt_validation in key data, to avoid rebuilding it for each check
        let val_key = self.key_source.get_key(header).await?;
        let jwt_validation = &self.validation.to_jwt_validation(&val_key.algs);
        let token_data = decode::<C>(token, &val_key.key, jwt_validation)?;

        if let Some(ref checker) = self.claims_checker {
            if !checker(&token_data.claims) {
                return Err(AuthError::InvalidClaims());
            }
        }

        Ok(token_data)
    }

    pub fn extract_token(&self, h: &HeaderMap) -> Option<String> {
        match &self.jwt_source {
            JwtSource::AuthorizationHeader => h
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.strip_prefix("Bearer "))
                .map(str::to_owned),
            JwtSource::Cookie(name) => h
                .get_all(http::header::COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|header| header.split(';'))
                .find_map(|pair| {
                    let (k, v) = pair.trim().split_once('=')?;
                    (k.trim() == name).then(|| v.trim().to_owned())
                }),
        }
    }
}

#[cfg(feature = "axum-layer")]
pub trait IntoLayer<C>
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C>;
}

#[cfg(feature = "axum-layer")]
impl<C> IntoLayer<C> for Vec<Authorizer<C>>
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C> {
        AuthorizationLayer::new(self.into_iter().map(Arc::new).collect())
    }
}

#[cfg(feature = "axum-layer")]
impl<C> IntoLayer<C> for Vec<Arc<Authorizer<C>>>
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C> {
        AuthorizationLayer::new(self.into_iter().collect())
    }
}

#[cfg(feature = "axum-layer")]
impl<C, const N: usize> IntoLayer<C> for [Authorizer<C>; N]
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C> {
        AuthorizationLayer::new(self.into_iter().map(Arc::new).collect())
    }
}

#[cfg(feature = "axum-layer")]
impl<C, const N: usize> IntoLayer<C> for [Arc<Authorizer<C>>; N]
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C> {
        AuthorizationLayer::new(self.into_iter().collect())
    }
}

#[cfg(feature = "axum-layer")]
impl<C> IntoLayer<C> for Authorizer<C>
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C> {
        AuthorizationLayer::new(vec![Arc::new(self)])
    }
}

#[cfg(feature = "axum-layer")]
impl<C> IntoLayer<C> for Arc<Authorizer<C>>
where
    C: Clone + DeserializeOwned + Send,
{
    fn into_layer(self) -> AuthorizationLayer<C> {
        AuthorizationLayer::new(vec![self])
    }
}
