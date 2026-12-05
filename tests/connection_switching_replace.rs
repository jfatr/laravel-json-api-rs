//! A replace of a to-many relationship whose related type's scope moves its query to another
//! connection: `Article` declares connection `a`, and its scope reads author 2's view from `b`.
//! On `a`, author 1 holds two articles; `b` holds more matching rows, none of which the
//! relationship links. The scope shows the request nothing the relationship holds on `a`, so a
//! complete replacement must be refused and nothing unlinked.

#![allow(missing_docs)]

mod common;

use laravel::config::database::ConnectionConfig;
use laravel::http::Request;
use laravel::model::{HasMany, create, model};
use laravel::testing::prelude::*;
use laravel::{Application, db};
use laravel_json_api::{Resource, Schema, Server, to_many};

#[model]
pub struct Author {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub articles: HasMany<Article>,
}

#[model(connection = "a")]
pub struct Article {
    pub id: i64,
    pub author_id: Option<i64>,
    pub editor_id: i64,
    pub title: String,
}

impl Resource for Author {
    const TYPE: &'static str = "authors";

    fn schema() -> Schema<Self> {
        Schema::new().relationship(to_many!(
            "articles",
            Author::articles,
            foreign_key = Article::author_id
        ))
    }
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["author_id", "editor_id"])
    }

    /// `x-editor: 2` reads editor 2's articles from `b`.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(
            match request
                .header("x-editor")
                .and_then(|editor| editor.parse::<i64>().ok())
            {
                Some(2) => query.connection("b").filter(Article::editor_id.eq(2)),
                Some(editor) => query.filter(Article::editor_id.eq(editor)),
                None => query,
            },
        )
    }
}

db::migrations!(fn migrations = "tests/relationship_writes_migrations");

/// The articles of author 1 on the connection `name`, edited by `editor`: `count` rows.
async fn articles(name: &str, editor: i64, count: i64) -> laravel::Result<()> {
    db::connection(name)?
        .schema()
        .create("articles", |table| {
            table.id();
            table.big_integer("author_id").nullable();
            table.big_integer("editor_id");
            table.string("title");
        })
        .await?;
    for id in 1..=count {
        db::table("articles")
            .connection(name)
            .insert(db::values! { id: id, author_id: 1, editor_id: editor, title: "Rust" })
            .await?;
    }
    Ok(())
}

fn app() -> Application {
    common::application_with(
        migrations(),
        || async {
            for name in ["Ann", "Bob"] {
                create!(Author { name }).await?;
            }
            articles("a", 1, 2).await?;
            articles("b", 2, 3).await
        },
        |route| {
            Server::new("/api").routes(route, |server| {
                server.resource::<Author>().update_relationships();
                server.resource::<Article>();
            });
        },
        |config, _| {
            for name in ["a", "b"] {
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection(name, connection);
            }
        },
    )
}

#[tokio::test]
async fn a_replace_is_refused_when_the_scope_reads_another_connection() {
    let app = app();
    let response = app
        .patch("/api/authors/1/relationships/articles")
        .json(json!({ "data": [] }))
        .header("content-type", "application/vnd.api+json")
        .header("x-editor", "2")
        .await;
    assert_eq!(response.status(), 403, "{}", response.text());
    let linked = app
        .get("/api/authors/1/relationships/articles")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        linked["data"].as_array().map(Vec::len),
        Some(2),
        "the replace unlinked rows on `a`: {linked}"
    );
}
