//! A cursor of another sort order is a `400`, even when it holds more columns than the
//! requested order or the same columns in the other direction.

mod common;
use laravel::Application;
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
            .sortable(["viewCount"])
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

async fn next_cursor(app: &Application, uri: &str) -> String {
    let document: Value = app.get(uri).await.json();
    document["meta"]["page"]["to"]
        .as_str()
        .unwrap_or_else(|| panic!("{uri}: no next cursor in {document}"))
        .to_owned()
}

#[tokio::test]
async fn a_cursor_of_another_sort_order_is_a_400() {
    let app = app();
    let by_views = next_cursor(&app, "/api/v1/articles?sort=-viewCount").await;
    assert_bad_parameter(
        &app,
        &format!("/api/v1/articles?page[after]={by_views}"),
        "page[after]",
    )
    .await;

    let ascending = next_cursor(&app, "/api/v1/articles?sort=viewCount").await;
    assert_bad_parameter(
        &app,
        &format!("/api/v1/articles?sort=-viewCount&page[after]={ascending}"),
        "page[after]",
    )
    .await;
}
