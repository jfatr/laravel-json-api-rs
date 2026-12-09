//! The JSON:API rendering of a framework error keeps every value of a repeated header.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::http::header;
use laravel::testing::prelude::*;

async fn unauthenticated() -> laravel::Result<String> {
    Err(laravel::abort(401)
        .with_header(header::WWW_AUTHENTICATE, "Basic realm=\"api\"")
        .with_header(header::WWW_AUTHENTICATE, "Bearer"))
}

fn unauthenticated_app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(common::migrations())
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/private", unauthenticated);
            });
        })
        .create()
}

#[tokio::test]
async fn every_value_of_a_repeated_header_is_kept() {
    let app = unauthenticated_app();
    let response = app
        .get("/private")
        .header("accept", "application/vnd.api+json")
        .await;
    assert_eq!(response.status().as_u16(), 401);
    assert_eq!(
        response.header("content-type"),
        Some("application/vnd.api+json")
    );
    let challenges: Vec<&str> = response
        .headers()
        .get_all(header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(challenges, ["Basic realm=\"api\"", "Bearer"]);
}
