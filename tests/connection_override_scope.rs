//! A related resource is checked against its type's scope on the connection it was read from,
//! even when the application loads it from another connection than the one its type declares.
//! `Article` declares connection `a`; `Note`'s scope preloads its article from `b`, where
//! article 1 belongs to tenant 2, while in `a` it belongs to tenant 1. `Memo` reads the same
//! notes with an alias, `story`, declared before `article`.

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

#[model(table = "comments")]
pub struct Memo {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
    #[belongs_to(foreign_key = "post_id")]
    pub article: BelongsTo<Article>,
}

impl Resource for Memo {
    const TYPE: &'static str = "memos";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id"])
            .relationship(to_one!("story", Memo::article))
            .relationship(to_one!("article", Memo::article))
    }

    fn scope(_: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(query.with(Memo::article.query(|query| query.connection("b"))))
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
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_config(|config, _| {
            for name in ["a", "b"] {
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection(name, connection);
            }
        })
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(|| async {
            seed().await?;
            articles("a", 1).await?;
            articles("b", 2).await
        }))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Note>();
                    server.resource::<Memo>();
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

#[tokio::test]
async fn an_included_resource_the_application_loaded_is_checked_too() {
    let app = app_with_two_connections();
    // Tenant 3 sees neither copy of article 1: the include reloads it from `a`, hides it and
    // restores the note's copy, which holds the article the scope preloaded from `b`.
    let document = app
        .get("/api/v1/notes/1?include=article")
        .header("x-tenant", "3")
        .await
        .assert_ok()
        .json();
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
}

#[tokio::test]
async fn an_alias_checks_the_relation_the_include_reloaded() {
    let app = app_with_two_connections();
    let article = json!({ "type": "articles", "id": "1" });
    // Tenant 1 sees article 1 on `a`, which the include reloads, and not on `b`, where the
    // scope preloaded it from.
    for query in ["include=article", "include=article&fields[memos]=article"] {
        let document = app
            .get(format!("/api/v1/memos/1?{query}"))
            .header("x-tenant", "1")
            .await
            .assert_ok()
            .json();
        let relationships = &document["data"]["relationships"];
        assert_eq!(
            relationships["article"].get("data"),
            Some(&article),
            "{document}"
        );
        assert_eq!(
            document["included"].as_array().map(Vec::len),
            Some(1),
            "{document}"
        );
        if !query.contains("fields") {
            assert_eq!(
                relationships["story"].get("data"),
                Some(&article),
                "{document}"
            );
        }
    }
}
