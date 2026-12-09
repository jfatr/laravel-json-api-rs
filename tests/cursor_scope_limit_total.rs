//! A scope's limit or offset doesn't change a cursor page's `meta.page.total`: the page drops
//! them, so the total counts every row the scope matches.

mod common;
use laravel::Application;
use laravel::db;
use laravel::http::Request;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{CursorPagination, Resource, Schema, Server};
use serde_json::Value;

/// An article: a row of the `posts` table.
#[model(table = "posts")]
pub struct Article {
    /// The key.
    pub id: i64,
    /// The author's user id.
    pub user_id: i64,
    /// The title.
    pub title: String,
    /// The body, if any.
    pub body: Option<String>,
    /// How many times it was viewed.
    pub view_count: i64,
    /// Whether it's published.
    pub published: bool,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id", "body"])
            .paginate(CursorPagination::new(3).with_total())
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        // `x-scope: offset` skips a row; any other request limits the index to two.
        Ok(match request.header("x-scope") {
            Some("offset") => query.offset(1),
            _ => query.limit(2),
        })
    }
}

async fn seed() -> laravel::Result<()> {
    create!(common::User {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    for (title, view_count) in [("A", 50), ("B", 40), ("C", 30), ("D", 20), ("E", 10)] {
        create!(Article {
            user_id: 1,
            title,
            body: None::<String>,
            view_count,
            published: true
        })
        .await?;
    }
    Ok(())
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(common::migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Article>();
                });
            });
        })
        .create()
}

fn assert_total(document: &Value) {
    let returned = document["data"].as_array().expect("data is a list").len();
    assert_eq!(returned, 3, "{document}");
    assert_eq!(document["meta"]["page"]["total"], 5, "{document}");
}

#[tokio::test]
async fn the_total_ignores_a_scope_limit() {
    let document = app().get("/api/v1/articles").await.assert_ok().json();
    assert_total(&document);
}

#[tokio::test]
async fn the_total_ignores_a_scope_offset() {
    let app = app();
    let document = app
        .get("/api/v1/articles")
        .header("x-scope", "offset")
        .await
        .assert_ok()
        .json();
    assert_total(&document);
}
