//! A related type with no connection of its own, whose scope pins its query to the default
//! connection, reached from a parent on another connection: the framework loads the related row
//! from the parent's connection, where the scope shows the request nothing, so the linkage reads
//! `null` even though the scope adds no clause on the default connection.

#![allow(missing_docs)]

mod common;
use common::seed;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{BelongsTo, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, to_one};
use serde_json::{Value, json};

#[model(table = "articles")]
pub struct Article {
    pub id: i64,
    pub title: String,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
    }

    /// `x-pinned` reads the articles of the default connection alone.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-pinned") {
            Some(_) => query.connection(db::manager().default_connection_name()),
            None => query,
        })
    }
}

#[model(table = "notes", connection = "b")]
pub struct Note {
    pub id: i64,
    pub article_id: i64,
    pub body: String,
    #[belongs_to]
    pub article: BelongsTo<Article>,
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["article_id"])
            .relationship(to_one!("article", Note::article))
    }
}

db::migrations!(fn migrations = "tests/connection_pinning_scope_migrations");

/// Article `id` on the connection `name`, whose table `articles` exists.
async fn article(name: &str, id: i64) -> laravel::Result<()> {
    db::table("articles")
        .connection(name)
        .insert(db::values! { id: id, title: "Rust" })
        .await?;
    Ok(())
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.add_connection("b", connection);
        })
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(|| async {
            seed().await?;
            // Article 2 exists on the default connection alone, article 1 on `b` alone.
            let default = db::manager().default_connection_name();
            article(&default, 2).await?;
            // The migrations create `articles` on the default connection alone.
            db::connection("b")?
                .schema()
                .create("articles", |table| {
                    table.id();
                    table.string("title");
                })
                .await?;
            article("b", 1).await?;
            db::connection("b")?
                .schema()
                .create("notes", |table| {
                    table.id();
                    table.big_integer("article_id");
                    table.string("body");
                })
                .await?;
            db::table("notes")
                .connection("b")
                .insert(db::values! { id: 1, article_id: 1, body: "Nice" })
                .await?;
            Ok(())
        }))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Note>();
                    server.resource::<Article>();
                });
            });
        })
        .create()
}

/// Note 1 with its article included, pinned to the default connection or not.
async fn note(app: &Application, pinned: bool) -> Value {
    let request = app.get("/api/v1/notes/1?include=article");
    let request = if pinned {
        request.header("x-pinned", "1")
    } else {
        request
    };
    request.await.assert_ok().json()
}

#[tokio::test]
async fn a_scope_pinned_to_the_default_connection_hides_a_row_read_elsewhere() {
    let app = app();
    let document = note(&app, true).await;
    assert_eq!(
        document["data"]["relationships"]["article"].get("data"),
        Some(&Value::Null),
        "{document}"
    );
    assert!(
        document["included"]
            .as_array()
            .is_none_or(|included| included.is_empty()),
        "{document}"
    );

    let document = note(&app, false).await;
    assert_eq!(
        document["data"]["relationships"]["article"].get("data"),
        Some(&json!({ "type": "articles", "id": "1" })),
        "{document}"
    );
}
