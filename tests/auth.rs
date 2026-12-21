use laravel::model::create;
use laravel::testing::prelude::*;

use app::models::User;

#[laravel::test]
async fn guests_are_redirected_to_the_login_page(app: Application) {
    app.get("/reviews").await.assert_redirect_to("/login");
    app.get("/").await.assert_redirect_to("/login");
}

#[laravel::test]
async fn the_login_page_renders(app: Application) {
    app.get("/login").await.assert_ok().assert_inertia().component("login");
}

#[laravel::test]
async fn an_allowed_admin_can_sign_in_and_see_the_dashboard(app: Application) -> laravel::Result<()> {
    let admin = create!(User {
        name: "Admin",
        email: "admin@example.com",
        password: "password",
        role: "admin",
    })
    .await?;

    app.post("/login")
        .form([("email", "admin@example.com"), ("password", "password")])
        .await
        .assert_redirect_to("/reviews")
        .assert_authenticated_as(&admin);

    app.get("/reviews")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("reviews/index");

    app.get("/api/v1/me")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_json(serde_json::json!({
            "userId": admin.id,
            "email": "admin@example.com",
            "name": "Admin",
            "role": "admin",
        }));

    Ok(())
}

#[laravel::test]
async fn an_email_outside_the_allowlist_cannot_sign_in(app: Application) -> laravel::Result<()> {
    create!(User {
        name: "Outsider",
        email: "outsider@example.com",
        password: "password",
        role: "admin",
    })
    .await?;

    let response = app
        .post("/login")
        .form([("email", "outsider@example.com"), ("password", "password")])
        .await;
    assert_eq!(response.status(), 403);
    response.assert_guest();

    Ok(())
}

#[laravel::test]
async fn a_non_admin_user_is_forbidden_from_the_dashboard(app: Application) -> laravel::Result<()> {
    let user = create!(User {
        name: "User",
        email: "admin@example.com",
        password: "password",
        role: "user",
    })
    .await?;

    app.get("/reviews").acting_as(&user).await.assert_forbidden();
    app.get("/api/v1/reviews").acting_as(&user).await.assert_forbidden();

    Ok(())
}

#[laravel::test]
async fn the_reviews_dashboard_lists_history_and_counts(app: Application) -> laravel::Result<()> {
    let admin = create!(User {
        name: "Admin",
        email: "admin@example.com",
        password: "password",
        role: "admin",
    })
    .await?;
    let id = app::services::review_history::insert_queued("acme", "widget", 7, "review")
        .await
        .expect("queued row id");

    app.get("/reviews")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("reviews/index")
        .has("rows")
        .equals("rows.0.owner", "acme")
        .equals("counts.queued", 1)
        .equals("total", 1);

    app.get(format!("/reviews/{}", id + 1_000_000))
        .acting_as(&admin)
        .await
        .assert_not_found();

    app.get(format!("/reviews/{id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("reviews/show");

    app.get("/api/v1/reviews/counts")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_json(serde_json::json!({
            "queued": 1,
            "running": 0,
            "success": 0,
            "failed": 0,
        }));

    app.get("/api/v1/queue/stats").acting_as(&admin).await.assert_ok();

    Ok(())
}
