// SPDX-License-Identifier: AGPL-3.0-or-later

//! #91. Unmodified Jellyfin 12.4.0 sends the changed movie or episode
//! followed by its parent summary in the same UserDataChanged event.
//! GMS must restrict the notification to sessions of the account that changed.

use super::*;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_favorite_change_reaches_both_devices_of_only_the_acting_user(pool: PgPool) {
    let server = Server::start(&pool).await;
    let phone = login(&pool, "Lee", "phone").await;
    let tv = login(&pool, "Lee", "tv").await;
    let admin = login(&pool, "Robin", "office").await;
    let user = phone.session.user_id;
    let (library, movies) = movies(&pool, &server, user).await;
    let item = movies[0].as_str();
    let mut sender = server.connect(&phone).await;
    let mut receiver = server.connect(&tv).await;
    let mut other = server.connect(&admin).await;

    server
        .request(
            &phone,
            Request::post(format!("/UserFavoriteItems/{item}")),
            StatusCode::OK,
        )
        .await;
    for channel in [&mut sender, &mut receiver] {
        let message = channel.receive("UserDataChanged").await;
        let data = &message["Data"];
        assert_eq!(data["UserId"], user.simple().to_string());
        let changes = data["UserDataList"].as_array().unwrap();
        assert_eq!(
            changes.len(),
            2,
            "expected the movie followed by its library"
        );
        let change = &changes[0];
        assert_eq!(change["ItemId"], item);
        assert_eq!(change["Key"], Uuid::parse_str(item).unwrap().to_string());
        assert_eq!(change["IsFavorite"], true);
        assert_eq!(change["PlayCount"], 0);
        assert_eq!(change["PlaybackPositionTicks"], 0);
        assert_eq!(change["Played"], false);
        let summary = &changes[1];
        assert_eq!(summary["ItemId"], library.simple().to_string());
        assert_eq!(summary["Key"], library.to_string());
        assert_eq!(summary["PlayCount"], 0);
        assert_eq!(summary["IsFavorite"], false);
        assert_eq!(summary["Played"], false);
        assert_eq!(summary["PlaybackPositionTicks"], 0);
        assert_eq!(summary["UnplayedItemCount"], 2);
        assert_eq!(summary["PlayedPercentage"].as_f64(), Some(0.0));
        channel.keep_alive().await;
    }
    other.keep_alive().await;

    let saved = server
        .request(
            &tv,
            Request::get(format!("/UserItems/{item}/UserData")),
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["IsFavorite"], true);
    assert_eq!(saved["Key"], Uuid::parse_str(item).unwrap().to_string());
}

