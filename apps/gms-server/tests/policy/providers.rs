// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102. Jellyfin 12.4.0 exposes one local Id/Name pair on each route
//! in a fresh installation. GMS advertises the provider IDs it accepts.

use super::{
    Body, Fixture, PgPool, Request, ServiceExt, StatusCode, header, json, request, to_bytes,
};

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn providers_require_a_current_admin_and_agree_with_the_account_policy(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let user = f.profile(&f.a).await;
    for (url, field, name) in [
        (
            "/Auth/Providers",
            "AuthenticationProviderId",
            "Local password",
        ),
        (
            "/Auth/PasswordResetProviders",
            "PasswordResetProviderId",
            "Administrator reset",
        ),
    ] {
        let reply = request(&f.app, Some(&f.admin), "GET", url, None, StatusCode::OK).await;
        assert_eq!(reply, json!([{"Id":user["Policy"][field],"Name":name}]));
        assert_eq!(reply[0]["Id"], "Gms.Local");
        for (actor, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(&f.b), StatusCode::FORBIDDEN),
        ] {
            let mut query = Request::get(url);
            if let Some(login) = actor {
                query = query.header(
                    header::AUTHORIZATION,
                    format!(r#"MediaBrowser Token="{}""#, login.token),
                );
            }
            let response = f
                .app
                .clone()
                .oneshot(query.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_full_policy_round_trip_preserves_private_accounts(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let user = f.profile(&f.a).await;
    assert_eq!(user["Policy"]["IsHidden"], true);
    f.change(
        &f.admin,
        f.a.session.user_id,
        user["Policy"].clone(),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.change(
        &f.admin,
        f.a.session.user_id,
        json!({"IsHidden":false,"IsAdministrator":true}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(f.profile(&f.a).await["Policy"], user["Policy"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn directory_uses_the_first_filter_value_and_reports_invalid_fields_together(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for (query, count) in [
        ("IsHidDEN=falSe&isHidden=true", 0),
        ("isHidden=%20True%20&isHidden=wrong", 3),
        ("isHidden=&isHidden=false", 3),
        ("isDisabled=true&isDisabled=false", 0),
    ] {
        let reply = request(
            &f.app,
            Some(&f.admin),
            "GET",
            &format!("/Users?{query}"),
            None,
            StatusCode::OK,
        )
        .await;
        assert_eq!(reply.as_array().unwrap().len(), count);
    }
    let url = "/Users?IsHidDEN=abc&isDisabled=zzz";
    let reply = request(
        &f.app,
        Some(&f.a),
        "GET",
        url,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        reply["errors"],
        json!({
            "isHidden":["The value 'abc' is not valid."],
            "isDisabled":["The value 'zzz' is not valid."],
        })
    );
    request(&f.app, None, "GET", url, None, StatusCode::UNAUTHORIZED).await;
}
