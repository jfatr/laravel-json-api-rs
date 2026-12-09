//! A custom sort repeated in `sort` is a `400` on `sort`, not a server error.

mod common;
use laravel::Application;
use laravel::db::col;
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
            .sort(Sort::custom("views", |query, descending| {
                let column = col("view_count");
                query.order_by(if descending {
                    column.desc()
                } else {
                    column.asc()
                })
            }))
            .paginate(CursorPagination::new(2))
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

async fn assert_bad_parameter(app: &Application, uri: &str, parameter: &str) {
    let response = app.get(uri).await;
    assert_eq!(
        response.status().as_u16(),
        400,
        "{uri}: {}",
        response.text()
    );
    let document: Value = response.json();
    assert_eq!(
        document["errors"][0]["source"]["parameter"], parameter,
        "{uri}: {document}"
    );
}

#[tokio::test]
async fn a_repeated_custom_sort_is_a_400() {
    let app = app();
    assert_bad_parameter(&app, "/api/v1/articles?sort=views,-views", "sort").await;
}
