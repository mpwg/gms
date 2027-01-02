// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unmodified Jellyfin 12.4.0, additional viewers on a single API login.
//! This list is distinct from synchronised playback groups.

use super::{Fixture, Request, StatusCode, Uuid, accounts, call, json, login};
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn additional_viewers_are_session_scoped_and_do_not_gain_playback_control(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let owner = f.read("/Users/Me").await;
    let owner = Uuid::parse_str(owner["Id"].as_str().unwrap()).unwrap();
    let member = accounts::create_user(&pool, owner, "Sam", "fixture".into())
        .await
        .unwrap();
    let sam = login(&f.app, "Sam", "sofa").await;
    let get = || f.read("/Sessions?deviceId=tv");
    let before = get().await;
    let id = before[0]["Id"].as_str().unwrap();
    let path = format!("/Sessions/{id}/User/{}", member.simple());
    let admin = Some(f.admin.as_str());
    let host = Some(f.viewer.as_str());
    let guest = Some(sam.as_str());
    for req in [Request::post(&path), Request::delete(&path)] {
        call(&f.app, req, None, None, StatusCode::UNAUTHORIZED).await;
    }
    for actor in [guest, host] {
        call(
            &f.app,
            Request::post(&path),
            actor,
            None,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    assert_eq!(get().await[0]["AdditionalUsers"], json!([]));
    let expected = json!([{"UserId":member.as_simple(),"UserName":"Sam"}]);
    for _ in 0..2 {
        call(
            &f.app,
            Request::post(&path),
            admin,
            None,
            StatusCode::NO_CONTENT,
        )
        .await;
        assert_eq!(get().await[0]["AdditionalUsers"], expected);
    }
    call(
        &f.app,
        Request::post(format!("/Sessions/{id}/Playing/Pause")),
        guest,
        None,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(
        f.read("/Sessions?deviceId=sofa").await[0]["AdditionalUsers"],
        json!([])
    );
    for actor in [guest, admin, host] {
        call(
            &f.app,
            Request::delete(&path),
            actor,
            None,
            StatusCode::NO_CONTENT,
        )
        .await;
        assert_eq!(get().await[0]["AdditionalUsers"], json!([]));
    }
    call(
        &f.app,
        Request::post(&path),
        admin,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    login(&f.app, "Lee", "tv").await;
    assert_eq!(get().await[0]["AdditionalUsers"], json!([]));
    call(
        &f.app,
        Request::post(&path),
        admin,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn malformed_and_missing_session_members_have_distinct_errors(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let before = f.read("/Sessions?deviceId=tv").await;
    let id = before[0]["Id"].as_str().unwrap();
    let admin = Some(f.admin.as_str());
    let path = format!("/Sessions/{id}/User/");
    let invalid = call(
        &f.app,
        Request::post(format!("{path}wrong")),
        admin,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(invalid["errors"]["userId"].is_array());
    let absent = Uuid::from_u128(47).simple();
    let bad = call(
        &f.app,
        Request::post(format!("{path}{absent}")),
        admin,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(bad.is_null());
    call(
        &f.app,
        Request::delete(format!("{path}{absent}")),
        admin,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let missing = format!("/Sessions/absent/User/{}", f.user.simple());
    for req in [Request::post(&missing), Request::delete(&missing)] {
        call(&f.app, req, admin, None, StatusCode::NOT_FOUND).await;
    }
    assert_eq!(f.read("/Sessions?deviceId=tv").await, before);
}
