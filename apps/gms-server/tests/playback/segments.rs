// SPDX-License-Identifier: AGPL-3.0-or-later

//! #92. GetItemSegments on Jellyfin 12.4.0, requested by Plezy 2.26.0 Linux.
//! The unmodified reference had no markers on the synthetic movie or episode.

use super::{
    Body, Library, PgPool, Request, ServiceExt, StatusCode, Uuid, Value, accounts, header, json,
};

async fn checked(c: &Library, path: &str, expected: StatusCode) -> Value {
    let (status, headers, bytes) = c.read("GET", path, None, None).await;
    assert_eq!(status, expected, "GET {path}");
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn empty_markers_follow_the_live_grant_and_hide_inaccessible_items(pool: PgPool) {
    let c = Library::new(&pool, "mkv").await;
    let path = format!("/MediaSegments/{}", c.item.simple());
    let missing = format!("/MediaSegments/{}", Uuid::new_v4());
    let page = json!({"Items":[], "TotalRecordCount":0, "StartIndex":0});
    assert_eq!(checked(&c, &path, StatusCode::OK).await, page);
    assert_eq!(
        checked(
            &c,
            &format!("{path}?includeSegmentTypes=Intro,Outro"),
            StatusCode::OK
        )
        .await,
        page
    );
    let absent = checked(&c, &missing, StatusCode::NOT_FOUND).await;
    assert_eq!(absent["title"], "Not Found");
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    assert_eq!(checked(&c, &path, StatusCode::NOT_FOUND).await, absent);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn validate_segment_filters_and_item_after_authentication(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let path = format!("/MediaSegments/{}", c.item);
    let name = "includeSegmentTypes";
    for (url, field, reason) in [
        (
            "/MediaSegments/wrong".to_owned(),
            "itemId",
            "The value 'wrong' is not valid.",
        ),
        (format!("{path}?{name}="), name, "The value '' is invalid."),
        (
            format!("{path}?{name}=6"),
            name,
            "The value '6' is invalid.",
        ),
        (
            format!("{path}?{name}=Intro,6"),
            name,
            "The value 'Intro,6' is invalid.",
        ),
        (
            format!("{path}?{name}=Intro,"),
            name,
            "The value 'Intro,' is not valid.",
        ),
        (
            format!("{path}?{name}=Intro,wrong"),
            name,
            "The value 'Intro,wrong' is not valid.",
        ),
        (
            format!("{path}?{name}=Intro&{name}=bad"),
            name,
            "The value 'bad' is not valid.",
        ),
    ] {
        let req = Request::get(&url).body(Body::empty()).unwrap();
        let response = c.app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let invalid = checked(&c, &url, StatusCode::BAD_REQUEST).await;
        assert_eq!(invalid["errors"], json!({(field):[reason]}));
    }
}

// Synthetic segments exercise the OpenAPI 12.4.0 MediaSegmentDto fields.
// The reference run covers empty media and field validation only.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn marker_filters_use_ordered_segment_ids_and_100ns_ticks(pool: PgPool) {
    use gms_store::media_segments::{self, Kind, Segment};
    let c = Library::new(&pool, "mp4").await;
    let edition: Uuid =
        sqlx::query_scalar("SELECT edition_id FROM gms_active_files WHERE file_id=$1")
            .bind(c.source)
            .fetch_one(&pool)
            .await
            .unwrap();
    let intro = Segment {
        id: Uuid::new_v4(),
        kind: Kind::Intro,
        start_ticks: 50,
        end_ticks: 999_999,
    };
    let recap = Segment {
        id: Uuid::new_v4(),
        kind: Kind::Recap,
        start_ticks: 1_000_000,
        end_ticks: 2_000_000,
    };
    let outro = Segment {
        id: Uuid::new_v4(),
        kind: Kind::Outro,
        start_ticks: 10_000_000,
        end_ticks: 19_999_999,
    };
    let path = format!("/MediaSegments/{}", c.item.simple());
    let url =
        format!("{path}?IncludeSegmentTypes=intro,%20Preview&includeSegmentTypes=Outro,Intro");
    assert_eq!(
        checked(&c, &url, StatusCode::OK).await["TotalRecordCount"],
        0
    );
    media_segments::replace(
        &pool,
        c.admin,
        media_segments::Source {
            item: c.item,
            edition,
            file: c.source,
        },
        &[intro, recap, outro],
    )
    .await
    .unwrap();
    let page = checked(&c, &url, StatusCode::OK).await;
    assert_eq!(
        page,
        json!({"StartIndex":0,"TotalRecordCount":2,"Items":[
            {"Id":intro.id.simple().to_string(),"ItemId":c.item.simple().to_string(),"Type":"Intro",
                "StartTicks":50,"EndTicks":999_999},
            {"Id":outro.id.simple().to_string(),"ItemId":c.item.simple().to_string(),"Type":"Outro",
                "StartTicks":10_000_000,"EndTicks":19_999_999}
        ]})
    );
    assert_eq!(c.get_json(&path).await["TotalRecordCount"], 3);
    assert_eq!(
        c.get_json(&format!("{path}?includeSegmentTypes=5,4")).await,
        page
    );
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    let denied = checked(&c, &url, StatusCode::NOT_FOUND).await;
    assert!(denied.get("Items").is_none());
}
