// SPDX-License-Identifier: AGPL-3.0-or-later

//! Seed the API login columns shared by schemas 22, 33, 44 and 50.

use gms_store::{accounts::Role, devices, sessions};
use sqlx::PgPool;
use uuid::Uuid;

pub struct LegacyLogin<'a> {
    pub id: Uuid,
    pub token: String,
    user_id: Uuid,
    external_id: &'a str,
    name: &'a str,
}

pub async fn insert<'a>(
    pool: &PgPool,
    user_id: Uuid,
    external_id: &'a str,
    name: &'a str,
) -> LegacyLogin<'a> {
    let token = gms_auth::issue_token().unwrap();
    let id = sqlx::query_scalar(
        "WITH device AS (
             INSERT INTO devices(user_id, external_id, name) VALUES ($1, $2, $3) RETURNING id
         )
         INSERT INTO sessions(user_id, device_id, token_digest, expires_at)
         SELECT $1, id, $4, now() + interval '30 days' FROM device RETURNING id",
    )
    .bind(user_id)
    .bind(external_id)
    .bind(name)
    .bind(gms_auth::token_digest(&token).as_slice())
    .fetch_one(pool)
    .await
    .unwrap();
    LegacyLogin {
        id,
        token,
        user_id,
        external_id,
        name,
    }
}

impl LegacyLogin<'_> {
    pub async fn assert_upgraded(&self, pool: &PgPool, grants: &[Uuid]) -> sessions::Session {
        let session = sessions::resolve(pool, &self.token, Some(self.external_id))
            .await
            .unwrap();
        assert_eq!(session.id, self.id);
        assert_eq!(session.user_id, self.user_id);
        assert_eq!(session.external_id, self.external_id);
        assert_eq!(session.device_name, self.name);
        assert_eq!(session.role, Role::Admin);
        assert_eq!(
            sessions::profile(pool, &session).await.unwrap().libraries,
            grants
        );
        let devices = devices::list(pool, &session, None, Some(self.external_id))
            .await
            .unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].app_name, "");
        assert_eq!(devices[0].app_version, "");
        session
    }
}
