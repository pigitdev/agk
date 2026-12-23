//! Encoding and credential primitives shared by Snout's host crates.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::{Digest, Sha256};

mod secret;
pub use secret::SecretString;

/// SHA-256 digest bytes.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// SHA-256 digest as a lowercase hexadecimal string.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha256(bytes))
}

/// Encode bytes as a standard (padded) base64 string.
pub fn base64_encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Decode a standard (padded) base64 string.
pub fn base64_decode(encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
    STANDARD.decode(encoded)
}

/// Encode bytes as **URL-safe, unpadded** base64 (`-`/`_` alphabet, no `=`).
///
/// The base64url variant RFC 7636 (OAuth PKCE `S256`), JWT segments, and URL
/// query values use — safe to drop into a URL without percent-encoding.
pub fn base64url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode a **URL-safe, unpadded** base64 string (the counterpart to
/// [`base64url_encode`]).
pub fn base64url_decode(encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
    URL_SAFE_NO_PAD.decode(encoded)
}

/// RFC 3986 "component" encode set: everything **except** the unreserved
/// set `A-Z` / `a-z` / `0-9` / `-` / `.` / `_` / `~` is percent-encoded
/// (uppercase hex). Non-ASCII bytes are always encoded. This is the
/// conservative encoder URL path segments, query keys/values, and
/// fragments want — equivalent to JS `encodeURIComponent` minus its
/// `!*'()` carve-outs.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Owned query pairs that can be appended to an existing URL or path.
///
/// This is intentionally not a URL parser. It only handles the common safe
/// operation needed for the authorization URL: append RFC 3986 component-encoded query
/// pairs before any existing `#fragment`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryParams {
    pairs: Vec<(String, String)>,
}

impl QueryParams {
    /// Create an empty query parameter builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one query key/value pair.
    pub fn pair(mut self, key: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        self.pairs
            .push((key.as_ref().to_string(), value.as_ref().to_string()));
        self
    }

    /// Return whether this builder contains no pairs.
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// Append the query pairs to `url`, preserving any existing `#fragment`.
    pub fn append_to(&self, url: &mut String) {
        if self.pairs.is_empty() {
            return;
        }

        let fragment = url.find('#').map(|idx| url.split_off(idx));
        push_query_separator(url);
        for (index, (key, value)) in self.pairs.iter().enumerate() {
            if index > 0 {
                url.push('&');
            }
            push_encoded_query_pair(url, key, value);
        }
        if let Some(fragment) = fragment {
            url.push_str(&fragment);
        }
    }
}

fn push_query_separator(url: &mut String) {
    if url.contains('?') {
        if !url.ends_with('?') && !url.ends_with('&') {
            url.push('&');
        }
    } else {
        url.push('?');
    }
}

fn push_encoded_query_pair(out: &mut String, key: &str, value: &str) {
    out.extend(utf8_percent_encode(key, COMPONENT));
    out.push('=');
    out.extend(utf8_percent_encode(value, COMPONENT));
}