async fn season_with_unavailable_episode(
    pool: &PgPool,
    server: &Server,
    user: Uuid,
) -> (Uuid, Uuid, Uuid) {
    use gms_store::catalog::{self, Item};

    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('TV','shows') RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    accounts::set_grant(pool, server.owner, user, library, true)
        .await
        .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let root = catalog::register_root(&mut db, library, "/Shows")
        .await
        .unwrap();
    let series_id = catalog::create_item(&mut db, library, Item::Series, "Harbor")
        .await
        .unwrap();
    let season_id = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id,
            number: 2,
        },
        "Season 2",
    )
    .await
    .unwrap();
    let mut episodes = Vec::new();
    for (number, title) in [(3, "Dock"), (4, "Bay"), (5, "Crossing")] {
        let episode =
            catalog::create_item(&mut db, library, Item::Episode { season_id, number }, title)
                .await
                .unwrap();
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, &format!("{title}.mp4"))
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, episode, "Main").await.unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        if number == 5 {
            sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
                .bind(file)
                .execute(&mut *db)
                .await
                .unwrap();
        }
        episodes.push(episode);
    }
    (series_id, season_id, episodes[0])
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn marking_an_episode_played_summarizes_only_visible_siblings_in_the_same_event(
    pool: PgPool,
) {
    let server = Server::start(&pool).await;
    let tv = login(&pool, "Lee", "tv").await;
    let user = tv.session.user_id;
    let (series, season, episode) = season_with_unavailable_episode(&pool, &server, user).await;
    let mut channel = server.connect(&tv).await;

    server
        .request(
            &tv,
            Request::post(format!("/UserPlayedItems/{}", episode.simple())),
            StatusCode::OK,
        )
        .await;
    let message = channel.receive("UserDataChanged").await;
    let data = &message["Data"];
    assert_eq!(data["UserId"], user.simple().to_string());
    let changes = data["UserDataList"].as_array().unwrap();
    assert_eq!(
        changes.len(),
        2,
        "expected the episode followed by its season"
    );
    let change = &changes[0];
    assert_eq!(change["ItemId"], episode.simple().to_string());
    assert_eq!(change["Key"], format!("{series}002003"));
    assert_eq!(change["Played"], true);
    assert_eq!(change["PlayCount"], 1);
    let summary = &changes[1];
    assert_eq!(summary["ItemId"], season.simple().to_string());
    assert_eq!(summary["Key"], format!("{series}002"));
    assert_eq!(summary["UnplayedItemCount"], 1);
    assert_eq!(summary["PlayedPercentage"].as_f64(), Some(50.0));
    channel.keep_alive().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_forbidden_favorite_change_notifies_neither_account(pool: PgPool) {
    let server = Server::start(&pool).await;
    let phone = login(&pool, "Lee", "phone").await;
    let admin = login(&pool, "Robin", "office").await;
    let (_, movies) = movies(&pool, &server, phone.session.user_id).await;
    let mut sender = server.connect(&phone).await;
    let mut other = server.connect(&admin).await;

    let request = Request::post(format!(
        "/UserFavoriteItems/{}?userId={}",
        movies[0],
        server.owner.simple()
    ))
    .header(
        header::AUTHORIZATION,
        authorization(&phone, &phone.session.external_id),
    )
    .body(Body::empty())
    .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    sender.keep_alive().await;
    other.keep_alive().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_first_committed_stop_announces_the_personal_position(pool: PgPool) {
    use gms_store::progress::{self, Event, Playback};

    let server = Server::start(&pool).await;
    let tv = login(&pool, "Lee", "tv").await;
    let phone = login(&pool, "Lee", "phone").await;
    let user = tv.session.user_id;
    let (_, movies) = movies(&pool, &server, user).await;
    let item = Uuid::parse_str(&movies[0]).unwrap();
    let file: Uuid = sqlx::query_scalar(
        "SELECT file_id FROM gms_primary_files p JOIN editions e ON e.id=p.edition_id WHERE e.item_id=$1",
    ).bind(item).fetch_one(&pool).await.unwrap();
    let id = progress::reserve(&pool, user, tv.session.id, item)
        .await
        .unwrap();
    let play = Playback {
        actor: user,
        session_id: tv.session.id,
        play_session_id: id,
        item_id: item,
        file_id: file,
    };
    assert!(
        progress::report(&pool, play, Event::Start(None))
            .await
            .unwrap()
    );
    let mut sender = server.connect(&tv).await;
    let mut receiver = server.connect(&phone).await;
    let stop =
        || {
            let request = Request::post("/Sessions/Playing/Stopped")
            .header(header::AUTHORIZATION, authorization(&tv, "tv"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "ItemId":item,"PlaySessionId":id,"MediaSourceId":file,"PositionTicks":12000000
            }).to_string())).unwrap();
            server.app.clone().oneshot(request)
        };
    assert_eq!(stop().await.unwrap().status(), StatusCode::NO_CONTENT);
    for channel in [&mut sender, &mut receiver] {
        let change = channel.receive("UserDataChanged").await;
        assert_eq!(change["Data"]["UserId"], user.simple().to_string());
        let data = &change["Data"]["UserDataList"][0];
        assert_eq!(data["ItemId"], movies[0]);
        assert_eq!(data["PlayCount"], 1);
        assert_eq!(data["PlaybackPositionTicks"], 12000000);
    }
    assert_eq!(stop().await.unwrap().status(), StatusCode::NO_CONTENT);
    sender.keep_alive().await;
    receiver.keep_alive().await;
}
