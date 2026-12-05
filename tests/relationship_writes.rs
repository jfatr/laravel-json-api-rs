//! Relationship writes: `PATCH`, `POST` and `DELETE /type/{id}/relationships/{name}`.

#![allow(missing_docs)]

mod common;

use laravel::http::Request;
use laravel::model::{BelongsTo, BelongsToMany, HasMany, create, model};
use laravel::testing::prelude::*;
use laravel::{Application, db};
use laravel_json_api::{Action, Resource, Schema, Server, belongs_to_many, to_many, to_one};

const MEDIA_TYPE: &str = "application/vnd.api+json";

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
    #[belongs_to]
    pub editor: BelongsTo<Author>,
    #[belongs_to_many]
    pub tags: BelongsToMany<Tag>,
    #[has_many]
    pub notes: HasMany<Note>,
}

#[model]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

#[model]
pub struct Note {
    pub id: i64,
    pub article_id: i64,
    pub body: String,
    #[belongs_to]
    pub article: BelongsTo<Article>,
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

    /// `x-author-db: secondary` reads authors from the `secondary` connection. Only the parent
    /// picks it: the related articles follow it through the relation.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-author-db") {
            Some("secondary") => query.connection("secondary"),
            _ => query,
        })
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
            .relationship(to_one!(
                "editor",
                Article::editor,
                foreign_key = Article::editor_id
            ))
            .relationship(belongs_to_many!("tags", Article::tags))
            .relationship(to_many!(
                "notes",
                Article::notes,
                foreign_key = Note::article_id
            ))
    }

    async fn authorize(action: Action<'_, Self>, request: &Request) -> laravel::Result<bool> {
        Ok(match action {
            Action::DetachRelationship(_, "tags") => request.header("x-role") == Some("admin"),
            _ => true,
        })
    }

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

impl Resource for Tag {
    const TYPE: &'static str = "tags";

    fn schema() -> Schema<Self> {
        Schema::new()
    }

    /// `x-hide-tag` hides one tag from the request.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(
            match request
                .header("x-hide-tag")
                .and_then(|tag| tag.parse::<i64>().ok())
            {
                Some(tag) => query.filter(Tag::id.ne(tag)),
                None => query,
            },
        )
    }
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["article_id"])
            .relationship(to_one!("article", Note::article))
    }
}

db::migrations!(fn migrations = "tests/relationship_writes_migrations");

fn app() -> Application {
    common::application_with(
        migrations(),
        seed,
        routes,
        |config: &mut laravel::config::Config, _: &laravel::config::Env| {
            // One pooled connection keeps the in-memory database alive between queries.
            let mut secondary = laravel::config::database::ConnectionConfig::new("sqlite::memory:");
            secondary.max_connections = 1;
            config
                .database
                .connections
                .insert("secondary".into(), secondary);
        },
    )
}

fn routes(route: &mut laravel::routing::Router) {
    {
        Server::new("/api").routes(route, |server| {
            server.resource::<Article>().update_relationships();
            server.resource::<Author>().update_relationships();
            server.resource::<Tag>();
            server.resource::<Note>().update_relationships();
        });
    }
}

