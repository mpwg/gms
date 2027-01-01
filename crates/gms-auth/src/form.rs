// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser form tokens scoped to one random credential, origin and action.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

fn form_mac(secret: &str, origin: &str, action: &str) -> Hmac<Sha256> {
    let mut tag =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    tag.update(b"GMS browser form v1\0");
    tag.update(origin.as_bytes());
    tag.update(&[0]);
    tag.update(action.as_bytes());
    tag
}

/// Sign the canonical origin and POST path with the private session token.
pub fn proof(secret: &str, origin: &str, action: &str) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in form_mac(secret, origin, action).finalize().into_bytes() {
        write!(hex, "{byte:02x}").expect("writing to a String is infallible");
    }
    hex
}

/// Reject malformed tags before comparing the full MAC in constant time.
pub fn valid(secret: &str, origin: &str, action: &str, submitted: &str) -> bool {
    if submitted.len() != 64
        || !submitted
            .bytes()
            .all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
    {
        return false;
    }
    let mut tag = [0; 32];
    for (i, byte) in tag.iter_mut().enumerate() {
        let Ok(value) = u8::from_str_radix(&submitted[i * 2..i * 2 + 2], 16) else {
            return false;
        };
        *byte = value;
    }
    form_mac(secret, origin, action).verify_slice(&tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proofs_have_one_canonical_encoding() {
        let tag = proof("example", "https://example.test", "/admin/sign-in");
        assert_ne!(tag, tag.to_ascii_uppercase());
        assert!(!valid(
            "example",
            "https://example.test",
            "/admin/sign-in",
            &tag.to_ascii_uppercase()
        ));
    }

    #[test]
    fn only_the_same_session_origin_and_action_can_reuse_a_form() {
        let secret = crate::issue_token().unwrap();
        let other = crate::issue_token().unwrap();
        let origin = "https://theatre.example";
        let action = "/admin/sign-out";
        let value = proof(&secret, origin, action);
        assert_eq!(value.len(), 64);
        assert!(valid(&secret, origin, action, &value));
        assert!(!valid(&other, origin, action, &value));
        assert!(!valid(&secret, "https://other.example", action, &value));
        assert!(!valid(&secret, origin, "/admin/sign-in", &value));
        for bad in [&value[..63], &format!("{value}0"), &"ø".repeat(32), &secret] {
            assert!(!valid(&secret, origin, action, bad));
        }
    }
}
