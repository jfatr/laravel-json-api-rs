//! A sort by a countable relationship keeps every resource of the page when the resource's
//! scope joins a table that repeats its rows.
//!
//! The seed gives post 1 two comments and post 3 one; `Thread::scope` joins the comments, so
//! post 1 appears twice in the query and post 2, without comments, not at all.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::db::{Builder, col};
use laravel::http::Request;
use laravel::model::{HasMany, model};
use laravel::testing::prelude::*;
use laravel_json_api::{PagePagination, Resource, Schema, Server, Sort, to_many};

/// A post seen through its comments.
#[model(table = "posts")]
pub struct Thread {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub comments: HasMany<Comment>,
}

impl Resource for Thread {
    const TYPE: &'static str = "threads";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(
                to_many!("comments", Thread::comments, foreign_key = Comment::post_id).countable(),
            )
            .sort(Sort::countable("comments"))
            .paginate(PagePagination::new(2).only_when_requested())
    }

    fn scope(_request: &Request, query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        Ok(query.join("comments as said", col("said.post_id").eq(col("posts.id"))))
    }
}

fn threads() -> laravel::Application {
    application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Thread>();
            server.resource::<Comment>();
        });
    })
}

#[tokio::test]
async fn a_countable_sort_keeps_each_resource_of_the_page_when_the_scope_repeats_rows() {
    let app = threads();
    let response = app
        .get("/api/v1/threads?sort=comments&page[number]=1&page[size]=2")
        .await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let document = response.json();
    let ids: Vec<&str> = document["data"]
        .as_array()
        .expect("data is a list")
        .iter()
        .map(|resource| resource["id"].as_str().expect("an id"))
        .collect();
    assert_eq!(ids, ["3", "1"], "{document:#}");
}
