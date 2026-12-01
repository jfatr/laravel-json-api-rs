//! Top-level query parameter names: the root of the query is always an object.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_numeric_parameter_name_is_an_ignored_parameter_not_a_server_failure() {
    let app = app();
    // `0` is a valid implementation-specific parameter name under JSON:API 1.0 (member-name
    // characters, at least one outside a-z), and the crate ignores the ones it doesn't use.
    let document = app.get("/api/v1/posts?0=x").await.assert_ok().json();
    assert_eq!(document["data"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn an_empty_parameter_name_is_a_bad_request() {
    let app = app();
    for query in ["%5B%5D=x", "%5Ba%5D=x"] {
        app.get(format!("/api/v1/posts?{query}"))
            .await
            .assert_status(400)
            .assert_header("content-type", "application/vnd.api+json")
            .assert_json_path("errors.0.status", "400");
    }
}
