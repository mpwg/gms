// SPDX-License-Identifier: AGPL-3.0-or-later

//! API credentials are independent of user and device sessions.

use std::fmt::Write;

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use gms_auth::token_digest;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::accounts::{AccountError, admin_transaction};

/// The application supplies this secret independently of the database.
pub struct MasterKey(Zeroizing<[u8; 32]>);

impl MasterKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.0).into())
    }
}

/// Borrow the token only to construct the authenticated admin response.
pub struct Key {
    pub id: i64,
    pub app: String,
    pub token: String,
    pub created: String,
    pub last_activity: String,
}

impl Drop for Key {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid application name, key ID or library selection")]
    Invalid,
    #[error("API key service unavailable")]
    Unavailable,
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

async fn admin(pool: &PgPool, actor: Uuid) -> Result<Transaction<'_, Postgres>, Error> {
    admin_transaction(pool, actor)
        .await
        .map_err(|error| match error {
            AccountError::Forbidden => Error::Forbidden,
            _ => Error::Unavailable,
        })
}

// Fixed-size domain, ID and digest followed by the UTF-8 application name.
fn associated_data(id: i64, digest: &[u8], app: &str) -> Vec<u8> {
    [
        b"gms.api-keys.v1".as_slice(),
        &id.to_be_bytes(),
        digest,
        app.as_bytes(),
    ]
    .concat()
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: i64,
    app: String,
    token_digest: Vec<u8>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

impl Stored {
    fn open(&self, master: &MasterKey) -> Result<Zeroizing<String>, Error> {
        let nonce = XNonce::try_from(self.nonce.as_slice()).map_err(|_| Error::Unavailable)?;
        let payload = Payload {
            msg: &self.ciphertext,
            aad: &associated_data(self.id, &self.token_digest, &self.app),
        };
        let bytes = master
            .cipher()
            .decrypt(&nonce, payload)
            .map_err(|_| Error::Unavailable)?;
        let token = Zeroizing::new(String::from_utf8(bytes).map_err(|invalid| {
            invalid.into_bytes().zeroize();
            Error::Unavailable
        })?);
        if self.token_digest != token_digest(&token) {
            return Err(Error::Unavailable);
        }
        Ok(token)
    }
}

fn generate() -> Result<Zeroizing<String>, Error> {
    let mut bytes = Zeroizing::new([0u8; 16]);
    getrandom::fill(&mut *bytes).map_err(|_| Error::Unavailable)?;
    let mut token = Zeroizing::new(String::with_capacity(32));
    for byte in bytes.iter() {
        write!(token, "{byte:02x}").map_err(|_| Error::Unavailable)?;
    }
    Ok(token)
}

/// A newly generated key, returned directly to the administrator who requested it.
pub struct Issued {
    pub id: i64,
    pub token: Zeroizing<String>,
}

#[derive(sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Summary {
    pub id: i64,
    pub app: String,
    pub created: String,
    pub last_activity: String,
}

