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

// #93 T2/T3. Unmodified Jellyfin 12.4.0 waits for both sessions on each
// movie, announces a common start time and rejects Pause from a nonmember.
async fn expect_queue(
    tv: &mut Channel,
    laptop: &mut Channel,
    id: Uuid,
    movies: &[String],
    reason: &str,
    index: usize,
) -> [Uuid; 2] {
    let update = tv.receive("SyncPlayGroupUpdate").await;
    assert_eq!(laptop.receive("SyncPlayGroupUpdate").await, update);
    assert_eq!(update["Data"]["GroupId"], id.simple().to_string());
    assert_eq!(update["Data"]["Type"], "PlayQueue");
    let queue = &update["Data"]["Data"];
    assert_eq!(queue["Reason"], reason);
    assert_eq!(queue["PlayingItemIndex"], index);
    assert_eq!(queue["StartPositionTicks"], 0);
    assert_eq!(queue["IsPlaying"], false);
    assert_eq!(queue["ShuffleMode"], "Sorted");
    assert_eq!(queue["RepeatMode"], "RepeatNone");
    assert_utc(&queue["LastUpdate"]);
    let playlist = queue["Playlist"].as_array().unwrap();
    assert_eq!(playlist.len(), 2);
    let entries = [0, 1].map(|i| {
        assert_eq!(playlist[i]["ItemId"], movies[i]);
        let key = playlist[i]["PlaylistItemId"].as_str().unwrap();
        let entry = Uuid::parse_str(key).unwrap();
        assert_eq!(key, entry.simple().to_string());
        assert!(!entry.is_nil());
        assert_ne!(key, movies[i]);
        entry
    });
    assert_ne!(entries[0], entries[1]);
    entries
}

async fn assert_state(server: &Server, id: Uuid, actors: [&Login; 2], state: &str) {
    for actor in actors {
        let path = format!("/SyncPlay/{}", id.simple());
        let group = server
            .request(actor, Request::get(path), StatusCode::OK)
            .await;
        assert_eq!(group["GroupId"], id.simple().to_string());
        assert_eq!(group["State"], state);
    }
}

async fn ready(server: &Server, actor: &Login, entry: Uuid) {
    let when = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    server.post(actor, "/SyncPlay/Ready", json!({
        "PlaylistItemId":entry.as_simple(), "When":when, "PositionTicks":0, "IsPlaying":false
    }), StatusCode::NO_CONTENT).await;
}

async fn expect_command(socket: &mut Channel, id: Uuid, entry: Uuid, name: &str) -> Value {
    let mut message = socket.receive("SyncPlayCommand").await;
    let command = message["Data"].take();
    assert_eq!(command["GroupId"], id.simple().to_string());
    assert_eq!(command["PlaylistItemId"], entry.simple().to_string());
    assert_eq!(command["Command"], name);
    command
}

async fn expect_start(
    socket: &mut Channel,
    id: Uuid,
    entry: Uuid,
) -> chrono::DateTime<chrono::FixedOffset> {
    let command = expect_command(socket, id, entry, "Unpause").await;
    let utc = |field: &str| {
        let time = chrono::DateTime::parse_from_rfc3339(command[field].as_str().unwrap()).unwrap();
        assert_eq!(time.offset().local_minus_utc(), 0);
        time
    };
    let when = utc("When");
    let delay = (when - utc("EmittedAt")).num_milliseconds();
    assert!(
        (900..=1100).contains(&delay),
        "scheduled delay was {delay} ms"
    );
    socket.expect(json!({
        "MessageType":"SyncPlayGroupUpdate",
        "Data":{"GroupId":id.as_simple(),"Type":"StateUpdate","Data":{"Reason":"Ready","State":"Playing"}}
    })).await;
    when
}

