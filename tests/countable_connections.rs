//! A custom action may answer with models read from several connections: each one's counts,
//! linkage and includes come from the connection it was read from, not from the first model's.
//!
//! The default connection holds post 1 with two comments (the common seed); connection `b` holds
//! post 5 with three.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Method;
use laravel::model::{HasMany, model};
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Resource, Schema, Server, to_many};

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
            .relationship(to_many!("remarks", Article::remarks).countable())
    }
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }
}

/// Post 5 with three comments on the connection `b`.
async fn other_database() -> laravel::Result<()> {
    let b = db::connection("b")?;
    for statement in [
        "CREATE TABLE posts (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, title TEXT NOT NULL, body TEXT, view_count INTEGER NOT NULL, published BOOLEAN NOT NULL)",
        "CREATE TABLE comments (id INTEGER PRIMARY KEY, post_id INTEGER NOT NULL, user_id INTEGER NOT NULL, body TEXT NOT NULL)",
        "INSERT INTO posts (id, user_id, title, body, view_count, published) VALUES (5, 1, 'Elsewhere', NULL, 0, 1)",
        "INSERT INTO comments (id, post_id, user_id, body) VALUES (11, 5, 1, 'One'), (12, 5, 1, 'Two'), (13, 5, 1, 'Three')",
    ] {
        b.query(statement).statement().await?;
    }
    Ok(())
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_config(|config, _| {
            // One pooled connection keeps the in-memory database alive between queries.
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.add_connection("b", connection);
        })
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(|| async {
            seed().await?;
            other_database().await
        }))
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Article>().action(
                        Method::GET,
                        "both",
                        |request: ActionRequest| async move {
                            let mut articles =
                                Article::query().filter(Article::id.eq(1)).get().await?;
                            articles.extend(
                                Article::query()
                                    .connection("b")
                                    .filter(Article::id.eq(5))
                                    .get()
                                    .await?,
                            );
                            JsonApiResponse::collection(&request, articles).await
                        },
                    );
                    server.resource::<Remark>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn each_model_counts_and_links_on_its_own_connection() {
    let document = app()
        .get("/api/v1/articles/-actions/both?withCount=remarks&include=remarks")
        .await
        .assert_ok()
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.remarks.meta.count", 2)
        .assert_json_path("data.1.id", "5")
        .assert_json_path("data.1.relationships.remarks.meta.count", 3)
        .json();
    let linkage = &document["data"][1]["relationships"]["remarks"]["data"];
    assert_eq!(linkage.as_array().map(Vec::len), Some(3), "{document:#}");
}
