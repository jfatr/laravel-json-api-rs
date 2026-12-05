//! Counts keep the related resources that the related type's `Resource::scope` keeps, as the
//! relationship's linkage and includes do; a cursor can't page by a count, and the relationship
//! write routes reject `withCount`.
//!
//! `Comment::scope` hides the comments of the user that `x-hide-commenter` names. The seed gives
//! post 1 a comment by user 2 and one by user 1, and post 3 one by user 1.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::db;
use laravel::model::{HasMany, model};
use laravel::testing::prelude::*;
use laravel_json_api::{CursorPagination, Resource, Schema, Server, Sort, to_many};
use serde_json::json;

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[tokio::test]
async fn with_count_counts_what_the_related_scope_keeps() {
    let app = app();
    let document = app
        .get("/api/v1/posts?withCount=comments&include=comments")
        .header("x-hide-commenter", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 1)
        .assert_json_path("data.2.id", "3")
        .assert_json_path("data.2.relationships.comments.meta.count", 0)
        .json();
    // The count is the linkage the document shows.
    let linkage = &document["data"][0]["relationships"]["comments"]["data"];
    assert_eq!(linkage.as_array().map(Vec::len), Some(1), "{document:#}");
}

#[tokio::test]
async fn a_countable_sort_orders_by_what_the_related_scope_keeps() {
    let app = app();
    // Unscoped, post 1 has two comments and post 3 one; hiding user 1's leaves post 1 with one
    // and post 3 with none, which ties with post 2 and falls back to the title.
    app.get("/api/v1/posts?sort=-comments,title")
        .header("x-hide-commenter", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 1)
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.1.relationships.comments.meta.count", 0)
        .assert_json_path("data.2.id", "2")
        .assert_json_path("data.2.relationships.comments.meta.count", 0);
}

#[tokio::test]
async fn a_with_count_sort_counts_the_relation_alone() {
    let app = app();
    // `Sort::with_count` publishes nothing, and counts every related row: under the scope, post
    // 3 would tie with post 2 and come first by its title.
    app.get("/api/v1/posts?sort=commentsCount,title")
        .header("x-hide-commenter", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "2")
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.2.id", "1");
}

#[tokio::test]
async fn the_related_route_counts_what_the_related_scope_keeps() {
    let app = app();
    app.get("/api/v1/posts/1/comments")
        .header("x-hide-commenter", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_missing_path("data.1")
        .assert_json_path("meta.count", 1);
}

#[tokio::test]
async fn the_relationship_route_counts_what_the_related_scope_keeps() {
    let app = app();
    app.get("/api/v1/posts/1/relationships/comments")
        .header("x-role", "admin")
        .header("x-hide-commenter", "2")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "2")
        .assert_json_missing_path("data.1")
        .assert_json_path("meta.count", 1);
}

#[tokio::test]
async fn counts_ignore_a_window_of_the_related_scope() {
    let app = app();
    // A limit of the related scope applies to linkage per post; `withCount` counts what the
    // scope's filters keep, as the framework's `load_count` does, whatever its order.
    app.get("/api/v1/posts?withCount=comments")
        .header("x-comment-limit", "1")
        .header("x-comment-order", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 2);
    // A count sort counts through one list of the scope's rows for every post, which a limit or
    // an offset would cut: it refuses them instead of ordering by a wrong count.
    app.get("/api/v1/posts?sort=-comments,title")
        .header("x-comment-limit", "1")
        .await
        .assert_status(500)
        .assert_header("content-type", MEDIA_TYPE);
}

#[tokio::test]
async fn a_count_sort_refuses_a_related_scope_on_another_connection() {
    let app = app();
    // The count is a subquery of the index, on the index's connection: it can't read related
    // rows the scope moves elsewhere, so it fails instead of counting the wrong database.
    app.get("/api/v1/posts?sort=-comments")
        .header("x-comment-db", "elsewhere")
        .await
        .assert_status(500)
        .assert_header("content-type", "application/vnd.api+json");
}

/// A post, paged by cursor, whose comments are writable.
#[model(table = "posts")]
pub struct Entry {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub comments: HasMany<Comment>,
}

impl Resource for Entry {
    const TYPE: &'static str = "entries";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(
                to_many!("comments", Entry::comments, foreign_key = Comment::post_id).countable(),
            )
            .sortable(["title"])
            .sort(Sort::countable("comments"))
            .sort(Sort::with_count("commentsCount", Entry::comments))
            .paginate(CursorPagination::new(2))
    }
}

fn entries() -> laravel::Application {
    application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Entry>().update_relationships();
            server.resource::<Comment>();
        });
    })
}

#[tokio::test]
async fn a_cursor_page_cannot_sort_by_a_count() {
    let app = entries();
    for sort in ["-comments", "commentsCount", "title,comments"] {
        app.get(format!("/api/v1/entries?sort={sort}&page[limit]=2"))
            .await
            .assert_status(400)
            .assert_json_path("errors.0.source.parameter", "sort");
    }
    // A column sort still pages by cursor.
    app.get("/api/v1/entries?sort=title&page[limit]=2")
        .await
        .assert_status(200);
}

#[tokio::test]
async fn the_relationship_write_routes_reject_with_count() {
    let app = entries();
    app.patch("/api/v1/entries/1/relationships/comments?withCount=comments")
        .json(json!({ "data": [{ "type": "comments", "id": "1" }] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount");
    // Nothing was written.
    app.assert_database_has("comments", json!({ "id": 2, "post_id": 1 }))
        .await;
}

/// A post sorted by the count of its comments, whose relationship isn't countable.
#[model(table = "posts")]
pub struct Draft {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub comments: HasMany<Comment>,
}

impl Resource for Draft {
    const TYPE: &'static str = "drafts";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_many!(
                "comments",
                Draft::comments,
                foreign_key = Comment::post_id
            ))
            .sortable(["title"])
            .sort(Sort::countable("comments"))
    }

    /// `x-distinct` reads distinct posts, which PostgreSQL orders only by selected expressions.
    fn scope(
        request: &laravel::http::Request,
        query: db::Builder<Self>,
    ) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-distinct") {
            Some(_) => query.distinct(),
            None => query,
        })
    }
}

#[tokio::test]
async fn a_count_sort_of_a_relationship_that_isnt_countable_selects_its_count() {
    let app = application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Draft>();
            server.resource::<Comment>();
        });
    });
    let queries = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = std::sync::Arc::clone(&queries);
    app.scope(async || {
        db::listen(move |query| recorded.lock().unwrap().push(query.sql.clone()));
    })
    .await;
    app.get("/api/v1/drafts?sort=-comments,title")
        .header("x-distinct", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.2.id", "2")
        .assert_json_missing_path("data.0.relationships.comments.meta");
    // The statement orders by the alias of the count it selects, never by the count itself.
    let ordering = queries
        .lock()
        .unwrap()
        .iter()
        .find(|sql| sql.contains("comments") && sql.contains("order by"))
        .cloned()
        .unwrap_or_default()
        .replace(['`', '"'], "");
    assert!(
        ordering.contains("order by json_api_count_0 desc"),
        "{ordering}"
    );
}