/// Authors 1 (Ann) and 2 (Bob); article 1 by Ann with tags 1 and 2 and note 1, article 2 with
/// no author; tags 1 to 3.
///
/// The `secondary` connection holds other authors and articles: articles 1 and 2 by author 2,
/// article 3 with no author, which a trigger keeps without one.
async fn seed() -> laravel::Result<()> {
    let secondary = db::connection("secondary")?;
    for statement in [
        "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        "CREATE TABLE articles (id INTEGER PRIMARY KEY, author_id INTEGER, editor_id INTEGER NOT NULL, title TEXT NOT NULL)",
        "INSERT INTO authors (id, name) VALUES (1, 'Cid'), (2, 'Dee')",
        "INSERT INTO articles (id, author_id, editor_id, title) VALUES (1, 2, 1, 'One'), (2, 2, 1, 'Two'), (3, NULL, 1, 'Three')",
        "CREATE TRIGGER locked BEFORE UPDATE OF author_id ON articles WHEN NEW.id = 3 AND NEW.author_id IS NOT NULL BEGIN SELECT RAISE(ABORT, 'article 3 is locked'); END",
    ] {
        secondary.query(statement).statement().await?;
    }
    for name in ["Ann", "Bob"] {
        create!(Author { name }).await?;
    }
    create!(Article {
        author_id: Some(1),
        editor_id: 1,
        title: "Rust"
    })
    .await?;
    create!(Article {
        author_id: None::<i64>,
        editor_id: 2,
        title: "PHP"
    })
    .await?;
    for name in ["a", "b", "c"] {
        create!(Tag { name }).await?;
    }
    let article = Article::query()
        .find(1)
        .await?
        .expect("article 1 was just created");
    article.tags().attach([1_i64, 2]).await?;
    create!(Note {
        article_id: 1,
        body: "Draft"
    })
    .await?;
    Ok(())
}

fn tags(ids: &[&str]) -> serde_json::Value {
    json!({ "data": ids.iter().map(|id| json!({ "type": "tags", "id": id })).collect::<Vec<_>>() })
}

