//! Long and mixed identifier lists of relationship writes: which identifier an error names, and
//! what a `DELETE` that names missing resources removes.

#![allow(missing_docs)]

mod common;

use laravel::Application;
use laravel::db;
use laravel::model::{BelongsTo, BelongsToMany, create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, belongs_to_many, to_one};

const MEDIA_TYPE: &str = "application/vnd.api+json";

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
    #[belongs_to_many]
    pub tags: BelongsToMany<Tag>,
}

#[model]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

impl Resource for Author {
    const TYPE: &'static str = "authors";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .relationship(to_one!(
                "author",
                Article::author,
                foreign_key = Article::author_id
            ))
            .relationship(belongs_to_many!("tags", Article::tags))
    }
}

impl Resource for Tag {
    const TYPE: &'static str = "tags";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

db::migrations!(fn migrations = "tests/relationship_writes_migrations");

async fn seed() -> laravel::Result<()> {
    create!(Author { name: "Ann" }).await?;
    create!(Article {
        author_id: 1,
        editor_id: 1,
        title: "Rust"
    })
    .await?;
    for name in ["a", "b", "c"] {
        create!(Tag { name }).await?;
    }
    Ok(())
}

fn app() -> Application {
    common::application(migrations(), seed, |route| {
        Server::new("/api").routes(route, |server| {
            server.resource::<Article>().update_relationships();
        });
    })
}

fn tags(ids: &[&str]) -> serde_json::Value {
    let data: Vec<_> = ids
        .iter()
        .map(|id| json!({ "type": "tags", "id": id }))
        .collect();
    json!({ "data": data })
}

#[tokio::test]
async fn an_error_names_the_first_identifier_that_fails() {
    let app = app();
    let mut without_id = tags(&["1", "2", "3"]);
    without_id["data"][2] = json!({ "type": "tags" });
    let mut other_type = tags(&["1", "2", "3"]);
    other_type["data"][1]["type"] = json!("authors");
    let cases = [
        // Several missing resources, one of them twice: the first in the document is named.
        ("tags", tags(&["1", "9", "2", "8", "9"]), 404, "/data/1"),
        // An id that isn't a key of the related type names no resource either.
        ("tags", tags(&["1", "2", "x", "9"]), 404, "/data/2"),
        ("tags", without_id, 400, "/data/2"),
        ("tags", other_type, 422, "/data/1/type"),
        // A to-one relationship's identifier has no index.
        (
            "author",
            json!({ "data": { "type": "authors", "id": "9" } }),
            404,
            "/data",
        ),
        (
            "author",
            json!({ "data": { "type": "tags", "id": "1" } }),
            422,
            "/data/type",
        ),
        (
            "author",
            json!({ "data": { "type": "authors" } }),
            400,
            "/data",
        ),
    ];
    for (relationship, body, status, pointer) in cases {
        app.patch(format!("/api/articles/1/relationships/{relationship}"))
            .json(body)
            .header("content-type", MEDIA_TYPE)
            .await
            .assert_status(status)
            .assert_json_path("errors.0.source.pointer", pointer);
    }
    app.assert_database_count("article_tag", 0).await;
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 1 }))
        .await;
}

#[tokio::test]
async fn a_delete_skips_missing_resources_wherever_they_are() {
    let app = app();
    app.patch("/api/articles/1/relationships/tags")
        .json(tags(&["1", "2", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.delete("/api/articles/1/relationships/tags")
        .json(tags(&["9", "3", "x", "9", "1", "8", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_count("article_tag", 1).await;
    app.assert_database_has("article_tag", json!({ "article_id": 1, "tag_id": 2 }))
        .await;
}
