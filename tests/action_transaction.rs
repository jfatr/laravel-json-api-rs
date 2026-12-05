//! A custom action that writes and then encodes its answer in a framework transaction keeps the
//! JSON:API error of a failed encoding, with its status, and the transaction rolls the write back.
//! `Remark::scope` refuses the request (`403`) when it sends `x-deny`.

#![allow(missing_docs)]

mod common;
use common::{migrations, seed};
use laravel::db;
use laravel::http::{Method, Request};
use laravel::model::{HasMany, UpdateBuilder, model};
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Resource, Schema, Server, to_many};

#[model(table = "posts")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub remarks: HasMany<Remark>,
}

#[model(table = "comments")]
pub struct Remark {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_many!("remarks", Article::remarks))
    }
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        if request.header("x-deny").is_some() {
            return Err(laravel::abort(403));
        }
        Ok(query)
    }
}

#[tokio::test]
async fn an_action_transaction_keeps_the_encoding_error_and_rolls_the_write_back() {
    let app = common::application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Article>().action_with_id(
                Method::POST,
                "rename",
                |request: ActionRequest, mut article: Article| async move {
                    request.validate_query::<Article>()?;
                    let response = db::transaction(async |_| {
                        UpdateBuilder::new(&mut article)
                            .set(Article::title, "Zig".to_owned())
                            .await?;
                        Ok(JsonApiResponse::resource(&request, article).await?)
                    })
                    .await?;
                    Ok(response)
                },
            );
            server.resource::<Remark>();
        });
    });
    let response = app
        .post("/api/v1/articles/1/-actions/rename?include=remarks")
        .header("accept", "application/vnd.api+json")
        .header("x-deny", "1")
        .await;
    assert_eq!(response.status(), 403, "{}", response.text());
    response.assert_json_path("errors.0.status", "403");
    app.assert_database_has("posts", json!({ "id": 1, "title": "Rust" }))
        .await;
}
