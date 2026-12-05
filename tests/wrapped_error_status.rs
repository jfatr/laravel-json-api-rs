//! A framework error that wraps a `JsonApiError` under a status of its own answers that status,
//! as `laravel::Error::new(status, ..)` gives it precedence.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::db;
use laravel::http::Request;
use laravel::model::model;
use laravel::testing::prelude::*;
use laravel_json_api::{JsonApiError, Resource, Schema, Server};

#[model(table = "posts")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["user_id"])
    }

    fn scope(_: &Request, _: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Err(laravel::Error::new(503, JsonApiError::forbidden()))
    }
}

#[tokio::test]
async fn an_explicit_status_around_a_json_api_error_is_kept() {
    let app = common::application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Article>();
        });
    });
    let response = app
        .get("/api/v1/articles/1")
        .header("accept", "application/vnd.api+json")
        .await;
    assert_eq!(response.status(), 503, "{}", response.text());
}
