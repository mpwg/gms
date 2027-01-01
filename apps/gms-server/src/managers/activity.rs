// SPDX-License-Identifier: AGPL-3.0-or-later

//! Count active local refreshes independently for each manager registry.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{Mutex, MutexGuard, PoisonError},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Activity(Mutex<BTreeMap<Uuid, usize>>);

impl Activity {
    fn counts(&self) -> MutexGuard<'_, BTreeMap<Uuid, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) async fn scan<F: Future>(&self, library: Uuid, refresh: F) -> F::Output {
        *self.counts().entry(library).or_default() += 1;
        // Only the registration survives the await. Dropping the future
        // on cancellation ends this scan just as returning a result does.
        let _registration = Registration {
            activity: self,
            library,
        };
        refresh.await
    }

    pub(super) fn libraries(&self) -> Vec<Uuid> {
        self.counts().keys().copied().collect()
    }
}

struct Registration<'a> {
    activity: &'a Activity,
    library: Uuid,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Entry::Occupied(mut entry) = self.activity.counts().entry(self.library) {
            if *entry.get() == 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../../xtask/src/bin/fixtures/clips.rs"]
mod clips;

#[cfg(test)]
mod tests {
    use super::super::{Job, Managers, enqueue};
    use super::{Activity, clips};
    use axum::{
        Extension, Router,
        body::{Body, to_bytes},
        http::{HeaderMap, Request, header, request::Builder},
    };
    use gms_store::{accounts, catalog, managed, scan, sessions};
    use serde_json::json;
    use sqlx::PgPool;
    use std::{fs, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        time::timeout,
    };
    use tower::ServiceExt;
    use uuid::Uuid;

    const HOST: &str = "cinema.example.test";
    const ORIGIN: &str = "https://cinema.example.test";
    const LOGIN: &str = "/admin/sign-in";

    async fn call(app: &Router, request: Builder, body: Body, status: u16) -> (HeaderMap, Vec<u8>) {
        let response = app
            .clone()
            .oneshot(request.header(header::HOST, HOST).body(body).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        let (parts, body) = response.into_parts();
        (
            parts.headers,
            to_bytes(body, 1024 * 1024).await.unwrap().to_vec(),
        )
    }

    fn cookie(headers: &HeaderMap, name: &str) -> String {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|value| value.starts_with(name))
            .expect("missing cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn sign_in(app: &Router) -> String {
        let (headers, page) = call(app, Request::get(LOGIN), Body::empty(), 200).await;
        let html = String::from_utf8(page).unwrap();
        let proof = html
            .split_once("name=\"proof\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let post = Request::post(LOGIN)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie(&headers, "__Host-gms-start="))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        let form = format!("username=Robin&password=fixture&proof={proof}");
        let (headers, _) = call(app, post, Body::from(form), 303).await;
        assert_eq!(headers[header::LOCATION], "/admin");
        cookie(&headers, "__Host-gms-admin=")
    }

    async fn dashboard(app: &Router, cookie: &str) -> String {
        let get = Request::get("/admin").header(header::COOKIE, cookie);
        let (_, html) = call(app, get, Body::empty(), 200).await;
        String::from_utf8(html).unwrap()
    }

    async fn direct_play(
        pool: &PgPool,
        app: &Router,
        admin: Uuid,
        path: &std::path::Path,
    ) -> (Builder, Body) {
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        fs::create_dir(path).unwrap();
        let bytes = clips::amber_mp4();
        fs::write(path.join("clip.mp4"), &bytes).unwrap();
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            path.canonicalize().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        scan::scan_root(pool, admin, root).await.unwrap();
        let file: Uuid = sqlx::query_scalar("SELECT id FROM media_files WHERE root_id=$1")
            .bind(root)
            .fetch_one(pool)
            .await
            .unwrap();
        let mut db = pool.acquire().await.unwrap();
        let item = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber")
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, item, "Original").await.unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        drop(db);
        let login = sessions::authenticate(
            pool,
            "Robin",
            "fixture".into(),
            sessions::Device {
                id: "tablet",
                name: "Tablet",
            },
        )
        .await
        .unwrap();
        let auth = format!(r#"MediaBrowser Token="{}""#, login.token);
        let play = Uuid::new_v4();
        let url = format!(
            "/Videos/{item}/stream.mp4?Static=true&MediaSourceId={file}&PlaySessionId={play}"
        );
        let get = Request::get(url)
            .header(header::AUTHORIZATION, &auth)
            .header(header::RANGE, "bytes=0-8");
        let (_, data) = call(app, get, Body::empty(), 206).await;
        assert_eq!(data, &bytes[..9]);
        let stop = Request::post("/Sessions/Playing/Stopped")
            .header(header::AUTHORIZATION, auth)
            .header(header::CONTENT_TYPE, "application/json");
        let body =
            json!({"ItemId":item,"PlaySessionId":play,"MediaSourceId":file,"PositionTicks":1});
        (stop, Body::from(body.to_string()))
    }

    #[test]
    fn cancellation_releases_only_one_of_two_scans_of_the_same_library() {
        use std::future::pending;
        use std::task::{Context, Waker};

        let activity = Activity::default();
        let movies = Uuid::from_u128(2);
        let shows = Uuid::from_u128(1);
        let mut first = Box::pin(activity.scan(movies, pending::<()>()));
        let mut second = Box::pin(activity.scan(movies, pending::<()>()));
        let mut third = Box::pin(activity.scan(shows, pending::<()>()));
        assert!(activity.libraries().is_empty());
        let mut context = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut context).is_pending());
        assert!(second.as_mut().poll(&mut context).is_pending());
        assert!(third.as_mut().poll(&mut context).is_pending());
        assert_eq!(activity.libraries(), [shows, movies]);
        drop(first);
        assert_eq!(activity.libraries(), [shows, movies]);
        drop(second);
        assert_eq!(activity.libraries(), [shows]);
        drop(third);
        assert!(activity.libraries().is_empty());
    }

    // Synthetic Radarr 7.1.2.11103 API v3 movie list, as in contracts/arr.md.
    // Hold each HTTP response until the test has inspected the pending fetch.
    async fn request(listener: &TcpListener) -> TcpStream {
        timeout(Duration::from_secs(5), async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).await.unwrap() > 0);
            }
            assert!(headers.starts_with("GET /api/v3/movie "));
            reader.into_inner()
        })
        .await
        .expect("manager did not request the next snapshot")
    }

    async fn respond(mut socket: TcpStream) {
        let response = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: 2\r\nConnection: close\r\n\r\n[]";
        socket.write_all(response).await.unwrap();
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn dashboard_tracks_a_local_scan_and_direct_play_independently(pool: PgPool) {
        let app = crate::router(pool.clone())
            .await
            .unwrap()
            .layer(Extension(ORIGIN.parse::<crate::PublicOrigin>().unwrap()));
        let actor = accounts::setup_admin(&pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let cookie = sign_in(&app).await;
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('West Archive','movies') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        fs::write(media.join("blue.mkv"), clips::blue_mkv()).unwrap();
        let (stop, body) = direct_play(&pool, &app, actor, &dir.path().join("playing")).await;
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            media.canonicalize().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        let instance = managed::register(&pool, actor, library, managed::Service::Radarr)
            .await
            .unwrap();
        managed::map_root(&pool, actor, instance, "/remote", root)
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = dir.path().join("key");
        fs::write(&key, "synthetic").unwrap();
        let config = dir.path().join("managers.json");
        let mapping = json!({
            "instance": instance, "operator": actor, "keyId": 1, "apiKeyFile": key,
            "origin": format!("http://{}", listener.local_addr().unwrap())
        });
        fs::write(&config, json!([mapping]).to_string()).unwrap();

        let registry = Managers::start(&pool, &config).unwrap();
        let view = registry.clone();
        let app = app.layer(Extension(view.clone()));
        let first = request(&listener).await;
        enqueue(registry.channel(1).unwrap().sender.clone()).unwrap();
        assert!(view.scanning().is_empty());
        assert!(!dashboard(&app, &cookie).await.contains("Scanning"));

        // The store must acquire this row to publish the scanned root.
        // Keep it locked until the dashboard has sampled the active refresh.
        let mut pause = pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM managed_instances WHERE id=$1 FOR UPDATE")
            .bind(instance)
            .fetch_one(&mut *pause)
            .await
            .unwrap();
        respond(first).await;
        timeout(Duration::from_secs(5), async {
            while view.scanning().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("running scan was not visible");
        assert_eq!(view.scanning(), [library]);
        let live = timeout(Duration::from_secs(5), dashboard(&app, &cookie))
            .await
            .expect("dashboard waited for its own operator's scan");
        for marker in ["Amber", "Direct Play", "West Archive", "Scanning"] {
            assert!(live.contains(marker), "missing {marker}");
        }
        fs::write(&config, "[]").unwrap();
        let restarted = Managers::start(&pool, &config).unwrap();
        assert!(restarted.scanning().is_empty());
        pause.commit().await.unwrap();

        let second = request(&listener).await;
        assert!(view.scanning().is_empty());
        let after = dashboard(&app, &cookie).await;
        assert!(!after.contains("Scanning") && !after.contains("West Archive"));
        assert!(after.contains("Amber") && after.contains("Direct Play"));
        call(&app, stop, body, 204).await;
        let idle = dashboard(&app, &cookie).await;
        for marker in ["Amber", "Direct Play", "Scanning"] {
            assert!(!idle.contains(marker), "stale {marker}");
        }
        fs::remove_file(media.join("blue.mkv")).unwrap();
        fs::remove_dir(&media).unwrap();
        enqueue(registry.channel(1).unwrap().sender.clone()).unwrap();
        respond(second).await;
        let third = request(&listener).await;
        assert!(view.scanning().is_empty());
        let generation: i64 =
            sqlx::query_scalar("SELECT scan_generation FROM media_roots WHERE id=$1")
                .bind(root)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(generation, 1);
        // A mapping that disappeared before lookup never starts a scan.
        let mut stale = Job {
            settings: serde_json::from_value(mapping).unwrap(),
            secret: zeroize::Zeroizing::new("synthetic".into()),
            activity: registry.activity.clone(),
        };
        stale.settings.instance = Uuid::nil();
        assert!(stale.refresh(&pool).await.is_err());
        assert!(view.scanning().is_empty());
        drop((app, registry, view, third));
    }
}
