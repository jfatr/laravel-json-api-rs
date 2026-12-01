//! A write whose body is not valid JSON answers with a JSON:API error document.

mod common;
use common::*;
use laravel::testing::prelude::*;

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[tokio::test]
async fn a_malformed_body_answers_with_a_json_api_error_document() {
    let app = app();
    let response = app
        .post("/api/v1/posts")
        .header("content-type", MEDIA_TYPE)
        .body("{")
        .await;
    response
        .assert_status(400)
        .assert_header("content-type", MEDIA_TYPE)
        .assert_json_path("errors.0.status", "400");
    app.assert_database_count("posts", 3).await;
}

#[tokio::test]
async fn media_type_parameters_answer_415_before_the_body_is_read() {
    let app = app();
    app.post("/api/v1/posts")
        .header("content-type", "application/vnd.api+json; charset=utf-8")
        .body("{")
        .await
        .assert_status(415)
        .assert_header("content-type", MEDIA_TYPE);
}