/// List non-secret fields only. Reading the browser page requires no decryption.
pub async fn summaries(pool: &PgPool, actor: Uuid) -> Result<Vec<Summary>, Error> {
    sqlx::query_scalar(
        r#"SELECT ARRAY(
                SELECT ROW(id, app,
                    to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS"Z"'),
                    to_char(last_activity AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS"Z"'))
                FROM api_keys ORDER BY id
           )
           WHERE EXISTS (SELECT FROM users WHERE id=$1 AND enabled AND role='admin')"#,
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Forbidden)
}

/// Revoke by the browser form's numeric ID without retrieving the credential.
pub async fn revoke_id(pool: &PgPool, actor: Uuid, id: i64) -> Result<(), Error> {
    let mut tx = admin(pool, actor).await?;
    let deleted = sqlx::query("DELETE FROM api_keys WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if deleted.rows_affected() != 1 {
        return Err(Error::Invalid);
    }
    tx.commit().await?;
    Ok(())
}

/// Issue an independent application credential. The admin can retrieve it
/// through the key list. No plaintext token is sent to PostgreSQL.
pub async fn create(
    pool: &PgPool,
    actor: Uuid,
    master: &MasterKey,
    app: &str,
) -> Result<(), Error> {
    issue(pool, actor, master, app).await.map(drop)
}

/// Issue one encrypted credential and return its original token after commit.
pub async fn issue(
    pool: &PgPool,
    actor: Uuid,
    master: &MasterKey,
    app: &str,
) -> Result<Issued, Error> {
    let mut tx = admin(pool, actor).await?;
    if app.trim().is_empty() || app.chars().count() > 256 || app.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    // Serialize first issuance across administrators and server processes.
    // A server using a different master cannot add an unreadable credential.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('gms.api_keys.create')::bigint)")
        .execute(&mut *tx)
        .await?;
    if let Some(first) = sqlx::query_as::<_, Stored>(
        "SELECT id,app,token_digest,nonce,ciphertext FROM api_keys ORDER BY id LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?
    {
        drop(first.open(master)?);
    }
    let id: i64 = sqlx::query_scalar("SELECT nextval(pg_get_serial_sequence('api_keys', 'id'))")
        .fetch_one(&mut *tx)
        .await?;
    let token = generate()?;
    let digest = token_digest(&token);
    let mut nonce = XNonce::default();
    getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
    let payload = Payload {
        msg: token.as_bytes(),
        aad: &associated_data(id, &digest, app),
    };
    let ciphertext = master
        .cipher()
        .encrypt(&nonce, payload)
        .map_err(|_| Error::Unavailable)?;
    sqlx::query(
        "INSERT INTO api_keys(id,app,token_digest,nonce,ciphertext) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(id)
    .bind(app)
    .bind(digest.as_slice())
    .bind(nonce.as_slice())
    .bind(ciphertext)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Issued { id, token })
}

#[derive(sqlx::FromRow)]
struct Listed {
    #[sqlx(flatten)]
    stored: Stored,
    created: String,
    last_activity: String,
}

/// Return all credentials in creation order, or none if verification fails.
pub async fn list(pool: &PgPool, actor: Uuid, master: &MasterKey) -> Result<Vec<Key>, Error> {
    let mut tx = admin(pool, actor).await?;
    let rows = sqlx::query_as::<_, Listed>(
        r#"SELECT id,app,token_digest,nonce,ciphertext,
                  to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created,
                  to_char(last_activity AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_activity
           FROM api_keys ORDER BY id"#,
    ).fetch_all(&mut *tx).await?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        let mut token = row.stored.open(master)?;
        keys.push(Key {
            id: row.stored.id,
            app: row.stored.app,
            token: std::mem::take(&mut *token),
            created: row.created,
            last_activity: row.last_activity,
        });
    }
    tx.commit().await?;
    Ok(keys)
}

/// Replace one key's complete catalog selection. An empty slice revokes
/// all catalog access while leaving the application credential intact.
pub async fn set_catalog_libraries(
    pool: &PgPool,
    actor: Uuid,
    key_id: i64,
    libraries: &[Uuid],
) -> Result<(), Error> {
    let mut tx = admin(pool, actor).await?;
    // Serialize replacement with revocation and changes by other admins.
    sqlx::query("SELECT id FROM api_keys WHERE id=$1 FOR UPDATE")
        .bind(key_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Invalid)?;
    // Each existing library can match only once. Hold the selected rows
    // against deletion until their new grants are committed.
    let selected =
        sqlx::query("SELECT id FROM libraries WHERE id=ANY($1) ORDER BY id FOR KEY SHARE")
            .bind(libraries)
            .fetch_all(&mut *tx)
            .await?;
    if selected.len() != libraries.len() {
        return Err(Error::Invalid);
    }
    sqlx::query("DELETE FROM catalog_key_grants WHERE key_id=$1")
        .bind(key_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO catalog_key_grants(key_id,library_id) SELECT $1,unnest($2::uuid[])")
        .bind(key_id)
        .bind(libraries)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Read only explicit grants for an already authenticated application key.
pub async fn catalog_libraries(
    pool: &PgPool,
    key_id: i64,
) -> Result<Vec<crate::browse::Library>, Error> {
    Ok(sqlx::query_as(
        "SELECT l.id,l.name,l.kind FROM catalog_key_grants g
         JOIN libraries l ON l.id=g.library_id
         WHERE g.key_id=$1 ORDER BY l.name,l.id",
    )
    .bind(key_id)
    .fetch_all(pool)
    .await?)
}

/// Unknown or already revoked credentials are a successful no-op.
pub async fn revoke(pool: &PgPool, actor: Uuid, token: &str) -> Result<(), Error> {
    let mut tx = admin(pool, actor).await?;
    if token.len() == 32 {
        sqlx::query("DELETE FROM api_keys WHERE token_digest=$1")
            .bind(token_digest(token).as_slice())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Validate only the application credential. A successful result grants
/// neither a login session nor the identity of the issuing administrator.
pub async fn authenticate(pool: &PgPool, master: &MasterKey, token: &str) -> Result<bool, Error> {
    Ok(authenticated_id(pool, master, token).await?.is_some())
}

/// Identify the registered application, never the issuing user.
pub async fn authenticated_id(
    pool: &PgPool,
    master: &MasterKey,
    token: &str,
) -> Result<Option<i64>, Error> {
    if token.len() != 32 {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    let stored = sqlx::query_as::<_, Stored>(
        "SELECT id,app,token_digest,nonce,ciphertext FROM api_keys WHERE token_digest=$1 FOR UPDATE",
    ).bind(token_digest(token).as_slice()).fetch_optional(&mut *tx).await?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    // The authenticated digest links the decrypted value to the exact lookup.
    drop(stored.open(master)?);
    sqlx::query(
        "UPDATE api_keys SET last_activity=greatest(last_activity,clock_timestamp()) WHERE id=$1",
    )
    .bind(stored.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(stored.id))
}
