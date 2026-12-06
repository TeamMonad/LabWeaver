use crate::Error;
use http::StatusCode;
use ssh_key::{EcdsaCurve, HashAlg, PublicKey, public::KeyData};
const MIN_RSA_BITS: usize = 3072;
#[derive(Debug)]
pub struct Admitted {
    pub public_key: String,
    pub fingerprint: String,
    pub comment: String,
}
fn invalid(detail: &str) -> Error {
    Error::new(StatusCode::UNPROCESSABLE_ENTITY, "ssh_key_invalid", detail)
}
pub fn admit(line: &str) -> Result<Admitted, Error> {
    let line = line.trim();
    if line.is_empty() || line.len() > 16_384 || line.contains(['\n', '\r']) {
        return Err(invalid("Provide exactly one OpenSSH public key line"));
    }
    let key = PublicKey::from_openssh(line)
        .map_err(|_| invalid("The text is not a valid OpenSSH public key"))?;
    match key.key_data() {
        KeyData::Ed25519(_) => {}
        KeyData::Ecdsa(ecdsa) => {
            if !matches!(ecdsa.curve(), EcdsaCurve::NistP256 | EcdsaCurve::NistP384) {
                return Err(invalid("Only ECDSA P-256 and P-384 keys are accepted"));
            }
        }
        KeyData::Rsa(rsa) => {
            let modulus = rsa
                .n
                .as_positive_bytes()
                .ok_or_else(|| invalid("RSA modulus is invalid"))?;
            let bits = modulus.first().map_or(0, |first| {
                modulus.len() * 8 - usize::try_from(first.leading_zeros()).unwrap_or(8)
            });
            if bits < MIN_RSA_BITS {
                return Err(invalid("RSA keys must have at least 3072 bits"));
            }
        }
        _ => {
            return Err(invalid(
                "Only ed25519, ECDSA P-256/P-384 and RSA (≥ 3072 bits) keys are accepted",
            ));
        }
    }
    let comment = key.comment().trim().to_owned();
    if comment.chars().count() > 255 || comment.chars().any(char::is_control) {
        return Err(invalid(
            "Key comment must be at most 255 printable characters",
        ));
    }
    Ok(Admitted {
        public_key: key
            .to_openssh()
            .map_err(|_| invalid("The key cannot be encoded"))?,
        fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
        comment,
    })
}
