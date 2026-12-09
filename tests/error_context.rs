//! The context a `laravel::Error` carries is for developers: a client error rendered as a
//! JSON:API document leaves it out, as the framework's own responses do.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::testing::prelude::*;

async fn denied() -> laravel::Result<String> {
    Err(laravel::abort(403).context("internal account 4711"))
}

#[derive(Debug)]
struct Denied;

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Denied")
    }
}

impl std::error::Error for Denied {}

#[derive(Debug)]
struct WithSource(std::io::Error);

impl std::fmt::Display for WithSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Not allowed")
    }
}

impl std::error::Error for WithSource {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

async fn denied_inside() -> laravel::Result<String> {
    Err(anyhow::Error::new(Denied).context("internal account 4711"))?
}

async fn denied_with_source() -> laravel::Result<String> {
    Err(laravel::Error::new(
        403,
        WithSource(std::io::Error::other("secret source 4711")),
    ))
}

fn denied_app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(common::migrations())
        .with_errors(|errors, _| {
            errors.status::<Denied>(403);
        })
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/denied", denied);
                route.get("/denied-inside", denied_inside);
                route.get("/denied-with-source", denied_with_source);
            });
        })
        .create()
}

#[tokio::test]
async fn a_client_error_leaves_out_the_error_context() {
    let app = denied_app();
    let response = app
        .get("/denied")
        .header("accept", "application/vnd.api+json")
        .await;
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(
        response.header("content-type"),
        Some("application/vnd.api+json")
    );
    assert!(
        !response.text().contains("internal account 4711"),
        "the context reached the client: {}",
        response.text()
    );
}

#[tokio::test]
async fn contexts_and_sources_inside_the_error_stay_private() {
    let app = denied_app();
    for path in ["/denied-inside", "/denied-with-source"] {
        let response = app
            .get(path)
            .header("accept", "application/vnd.api+json")
            .await;
        assert_eq!(response.status().as_u16(), 403, "{path}");
        assert!(
            !response.text().contains("4711"),
            "{path}: {}",
            response.text()
        );
    }
}
