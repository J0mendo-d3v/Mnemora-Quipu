//! FNV-1a 64-bit digest for the context7 mirror (task T11 prep [S10], D26).
//!
//! Dependency audit before the single parent-authorized fetch (2026-12-01):
//! the workspace `Cargo.lock` carries no hash crate (no sha2, no blake3), and
//! the parent task forbids new hash dependencies here, proposing "a documented
//! hex of the raw body via FNV" instead. `std::collections::DefaultHasher`
//! (SipHash) is explicitly documented as "not guaranteed" to produce the same
//! output across rustc versions, so it cannot back a persisted content_hash
//! (D25 drift detection needs cross-version stability). Decision: a hand
//! written FNV-1a 64-bit over the raw response body bytes — pure integer
//! math, constants fixed by Glenn Fowler, Landon Curt Noll and Phong Vo's
//! FNV reference, stable across rustc/platform versions. The engine's real
//! hash policy (sha256/blake3) is settled at F7 wiring, when a hash dependency
//! may be adopted workspace-wide; until then this is the documented
//! "content_hash emulation".
//!
//! Hex format `fnv1a64:<16 lowercase hex>` tags the algorithm inside the
//! string so downstream consumers can identify it unambiguously.

/// FNV-1a 64-bit offset basis (FNV reference constants).
const FNV1A_64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime (FNV reference constants).
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64-bit of `data` bytes.
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = FNV1A_64_OFFSET_BASIS;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV1A_64_PRIME);
    }
    hash
}

/// Deterministic hex digest (`fnv1a64:<16 lowercase hex>`) of `data`.
pub fn fnv1a64_hex(data: &[u8]) -> String {
    format!("fnv1a64:{:016x}", fnv1a64(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a property: hashing zero bytes returns the offset basis itself
    /// (one basis+prime-step per byte; none taken on an empty input).
    #[test]
    fn empty_input_is_offset_basis() {
        assert_eq!(fnv1a64(b""), FNV1A_64_OFFSET_BASIS);
    }

    /// One- and two-step identity derivations computed from the FNV-1a
    /// recurrence (`hash ^= byte; hash *= prime`) — pins the exact loop math.
    #[test]
    fn recurrence_matches_hand_derivation() {
        let offset = FNV1A_64_OFFSET_BASIS;
        let prime = FNV1A_64_PRIME;
        // Empty input.
        assert_eq!(fnv1a64(b""), offset);
        assert_eq!(fnv1a64_hex(b""), "fnv1a64:cbf29ce484222325");
        // One step.
        let one = (offset ^ u64::from(b'a')).wrapping_mul(prime);
        assert_eq!(fnv1a64(b"a"), one);
        // Two steps.
        let two = (one ^ u64::from(b'b')).wrapping_mul(prime);
        assert_eq!(fnv1a64(b"ab"), two);
    }

    /// Determinism + discrimination on a representative input.
    #[test]
    fn deterministic_and_input_sensitive() {
        let input = b"mnemora-quipu context7 mirror body";
        assert_eq!(fnv1a64(input), fnv1a64(input), "same input, same digest");
        assert_eq!(fnv1a64_hex(input), fnv1a64_hex(input));
        assert_ne!(fnv1a64(input), fnv1a64(b"mnemora-quipu context7 mirror bod"));
        assert_ne!(fnv1a64_hex(input), fnv1a64_hex(b"mnemora-quipu context7 mirror bod"));
        // Hex shape: 8+16 lowercase hex chars.
        let hex = fnv1a64_hex(input);
        assert_eq!(hex.len(), 8 + 16);
        assert!(hex.starts_with("fnv1a64:"));
        assert!(hex["fnv1a64:".len()..].chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    }

    /// Regression pin cross-validated 2026-12-01 with an independent
    /// implementation of FNV-1a 64 (python, same constants): the same input
    /// digests to f93f83016f8d7024 there. Guards constants + hex format
    /// against accidental change, since content_hash values must compare
    /// equal across versions (D25 drift identity).
    #[test]
    fn pinned_regression_vector() {
        assert_eq!(fnv1a64_hex(b"mnemora-quipu context7 mirror body"), "fnv1a64:f93f83016f8d7024");
    }
}
