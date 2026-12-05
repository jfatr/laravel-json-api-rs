//! A sort by the count of a relationship of a type to itself refuses a scope that only orders
//! its query too: whether an order leaves rows out isn't something the query's print can tell
//! (an order by a set-returning function does on PostgreSQL), so any change to the related query
//! counts as narrowing it.
//!
//! The siblings of a post are the posts of its author.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::db::Builder;
use laravel::http::Request;
use laravel::model::{HasMany, model};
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
        Ok(query.order_by(Entry::title.desc()))
    }
}

fn entries() -> laravel::Application {
    application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Entry>();
        });
    })
}

#[tokio::test]
async fn a_countable_sort_of_a_self_relationship_refuses_an_ordering_scope() {
    let app = entries();
    app.get("/api/v1/entries?sort=siblings")
        .await
        .assert_status(500)
        .assert_header("content-type", "application/vnd.api+json");
}
