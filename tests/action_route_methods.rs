//! A type action registered right below the resource takes its path for every method, as the
//! `actions_prefix` docs say: the resource whose id it spells answers a JSON:API `405` to the
//! other methods, and the other resources still reach show.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::http::Method;
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Server};
use serde_json::Map;

#[tokio::test]
async fn a_post_action_without_prefix_takes_its_path_for_every_method() {
    let app = application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Post>().actions_prefix("").action(
                Method::POST,
                "1",
                |_: ActionRequest| async { Ok(JsonApiResponse::meta(Map::new())) },
            );
            server.resource::<User>();
            server.resource::<Comment>();
        });
    });
    let response = app
        .get("/api/v1/posts/1")
        .header("accept", "application/vnd.api+json")
        .await;
    assert_eq!(response.status(), 405, "{}", response.text());
    response.assert_json_path("errors.0.status", "405");
    app.get("/api/v1/posts/2")
        .await
        .assert_status(200)
        .assert_json_path("data.id", "2");
}