#[tokio::test]
async fn patch_replaces_a_belongs_to_many_relationship() {
    let app = app();
    // The relationship ends up as requested: 204 (JSON:API 1.0 §Responses).
    app.patch("/api/articles/1/relationships/tags")
        .json(tags(&["2", "3", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_count("article_tag", 2).await;
    app.assert_database_missing("article_tag", json!({ "article_id": 1, "tag_id": 1 }))
        .await;

    app.patch("/api/articles/1/relationships/tags")
        .json(json!({ "data": [] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_count("article_tag", 0).await;
}

#[tokio::test]
async fn writes_respect_links_the_related_scope_hides() {
    let app = app();
    // Tag 1 is hidden from these requests. A replace can't be complete, so it is refused
    // (JSON:API 1.0 §Updating To-Many Relationships) and nothing changes.
    app.patch("/api/articles/1/relationships/tags")
        .json(tags(&["3"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-hide-tag", "1")
        .await
        .assert_status(403);
    app.assert_database_count("article_tag", 2).await;

    // Linking it is a 404: it doesn't exist for the request.
    app.post("/api/articles/2/relationships/tags")
        .json(tags(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-hide-tag", "1")
        .await
        .assert_status(404)
        .assert_json_path("errors.0.source.pointer", "/data/0");
    app.assert_database_has("article_tag", json!({ "article_id": 1, "tag_id": 1 }))
        .await;
    app.assert_database_count("article_tag", 2).await;

    // Removing it answers 204 whether it is linked or not, so the answer reveals nothing: a
    // linked one is unlinked (JSON:API 1.0: remove it; the PHP package's detach ignores the
    // scope too), one that isn't is already missing.
    app.delete("/api/articles/1/relationships/tags")
        .json(tags(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-role", "admin")
        .header("x-hide-tag", "1")
        .await
        .assert_status(204);
    app.assert_database_missing("article_tag", json!({ "article_id": 1, "tag_id": 1 }))
        .await;
    app.delete("/api/articles/2/relationships/tags")
        .json(tags(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-role", "admin")
        .header("x-hide-tag", "1")
        .await
        .assert_status(204);
    app.assert_database_count("article_tag", 1).await;

    // The same for a has_many relationship: articles 1 is Ann's, but hidden by x-author 2.
    app.patch("/api/authors/1/relationships/articles")
        .json(json!({ "data": [] }))
        .header("content-type", MEDIA_TYPE)
        .header("x-author", "2")
        .await
        .assert_status(403);
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 1 }))
        .await;
}

#[tokio::test]
async fn post_attaches_and_delete_detaches_belongs_to_many_resources() {
    let app = app();
    app.post("/api/articles/1/relationships/tags")
        .json(tags(&["2", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    // Tag 2 was already linked: it isn't added again.
    app.assert_database_count("article_tag", 3).await;

    app.delete("/api/articles/1/relationships/tags")
        .json(tags(&["1", "3"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-role", "admin")
        .await
        .assert_status(204);
    app.assert_database_count("article_tag", 1).await;
    app.assert_database_has("article_tag", json!({ "article_id": 1, "tag_id": 2 }))
        .await;
}

#[tokio::test]
async fn relationship_writes_are_authorized_per_action() {
    let app = app();
    app.delete("/api/articles/1/relationships/tags")
        .json(tags(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403)
        .assert_json_path("errors.0.status", "403");
    app.assert_database_count("article_tag", 2).await;
}

#[tokio::test]
async fn patch_sets_and_clears_a_belongs_to_foreign_key() {
    let app = app();
    app.patch("/api/articles/2/relationships/author")
        .json(json!({ "data": { "type": "authors", "id": "2" } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 2, "author_id": 2 }))
        .await;

    app.patch("/api/articles/2/relationships/author")
        .json(json!({ "data": null }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 2, "author_id": null }))
        .await;
}

#[tokio::test]
async fn a_required_foreign_key_cannot_be_cleared() {
    let app = app();
    app.patch("/api/articles/1/relationships/editor")
        .json(json!({ "data": null }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.assert_database_has("articles", json!({ "id": 1, "editor_id": 1 }))
        .await;
}

#[tokio::test]
async fn to_one_relationships_cannot_be_attached_or_detached() {
    let app = app();
    for method in ["post", "delete"] {
        let request = match method {
            "post" => app.post("/api/articles/1/relationships/author"),
            _ => app.delete("/api/articles/1/relationships/author"),
        };
        request
            .json(json!({ "data": { "type": "authors", "id": "2" } }))
            .header("content-type", MEDIA_TYPE)
            .await
            .assert_status(403);
    }
}

#[tokio::test]
async fn belongs_to_linkage_comes_from_the_foreign_key_without_loading() {
    let app = app();
    app.get("/api/articles/1")
        .await
        .assert_status(200)
        .assert_json_path(
            "data.relationships.author.data",
            json!({ "type": "authors", "id": "1" }),
        )
        .assert_json_path(
            "data.relationships.editor.data",
            json!({ "type": "authors", "id": "1" }),
        );
    app.get("/api/articles/2")
        .await
        .assert_json_path("data.relationships.author.data", serde_json::Value::Null);
}

#[tokio::test]
async fn has_many_writes_move_the_related_foreign_keys() {
    let app = app();
    // Ann gets article 2 and loses nothing else.
    app.post("/api/authors/1/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "2" }] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 2, "author_id": 1 }))
        .await;

    // Bob becomes the author of exactly article 1: Ann keeps none.
    app.patch("/api/authors/2/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "1" }] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 2 }))
        .await;
    app.assert_database_has("articles", json!({ "id": 2, "author_id": 1 }))
        .await;

    // Detaching clears the foreign key, and only of rows in the relationship.
    app.delete("/api/authors/2/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "1" }, { "type": "articles", "id": "2" }] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 1, "author_id": null }))
        .await;
    app.assert_database_has("articles", json!({ "id": 2, "author_id": 1 }))
        .await;

    // Replacing with an empty list clears the rest.
    app.patch("/api/authors/1/relationships/articles")
        .json(json!({ "data": [] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 2, "author_id": null }))
        .await;
}

#[tokio::test]
async fn has_many_rows_with_a_required_foreign_key_cannot_be_removed() {
    let app = app();
    app.delete("/api/articles/1/relationships/notes")
        .json(json!({ "data": [{ "type": "notes", "id": "1" }] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.patch("/api/articles/1/relationships/notes")
        .json(json!({ "data": [] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.assert_database_has("notes", json!({ "id": 1, "article_id": 1 }))
        .await;
    // Attaching moves the row, which needs no NULL.
    app.post("/api/articles/2/relationships/notes")
        .json(json!({ "data": [{ "type": "notes", "id": "1" }] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("notes", json!({ "id": 1, "article_id": 2 }))
        .await;
}

#[tokio::test]
async fn relationships_without_a_declared_write_answer_403() {
    let app = app();
    app.patch("/api/notes/1/relationships/article")
        .json(json!({ "data": { "type": "articles", "id": "2" } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403)
        .assert_json_path(
            "errors.0.detail",
            "The article relationship cannot be modified.",
        );
}

#[tokio::test]
async fn resources_without_relationship_writes_answer_405() {
    let app = app();
    app.patch("/api/tags/1/relationships/anything")
        .json(json!({ "data": null }))
        .header("content-type", MEDIA_TYPE)
        .header("accept", MEDIA_TYPE)
        .await
        .assert_status(405);
}

#[tokio::test]
async fn relationship_documents_are_checked() {
    let app = app();
    let cases = [
        // A related identifier of another type.
        (
            tags(&["1"]).to_string().replace("tags", "authors"),
            422,
            "/data/0/type",
        ),
        // A related resource that doesn't exist.
        (tags(&["1", "9"]).to_string(), 404, "/data/1"),
        // A to-many relationship needs a list.
        (
            json!({ "data": { "type": "tags", "id": "1" } }).to_string(),
            400,
            "/data",
        ),
        // The whole document (JSON Pointer "").
        (json!({ "meta": {} }).to_string(), 400, ""),
        ("[]".to_owned(), 400, ""),
        (json!({ "data": [], "errors": [] }).to_string(), 400, ""),
    ];
    for (body, status, pointer) in cases {
        app.patch("/api/articles/1/relationships/tags")
            .body(body.clone())
            .header("content-type", MEDIA_TYPE)
            .await
            .assert_status(status)
            .assert_json_path("errors.0.source.pointer", pointer);
    }
    app.assert_database_count("article_tag", 2).await;

    // Unknown relationships and resources are a 404, scoped resources too.
    app.patch("/api/articles/1/relationships/unknown")
        .json(tags(&[]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(404);
    app.patch("/api/articles/1/relationships/tags")
        .json(tags(&["3"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-author", "2")
        .await
        .assert_status(404);
    app.assert_database_count("article_tag", 2).await;

    // Removing a resource that doesn't exist succeeds, and removes the rest.
    app.delete("/api/articles/1/relationships/tags")
        .json(tags(&["9", "2"]))
        .header("content-type", MEDIA_TYPE)
        .header("x-role", "admin")
        .await
        .assert_status(204);
    app.assert_database_missing("article_tag", json!({ "article_id": 1, "tag_id": 2 }))
        .await;

    // A body that isn't a JSON:API document.
    app.patch("/api/articles/1/relationships/tags")
        .json(tags(&["3"]))
        .await
        .assert_status(415);
}

#[tokio::test]
async fn writes_run_on_the_connection_the_resource_was_read_from() {
    // The related rows are checked and written on the parent's connection, not the default one.
    let app = app();
    app.post("/api/authors/1/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "2" }] }))
        .header("content-type", MEDIA_TYPE)
        .header("x-author-db", "secondary")
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 2, "author_id": 1 }))
        .connection("secondary")
        .await;
    app.assert_database_has("articles", json!({ "id": 2, "author_id": null }))
        .await;

    // The answer is read back there too: on the default connection author 1 owns article 1.
    let app = self::app();
    app.patch("/api/authors/1/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "2" }] }))
        .header("content-type", MEDIA_TYPE)
        .header("x-author-db", "secondary")
        .await
        .assert_status(204);
    app.assert_database_has("articles", json!({ "id": 1, "author_id": 1 }))
        .await;
}

#[tokio::test]
async fn a_failed_write_rolls_back_on_the_connection_it_ran_on() {
    // Articles 1 and 2 are released, then assigning article 3 fails: the release is undone.
    let app = app();
    app.patch("/api/authors/2/relationships/articles")
        .json(json!({ "data": [{ "type": "articles", "id": "3" }] }))
        .header("content-type", MEDIA_TYPE)
        .header("x-author-db", "secondary")
        .await
        .assert_status(500);
    for id in [1, 2] {
        app.assert_database_has("articles", json!({ "id": id, "author_id": 2 }))
            .connection("secondary")
            .await;
    }
}
