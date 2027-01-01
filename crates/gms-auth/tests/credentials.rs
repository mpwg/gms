// SPDX-License-Identifier: AGPL-3.0-or-later

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHasher, phc::PasswordHash},
};
use gms_auth::{AuthError, hash_password, issue_token, token_digest, verify_password};

const PASSWORD: &str = " synthetic example ";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_passwords_get_distinct_argon2id_salts() {
    let (a, b) = tokio::join!(
        hash_password(PASSWORD.into()),
        hash_password(PASSWORD.into())
    );
    let a = PasswordHash::new(&a.unwrap()).unwrap();
    let b = PasswordHash::new(&b.unwrap()).unwrap();
    assert_eq!(a.algorithm.as_str(), "argon2id");
    assert_eq!(a.version, Some(19));
    assert_eq!(a.params.as_str(), "m=19456,t=2,p=1");
    assert_eq!(a.hash.unwrap().len(), 32);
    let first = a.salt.unwrap();
    assert_eq!(first.len(), 16);
    assert_ne!(first, b.salt.unwrap());
}

#[tokio::test]
async fn verification_requires_the_exact_password() {
    let hash = hash_password(PASSWORD.into()).await.unwrap();
    assert!(
        verify_password(PASSWORD.into(), Some(hash.clone()))
            .await
            .unwrap()
    );
    assert!(
        !verify_password(PASSWORD.trim().into(), Some(hash))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn empty_passwords_cannot_be_set_or_used_for_login() {
    assert!(matches!(
        hash_password(String::new()).await,
        Err(AuthError::EmptyPassword)
    ));
    let hash = Argon2::default()
        .hash_password_with_salt(b"", b"0123456789abcdef")
        .unwrap();
    assert!(
        !verify_password(String::new(), Some(hash.to_string()))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn missing_and_malformed_credentials_fail_like_a_wrong_password() {
    for hash in [
        None,
        Some("not a PHC hash"),
        Some("$argon2id$v=19$m=19456,t=2,p=1"),
    ] {
        assert!(
            !verify_password(PASSWORD.into(), hash.map(str::to_owned))
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn omitted_parameters_do_not_fall_back_to_library_defaults() {
    let hash = hash_password(PASSWORD.into()).await.unwrap();
    let incomplete = hash.replace(",p=1$", "$");
    assert!(
        !verify_password(PASSWORD.into(), Some(incomplete))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn stored_parameters_cannot_override_the_password_policy() {
    let params = Params::new(1024, 1, 1, None).unwrap();
    let hash = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(PASSWORD.as_bytes(), b"0123456789abcdef")
        .unwrap();
    assert!(
        !verify_password(PASSWORD.into(), Some(hash.to_string()))
            .await
            .unwrap()
    );
}

#[test]
fn session_tokens_are_distinct_and_contain_64_lowercase_hex_digits() {
    let token = issue_token().unwrap();
    assert_eq!(token.len(), 64);
    assert!(
        token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
    assert_ne!(token, issue_token().unwrap());
}

#[test]
fn token_storage_uses_the_binary_sha256_digest_of_the_exact_input() {
    // RFC 6234, section 8.5, SHA-256 test vector for "abc".
    assert_eq!(
        token_digest("abc"),
        [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ]
    );
}
