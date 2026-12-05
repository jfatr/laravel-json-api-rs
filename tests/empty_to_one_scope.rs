//! A related type's scope that refuses the request refuses an empty to-one relationship too, as
//! it does a filled one: whether the parent links a resource must not change the answer.
//! `Author::scope` answers `403` to `x-deny`; article 1 has an author, article 2 has none.
//! A to-many relationship that shows no data isn't checked: `Article::scope` answers `403` to
//! `x-deny-articles`, and an author's articles show only links unless included.
//! `Article::scope` preloads the author, so a fieldset that leaves the relationship out still
//! meets a loaded relation: filled for article 1, empty for article 2.

#![allow(missing_docs)]

mod common;

use laravel::http::Request;
use laravel::model::{BelongsTo, HasMany, create, model};
use laravel::testing::prelude::*;
use laravel::{Application, db};
use laravel_json_api::{Resource, Schema, Server, to_many, to_one};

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
    #[belongs_to]
    pub author: BelongsTo<Option<Author>>,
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

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        if request.header("x-deny-articles").is_some() {
            return Err(laravel::abort(403));
        }
        Ok(query.with(Article::author))
    }
}

db::migrations!(fn migrations = "tests/relationship_writes_migrations");

/// Author 1; article 1 by author 1, article 2 with no author.
async fn seed() -> laravel::Result<()> {
    create!(Author { name: "Ann" }).await?;
    create!(Article {
        author_id: Some(1),
        editor_id: 1,
        title: "Rust"
    })
    .await?;
    create!(Article {
        author_id: None::<i64>,
        editor_id: 1,
        title: "PHP"
    })
    .await?;
    Ok(())
}

fn app() -> Application {
    common::application(migrations(), seed, |route| {
        Server::new("/api").routes(route, |server| {
            server.resource::<Article>();
            server.resource::<Author>().update_relationships();
        });
    })
}

#[tokio::test]
async fn a_refusing_scope_refuses_an_empty_to_one_relationship() {
    let app = app();
    for article in ["1", "2"] {
        let response = app
            .get(format!("/api/articles/{article}/author"))
            .header("x-deny", "1")
            .await;
        assert_eq!(
            response.status(),
            403,
            "article {article}: {}",
            response.text()
        );
    }
}

#[tokio::test]
async fn a_refusing_scope_answers_alike_whether_or_not_a_resource_is_linked() {
    let app = app();
    for article in ["1", "2"] {
        let response = app
            .get(format!("/api/articles/{article}"))
            .header("x-deny", "1")
            .await;
        assert_eq!(
            response.status(),
            403,
            "article {article}: {}",
            response.text()
        );
    }
}

#[tokio::test]
async fn a_to_many_relationship_that_shows_no_data_is_not_checked() {
    let app = app();
    let response = app
        .get("/api/authors/1")
        .header("x-deny-articles", "1")
        .await;
    assert_eq!(response.status(), 200, "{}", response.text());
}

#[tokio::test]
async fn a_refusing_scope_refuses_emptying_a_to_many_relationship() {
    let app = app();
    let response = app
        .patch("/api/authors/1/relationships/articles")
        .json(json!({ "data": [] }))
        .header("content-type", "application/vnd.api+json")
        .header("x-deny-articles", "1")
        .await;
    assert_eq!(response.status(), 403, "{}", response.text());
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 1 }))
        .await;
}

#[tokio::test]
async fn a_refusing_scope_answers_alike_for_a_preloaded_relation_outside_the_fieldset() {
    let app = app();
    for article in ["1", "2"] {
        let response = app
            .get(format!("/api/articles/{article}?fields[articles]=title"))
            .header("x-deny", "1")
            .await;
        assert_eq!(
            response.status(),
            403,
            "article {article}: {}",
            response.text()
        );
    }
}
