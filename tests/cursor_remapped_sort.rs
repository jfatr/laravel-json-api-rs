//! A cursor written while a sort ordered by one column is a `400` once the same
//! sort name orders by another, not a silent first page. `Before` and `After` are the same
//! index, mounted at the same path, before and after a deployment remaps `viewCount`.

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{CursorPagination, Resource, Schema, Server, Sort};
use serde_json::Value;

/// The index before the deployment: `viewCount` orders by `view_count`.
#[model(table = "posts")]
pub struct Before {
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

impl Resource for Before {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id", "body"])
            .sort(Sort::column("viewCount", "view_count"))
            .paginate(CursorPagination::new(2))
    }
}

/// The index after the deployment: `viewCount` orders by `title`.
#[model(table = "posts")]
pub struct After {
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

impl Resource for After {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id", "body"])
            .sort(Sort::column("viewCount", "title"))
            .paginate(CursorPagination::new(2))
    }
}

async fn seed() -> laravel::Result<()> {
    create!(common::User {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    for (title, view_count) in [("A", 50), ("B", 40), ("C", 30), ("D", 20), ("E", 10)] {
        create!(Before {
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

fn app(remapped: bool) -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        // One key for both deployments, so the old cursor still decrypts.
        .with_env(
            "APP_KEY",
            "base64:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
        )
        .with_migrations(common::migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                Server::new("/api/v1").routes(route, |server| {
                    if remapped {
                        server.resource::<After>();
                    } else {
                        server.resource::<Before>();
                    }
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_before_cursor_from_a_remapped_sort_is_a_400() {
    let before = {
        let app = app(false);
        let first: Value = app
            .get("/api/v1/articles?sort=viewCount")
            .await
            .assert_ok()
            .json();
        let after = first["meta"]["page"]["to"]
            .as_str()
            .expect("a next cursor")
            .to_owned();
        let second: Value = app
            .get(format!(
                "/api/v1/articles?sort=viewCount&page[after]={after}"
            ))
            .await
            .assert_ok()
            .json();
        second["meta"]["page"]["from"]
            .as_str()
            .expect("a previous cursor")
            .to_owned()
    };
    let app = app(true);
    let response = app
        .get(format!(
            "/api/v1/articles?sort=viewCount&page[before]={before}"
        ))
        .await;
    assert_eq!(response.status().as_u16(), 400, "{}", response.text());
}

#[tokio::test]
async fn an_after_cursor_from_a_remapped_sort_is_a_400() {
    let after = {
        let app = app(false);
        let first: Value = app
            .get("/api/v1/articles?sort=viewCount")
            .await
            .assert_ok()
            .json();
        first["meta"]["page"]["to"]
            .as_str()
            .expect("a next cursor")
            .to_owned()
    };
    let app = app(true);
    let response = app
        .get(format!(
            "/api/v1/articles?sort=viewCount&page[after]={after}"
        ))
        .await;
    assert_eq!(response.status().as_u16(), 400, "{}", response.text());
}
