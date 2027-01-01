// SPDX-License-Identifier: AGPL-3.0-or-later

//! Password and session credentials for GMS.
//!
//! Use a Tokio runtime for password operations. For sessions, return the
//! token to the client once and persist only its digest.
//!
//! ```
//! let token = gms_auth::issue_token()?;
//! let digest = gms_auth::token_digest(&token);
//! # Ok::<(), gms_auth::AuthError>(())
//! ```

use std::fmt::{self, Write};

pub mod form;

use argon2::{
    Algorithm, Argon2, Params, RECOMMENDED_SALT_LEN, Version,
    password_hash::{
        Error, PasswordHasher, PasswordVerifier,
        phc::{ParamsString, PasswordHash},
    },
};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

// Two concurrent Argon2id jobs require 38 MiB of working memory.
static PASSWORD_JOBS: Semaphore = Semaphore::const_new(2);

/// Failures that prevent issuing or checking a credential.
#[derive(Debug)]
pub enum AuthError {
    EmptyPassword,
    Unavailable,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EmptyPassword => "password must not be empty",
            Self::Unavailable => "credential processing unavailable",
        })
    }
}

impl std::error::Error for AuthError {}

/// Creates an Argon2id PHC string with a fresh random salt.
///
/// # Errors
/// Rejects empty passwords and reports random source or worker failures.
pub async fn hash_password(password: String) -> Result<String, AuthError> {
    if password.is_empty() {
        return Err(AuthError::EmptyPassword);
    }
    password_job(password, |bytes| {
        Argon2::default()
            .hash_password(bytes)
            .map(|phc| phc.to_string())
            .map_err(|_| AuthError::Unavailable)
    })
    .await
}

/// Checks a password, taking `None` for an unknown account.
///
/// Empty or wrong passwords and missing or invalid hashes return `false`.
///
/// # Errors
/// Returns [`AuthError::Unavailable`] if password processing fails.
pub async fn verify_password(password: String, hash: Option<String>) -> Result<bool, AuthError> {
    let hash = hash.map(Zeroizing::new);
    password_job(password, move |bytes| {
        let argon2 = Argon2::default();
        let parsed = hash
            .as_ref()
            .and_then(|value| PasswordHash::new(value).ok())
            .filter(supported_hash);
        let Some(parsed) = parsed else {
            // Spend the same Argon2id work even when no credential can match.
            argon2
                .hash_password(bytes)
                .map_err(|_| AuthError::Unavailable)?;
            return Ok(false);
        };
        match argon2.verify_password(bytes, &parsed) {
            Ok(()) => Ok(!bytes.is_empty()),
            Err(Error::PasswordInvalid) => Ok(false),
            Err(_) => Err(AuthError::Unavailable),
        }
    })
    .await
}

fn supported_hash(phc: &PasswordHash) -> bool {
    let (Some(salt), Some(output)) = (&phc.salt, &phc.hash) else {
        return false;
    };
    // The verifier trusts costs from storage. Require the complete profile
    // written by hash_password before allocating any Argon2 memory.
    phc.algorithm == Algorithm::Argon2id.ident()
        && phc.version == Some(Version::V0x13.into())
        && ParamsString::try_from(Params::DEFAULT).is_ok_and(|defaults| phc.params == defaults)
        && salt.len() == RECOMMENDED_SALT_LEN
        && output.len() == Params::DEFAULT_OUTPUT_LEN
}

async fn password_job<T: Send + 'static>(
    password: String,
    work: impl FnOnce(&[u8]) -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    let password = Zeroizing::new(password);
    let permit = PASSWORD_JOBS
        .acquire()
        .await
        .map_err(|_| AuthError::Unavailable)?;
    tokio::task::spawn_blocking(move || {
        // A cancelled request must not release the permit while work continues.
        let _permit = permit;
        work(password.as_bytes())
    })
    .await
    .map_err(|_| AuthError::Unavailable)?
}

/// Issues a random 256-bit bearer token in lowercase hexadecimal.
///
/// # Errors
/// Returns [`AuthError::Unavailable`] if system randomness is unavailable.
pub fn issue_token() -> Result<String, AuthError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| AuthError::Unavailable)?;
    let mut token = String::with_capacity(64);
    for byte in bytes.iter() {
        write!(token, "{byte:02x}").expect("writing to a String is infallible");
    }
    Ok(token)
}

/// Computes the binary SHA-256 lookup key for the exact token sent by the client.
pub fn token_digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}
