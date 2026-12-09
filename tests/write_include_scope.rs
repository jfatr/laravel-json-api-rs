//! A related type's scope that rejects the request fails a create or an update as a whole: the
//! write is rolled back. `Remark::scope` answers `403`, and `include=remarks` reads through it.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::db;
use laravel::http::Request;
use laravel::model::{HasMany, model};
use laravel::testing::prelude::*;
use laravel::validation::Sometimes;
use laravel_json_api::{Resource, Schema, Server, to_many};

#[model(table = "posts")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub remarks: HasMany<Remark>,
}

#[model(table = "comments")]
pub struct Remark {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_many!("remarks", Article::remarks))
    }
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }

    fn scope(_: &Request, _: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Err(laravel::abort(403))
    }
}

#[laravel::input(fills = Article)]
#[validate(anyone)]
#[derive(Debug)]
pub struct StoreArticle {
    #[validate(required)]
    pub title: String,
    #[validate(required)]
    pub view_count: i64,
    #[validate(required)]
    pub published: bool,
    #[validate(required)]
    #[fill(column = "user_id")]
    pub author: i64,
}

#[laravel::input(fills = Article)]
#[validate(anyone)]
#[derive(Debug)]
pub struct UpdateArticle {
    #[validate(max_length(20))]
    pub title: Sometimes<String>,
}

fn app_with_articles() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server
                        .resource::<Article>()
                        .store::<StoreArticle>()
                        .update::<UpdateArticle>();
                    server.resource::<Remark>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_failing_include_scope_leaves_the_update_unwritten() {
    let app = app_with_articles();
    let response = app
        .patch("/api/v1/articles/1?include=remarks")
        .json(json!({
            "data": { "type": "articles", "id": "1", "attributes": { "title": "Changed" } }
        }))
        .header("content-type", "application/vnd.api+json")
        .await;
    assert_eq!(response.status(), 403);
    app.assert_database_has("posts", json!({ "id": 1, "title": "Rust" }))
        .await;
}

#[tokio::test]
async fn a_failing_include_scope_leaves_the_create_unwritten() {
    let app = app_with_articles();
    let response = app
        .post("/api/v1/articles?include=remarks")
        .json(json!({
            "data": {
                "type": "articles",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true, "author": 1 }
            }
        }))
        .header("content-type", "application/vnd.api+json")
        .await;
    assert_eq!(response.status(), 403, "{}", response.text());
    app.assert_database_count("posts", 3).await;
}
