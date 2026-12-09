//! A default page size above `max_size` doesn't turn a request without `page[size]` into a
//! `400`.

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{PagePagination, Resource, Schema, Server};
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
            .paginate(PagePagination::new(300).max_size(250))
    }
}

async fn seed() -> laravel::Result<()> {
    create!(common::User {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    for (title, view_count) in [("A", 10), ("B", 10), ("C", 20), ("D", 20), ("E", 30)] {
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

#[tokio::test]
async fn a_request_without_a_size_pages_with_a_default_above_the_maximum() {
    let app = app();
    let response = app.get("/api/v1/articles").await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let document: Value = response.json();
    assert_eq!(document["meta"]["page"]["perPage"], 250, "{document}");
    assert_eq!(document["data"].as_array().map(Vec::len), Some(5));

    let response = app.get("/api/v1/articles?page[size]=251").await;
    assert_eq!(response.status().as_u16(), 400, "{}", response.text());
    let document: Value = response.json();
    assert_eq!(document["errors"][0]["source"]["parameter"], "page[size]");
}
