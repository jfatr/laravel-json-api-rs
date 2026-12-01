//! A relationship route does not support `sort`, so a request that asks for one is a `400`.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_sort_on_a_to_one_relationship_route_is_a_bad_request() {
    let app = app();
    app.get("/api/v1/posts/1/relationships/author?sort=unknown")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "sort");
}
