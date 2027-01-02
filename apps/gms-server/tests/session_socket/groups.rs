// SPDX-License-Identifier: AGPL-3.0-or-later

//! #93 T1. Unmodified Jellyfin 12.4.0 with two synthetic MediaBrowser
//! sessions sends GroupJoined before the initial Stop. Membership belongs
//! to each session, while Participants lists each account only once.

use super::*;

fn assert_utc(value: &Value) {
    let time = chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap()).unwrap();
    assert_eq!(time.offset().local_minus_utc(), 0);
}

fn assert_group(group: &Value, id: Uuid, participants: &[&str]) {
    assert_eq!(group["GroupId"], id.simple().to_string());
    assert_eq!(group["GroupName"], "Screen");
    assert_eq!(group["State"], "Idle");
    assert_eq!(group["Participants"], json!(participants));
    assert_utc(&group["LastUpdatedAt"]);
}

async fn expect_joined(socket: &mut Channel, id: Uuid, participants: &[&str]) {
    let update = socket.receive("SyncPlayGroupUpdate").await;
    assert_eq!(update["Data"]["GroupId"], id.simple().to_string());
    assert_eq!(update["Data"]["Type"], "GroupJoined");
    assert_group(&update["Data"]["Data"], id, participants);

    let message = socket.receive("SyncPlayCommand").await;
    let command = &message["Data"];
    assert_eq!(command["GroupId"], id.simple().to_string());
    assert_eq!(
        command["PlaylistItemId"],
        "00000000000000000000000000000000"
    );
    assert_eq!(command["Command"], "Stop");
    assert_eq!(command["PositionTicks"], 0);
    assert_utc(&command["EmittedAt"]);
    assert_utc(&command["When"]);
}

async fn list(server: &Server, actor: &Login) -> Value {
    server
        .request(actor, Request::get("/SyncPlay/List"), StatusCode::OK)
        .await
}

async fn assert_only_group(server: &Server, actor: &Login, id: Uuid, participants: &[&str]) {
    let groups = list(server, actor).await;
    assert_eq!(groups.as_array().unwrap().len(), 1);
    assert_group(&groups[0], id, participants);
}

async fn create(server: &Server, actor: &Login, socket: &mut Channel) -> Uuid {
    let group = server
        .post(
            actor,
            "/SyncPlay/New",
            json!({"GroupName":"Screen"}),
            StatusCode::OK,
        )
        .await;
    let id = Uuid::parse_str(group["GroupId"].as_str().unwrap()).unwrap();
    assert!(!id.is_nil());
    assert_group(&group, id, &["Lee"]);
    expect_joined(socket, id, &["Lee"]).await;
    id
}

async fn join(server: &Server, actor: &Login, id: Uuid) {
    server
        .post(
            actor,
            "/SyncPlay/Join",
            json!({"GroupId":id.as_simple()}),
            StatusCode::NO_CONTENT,
        )
        .await;
}

async fn leave(server: &Server, actor: &Login, socket: &mut Channel, id: Uuid) {
    server
        .request(
            actor,
            Request::post("/SyncPlay/Leave"),
            StatusCode::NO_CONTENT,
        )
        .await;
    expect_update(socket, id, "GroupLeft", &id.to_string()).await;
}

async fn expect_update(socket: &mut Channel, id: Uuid, kind: &str, data: &str) {
    socket
        .expect(json!({
            "MessageType":"SyncPlayGroupUpdate",
            "Data":{"GroupId":id.as_simple(),"Type":kind,"Data":data}
        }))
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn group_membership_changes_reach_each_session_in_order(pool: PgPool) {
    let server = Server::start(&pool).await;
    let lee = login(&pool, "Lee", "tv").await;
    let robin = login(&pool, "Robin", "laptop").await;
    movies(&pool, &server, lee.session.user_id).await;
    let mut tv = server.connect(&lee).await;
    let mut laptop = server.connect(&robin).await;

    assert_eq!(list(&server, &lee).await, json!([]));
    let id = create(&server, &lee, &mut tv).await;
    assert_only_group(&server, &robin, id, &["Lee"]).await;

    join(&server, &robin, id).await;
    expect_joined(&mut laptop, id, &["Lee", "Robin"]).await;
    expect_update(&mut tv, id, "UserJoined", "Robin").await;
    for actor in [&lee, &robin] {
        let group = server
            .request(
                actor,
                Request::get(format!("/SyncPlay/{}", id.simple())),
                StatusCode::OK,
            )
            .await;
        assert_group(&group, id, &["Lee", "Robin"]);
    }

    leave(&server, &robin, &mut laptop, id).await;
    expect_update(&mut tv, id, "UserLeft", "Robin").await;
    assert_only_group(&server, &lee, id, &["Lee"]).await;

    leave(&server, &lee, &mut tv, id).await;
    assert_eq!(list(&server, &robin).await, json!([]));
    tv.keep_alive().await;
    laptop.keep_alive().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn one_account_can_leave_on_one_device_and_stay_on_another(pool: PgPool) {
    let server = Server::start(&pool).await;
    let first = login(&pool, "Lee", "tv").await;
    let second = login(&pool, "Lee", "phone").await;
    assert_eq!(first.session.user_id, second.session.user_id);
    assert_ne!(first.session.id, second.session.id);
    movies(&pool, &server, first.session.user_id).await;
    let mut tv = server.connect(&first).await;
    let mut phone = server.connect(&second).await;

    let id = create(&server, &first, &mut tv).await;
    join(&server, &second, id).await;
    expect_joined(&mut phone, id, &["Lee"]).await;
    expect_update(&mut tv, id, "UserJoined", "Lee").await;
    assert_only_group(&server, &first, id, &["Lee"]).await;

    leave(&server, &second, &mut phone, id).await;
    expect_update(&mut tv, id, "UserLeft", "Lee").await;
    assert_only_group(&server, &first, id, &["Lee"]).await;
    leave(&server, &first, &mut tv, id).await;
    assert_eq!(list(&server, &second).await, json!([]));
    tv.keep_alive().await;
    phone.keep_alive().await;
}
