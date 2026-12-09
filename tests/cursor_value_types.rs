//! A cursor whose value doesn't have the type of its column is a `400`, not a query that
//! compares a column with a value of another type.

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
async fn a_cursor_value_of_another_type_is_a_400() {
    use base64::Engine as _;
    let app = app();
    let cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"id":"x","_pointsToNextItems":true}"#);
    assert_bad_parameter(
        &app,
        &format!("/api/v1/articles?page[after]={cursor}"),
        "page[after]",
    )
    .await;
}
