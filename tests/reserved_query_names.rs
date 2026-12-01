//! Reserved query parameter names: an unknown all-lowercase name is a bad request.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn an_unknown_all_lowercase_parameter_is_a_bad_request() {
    let app = app();
    // JSON:API 1.0 reserves the names made only of a-z characters: a server that doesn't know
    // one must answer 400, and the error names the parameter.
    app.get("/api/v1/posts?limit=1")
        .await
        .assert_status(400)
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("errors.0.status", "400")
        .assert_json_path("errors.0.source.parameter", "limit");
}
