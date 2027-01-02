// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unmodified Jellyfin 12.4.0, two synthetic API users and an idle group.

use super::*;

async fn access(f: &Fixture, mode: &str) {
    call(
        &f.app,
        Request::post(format!("/Users/{}/Policy", f.user)),
        Some(&f.admin),
        Some(json!({"SyncPlayAccess":mode})),
        StatusCode::NO_CONTENT,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn access_changes_take_effect_on_an_existing_connection(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let admin = Some(f.admin.as_str());
    let viewer = Some(f.viewer.as_str());
    let create = || Request::post("/SyncPlay/New");
    let join = || Request::post("/SyncPlay/Join");
    let leave = || Request::post("/SyncPlay/Leave");
    let list = || Request::get("/SyncPlay/List");
    let screen = json!({"GroupName":"Screen"});
    let created = call(
        &f.app,
        create(),
        admin,
        Some(screen.clone()),
        StatusCode::OK,
    )
    .await;
    let path = format!("/SyncPlay/{}", created["GroupId"].as_str().unwrap());
    let read = || Request::get(&path);
    let request = json!({"GroupId":created["GroupId"]});
    for route in [create(), join(), leave(), read(), list()] {
        call(&f.app, route, None, None, StatusCode::UNAUTHORIZED).await;
    }
    access(&f, "JoinGroups").await;
    call(
        &f.app,
        create(),
        viewer,
        Some(screen.clone()),
        StatusCode::FORBIDDEN,
    )
    .await;
    call(
        &f.app,
        join(),
        viewer,
        Some(request.clone()),
        StatusCode::NO_CONTENT,
    )
    .await;
    let together = call(&f.app, read(), viewer, None, StatusCode::OK).await;
    assert_eq!(together["Participants"], json!(["Robin", "Lee"]));
    access(&f, "None").await;
    for (route, body) in [
        (list(), None),
        (read(), None),
        (create(), Some(screen)),
        (join(), Some(request)),
        (leave(), None),
    ] {
        call(&f.app, route, viewer, body, StatusCode::FORBIDDEN).await;
    }
    let solo = call(&f.app, read(), admin, None, StatusCode::OK).await;
    assert_eq!(solo["Participants"], json!(["Robin"]));
    access(&f, "CreateAndJoinGroups").await;
    call(&f.app, leave(), viewer, None, StatusCode::FORBIDDEN).await;
    call(&f.app, leave(), admin, None, StatusCode::NO_CONTENT).await;
    assert_eq!(
        call(&f.app, read(), admin, None, StatusCode::NOT_FOUND).await["status"],
        404
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_groups_and_invalid_documents_create_no_membership(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let auth = Some(f.viewer.as_str());
    for operation in ["New", "Join"] {
        let path = format!("/SyncPlay/{operation}");
        call(
            &f.app,
            Request::post(&path),
            auth,
            None,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        )
        .await;
        let problem = call(
            &f.app,
            Request::post(&path),
            auth,
            Some(Value::Null),
            StatusCode::BAD_REQUEST,
        )
        .await;
        for key in ["", "requestData"] {
            assert!(problem["errors"][key].is_array());
        }
    }
    let problem = call(
        &f.app,
        Request::post("/SyncPlay/New"),
        auth,
        Some(json!({"GroupName":"a".repeat(201)})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(problem["errors"]["GroupName"].is_array());
    call(
        &f.app,
        Request::post("/SyncPlay/Join"),
        auth,
        Some(json!({"GroupId":"malformed"})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for body in [json!({}), json!({"GroupId":Uuid::new_v4()})] {
        call(
            &f.app,
            Request::post("/SyncPlay/Join"),
            auth,
            Some(body),
            StatusCode::NO_CONTENT,
        )
        .await;
    }
    call(
        &f.app,
        Request::post("/SyncPlay/Leave"),
        auth,
        None,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(
        call(
            &f.app,
            Request::get("/SyncPlay/List"),
            auth,
            None,
            StatusCode::OK
        )
        .await,
        json!([])
    );
    let created = call(
        &f.app,
        Request::post("/SyncPlay/New"),
        auth,
        Some(json!({})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(created["GroupName"], "");
    call(
        &f.app,
        Request::post("/Sessions/Logout"),
        auth,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let visible = call(
        &f.app,
        Request::get("/SyncPlay/List"),
        Some(&f.admin),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(visible, json!([]));
}
