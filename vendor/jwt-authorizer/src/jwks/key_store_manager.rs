use jsonwebtoken::{jwk::JwkSet, Algorithm};
use reqwest::{Client, Url};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

use crate::error::AuthError;

use super::{KeyData, KeySet};

/// Defines the strategy for the JWKS refresh.
#[derive(Clone)]
pub enum RefreshStrategy {
    /// refresh periodicaly
    Interval,

    /// refresh when kid not found in the store
    KeyNotFound,

    /// loading is triggered only once by the first use
    NoRefresh,
}

/// JWKS Refresh configuration
#[derive(Clone)]
pub struct Refresh {
    pub strategy: RefreshStrategy,
    /// After the refresh interval the store will/can be refreshed.
    ///
    /// - RefreshStrategy::KeyNotFound - refresh will be performed only if a kid is not found in the store
    ///      (if no kid is in the token header the alg is looked up)
    /// - RefreshStrategy::Interval - refresh will be performed each time the refresh interval has elapsed
    ///      (before checking a new token -> lazy behaviour)
    pub refresh_interval: Duration,
    /// don't refresh before (after an error or jwks is unawailable)
    /// (we let a little bit of time to the jwks endpoint to recover)
    pub retry_interval: Duration,
}

impl Default for Refresh {
    fn default() -> Self {
        Self {
            strategy: RefreshStrategy::KeyNotFound,
            refresh_interval: Duration::from_secs(600),
            retry_interval: Duration::from_secs(10),
        }
    }
}

#[derive(Clone)]
pub struct KeyStoreManager {
    key_url: Url,
    http_client: Client,
    /// in case of fail loading (error or key not found), minimal interval
    refresh: Refresh,
    keystore: Arc<Mutex<KeyStore>>,
}

pub struct KeyStore {
    /// key set
    keys: KeySet,
    /// time of the last successfully loaded jwkset
    load_time: Option<Instant>,
    /// time of the last failed load
    fail_time: Option<Instant>,
}

impl KeyStoreManager {
    pub(crate) fn new(key_url: Url, refresh: Refresh, http_client: Client) -> KeyStoreManager {
        KeyStoreManager {
            key_url,
            http_client,
            refresh,
            keystore: Arc::new(Mutex::new(KeyStore {
                keys: KeySet::default(),
                load_time: None,
                fail_time: None,
            })),
        }
    }

    pub(crate) async fn get_key(&self, header: &jsonwebtoken::Header) -> Result<Arc<KeyData>, AuthError> {
        let kstore = self.keystore.clone();
        let mut ks_gard = kstore.lock().await;
        let key = match self.refresh.strategy {
            RefreshStrategy::Interval => {
                if ks_gard.can_refresh(self.refresh.refresh_interval, self.refresh.retry_interval) {
                    ks_gard.refresh(&self.http_client, &self.key_url, &[]).await?;
                }
                ks_gard.get_key(header)?
            }
            RefreshStrategy::KeyNotFound => {
                if let Some(ref kid) = header.kid {
                    let jwk_opt = ks_gard.find_kid(kid);
                    if let Some(jwk) = jwk_opt {
                        jwk
                    } else if ks_gard.can_refresh_on_miss(self.refresh.retry_interval) {
                        ks_gard
                            .refresh(&self.http_client, &self.key_url, &[("kid", kid)])
                            .await?;
                        ks_gard.find_kid(kid).ok_or_else(|| AuthError::InvalidKid(kid.to_owned()))?
                    } else {
                        return Err(AuthError::InvalidKid(kid.to_owned()));
                    }
                } else {
                    let jwk_opt = ks_gard.find_alg(&header.alg);
                    if let Some(jwk) = jwk_opt {
                        jwk
                    } else if ks_gard.can_refresh_on_miss(self.refresh.retry_interval) {
                        ks_gard
                            .refresh(
                                &self.http_client,
                                &self.key_url,
                                &[(
                                    "alg",
                                    &serde_json::to_string(&header.alg).map_err(|_| AuthError::InvalidKeyAlg(header.alg))?,
                                )],
                            )
                            .await?;
                        ks_gard
                            .find_alg(&header.alg)
                            .ok_or_else(|| AuthError::InvalidKeyAlg(header.alg))?
                    } else {
                        return Err(AuthError::InvalidKeyAlg(header.alg));
                    }
                }
            }
            RefreshStrategy::NoRefresh => {
                if ks_gard.load_time.is_none()
                    // if jwks endpoint is down for the loading, respect retry_interval
                    && ks_gard.can_refresh(self.refresh.refresh_interval, self.refresh.retry_interval)
                {
                    ks_gard.refresh(&self.http_client, &self.key_url, &[]).await?;
                }
                ks_gard.get_key(header)?
            }
        };
        Ok(key.clone())
    }
}

