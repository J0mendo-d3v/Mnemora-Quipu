//! Error contract for the context7 reader (`Ctx7Error`, task T11 [S10],
//! docs/plan.md §2 D26): graceful degrade is core — a failing fetch must
//! NEVER yield invented content, so every failure is typed and the raw
//! (bounded) evidence travels with schema problems so callers can surface an
//! honest banner (D25/D28: freshness and budgets over guesswork).
//!
//! Mapping (documented client behavior, asserted in `src/lib.rs` tests): the v2
//! docs endpoint carries NO `error_code` envelope — failures ARE HTTP status
//! codes with a `{error, message}` body (context7 OpenAPI:
//! `https://context7.com/openapi.json`), so:
//! - HTTP 202            → [`Ctx7Error::NotReady`] (library not finalized yet:
//!   a retryable failure)
//! - HTTP 429            → [`Ctx7Error::RateLimited`]
//! - any other non-2xx   → [`Ctx7Error::Network`] carrying the status + the
//!   provider's `error: message` summary (bounded raw body when the body is not
//!   that shape)
//! - 301/302/303/307/308 → followed through the body's `redirectUrl` up to
//!   [`MAX_REDIRECTS`](crate::MAX_REDIRECTS) moves, then
//!   [`Ctx7Error::Redirect`] naming the chain
//! - transport failure (connection refused, DNS, TLS, read) →
//!   [`Ctx7Error::Offline`]
//! - a 2xx body that does not parse into the documented shape →
//!   [`Ctx7Error::SchemaMismatch`] carrying ≤1 KiB of the raw body.

use std::fmt;

/// Upper bound of the raw-body excerpt attached to schema mismatches (task:
/// "SchemaMismatch with ≤1KB excerpt" for the honest banner; UTF-8-safe
/// truncation per D28-P5).
pub(crate) const MAX_EXCERPT_BYTES: usize = 1024;

/// Gracefully degrading reader errors (no invented content — D26).
#[derive(Debug, Clone, PartialEq)]
pub enum Ctx7Error {
    /// A non-429 HTTP error status (`status`, tiny summary of the body).
    Network { status: u16, summary: String },
    /// The response did not match the documented shape. `detail` includes the
    /// bounded (≤1 KiB, UTF-8-safe) raw body excerpt for the honest banner.
    SchemaMismatch { detail: String },
    /// Provider rate limiting (HTTP 429).
    RateLimited,
    /// HTTP 202: the provider accepted the request but has not finalized this
    /// library's docs yet — a retryable failure, never a body to parse.
    NotReady { detail: String },
    /// A redirect the client will not follow: the chain exceeded the documented
    /// three moves, repeated a hop, or carried no `redirectUrl`. `chain` lists
    /// every hop in order (legible, never a bare status).
    Redirect { chain: String },
    /// Transport failure (unreachable host, refused connection, TLS, read).
    Offline { cause: String },
}

impl fmt::Display for Ctx7Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ctx7Error::Network { status, summary } => {
                write!(f, "context7 network failure (HTTP {status}): {summary}")
            }
            Ctx7Error::SchemaMismatch { detail } => {
                write!(f, "context7 response schema mismatch: {detail}")
            }
            Ctx7Error::RateLimited => write!(f, "context7 rate limited (HTTP 429)"),
            Ctx7Error::NotReady { detail } => write!(
                f,
                "context7 library docs are not finalized yet (HTTP 202): {detail} - retry later"
            ),
            Ctx7Error::Redirect { chain } => {
                write!(f, "context7 redirect not followed: {chain}")
            }
            Ctx7Error::Offline { cause } => write!(f, "context7 offline / transport failure: {cause}"),
        }
    }
}

impl std::error::Error for Ctx7Error {}

/// Bound `body` to at most [`MAX_EXCERPT_BYTES`] bytes without splitting a
/// UTF-8 code point (D28-P5 UTF-8-safe truncation).
pub(crate) fn bound_excerpt(body: &str) -> String {
    if body.len() <= MAX_EXCERPT_BYTES {
        return body.to_string();
    }
    let mut cut = MAX_EXCERPT_BYTES;
    while cut > 0 && !body.is_char_boundary(cut) {
        cut -= 1;
    }
    body[..cut].to_string()
}

/// Build a `SchemaMismatch` detail string: cause + bounded raw excerpt.
pub(crate) fn schema_mismatch_detail(cause: &str, raw_body: &str) -> String {
    format!("{cause}; raw body excerpt (first {} bytes, UTF-8-safe): {}", MAX_EXCERPT_BYTES, bound_excerpt(raw_body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ≤1 KiB bound on ASCII bodies.
    #[test]
    fn ascii_excerpt_is_bounded() {
        let body = "x".repeat(5_000);
        let excerpt = bound_excerpt(&body);
        assert_eq!(excerpt.len(), MAX_EXCERPT_BYTES);
        assert!(excerpt.chars().all(|c| c == 'x'));
        assert!(bound_excerpt("short").chars().all(|c| c.is_ascii_lowercase()));
        assert_eq!(bound_excerpt("short"), "short");
    }

    /// Truncation never splits a multi-byte code point (D28-P5).
    #[test]
    fn utf8_safe_truncation() {
        // Four-byte emoji repeated: 1024 is a multiple of 4, so the floor
        // lands exactly on the last full char boundary (1024).
        let body: String = "🐈".repeat(500);
        let excerpt = bound_excerpt(&body);
        assert_eq!(excerpt.len(), 1024);
        assert!(excerpt.is_char_boundary(excerpt.len()));
        assert_eq!(excerpt.matches('🐈').count(), 256);
        // Three-byte path (CJK U+70B9) where 1024 % 3 = 1 →
        // floor to 1023 (341 chars × 3 bytes).
        let body3: String = "\u{70B9}".repeat(400);
        let excerpt3 = bound_excerpt(&body3);
        assert_eq!(excerpt3.len(), 1023);
        assert!(excerpt3.is_char_boundary(excerpt3.len()));
    }

    /// Detail text names the mismatch cause and carries the bounded excerpt.
    #[test]
    fn detail_includes_bounded_excerpt() {
        let detail = schema_mismatch_detail("json parse: unexpected token", "<html>boom</html>");
        assert!(detail.starts_with("json parse: unexpected token"));
        assert!(detail.contains("raw body excerpt"));
        assert!(detail.contains("<html>boom</html>"));
    }
}
