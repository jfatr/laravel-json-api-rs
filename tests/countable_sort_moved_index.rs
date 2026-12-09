//! A count sort on an index whose scope moves it to another connection, while the related type's
//! scope pins its rows to the default connection: the count is a subquery of the index, so it
//! reads the index's connection, where the related scope shows nothing.
//!
//! The default connection holds post 1 with two comments (the common seed); connection `b` holds
//! post 5 with three.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{HasMany, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, Sort, to_many};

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
    #[has_many(foreign_key = "post_id")]
    pub notes: HasMany<Note>,
}

/// A comment that always lives on the connection `b`, whatever its post's.
#[model(table = "comments", connection = "b")]
pub struct Note {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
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
            .relationship(to_many!("notes", Article::notes).countable())
            .sort(Sort::countable("remarks"))
            .sort(Sort::countable("notes"))
    }

    /// `x-tenant: b` reads the articles of connection `b`.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-tenant") {
            Some("b") => query.connection("b"),
            _ => query,
        })
    }
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }

    /// `x-pinned` reads the remarks of the default connection alone.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-pinned") {
            Some(_) => query.connection(db::manager().default_connection_name()),
            None => query,
        })
    }
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }
}

/// Post 5 with three comments on the connection `b`.
async fn other_database() -> laravel::Result<()> {
    let b = db::connection("b")?;
    b.schema()
        .create("posts", |table| {
            table.id();
            table.big_integer("user_id");
            table.string("title");
            table.text("body").nullable();
            table.big_integer("view_count");
            table.boolean("published");
        })
        .await?;
    b.schema()
        .create("comments", |table| {
            table.id();
            table.big_integer("post_id");
            table.big_integer("user_id");
            table.string("body");
        })
        .await?;
    db::table("posts")
        .connection("b")
        .insert(
            db::values! { id: 5, user_id: 1, title: "Elsewhere", view_count: 0, published: true },
        )
        .await?;
    for id in [11, 12, 13] {
        db::table("comments")
            .connection("b")
            .insert(db::values! { id: id, post_id: 5, user_id: 1, body: "Remark" })
            .await?;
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
                    server.resource::<Article>();
                    server.resource::<Remark>();
                    server.resource::<Note>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_count_sort_does_not_count_rows_a_pinned_related_scope_hides() {
    // The related scope reads the default connection and the index reads `b`: a subquery of
    // the index can't count what that scope shows, so the sort refuses.
    app()
        .get("/api/v1/articles?sort=-remarks")
        .header("x-tenant", "b")
        .header("x-pinned", "1")
        .await
        .assert_status(500)
        .assert_header("content-type", "application/vnd.api+json");
}

#[tokio::test]
async fn a_count_sort_counts_on_the_connection_the_parent_scope_reads() {
    // The parent's scope moves the index to `b`, and the related rows of its posts are on `b`
    // too, where the related scope leaves them: the count reads them there.
    app()
        .get("/api/v1/articles?sort=-remarks")
        .header("x-tenant", "b")
        .await
        .assert_ok()
        .assert_json_path("data.0.id", "5")
        .assert_json_path("data.0.relationships.remarks.meta.count", 3);
}

#[tokio::test]
async fn a_count_sort_refuses_a_related_type_on_another_connection() {
    // Notes live on `b` and the index reads the default connection: a subquery of the index
    // can't count them.
    app()
        .get("/api/v1/articles?sort=-notes")
        .await
        .assert_status(500)
        .assert_header("content-type", "application/vnd.api+json");
}