impl KeyStore {
    fn can_refresh_on_miss(&self, minimal_retry: Duration) -> bool {
        if let Some(fail_time) = self.fail_time {
            fail_time.elapsed() > minimal_retry
        } else {
            self.load_time
                .is_none_or(|load_time| load_time.elapsed() > minimal_retry)
        }
    }

    fn can_refresh(&self, refresh_interval: Duration, minimal_retry: Duration) -> bool {
        if let Some(fail_tm) = self.fail_time {
            if let Some(load_tm) = self.load_time {
                fail_tm.elapsed() > minimal_retry && load_tm.elapsed() > refresh_interval
            } else {
                fail_tm.elapsed() > minimal_retry
            }
        } else if let Some(load_tm) = self.load_time {
            load_tm.elapsed() > refresh_interval
        } else {
            true
        }
    }

    async fn refresh(
        &mut self,
        http_client: &Client,
        key_url: &Url,
        qparam: &[(&str, &str)],
    ) -> Result<(), AuthError> {
        metrics::counter!("labweaver_auth_jwks_refreshes", "result" => "attempt").increment(1);
        http_client
            .get(key_url.as_ref())
            .query(qparam)
            .send()
            .await
            .map_err(|e| {
                self.fail_time = Some(Instant::now());
                metrics::counter!("labweaver_auth_jwks_refreshes", "result" => "transport_error")
                    .increment(1);
                AuthError::JwksRefreshError(e.to_string())
            })?
            .json::<JwkSet>()
            .await
            .map(|jwks| {
                self.load_time = Some(Instant::now());
                // self.jwks = jwks;
                let mut keys: Vec<Arc<KeyData>> = Vec::with_capacity(jwks.keys.len());
                for jwk in jwks.keys {
                    match KeyData::from_jwk(&jwk) {
                        Ok(kdata) => keys.push(Arc::new(kdata)),
                        Err(err) => {
                            tracing::warn!("Jwk decoding error, the key will be ignored! ({})", err);
                        }
                    };
                }
                if keys.is_empty() {
                    metrics::counter!("labweaver_auth_jwks_refreshes", "result" => "empty")
                        .increment(1);
                    Err(AuthError::JwksRefreshError("No valid keys in the Jwk Set!".to_owned()))
                } else {
                    self.keys = keys.into();
                    self.fail_time = None;
                    metrics::counter!("labweaver_auth_jwks_refreshes", "result" => "success")
                        .increment(1);
                    Ok(())
                }
            })
            .map_err(|e| {
                self.fail_time = Some(Instant::now());
                metrics::counter!("labweaver_auth_jwks_refreshes", "result" => "invalid")
                    .increment(1);
                AuthError::JwksRefreshError(e.to_string())
            })?
    }

    /// Find the key in the set that matches the given key id, if any.
    pub fn find_kid(&self, kid: &str) -> Option<&Arc<KeyData>> {
        self.keys.find_kid(kid)
    }

    /// Find the key in the set that matches the given key id, if any.
    pub fn find_alg(&self, alg: &Algorithm) -> Option<&Arc<KeyData>> {
        self.keys.find_alg(alg)
    }

    fn get_key(&self, header: &jsonwebtoken::Header) -> Result<&Arc<KeyData>, AuthError> {
        self.keys.get_key(header)
    }

    /// Find first key.
    pub fn find_first(&self) -> Option<&Arc<KeyData>> {
        self.keys.first()
    }
}
