//! A sort by a countable relationship counts each resource's own related resources when the
//! related type's scope joins the resource's table.
//!
//! The seed gives post 1 (user 1) two comments, post 2 (user 1) none and post 3 (user 2) one;
//! `Reply::scope` keeps the comments of user 1's posts by joining `posts`.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::db::{Builder, col};
use laravel::http::Request;
use laravel::model::{HasMany, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, Sort, to_many};

/// A post whose comments are replies.
#[model(table = "posts")]
pub struct Topic {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub replies: HasMany<Reply>,
}

/// A comment, kept only on user 1's posts.
#[model(table = "comments")]
pub struct Reply {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
}

impl Resource for Topic {
    const TYPE: &'static str = "topics";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_many!("replies", Topic::replies).countable())
            .sort(Sort::countable("replies"))
    }
}

impl Resource for Reply {
    const TYPE: &'static str = "replies";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }

    fn scope(_request: &Request, query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        Ok(query
            .join("posts", col("posts.id").eq(col("comments.post_id")))
            .filter(col("posts.user_id").eq(1)))
    }
}

fn topics() -> laravel::Application {
    application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Topic>();
            server.resource::<Reply>();
        });
    })
}

#[tokio::test]
async fn a_countable_sort_counts_each_resource_when_the_related_scope_joins_its_table() {
    let app = topics();
    let response = app.get("/api/v1/topics?sort=-replies").await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let document = response.json();
    let counts: Vec<(String, u64)> = document["data"]
        .as_array()
        .expect("data is a list")
        .iter()
        .map(|topic| {
            (
                topic["id"].as_str().expect("an id").to_owned(),
                topic["relationships"]["replies"]["meta"]["count"]
                    .as_u64()
                    .expect("a count"),
            )
        })
        .collect();
    assert_eq!(counts[0], ("1".to_owned(), 2), "{document:#}");
    assert!(
        counts[1..].iter().all(|(_, count)| *count == 0),
        "{counts:?}"
    );
}
