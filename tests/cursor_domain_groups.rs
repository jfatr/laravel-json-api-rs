//! A cursor belongs to the mounted index that wrote it: the same server path and type on two
//! domains are two indexes.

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

/// Another model exposed under the same type by the legacy API.
#[model(table = "users")]
pub struct LegacyArticle {
    /// The key.
    pub id: i64,
    /// The name.
    pub name: String,
    /// The email address.
    pub email: String,
}

impl Resource for LegacyArticle {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["email"])
            .paginate(CursorPagination::new(2))
    }
}

async fn seed() -> laravel::Result<()> {
    for (name, email) in [
        ("Ann", "ann@example.com"),
        ("Bob", "bob@example.com"),
        ("Cy", "cy@example.com"),
    ] {
        create!(common::User { name, email }).await?;
    }
    for title in ["A", "B", "C", "D", "E"] {
        create!(Article {
            user_id: 1,
            title,
            body: None::<String>,
            view_count: 1,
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
                route.domain("legacy.example.com").group(|route| {
                    Server::new("/api/v1").routes(route, |server| {
                        server.resource::<LegacyArticle>();
                    });
                });
                route.domain("current.example.com").group(|route| {
                    Server::new("/api/v1").routes(route, |server| {
                        server.resource::<Article>();
                    });
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_cursor_of_another_domain_is_rejected() {
    let app = app();
    let response = app
        .get("/api/v1/articles?sort=id&page[limit]=2")
        .header("host", "legacy.example.com")
        .await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let legacy: Value = response.json();
    assert_eq!(legacy["data"][0]["attributes"]["name"], "Ann");
    let after = legacy["meta"]["page"]["to"]
        .as_str()
        .expect("a cursor")
        .to_owned();

    let uri = format!("/api/v1/articles?sort=id&page[limit]=2&page[after]={after}");
    let response = app.get(&uri).header("host", "current.example.com").await;
    assert_eq!(
        response.status().as_u16(),
        400,
        "{uri}: {}",
        response.text()
    );
    let document: Value = response.json();
    assert_eq!(document["errors"][0]["source"]["parameter"], "page[after]");
}
