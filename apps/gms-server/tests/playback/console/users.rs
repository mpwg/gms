// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser acceptance for #83, including independent QR decoding.

use super::{Library, ORIGIN, Page, PgPool, StatusCode, get, header, send, sign_in, submit, web};
use gms_store::{activation, sessions};

#[path = "../../support/qr.rs"]
mod qr;

const USERS: &str = "/admin/users";
const NEW: &str = "/admin/users/new";

impl Page {
    fn invitation(&self) -> String {
        assert_eq!(self.status, StatusCode::OK);
        assert_eq!(self.headers[header::CACHE_CONTROL], "no-store");
        let link = self
            .html
            .split_once("href=\"https://cinema.example.test/activate/")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0;
        let image = self.html.split_once("role=\"img\"").unwrap().1;
        let svg = &image[image.find("<svg ").unwrap()..image.find("</svg>").unwrap() + 6];
        assert_eq!(qr::decode(svg), format!("{ORIGIN}/activate/{link}"));
        link.to_owned()
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn issuing_a_second_invite_invalidates_the_first_link_and_updates_the_qr(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let list = get(&app, USERS, &cookie).await;
    let create = submit(&app, &cookie, &list, NEW, "username=Casey").await;
    assert_eq!(create.status, StatusCode::SEE_OTHER);
    let user = create.headers[header::LOCATION].to_str().unwrap();
    let detail = get(&app, user, &cookie).await;
    assert!(detail.html.contains("Casey"));
    let action = format!("{user}/invite");
    let old = submit(&app, &cookie, &detail, &action, "")
        .await
        .invitation();
    let detail = get(&app, user, &cookie).await;
    assert!(detail.html.contains("Invitation expires"));
    assert!(!detail.html.contains(&old));
    let new = submit(&app, &cookie, &detail, &action, "")
        .await
        .invitation();
    assert_ne!(old, new);
    assert!(matches!(
        activation::redeem(&pool, &old, "no".into()).await,
        Err(activation::ActivationError::Invalid)
    ));
    activation::redeem(&pool, &new, "fixture".into())
        .await
        .unwrap();
    let login = Library::login(&pool, "Casey", "tablet").await;
    assert_eq!(user, format!("{USERS}/{}", login.session.user_id));
    let detail = get(&app, user, &cookie).await;
    assert!(!detail.html.contains("Invitation expires") && !detail.html.contains(&new));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revocation_targets_only_the_displayed_session_and_requires_its_own_form(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let second = Library::login(&pool, "Lee", "phone").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let user = format!("{USERS}/{}", movie.user);
    let page = get(&app, &user, &cookie).await;
    assert_eq!(page.status, StatusCode::OK);
    let revoke = |id| format!("{user}/devices/{id}/revoke");
    let path = revoke(movie.login.session.id);
    let wrong = page.proof_for(&revoke(second.session.id));
    let denied = send(&app, &path, &cookie, ORIGIN, Some(format!("proof={wrong}"))).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert!(
        sessions::resolve(&pool, &movie.login.token, None)
            .await
            .is_ok()
    );
    assert_eq!(
        submit(&app, &cookie, &page, &path, "").await.status,
        StatusCode::SEE_OTHER
    );
    assert!(
        sessions::resolve(&pool, &movie.login.token, None)
            .await
            .is_err()
    );
    assert!(sessions::resolve(&pool, &second.token, None).await.is_ok());
    let after = get(&app, &user, &cookie).await;
    assert!(after.html.contains("phone") && !after.html.contains("tablet"));
    assert!(!after.html.contains(&second.token));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_removed_grant_blocks_both_stream_and_poster_and_preserves_playback_limits(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    // The local posters.rs fixture, a single 8-bit gray pixel.
    let poster = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\x3a\x7e\x9b\x55\
                   \0\0\0\x0dIDAT\x78\x01\x01\x02\0\xfd\xff\0\x80\0\x82\0\x81\xc3\x6e\x25\xe0\
                   \0\0\0\0IEND\xae\x42\x60\x82";

    gms_store::posters::save(&mut pool.acquire().await.unwrap(), movie.item, poster)
        .await
        .unwrap();
    let image = format!("/Items/{}/Images/Primary", movie.item);
    let stream = movie.url(".mp4");
    assert_eq!(
        movie.read("GET", &image, None, None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        movie.read("GET", &stream, Some("bytes=1-3"), None).await.0,
        StatusCode::PARTIAL_CONTENT
    );
    let user = format!("{USERS}/{}", movie.user);
    let detail = get(&app, &user, &cookie).await;
    assert_eq!(detail.status, StatusCode::OK);
    // Even a copy of the exact form is insufficient with a client token.
    let path = format!("{user}/libraries/{}", movie.library);
    let forged = super::Request::post(&path)
        .header(header::HOST, super::HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, movie.login.token),
        )
        .body(super::Body::from(format!(
            "proof={}&granted=false",
            detail.proof_for(&path)
        )))
        .unwrap();
    let denied = super::ServiceExt::oneshot(app.clone(), forged)
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(
        gms_store::accounts::can_read(&pool, movie.user, movie.library)
            .await
            .unwrap()
    );
    for (action, fields) in [
        (
            format!("{user}/libraries/{}", movie.library),
            "granted=false",
        ),
        (
            format!("{user}/limits"),
            "max_streams=2&remote_bitrate=7123456",
        ),
        (format!("{user}/language"), "language=de-CH"),
    ] {
        let reply = submit(&app, &cookie, &detail, &action, fields).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.headers[header::LOCATION], user);
    }
    for path in [image, stream] {
        assert_eq!(
            movie.read("GET", &path, None, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let reloaded = get(&app, &user, &cookie).await;
    for value in ["7123456", "2", "de-ch"] {
        assert!(reloaded.html.contains(&format!("value=\"{value}\"")));
    }
    let bad = submit(
        &app,
        &cookie,
        &reloaded,
        &format!("{user}/limits"),
        "max_streams=0&remote_bitrate=",
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert!(get(&app, &user, &cookie).await.html.contains("7123456"));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_admin_can_assign_passwords_and_switch_between_two_roles(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let user = format!("{USERS}/{}", movie.user);
    let details = get(&app, &user, &cookie).await;
    assert_eq!(details.status, StatusCode::OK);
    let password = format!("{user}/password");
    let role = format!("{user}/role");
    let forged = format!("__Host-gms-admin={}", movie.login.token);
    let denied = submit(&app, &forged, &details, &role, "role=admin").await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert!(matches!(
        sessions::resolve(&pool, &movie.login.token, None)
            .await
            .unwrap()
            .role,
        gms_store::accounts::Role::User
    ));
    let bad = submit(
        &app,
        &cookie,
        &details,
        &password,
        "password=wrong&confirm=different",
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert!(!bad.html.contains("different"));
    assert!(
        sessions::resolve(&pool, &movie.login.token, None)
            .await
            .is_ok()
    );
    let ok = submit(
        &app,
        &cookie,
        &details,
        &password,
        "password=assigned&confirm=assigned",
    )
    .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    assert!(
        sessions::resolve(&pool, &movie.login.token, None)
            .await
            .is_err()
    );
    let login =
        || sessions::authenticate_admin(&pool, "Lee", "assigned".into(), uuid::Uuid::new_v4());
    assert!(matches!(
        login().await,
        Err(sessions::SessionError::Forbidden)
    ));
    for (form, expected) in [
        ("role=guest", StatusCode::BAD_REQUEST),
        ("role=admin", StatusCode::SEE_OTHER),
    ] {
        assert_eq!(
            submit(&app, &cookie, &details, &role, form).await.status,
            expected
        );
    }
    let browser = login().await.unwrap();
    assert_eq!(
        submit(&app, &cookie, &details, &role, "role=user")
            .await
            .status,
        StatusCode::SEE_OTHER
    );
    assert!(
        sessions::resolve_admin(&pool, &browser.token)
            .await
            .is_err()
    );
}
