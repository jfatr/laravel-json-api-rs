//! A related resource is checked against its type's scope on the connection it was read from,
//! even when the application loads it from another connection than the one its type declares.
//! `Article` declares connection `a`; `Note`'s scope preloads its article from `b`, where
//! article 1 belongs to tenant 2, while in `a` it belongs to tenant 1.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{BelongsTo, Relation, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, to_one};
use serde_json::{Value, json};

#[model(table = "articles", connection = "a")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["user_id"])
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(
            match request
                .header("x-tenant")
                .and_then(|tenant| tenant.parse::<i64>().ok())
            {
                Some(user) => query.filter(Article::user_id.eq(user)),
                None => query,
            },
        )
    }
}

#[model(table = "comments")]
pub struct Note {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
    #[belongs_to(foreign_key = "post_id")]
    pub article: BelongsTo<Article>,
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id"])
            .relationship(to_one!("article", Note::article))
    }

    fn scope(_: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(query.with(Note::article.query(|query| query.connection("b"))))
    }
}

/// Article 1 belongs to `owner` on the connection named `name`.
async fn articles(name: &str, owner: i64) -> laravel::Result<()> {
    db::connection(name)?
        .schema()
        .create("articles", |table| {
            table.id();
            table.big_integer("user_id");
            table.string("title");
        })
        .await?;
    db::table("articles")
        .connection(name)
        .insert(db::values! { id: 1, user_id: owner, title: "Rust" })
        .await?;
    Ok(())
}

fn app_with_two_connections() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_config(|config, _| {
            for name in ["a", "b"] {
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection(name, connection);
            }
        })
        .with_migrations(migrations())
        .refresh_database()
        .seed(|| async {
            seed().await?;
            articles("a", 1).await?;
            articles("b", 2).await
        })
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

/// The linkage of note 1's article for the user in `x-tenant`.
async fn article_of_note(app: &Application, tenant: &str) -> Option<Value> {
    let document = app
        .get("/api/v1/notes/1")
        .header("x-tenant", tenant)
        .await
        .assert_ok()
        .json();
    document["data"]["relationships"]["article"]
        .get("data")
        .cloned()
}

#[tokio::test]
async fn a_related_resource_is_checked_on_the_connection_it_was_read_from() {
    let app = app_with_two_connections();
    assert_eq!(article_of_note(&app, "1").await, Some(Value::Null));
    assert_eq!(
        article_of_note(&app, "2").await,
        Some(json!({ "type": "articles", "id": "1" }))
    );
}
