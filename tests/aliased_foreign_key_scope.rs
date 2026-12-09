//! A `belongs_to` relationship without an unload, declared after a `to_one!` alias over the same
//! relation, reads `null` when the related type's scope hides the resource both the preload and
//! the foreign key name. `Article` declares connection `a`; `Memo::scope` preloads its article
//! from `b`. Article 1 belongs to tenant 1 on `a` and to tenant 2 on `b`, so tenant 3 sees
//! neither. `Jot` reads the same notes with a hand-built `to_one` alias, which has no foreign
//! key to fall back on, after the `to_one!` one.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{BelongsTo, Relation, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Relationship, Resource, Schema, Server, to_one};
use serde_json::Value;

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
            .relationship(Relationship::belongs_to(
                "article",
                Memo::article,
                |memo| memo.article.try_loaded().map(Some),
                Memo::post_id,
            ))
    }

    fn scope(_: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(query.with(Memo::article.query(|query| query.connection("b"))))
    }
}

#[model(table = "comments")]
pub struct Jot {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
    #[belongs_to(foreign_key = "post_id")]
    pub article: BelongsTo<Article>,
}

impl Resource for Jot {
    const TYPE: &'static str = "jots";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id"])
            .relationship(to_one!("story", Jot::article))
            .relationship(Relationship::to_one("article", Jot::article, |jot| {
                jot.article.try_loaded().map(Some)
            }))
    }

    fn scope(_: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(query.with(Jot::article.query(|query| query.connection("b"))))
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

fn app() -> Application {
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
                    server.resource::<Memo>();
                    server.resource::<Jot>();
                    server.resource::<Article>();
                });
            });
        })
        .create()
}

/// The linkage of `article` in resource 1 of `kind`, for tenant `tenant`, with the alias left
/// out of the fieldset.
async fn article(app: &Application, kind: &str, tenant: &str) -> Value {
    let document = app
        .get(format!("/api/v1/{kind}/1?fields[{kind}]=article"))
        .header("x-tenant", tenant)
        .await
        .assert_ok()
        .json();
    document["data"]["relationships"]["article"]["data"].clone()
}

#[tokio::test]
async fn a_foreign_key_linkage_behind_an_alias_follows_the_scope() {
    let app = app();
    // Tenant 3 sees article 1 on neither connection; tenant 1 sees it on `a` only, and the
    // relation holds the copy from `b`, so both read the hidden resource.
    for tenant in ["3", "1"] {
        let document = app
            .get("/api/v1/memos/1?fields[memos]=article")
            .header("x-tenant", tenant)
            .await
            .assert_ok()
            .json();
        assert_eq!(
            document["data"]["relationships"]["article"].get("data"),
            Some(&Value::Null),
            "tenant {tenant}: {document}"
        );
    }
}

#[tokio::test]
async fn an_alias_without_a_foreign_key_reads_null_after_another_alias_unloads() {
    let app = app();
    for tenant in ["3", "1"] {
        assert_eq!(
            article(&app, "jots", tenant).await,
            Value::Null,
            "tenant {tenant}"
        );
    }
    // Tenant 2 sees the copy from `b`, which every alias shows.
    assert_eq!(
        article(&app, "jots", "2").await,
        serde_json::json!({ "type": "articles", "id": "1" })
    );
}
