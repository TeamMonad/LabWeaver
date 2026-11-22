//! Name alphabets shared by every service that validates Kubernetes-bound identifiers.
//! Resource and the scenario contracts must agree on these exactly, otherwise a
//! profile accepted by one service is rejected by the next.

/// RFC 1123 DNS label: `[a-z0-9-]`, 1..=63 bytes, no leading or trailing `-`.
#[must_use]
pub fn dns_label(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// Node-group label value: `[a-z0-9-]`, 1..=32 bytes, no leading or trailing `-`.
#[must_use]
pub fn node_group(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// Profile names follow image names such as `ubuntu-24.04`: lowercase
/// alphanumerics, `-` and `.`, 1..=63 bytes, starting and ending alphanumeric.
#[must_use]
pub fn profile_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alphabets_and_bounds() {
        assert!(dns_label("public-web"));
        assert!(!dns_label("Public"));
        assert!(!dns_label("-a"));
        assert!(!dns_label("a-"));
        assert!(!dns_label(""));
        assert!(!dns_label(&"a".repeat(64)));
        assert!(node_group("gpu-p40"));
        assert!(!node_group("GPU"));
        assert!(!node_group("-a"));
        assert!(!node_group(&"a".repeat(33)));
        assert!(profile_name("ubuntu-24.04"));
        assert!(!profile_name(".ubuntu"));
        assert!(!profile_name("ubuntu."));
        assert!(!profile_name("Ubuntu"));
    }
}
