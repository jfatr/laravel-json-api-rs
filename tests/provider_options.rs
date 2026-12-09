//! The provider's opt-ins widen the PHP fork's default rule, reading `Accept` with the crate's
//! own parser.

mod common;
use common::*;
use laravel::Application;
use laravel::testing::prelude::*;
use laravel_json_api::Server;

fn app_accepting_json() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider().accepts_json());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Post>();
                    server.resource::<User>();
                    server.resource::<Comment>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn accepts_json_renders_when_json_is_the_preferred_type() {
    let app = app_accepting_json();
    for accept in [
        "application/json",
        "Application/JSON",
        r#"application/json; note="x, text/html", text/html;q=0.5"#,
    ] {
        app.get("/api/v1/ghosts")
            .header("accept", accept)
            .await
            .assert_status(404)
            .assert_header("content-type", "application/vnd.api+json");
    }
    let response = app
        .get("/api/v1/ghosts")
        .header("accept", "text/html")
        .await;
    response.assert_status(404);
    assert_ne!(
        response.header("content-type"),
        Some("application/vnd.api+json")
    );
}
