use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OidcTransaction {
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    pub browser_binding: String,
    pub return_to: Option<String>,
}
impl OidcTransaction {
    pub fn generate() -> Result<Self, OidcTransactionError> {
        Ok(Self {
            state: random_value()?,
            nonce: random_value()?,
            pkce_verifier: random_value()?,
            browser_binding: random_value()?,
            return_to: None,
        })
    }
    pub fn verify_state(&self, returned_state: Option<&str>) -> Result<(), OidcTransactionError> {
        let returned_state = returned_state.ok_or(OidcTransactionError::StateMissing)?;
        if returned_state.len() != self.state.len()
            || self
                .state
                .as_bytes()
                .ct_eq(returned_state.as_bytes())
                .unwrap_u8()
                != 1
        {
            return Err(OidcTransactionError::StateMismatch);
        }
        Ok(())
    }
    pub fn verify_browser_binding(&self, binding: &str) -> Result<(), OidcTransactionError> {
        if binding.len() != self.browser_binding.len()
            || self
                .browser_binding
                .as_bytes()
                .ct_eq(binding.as_bytes())
                .unwrap_u8()
                != 1
        {
            return Err(OidcTransactionError::BrowserBindingMismatch);
        }
        Ok(())
    }
}
fn random_value() -> Result<String, OidcTransactionError> {
    let mut bytes = [0_u8; 48];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| OidcTransactionError::RandomnessUnavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OidcTransactionError {
    #[error("LW_AUTH_OIDC_RANDOMNESS_UNAVAILABLE")]
    RandomnessUnavailable,
    #[error("LW_AUTH_OIDC_STATE_REQUIRED")]
    StateMissing,
    #[error("LW_AUTH_OIDC_STATE_REJECTED")]
    StateMismatch,
    #[error("LW_AUTH_OIDC_BROWSER_REJECTED")]
    BrowserBindingMismatch,
}
