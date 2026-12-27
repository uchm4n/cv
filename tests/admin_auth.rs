#![cfg(not(feature = "standalone"))]

use app::models::{User, UserRole};
use laravel::hash;
use laravel::model::update;
use laravel::testing::prelude::*;

#[laravel::test]
async fn user_roles_distinguish_admins_from_regular_users(_app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let regular = User::factory().create().await?;

    assert!(admin.is_admin());
    assert_eq!(admin.role, UserRole::Admin);
    assert!(!regular.is_admin());
    assert_eq!(regular.role, UserRole::User);

    Ok(())
}

#[laravel::test]
async fn guests_are_redirected_to_admin_login(app: Application) {
    app.get("/admin").await.assert_redirect_to("/admin/login");
}

#[laravel::test]
async fn hosted_build_has_no_update_route(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;

    let hosted = app.get("/admin/update").acting_as(&admin).await;
    hosted.assert_not_found();
    app.get("/admin/update").await.assert_not_found();

    Ok(())
}

#[laravel::test]
async fn the_admin_login_page_renders(app: Application) {
    let page = app.get("/admin/login").await.assert_ok().assert_inertia();

    assert_eq!(page.page().component.as_str(), "admin/Login");
}

#[laravel::test]
async fn invalid_credentials_return_an_email_error(app: Application) {
    app.post("/admin/login")
        .from("/admin/login")
        .form([("email", "missing@example.com"), ("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["email"]);
}

#[laravel::test]
async fn valid_credentials_sign_the_user_in(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    let response = app
        .post("/admin/login")
        .form([("email", user.email.as_str()), ("password", "password")])
        .await;

    response.assert_redirect_to("/admin");

    app.get("/admin").with_cookies_from(&response).await.assert_ok();

    Ok(())
}

#[laravel::test]
async fn signed_in_users_are_redirected_away_from_login(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.get("/admin/login")
        .acting_as(&user)
        .await
        .assert_redirect_to("/admin");

    Ok(())
}

#[laravel::test]
async fn logout_clears_the_session(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    let login_response = app
        .post("/admin/login")
        .form([("email", user.email.as_str()), ("password", "password")])
        .await;

    login_response
        .assert_redirect_to("/admin")
        .assert_authenticated_as(&user);

    let logout_response = app.post("/admin/logout").with_cookies_from(&login_response).await;

    logout_response.assert_redirect_to("/admin/login").assert_guest();

    app.get("/admin")
        .with_cookies_from(&logout_response)
        .await
        .assert_redirect_to("/admin/login");

    Ok(())
}

#[laravel::test]
async fn the_dashboard_shows_cv_stats(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;

    app.get("/admin")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("admin/Dashboard")
        .has("stats")
        .equals("stats.cv_profiles", 2);

    Ok(())
}

#[laravel::test]
async fn hosted_login_keeps_six_byte_passwords_and_rejects_oversized_passwords(
    app: Application,
) -> laravel::Result<()> {
    let mut user = User::factory().create().await?;
    let six_byte_hash = hash::make("sixchr").await?;
    update!(user {
        password: six_byte_hash
    })
    .await?;

    app.post("/admin/login")
        .form([("email", user.email.as_str()), ("password", "sixchr")])
        .await
        .assert_redirect_to("/admin")
        .assert_authenticated_as(&user);

    let oversized = "x".repeat(73);
    app.post("/admin/login")
        .from("/admin/login")
        .form([("email", user.email.as_str()), ("password", oversized.as_str())])
        .await
        .assert_redirect_back_with_errors(&["password"])
        .assert_session_missing_input("password")
        .assert_guest();

    Ok(())
}

#[laravel::test]
async fn repeated_failed_logins_are_rate_limited(app: Application) {
    for _ in 0..5 {
        app.post("/admin/login")
            .with_ip([203, 0, 113, 7])
            .form([("email", "rate-limit@example.com"), ("password", "wrong")])
            .await
            .assert_redirect();
    }

    app.post("/admin/login")
        .with_ip([203, 0, 113, 7])
        .from("/admin/login")
        .form([("email", "rate-limit@example.com"), ("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["email"])
        .assert_guest();

    let throttled = app
        .post("/admin/login")
        .with_ip([203, 0, 113, 7])
        .header("accept", "application/json")
        .json(serde_json::json!({ "email": "rate-limit@example.com", "password": "wrong" }))
        .await;
    throttled.assert_too_many_requests();
    let body = throttled.json();
    assert!(
        body["errors"]["email"][0]
            .as_str()
            .is_some_and(|message| message.contains("Too many login attempts")),
        "{body}"
    );
}
