//! A relationship `PATCH` that stores exactly what it asked for answers `204`, even when the
//! write moves the related resources out of what the related type's scope shows the request.

#![allow(missing_docs)]

mod common;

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

#[model]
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

    /// `x-author` shows the articles of that author alone.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(
            match request
                .header("x-author")
                .and_then(|author| author.parse::<i64>().ok())
            {
                Some(author) => query.filter(Article::author_id.eq(author)),
                None => query,
            },
        )
    }
}

db::migrations!(fn migrations = "tests/relationship_writes_migrations");

/// Authors 1 and 2; article 1 by author 1.
async fn seed() -> laravel::Result<()> {
    for name in ["Ann", "Bob"] {
        create!(Author { name }).await?;
    }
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
            server.resource::<Author>().update_relationships();
            server.resource::<Article>();
        });
    })
}

#[tokio::test]
async fn a_patch_that_stores_what_it_asked_for_answers_no_content() {
    let app = app();
    let response = app
        .patch("/api/authors/2/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "1" }] }))
        .header("content-type", "application/vnd.api+json")
        .header("x-author", "1")
        .await;
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 2 }))
        .await;
    assert_eq!(response.status(), 204, "{}", response.text());
}
