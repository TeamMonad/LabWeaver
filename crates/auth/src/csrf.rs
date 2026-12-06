use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::TryRngCore;
use subtle::ConstantTimeEq;
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CsrfToken(String);
impl CsrfToken {
    pub fn generate() -> Result<Self, CsrfError> {
        let mut bytes = [0_u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| CsrfError::RandomnessUnavailable)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
    #[must_use]
    pub fn from_secret(value: String) -> Self {
        Self(value)
    }
}
pub fn verify_csrf_token(expected: &CsrfToken, supplied: Option<&str>) -> Result<(), CsrfError> {
    let supplied = supplied.ok_or(CsrfError::Missing)?;
    if supplied.len() != expected.0.len()
        || expected.0.as_bytes().ct_eq(supplied.as_bytes()).unwrap_u8() != 1
    {
        return Err(CsrfError::Mismatch);
    }
    Ok(())
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CsrfError {
    #[error("LW_AUTH_CSRF_RANDOMNESS_UNAVAILABLE")]
    RandomnessUnavailable,
    #[error("LW_AUTH_CSRF_REQUIRED")]
    Missing,
    #[error("LW_AUTH_CSRF_REJECTED")]
    Mismatch,
}
#[cfg(test)]
mod tests {
    use super::{CsrfToken, verify_csrf_token};
    #[test]
    fn rejects_missing_and_mismatched_tokens() -> Result<(), Box<dyn std::error::Error>> {
        let token = CsrfToken::generate()?;
        assert!(verify_csrf_token(&token, None).is_err());
        assert!(verify_csrf_token(&token, Some("not-the-token")).is_err());
        verify_csrf_token(&token, Some(token.expose()))?;
        Ok(())
    }
}
