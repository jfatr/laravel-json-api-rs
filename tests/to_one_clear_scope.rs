//! A relationship `PATCH` that clears a to-one relationship fails as a whole when the related
//! type's scope refuses the request: the foreign key is kept. `Author::scope` answers `403` to
//! `x-deny`; article 1 belongs to author 1.

#![allow(missing_docs)]

mod common;

use laravel::http::Request;
use laravel::model::{BelongsTo, create, model};
use laravel::testing::prelude::*;
use laravel::{Application, db};
use laravel_json_api::{Resource, Schema, Server, to_one};

#[model]
pub struct Author {
    pub id: i64,
    pub name: String,
}

#[model]
pub struct Article {
    pub id: i64,
    pub author_id: Option<i64>,
    pub editor_id: i64,
    pub title: String,
    #[belongs_to]
    pub author: BelongsTo<Option<Author>>,
}

impl Resource for Author {
    const TYPE: &'static str = "authors";

    fn schema() -> Schema<Self> {
        Schema::new()
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        if request.header("x-deny").is_some() {
            return Err(laravel::abort(403));
        }
        Ok(query)
    }
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["author_id", "editor_id"])
            .relationship(to_one!(
                "author",
                Article::author,
                foreign_key = Article::author_id
            ))
    }
}

db::migrations!(fn migrations = "tests/relationship_writes_migrations");

/// Author 1; article 1 by author 1.
async fn seed() -> laravel::Result<()> {
    create!(Author { name: "Ann" }).await?;
    create!(Article {
        author_id: Some(1),
        editor_id: 1,
        title: "Rust"
    })
    .await?;
    Ok(())
}

fn app() -> Application {
    common::application(migrations(), seed, |route| {
        Server::new("/api").routes(route, |server| {
            server.resource::<Article>().update_relationships();
            server.resource::<Author>();
        });
    })
}

#[tokio::test]
async fn a_refusing_scope_keeps_a_cleared_to_one_relationship() {
    let app = app();
    let response = app
        .patch("/api/articles/1/relationships/author")
        .json(json!({ "data": null }))
        .header("content-type", "application/vnd.api+json")
        .header("x-deny", "1")
        .await;
    assert_eq!(response.status(), 403, "{}", response.text());
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 1 }))
        .await;
}
