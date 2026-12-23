//! Stable labels for correlating diagnostics across process restarts.
//! Short, unsalted hashes may be guessable for low-entropy identifiers.

use sha2::{Digest, Sha256};

/// Represent an identifier by the first eight bytes of its SHA-256 digest.
pub fn redact_identifier(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    format!(
        "sha256:{:016x}",
        u64::from_be_bytes(digest[..8].try_into().unwrap())
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels_are_stable_across_processes() {
        assert_eq!(super::redact_identifier("abc"), "sha256:ba7816bf8f01cfea");
    }
}
