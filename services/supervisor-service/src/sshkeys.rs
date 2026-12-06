//! OpenSSH public key admission: ed25519, ECDSA P-256/P-384 and RSA ≥ 3072 bits.
use crate::Error;
use http::StatusCode;
use ssh_key::{EcdsaCurve, HashAlg, PublicKey, public::KeyData};

const MIN_RSA_BITS: usize = 3072;

/// A parsed key in canonical OpenSSH form.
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

#[cfg(test)]
mod tests {
    use super::admit;

    // Generated with ssh-keygen for these tests only (private halves discarded).
    const ED25519: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKSd6iw/WmUN+dltG9KFk60v0TgL9jJhBRtUc6phkUuq ed25519@example";
    const ECDSA_256: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEbanYzp8Pw7dMaFTnrpcIpK3ybYpWATpHlQ369dGDuBYb+CD5X9UmIHKb/LSS5wonoPGeOFbB1QvJ9dgEp/YVQ= ecdsab256@example";
    const RSA_3072: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQC0jwaIOE9WssHSP7eaaiyC3XLhyAoOWWqxEEk/I43DVrThJ6xYlLlM/BnqOL/xWYJNA3dlZHtEo1vl48Gmbzc400Gqmlqd3UK/z/8xcOWeIPJ2CK5gegNPOJwoP4qhAiT6zlP3Qf8aUjkNz1JAUeJMPiGdgzv+6C0I6AJGbGiTm10zgA3rBUAZfRvGRSemT9/CQ+RN0fa13Oi4XsQJJynwqZ0CWDQkbTx4/E+2HfKSEzPjgsNmnj6ZvHdeFczpXyNmTelT8sbCRDtrPm53nmcCOebwmHtzIoDBXurAVz3jQoyw5aoNukdzsHt2Yz1fV8a52KkungXPC0x73Sf/79RH2CRJ1aAYy+hLUEg/+4YitmZ7AzALJ+AaEMW5zu6fsEbt4wigEZI0osYvHT4uCSm5cqjM7PFuXZA876PvGUrq5A0Bws3hXso68QgeDCzkbYbxodHACFCGIAOjZ3ol8W6JfbGLmCPBI1SpgcodJo2xTV+ha9gxx1t+DGa6hAf2UEU= rsab3072@example";
    const RSA_1024: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQDe9om8iXlqKoNnWw+AVI+UK9cMKKnvQPkCVlq+5yftYA6Ybamqzm8KIkhp0rO/YUK9uGyEnxzTH/cBm+b+LpiVoZsPZDU3AmpbS7ARLeYeHHpGWvulTFlXfSDjuthJEUuK9STd4bHtqzSBXZxWbqgPAq5vKvAKHLPA0JEp9EAYvQ== rsab1024@example";
    const ECDSA_521: &str = "ecdsa-sha2-nistp521 AAAAE2VjZHNhLXNoYTItbmlzdHA1MjEAAAAIbmlzdHA1MjEAAACFBAAk+A1+SX3MNFEN+jsWuw827oOc+Gev5AhBQaiYYiSCDu1IhaOttRu3NGL8RP5undRjUjBoWsvCiiQJrSqAC3GBQwGEu1VdGOgZ/F0BYloX4nhf7u5lulHAG3/ZgYVb8Ifu3NY3vNqGXj35ObNNjM08v7N/XjA87rhL58XOd1K4nYS4Vw== ecdsab521@example";

    #[test]
    fn accepts_modern_keys_with_canonical_fingerprint() -> Result<(), crate::Error> {
        let key = admit(ED25519)?;
        assert!(key.public_key.starts_with("ssh-ed25519 "));
        assert!(key.fingerprint.starts_with("SHA256:"));
        assert_eq!(key.comment, "ed25519@example");
        assert_eq!(key.public_key, ED25519);
        let key = admit(&format!("  {ECDSA_256}\n"))?;
        assert!(key.public_key.starts_with("ecdsa-sha2-nistp256 "));
        assert!(admit(RSA_3072)?.public_key.starts_with("ssh-rsa "));
        Ok(())
    }

    #[test]
    fn rejects_weak_unknown_and_malformed_keys() {
        for bad in [
            RSA_1024,
            ECDSA_521,
            "",
            "ssh-ed25519 AAAA",
            "not a key",
            &format!("{ED25519}\n{ED25519}"),
        ] {
            assert_eq!(
                admit(bad).err().map(|e| e.code),
                Some("ssh_key_invalid".to_owned()),
                "{bad}"
            );
        }
    }
}
