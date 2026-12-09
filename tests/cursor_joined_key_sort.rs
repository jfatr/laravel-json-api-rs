//! A sort by a joined table's key still breaks ties by the resource key, so every resource
//! of one author is paged.

mod common;
use laravel::Application;
use laravel::db::{Builder, col};
use laravel::http::Request;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{CursorPagination, Resource, Schema, Server, Sort};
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
            .sort(Sort::column("author", "users.id"))
            .paginate(CursorPagination::new(2))
    }

    fn scope(_request: &Request, query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        Ok(query.join("users", col("users.id").eq(col("posts.user_id"))))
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

fn ids(document: &Value) -> Vec<String> {
    document["data"]
        .as_array()
        .expect("data is a list")
        .iter()
        .map(|resource| resource["id"].as_str().expect("an id").to_owned())
        .collect()
}

#[tokio::test]
async fn a_sort_by_a_joined_key_pages_through_every_resource() {
    let app = app();
    let mut uri = "/api/v1/articles?sort=author&page[limit]=2".to_owned();
    let mut seen = Vec::new();
    for _ in 0..5 {
        let response = app.get(&uri).await;
        assert_eq!(
            response.status().as_u16(),
            200,
            "{uri}: {}",
            response.text()
        );
        let document: Value = response.json();
        seen.extend(ids(&document));
        let Some(next) = document["links"]["next"].as_str() else {
            break;
        };
        uri = next[next.find("/api/v1").expect("a server URL")..].to_owned();
    }
    seen.sort();
    assert_eq!(seen, ["1", "2", "3", "4", "5"]);
}
