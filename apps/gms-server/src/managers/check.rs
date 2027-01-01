// SPDX-License-Identifier: AGPL-3.0-or-later

//! Operator-triggered checks never enqueue imports or return manager content.

use super::{
    ApiResult, Channel, Check, Managers, Status, StatusCode, lookup_error, managed, managed_lookup,
    manager_client,
};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{MutexGuard, PoisonError},
};
use uuid::Uuid;

impl Channel {
    fn result(&self) -> MutexGuard<'_, Option<Check>> {
        self.last_check
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Managers {
    /// Local configuration and the last explicit check, never a network request.
    pub(crate) async fn statuses(&self, pool: &PgPool, actor: Uuid) -> ApiResult<Vec<Status>> {
        let ids: Vec<_> = self.channels.values().map(|c| c.instance).collect();
        let services: HashMap<_, _> = managed_lookup::services(pool, actor, &ids)
            .await
            .map_err(lookup_error)?
            .into_iter()
            .collect();
        let mut rows: Vec<_> = self
            .channels
            .values()
            .map(|channel| {
                let instance = channel.instance;
                let service = services.get(&instance).copied();
                Status {
                    instance,
                    service,
                    last_check: service.and_then(|_| *channel.result()),
                }
            })
            .collect();
        rows.sort_unstable_by_key(|s| s.instance);
        Ok(rows)
    }

    /// The caller authorizes the browser action. Recheck the configured
    /// operator before sending any credentials to that instance.
    pub(crate) async fn check(&self, pool: &PgPool, instance: Uuid) -> ApiResult<Check> {
        let channel = self
            .channels
            .values()
            .find(|c| c.instance == instance)
            .ok_or(StatusCode::NOT_FOUND)?;
        let scope = managed_lookup::scope(pool, channel.operator, instance)
            .await
            .map_err(|error| match error {
                managed::Error::Invalid => StatusCode::NOT_FOUND,
                other => lookup_error(other),
            })?;
        let job = &channel.job;
        let result =
            match manager_client::check(&job.settings.origin, job.api_key(), scope.service).await {
                Ok(()) => Check::Connected,
                Err(_) => Check::Failed,
            };
        *channel.result() = Some(result);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        http::{HeaderMap, Method, Uri},
    };
    use gms_store::{accounts, managed::Service};
    use serde_json::json;
    use std::{
        fs,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use tokio::net::{TcpListener, TcpSocket};

    // Radarr 7.1.2.11103 and Sonarr 4.0.20.3014 API v3 SystemResource,
    // per contracts/arr.md. All response data is synthetic.
    const KEY: &str = "synthetic-credential";
    const OK: &str =
        r#"{"appName":"Sonarr","version":"4.0.20.3014","instanceName":"private-body"}"#;

    async fn manager(responses: Vec<(StatusCode, &'static str)>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}/private-prefix", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let router = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            let response = responses.get(n).copied();
            async move {
                if method != Method::GET
                    || uri != "/private-prefix/api/v3/system/status"
                    || headers.get("x-api-key").is_none_or(|value| value != KEY)
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let (status, body) = response.ok_or(StatusCode::NOT_FOUND)?;
                Ok((
                    status,
                    [
                        ("content-type", "application/json"),
                        ("x-test", "private-header"),
                    ],
                    body,
                ))
            }
        });
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (origin, calls)
    }

    #[tokio::test]
    async fn probe_accepts_only_a_complete_status_for_the_expected_product() {
        let (origin, calls) = manager(vec![
            (StatusCode::OK, OK),
            (StatusCode::OK, r#"{"appName":"Sonarr","appName":"Radarr"}"#),
            (StatusCode::OK, r#"["Radarr"]"#),
            (StatusCode::UNAUTHORIZED, "private-body"),
            (StatusCode::OK, r#"{"appName":"Radarr"}trailing"#),
            (
                StatusCode::OK,
                r#"{"appName":"Radarr","version":"7.1.2.11103"}"#,
            ),
        ])
        .await;
        for _ in 0..5 {
            let error = manager_client::check(&origin, KEY, Service::Radarr)
                .await
                .unwrap_err();
            assert_eq!(format!("{error:?}"), "Error");
        }
        manager_client::check(&origin, KEY, Service::Radarr)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 6);
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn a_failed_probe_leaves_the_other_connection_and_config_intact(pool: PgPool) {
        gms_store::initialize(&pool).await.unwrap();
        let actor = accounts::setup_admin(&pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let viewer = accounts::create_pending_user(&pool, actor, "Lee")
            .await
            .unwrap();
        // No roots are mapped. Startup jobs cannot fetch or publish a snapshot.
        let register = async |kind: &str, service| {
            let library =
                sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES($1,$1) RETURNING id")
                    .bind(kind)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            managed::register(&pool, actor, library, service)
                .await
                .unwrap()
        };
        let movies = register("movies", Service::Radarr).await;
        let shows = register("shows", Service::Sonarr).await;
        let offline = TcpSocket::new_v4().unwrap();
        offline.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let down = format!("http://{}", offline.local_addr().unwrap());
        let (up, calls) = manager(vec![(StatusCode::OK, OK), (StatusCode::OK, OK)]).await;
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("private-key-path");
        let config = dir.path().join("managers.json");
        fs::write(&key, format!("{KEY}\n")).unwrap();
        let original = json!([
            {"instance":movies,"operator":actor,"keyId":1,"apiKeyFile":key,"origin":down},
            {"instance":shows,"operator":actor,"keyId":2,"apiKeyFile":key,"origin":up}
        ])
        .to_string();
        fs::write(&config, &original).unwrap();
        let registry = Managers::start(&pool, &config).unwrap();
        let mut expected = [
            Status {
                instance: movies,
                service: Some(Service::Radarr),
                last_check: None,
            },
            Status {
                instance: shows,
                service: Some(Service::Sonarr),
                last_check: None,
            },
        ];
        expected.sort_by_key(|s| s.instance);
        assert_eq!(registry.statuses(&pool, actor).await.unwrap(), expected);
        assert_eq!(
            registry.statuses(&pool, viewer).await,
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            registry.check(&pool, Uuid::nil()).await,
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(registry.check(&pool, shows).await, Ok(Check::Connected));
        assert_eq!(registry.check(&pool, movies).await, Ok(Check::Failed));
        for row in &mut expected {
            row.last_check = Some(if row.instance == shows {
                Check::Connected
            } else {
                Check::Failed
            });
        }
        let result = registry.clone().statuses(&pool, actor).await.unwrap();
        assert_eq!(result, expected);
        for private in [
            KEY,
            "http://",
            "private-prefix",
            "private-key-path",
            "private-body",
            "private-header",
        ] {
            assert!(!format!("{result:?}").contains(private));
        }
        assert_eq!(registry.check(&pool, shows).await, Ok(Check::Connected));
        assert!(fs::read_to_string(&config).unwrap() == original);
        assert!(fs::read_to_string(&key).unwrap().trim() == KEY);
        sqlx::query("DELETE FROM managed_instances WHERE id=$1")
            .bind(movies)
            .execute(&pool)
            .await
            .unwrap();
        let missing = expected
            .iter_mut()
            .find(|row| row.instance == movies)
            .unwrap();
        missing.service = None;
        missing.last_check = None;
        assert_eq!(registry.statuses(&pool, actor).await.unwrap(), expected);
        assert_eq!(
            registry.check(&pool, movies).await,
            Err(StatusCode::NOT_FOUND)
        );
        sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
            .bind(actor)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            registry.check(&pool, shows).await,
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
