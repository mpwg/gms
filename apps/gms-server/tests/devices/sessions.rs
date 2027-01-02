// SPDX-License-Identifier: AGPL-3.0-or-later

//! #91 T1. Unmodified Jellyfin 12.4.0, two sessions belonging to the
//! same non-administrator and a separate administrator.

use super::{Fixture, Request, StatusCode, Value, call, json, login};
use sqlx::PgPool;

impl Fixture {
    async fn sessions(&self, query: &str) -> Value {
        call(
            &self.app,
            Request::get(format!("/Sessions{query}")),
            Some(&self.viewer),
            None,
            StatusCode::OK,
        )
        .await
    }

    async fn report(
        &self,
        token: &str,
        suffix: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> Value {
        call(
            &self.app,
            Request::post(format!("/Sessions/Capabilities{suffix}")),
            Some(token),
            body,
            status,
        )
        .await
    }
}

fn by_device<'a>(list: &'a Value, device: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|row| row["DeviceId"] == device)
        .unwrap()
}

fn initial(persistent: bool) -> Value {
    json!({"PlayableMediaTypes":[],"SupportedCommands":[],"SupportsMediaControl":false,"SupportsPersistentIdentifier":persistent})
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn two_clients_replace_only_their_own_capabilities(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let phone = login(&f.app, "Lee", "phone").await;
    let before = f.sessions("").await;
    assert_eq!(before.as_array().unwrap().len(), 2);
    assert_eq!(f.read("/Sessions").await.as_array().unwrap().len(), 3);
    let tv = by_device(&before, "tv");
    assert_eq!(tv["Capabilities"], initial(true));
    assert_eq!(tv["Client"], "Projector");
    assert_eq!(tv["ApplicationVersion"], "1.2");
    assert_eq!(tv["UserName"], "Lee");
    assert_eq!(tv["UserId"], f.user.simple().to_string());
    assert_eq!(tv["IsActive"], true);
    assert_eq!(tv["LastPlaybackCheckIn"], "0001-01-01T00:00:00.0000000Z");
    assert_eq!(tv["PlayState"]["IsPaused"], false);
    let sid = tv["Id"].as_str().unwrap();
    f.report(&f.viewer, &format!("?id={sid}&playableMediaTypes=Video,Audio&supportedCommands=DisplayMessage,SetVolume&supportsMediaControl=true&supportsPersistentIdentifier=false"),None,StatusCode::NO_CONTENT).await;
    f.report(&phone, "/Full",Some(json!({"playableMediaTypes":["audio","Video","Audio"],"supportedCommands":["select","toggleosd"]})),StatusCode::NO_CONTENT).await;
    let updated = f.sessions("").await;
    let tv = by_device(&updated, "tv");
    assert_eq!(
        tv["Capabilities"],
        json!({
            "PlayableMediaTypes":["Video","Audio"],"SupportedCommands":["DisplayMessage","SetVolume"],
            "SupportsMediaControl":true,"SupportsPersistentIdentifier":false
        })
    );
    assert_eq!(tv["SupportsRemoteControl"], false);
    let mobile = by_device(&updated, "phone");
    assert_eq!(
        mobile["Capabilities"],
        json!({
            "PlayableMediaTypes":["Audio","Video","Audio"],"SupportedCommands":["Select","ToggleOsd"],
            "SupportsMediaControl":false,"SupportsPersistentIdentifier":false
        })
    );
    for session in [tv, mobile] {
        for key in ["PlayableMediaTypes", "SupportedCommands"] {
            assert_eq!(session[key], session["Capabilities"][key]);
        }
        // Jellyfin 12.4.0 reports the declaration in Capabilities, but
        // the session cannot accept media control without a channel.
        assert_eq!(session["SupportsMediaControl"], false);
    }
    let raw = updated.to_string();
    for secret in [&f.admin, &f.viewer, &phone] {
        assert!(!raw.contains(secret));
    }
    f.report(&f.viewer, "/Full", Some(json!({})), StatusCode::NO_CONTENT)
        .await;
    let reset = f.sessions("").await;
    assert_eq!(by_device(&reset, "tv")["Capabilities"], initial(false));
    assert_eq!(
        by_device(&reset, "phone")["Capabilities"],
        mobile["Capabilities"]
    );
    assert_eq!(
        f.read("/Devices/Info?id=tv").await["Capabilities"],
        initial(true)
    );
    f.report(&f.viewer, "", None, StatusCode::NO_CONTENT).await;
    assert_eq!(
        f.sessions("?deviceId=tv").await[0]["Capabilities"],
        initial(true)
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn selecting_a_session_requires_a_live_login_on_the_same_account(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let phone = login(&f.app, "Lee", "phone").await;
    let all = f.read("/Sessions").await;
    let target = |device| by_device(&all, device)["Id"].as_str().unwrap();
    let route = |id: &str| {
        format!(
            "?id={id}&playableMediaTypes=Audio,Unknown,Fiction&playableMediaTypes=Video&supportedCommands=Select,Fiction&supportedCommands=Play"
        )
    };
    for id in [
        "missing",
        "00000000000000000000000000000000",
        target("office"),
    ] {
        f.report(&f.viewer, &route(id), None, StatusCode::NOT_FOUND)
            .await;
        f.report(
            &f.viewer,
            &format!("/Full?id={id}"),
            Some(json!({})),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    let id = target("phone");
    f.report(&f.viewer, &route(id), None, StatusCode::NO_CONTENT)
        .await;
    let phone_list = f.sessions("?deviceId=PHONE").await;
    assert_eq!(phone_list.as_array().unwrap().len(), 1);
    let caps = &phone_list[0]["Capabilities"];
    assert_eq!(
        caps["PlayableMediaTypes"],
        json!(["Audio", "Unknown", "Video"])
    );
    assert_eq!(caps["SupportedCommands"], json!(["Select", "Play"]));
    assert_eq!(caps["SupportsPersistentIdentifier"], true);
    let all_after = f.read("/Sessions").await;
    for device in ["tv", "office"] {
        assert_eq!(by_device(&all_after, device)["Capabilities"], initial(true));
    }
    let profile = json!({
        "DeviceProfile":{"Name":"Pod","MaxStreamingBitrate":null},
        "AppStoreUrl":"https://example.test/","IconUrl":"https://example.test/icon"
    });
    f.report(
        &f.viewer,
        &format!("/Full?id={id}"),
        Some(profile),
        StatusCode::NO_CONTENT,
    )
    .await;
    let updated = f.sessions("?deviceId=phone").await;
    let saved = &updated[0]["Capabilities"];
    assert_eq!(saved["DeviceProfile"]["Name"], "Pod");
    assert_eq!(saved["DeviceProfile"]["MaxStaticBitrate"], 8_000_000);
    assert!(saved["DeviceProfile"].get("MaxStreamingBitrate").is_none());
    assert_eq!(saved["DeviceProfile"]["DirectPlayProfiles"], json!([]));
    assert_eq!(saved["AppStoreUrl"], "https://example.test/");
    assert_eq!(saved["IconUrl"], "https://example.test/icon");
    call(
        &f.app,
        Request::post("/Sessions/Logout"),
        Some(&phone),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    f.report(&f.viewer, &route(id), None, StatusCode::NOT_FOUND)
        .await;
    assert_eq!(f.sessions("?deviceId=phone").await, json!([]));
    login(&f.app, "Lee", "phone").await;
    assert_eq!(
        f.sessions("?deviceId=phone").await[0]["Capabilities"],
        initial(true)
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn validation_and_denials_do_not_replace_a_good_report(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for req in [
        Request::get("/Sessions?activeWithinSeconds=bogus"),
        Request::post("/Sessions/Capabilities"),
        Request::post("/Sessions/Capabilities/Full"),
    ] {
        call(&f.app, req, None, None, StatusCode::UNAUTHORIZED).await;
    }
    f.report(
        &f.viewer,
        "?playableMediaTypes=Video&supportsMediaControl=true",
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let bad = f
        .report(
            &f.viewer,
            "?supportsMediaControl=1&supportsPersistentIdentifier=No",
            None,
            StatusCode::BAD_REQUEST,
        )
        .await;
    for field in ["supportsMediaControl", "supportsPersistentIdentifier"] {
        assert!(bad["errors"][field].is_array());
    }
    let both = f
        .report(&f.viewer, "?id=&Id=second", None, StatusCode::BAD_REQUEST)
        .await;
    assert!(both["errors"]["id"].is_array());
    let json_type = f
        .report(&f.viewer, "/Full", None, StatusCode::UNSUPPORTED_MEDIA_TYPE)
        .await;
    assert_eq!(json_type["status"], 415);
    for (doc, key) in [
        (Value::Null, "capabilities"),
        (json!([]), "$"),
        (json!({"PlayableMediaTypes":["Egg"]}), "$[0]"),
        (json!({"SupportedCommands":["Play","Fake"]}), "$[1]"),
        (
            json!({"DeviceProfile":{"DirectPlayProfiles":[{"Type":"Camera"}]}}),
            "$.DeviceProfile.DirectPlayProfiles[0].Type",
        ),
        (json!({"DeviceProfile":[]}), "$.DeviceProfile"),
    ] {
        let error = f
            .report(&f.viewer, "/Full", Some(doc), StatusCode::BAD_REQUEST)
            .await;
        assert!(error["errors"][key].is_array(), "{key}");
    }
    for document in [
        json!({"IconUrl":"test\u{0000}"}),
        json!({"DeviceProfile":{"TranscodingProfiles":vec![json!({});220]}}),
    ] {
        f.report(&f.viewer, "/Full", Some(document), StatusCode::BAD_REQUEST)
            .await;
    }
    let current = f.sessions("").await;
    assert_eq!(current[0]["PlayableMediaTypes"], json!(["Video"]));
    assert_eq!(current[0]["Capabilities"]["SupportsMediaControl"], true);
    assert_eq!(current[0]["SupportsMediaControl"], false);
    assert_eq!(current[0]["SupportsRemoteControl"], false);
    assert_eq!(
        f.sessions(&format!("?controllableByUserId={}", f.user))
            .await,
        json!([])
    );
    let invalid = call(
        &f.app,
        Request::get("/Sessions?activeWithinSeconds=bogus&controllableByUserId=wrong"),
        Some(&f.viewer),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        invalid["errors"]["activeWithinSeconds"],
        json!(["The value 'bogus' is not valid."])
    );
    assert_eq!(
        invalid["errors"]["controllableByUserId"],
        json!(["The value 'wrong' is not valid."])
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn session_filters_and_aliases_follow_live_state(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    login(&f.app, "Lee", "phone").await;
    sqlx::query("UPDATE sessions SET created_at=now()-interval '10 minutes' WHERE device_id IN (SELECT id FROM devices WHERE external_id='phone')")
        .execute(&pool).await.unwrap();
    for seconds in [-1, 0, 1200] {
        assert_eq!(
            f.sessions(&format!("?activeWithinSeconds={seconds}"))
                .await
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    assert_eq!(
        f.sessions("?activeWithinSeconds=300")
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(f.sessions("?deviceId=office").await, json!([]));
    call(
        &f.app,
        Request::post("/Devices/Options?id=phone"),
        Some(&f.admin),
        Some(json!({"CustomName":"Oak"})),
        StatusCode::NO_CONTENT,
    )
    .await;
    let updated = f.sessions("?deviceId=phone").await;
    assert_eq!(updated[0]["HasCustomDeviceName"], true);
    assert_eq!(updated[0]["DeviceName"], "Oak");
}