async fn start_item(
    server: &Server,
    id: Uuid,
    actors: [&Login; 2],
    [tv, laptop]: [&mut Channel; 2],
    entry: Uuid,
) {
    assert_state(server, id, actors, "Waiting").await;
    ready(server, actors[0], entry).await;
    expect_command(tv, id, entry, "Pause").await;
    tv.keep_alive().await;
    laptop.keep_alive().await;

    ready(server, actors[1], entry).await;
    let when = expect_start(tv, id, entry).await;
    assert_eq!(expect_start(laptop, id, entry).await, when);
    assert_state(server, id, actors, "Playing").await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn each_movie_waits_for_both_members_and_ignores_outside_control(pool: PgPool) {
    let server = Server::start(&pool).await;
    let lee = login(&pool, "Lee", "tv").await;
    let robin = login(&pool, "Robin", "laptop").await;
    let members = [&lee, &robin];
    let (library, films) = movies(&pool, &server, lee.session.user_id).await;
    let alex = accounts::create_user(&pool, server.owner, "Alex", "fixture".into())
        .await
        .unwrap();
    accounts::set_grant(&pool, server.owner, alex, library, true)
        .await
        .unwrap();
    let outsider = login(&pool, "Alex", "phone").await;
    let mut tv = server.connect(&lee).await;
    let mut laptop = server.connect(&robin).await;
    let id = create(&server, &lee, &mut tv).await;
    join(&server, &robin, id).await;
    expect_joined(&mut laptop, id, &["Lee", "Robin"]).await;
    expect_update(&mut tv, id, "UserJoined", "Robin").await;

    server
        .post(
            &lee,
            "/SyncPlay/SetNewQueue",
            json!({
                "PlayingQueue":films, "PlayingItemPosition":0, "StartPositionTicks":0
            }),
            StatusCode::NO_CONTENT,
        )
        .await;
    let entries = expect_queue(&mut tv, &mut laptop, id, &films, "NewPlaylist", 0).await;
    start_item(&server, id, members, [&mut tv, &mut laptop], entries[0]).await;

    let request = Request::post("/SyncPlay/Pause")
        .header(header::AUTHORIZATION, authorization(&outsider, "phone"))
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(
        to_bytes(response.into_body(), 1024)
            .await
            .unwrap()
            .is_empty()
    );
    tv.keep_alive().await;
    laptop.keep_alive().await;
    assert_state(&server, id, members, "Playing").await;

    server
        .post(
            &robin,
            "/SyncPlay/NextItem",
            json!({
                "PlaylistItemId":entries[0].as_simple()
            }),
            StatusCode::NO_CONTENT,
        )
        .await;
    let next = expect_queue(&mut tv, &mut laptop, id, &films, "NextItem", 1).await;
    assert_eq!(next, entries);
    start_item(&server, id, members, [&mut tv, &mut laptop], entries[1]).await;
}

async fn expect_forbidden(server: &Server, actor: &Login, path: &str, body: &Value) {
    let request = Request::post(path)
        .header(
            header::AUTHORIZATION,
            authorization(actor, &actor.session.external_id),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    assert!(bytes.is_empty(), "expected an empty response for {path}");
}

// GMS media protection. Even an administrator cannot share a queue with a
// participant who lacks library access. Revocation applies to active sessions.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn every_participant_needs_current_access_to_the_queued_movies(pool: PgPool) {
    let server = Server::start(&pool).await;
    let lee = login(&pool, "Lee", "tv").await;
    let robin = login(&pool, "Robin", "laptop").await;
    let (library, films) = movies(&pool, &server, lee.session.user_id).await;
    let grant =
        |allowed| accounts::set_grant(&pool, server.owner, lee.session.user_id, library, allowed);
    let mut tv = server.connect(&lee).await;
    let mut laptop = server.connect(&robin).await;
    let id = create(&server, &lee, &mut tv).await;
    join(&server, &robin, id).await;
    expect_joined(&mut laptop, id, &["Lee", "Robin"]).await;
    expect_update(&mut tv, id, "UserJoined", "Robin").await;

    let queue = json!({"PlayingQueue":films, "PlayingItemPosition":0, "StartPositionTicks":0});
    grant(false).await.unwrap();
    expect_forbidden(&server, &robin, "/SyncPlay/SetNewQueue", &queue).await;
    tv.keep_alive().await;
    laptop.keep_alive().await;
    assert_state(&server, id, [&lee, &robin], "Idle").await;

    grant(true).await.unwrap();
    server
        .post(
            &robin,
            "/SyncPlay/SetNewQueue",
            queue,
            StatusCode::NO_CONTENT,
        )
        .await;
    let entries = expect_queue(&mut tv, &mut laptop, id, &films, "NewPlaylist", 0).await;

    grant(false).await.unwrap();
    let ready = json!({
        "PlaylistItemId":entries[0].as_simple(), "PositionTicks":0, "IsPlaying":false,
        "When":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    });
    expect_forbidden(&server, &lee, "/SyncPlay/Ready", &ready).await;
    let group = || {
        server.request(
            &robin,
            Request::get(format!("/SyncPlay/{}", id.simple())),
            StatusCode::OK,
        )
    };
    assert_eq!(group().await["Participants"], json!(["Robin"]));
    assert_eq!(group().await["State"], "Playing");
    expect_command(&mut laptop, id, entries[0], "Unpause").await;
    expect_state(&mut laptop, id, "Unpause", "Playing").await;
    tv.keep_alive().await;

    accounts::create_user(&pool, server.owner, "Alex", "fixture".into())
        .await
        .unwrap();
    let alex = login(&pool, "Alex", "phone").await;
    let mut phone = server.connect(&alex).await;
    expect_forbidden(
        &server,
        &alex,
        "/SyncPlay/Join",
        &json!({"GroupId":id.as_simple()}),
    )
    .await;
    assert_eq!(group().await["Participants"], json!(["Robin"]));
    phone.keep_alive().await;
}

async fn expect_state(socket: &mut Channel, group: Uuid, reason: &str, state: &str) {
    socket.expect(json!({
        "MessageType":"SyncPlayGroupUpdate",
        "Data":{"GroupId":group.as_simple(),"Type":"StateUpdate","Data":{"Reason":reason,"State":state}}
    })).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn seek_waits_for_current_reports_and_stays_within_the_movie(pool: PgPool) {
    let server = Server::start(&pool).await;
    let lee = login(&pool, "Lee", "tv").await;
    let robin = login(&pool, "Robin", "laptop").await;
    let (_, films) = movies(&pool, &server, lee.session.user_id).await;
    sqlx::query(
        "UPDATE media_files SET fs_device=1,fs_inode=2,byte_length=3,modified_ns=4,
                  duration_ns=2000000000 WHERE relative_path='Indigo.mp4'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut tv = server.connect(&lee).await;
    let mut laptop = server.connect(&robin).await;
    let id = create(&server, &lee, &mut tv).await;
    join(&server, &robin, id).await;
    expect_joined(&mut laptop, id, &["Lee", "Robin"]).await;
    expect_update(&mut tv, id, "UserJoined", "Robin").await;
    server
        .post(
            &lee,
            "/SyncPlay/SetNewQueue",
            json!({"PlayingQueue":films}),
            StatusCode::NO_CONTENT,
        )
        .await;
    let entries = expect_queue(&mut tv, &mut laptop, id, &films, "NewPlaylist", 0).await;
    start_item(
        &server,
        id,
        [&lee, &robin],
        [&mut tv, &mut laptop],
        entries[0],
    )
    .await;

    server
        .post(
            &lee,
            "/SyncPlay/Ping",
            json!({"Ping":32}),
            StatusCode::NO_CONTENT,
        )
        .await;
    server
        .request(
            &lee,
            Request::post("/SyncPlay/Pause"),
            StatusCode::NO_CONTENT,
        )
        .await;
    for socket in [&mut tv, &mut laptop] {
        expect_command(socket, id, entries[0], "Pause").await;
        expect_state(socket, id, "Pause", "Paused").await;
    }
    server
        .post(
            &robin,
            "/SyncPlay/Seek",
            json!({"PositionTicks":40000000}),
            StatusCode::NO_CONTENT,
        )
        .await;
    for socket in [&mut tv, &mut laptop] {
        let seek = expect_command(socket, id, entries[0], "Seek").await;
        assert_eq!(seek["PositionTicks"], 20000000);
        expect_state(socket, id, "Seek", "Waiting").await;
    }
    ready(&server, &robin, entries[1]).await;
    tv.keep_alive().await;
    laptop.keep_alive().await;
    server
        .request(
            &lee,
            Request::post("/SyncPlay/Unpause"),
            StatusCode::NO_CONTENT,
        )
        .await;
    server
        .post(
            &lee,
            "/SyncPlay/SetIgnoreWait",
            json!({"IgnoreWait":true}),
            StatusCode::NO_CONTENT,
        )
        .await;
    let report = |playing| {
        json!({"PlaylistItemId":entries[0],"PositionTicks":40000000,
        "When":chrono::Utc::now().to_rfc3339(),"IsPlaying":playing})
    };
    server
        .post(
            &robin,
            "/SyncPlay/Buffering",
            report(true),
            StatusCode::NO_CONTENT,
        )
        .await;
    server
        .post(
            &robin,
            "/SyncPlay/Ready",
            report(false),
            StatusCode::NO_CONTENT,
        )
        .await;
    for socket in [&mut tv, &mut laptop] {
        expect_state(socket, id, "Unpause", "Waiting").await;
        expect_state(socket, id, "Buffer", "Waiting").await;
        expect_start(socket, id, entries[0]).await;
    }
    server
        .request(
            &robin,
            Request::post("/SyncPlay/Stop"),
            StatusCode::NO_CONTENT,
        )
        .await;
    for socket in [&mut tv, &mut laptop] {
        let stop = expect_command(socket, id, entries[0], "Stop").await;
        assert_eq!(stop["PositionTicks"], 20000000);
    }
    assert_state(&server, id, [&lee, &robin], "Idle").await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn navigation_past_either_end_keeps_entries_and_does_not_send_stop(pool: PgPool) {
    let server = Server::start(&pool).await;
    let lee = login(&pool, "Lee", "tv").await;
    let robin = login(&pool, "Robin", "laptop").await;
    let (_, movies) = movies(&pool, &server, lee.session.user_id).await;
    let mut tv = server.connect(&lee).await;
    let mut laptop = server.connect(&robin).await;
    let id = create(&server, &lee, &mut tv).await;
    join(&server, &robin, id).await;
    expect_joined(&mut laptop, id, &["Lee", "Robin"]).await;
    expect_update(&mut tv, id, "UserJoined", "Robin").await;
    for (index, action) in [(1, "NextItem"), (0, "PreviousItem")] {
        server
            .post(
                &lee,
                "/SyncPlay/SetNewQueue",
                json!({
                    "PlayingQueue":movies, "PlayingItemPosition":index
                }),
                StatusCode::NO_CONTENT,
            )
            .await;
        let entries = expect_queue(&mut tv, &mut laptop, id, &movies, "NewPlaylist", index).await;
        server
            .post(
                &robin,
                &format!("/SyncPlay/{action}"),
                json!({
                    "PlaylistItemId":entries[index]
                }),
                StatusCode::NO_CONTENT,
            )
            .await;
        assert_state(&server, id, [&lee, &robin], "Idle").await;
        tv.keep_alive().await;
        laptop.keep_alive().await;
        server
            .post(
                &lee,
                "/SyncPlay/SetPlaylistItem",
                json!({"PlaylistItemId":entries[1]}),
                StatusCode::NO_CONTENT,
            )
            .await;
        assert_eq!(
            expect_queue(&mut tv, &mut laptop, id, &movies, "SetCurrentItem", 1).await,
            entries
        );
    }
    leave(&server, &robin, &mut laptop, id).await;
    expect_update(&mut tv, id, "UserLeft", "Robin").await;
    let start = tv.receive("SyncPlayCommand").await;
    assert_eq!(start["Data"]["Command"], "Unpause");
    expect_state(&mut tv, id, "Unpause", "Playing").await;
    let result = list(&server, &lee).await;
    assert_eq!(result[0]["State"], "Playing");
}
