//! A related type's scope that moves its query to another connection: `Article` declares
//! connection `a`, and its scope reads tenant 2's articles from `b`. Article 1 belongs to
//! tenant 1 on `a` and to tenant 2 on `b`, so tenant 2 must never see the article on `a`.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{BelongsTo, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, to_one};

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

    /// Tenant 2's articles live on `b`.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(
            match request
                .header("x-tenant")
                .and_then(|tenant| tenant.parse::<i64>().ok())
            {
                Some(2) => query.connection("b").filter(Article::user_id.eq(2)),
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
}

/// Article 1 belongs to `owner` on the connection `name`, titled `title`.
async fn articles(name: &str, owner: i64, title: &str) -> laravel::Result<()> {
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
        .insert(db::values! { id: 1, user_id: owner, title: title })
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
            articles("a", 1, "Tenant one").await?;
            articles("b", 2, "Tenant two").await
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

#[tokio::test]
async fn an_included_resource_is_checked_where_the_scope_reads_it() {
    let app = app();
    let document = app
        .get("/api/v1/notes/1?include=article")
        .header("x-tenant", "2")
        .await
        .assert_ok()
        .json();
    let leaked = document["included"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|resource| resource["attributes"]["title"] == "Tenant one");
    assert!(!leaked, "tenant 2 sees tenant 1's article: {document}");
}
