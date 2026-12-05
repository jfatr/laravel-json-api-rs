//! A sort by the count of a relationship of a type to itself refuses a scope that narrows the
//! related rows: the framework renames the outer table's columns inside the scope's query while
//! the query still reads that table, so the count would keep rows the scope hides.
//!
//! `Entry::scope` keeps the posts with at least two comments. With the common seed and post 4
//! (user 1, one comment), post 1 is the only one kept; its siblings (the posts of its author)
//! are posts 1, 2 and 4, of which the scope keeps post 1 alone.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::db::{Builder, col};
use laravel::http::Request;
use laravel::model::{HasMany, create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, Sort, to_many};

/// A post whose siblings are the posts of the same author.
#[model(table = "posts")]
pub struct Entry {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(local_key = "user_id", foreign_key = "user_id")]
    pub siblings: HasMany<Entry>,
}

impl Resource for Entry {
    const TYPE: &'static str = "entries";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_many!("siblings", Entry::siblings).countable())
            .sort(Sort::countable("siblings"))
    }

    fn scope(_request: &Request, query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        Ok(query
            .join("comments", col("comments.post_id").eq(col("posts.id")))
            .group_by([col("posts.id")])
            .having(col("*").count().ge(2)))
    }
}

async fn seed_with_post_4() -> laravel::Result<()> {
    seed().await?;
    create!(Post {
        user_id: 1,
        title: "Zig",
        body: None::<String>,
        view_count: 5,
        published: true
    })
    .await?;
    create!(Comment {
        post_id: 4,
        user_id: 2,
        body: "Once"
    })
    .await?;
    Ok(())
}

fn entries() -> laravel::Application {
    application(migrations(), seed_with_post_4, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Entry>();
        });
    })
}

#[tokio::test]
async fn a_countable_sort_of_a_self_relationship_refuses_a_narrowing_scope() {
    let app = entries();
    // Counted through the renamed columns, post 1 would count its hidden siblings 2 and 4.
    app.get("/api/v1/entries?sort=-siblings")
        .await
        .assert_status(500)
        .assert_header("content-type", "application/vnd.api+json");
    // Without the sort, the index still answers, counting with the framework's `load_count`.
    app.get("/api/v1/entries?withCount=siblings")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_missing_path("data.1");
}
