//! A `withCount` list with an empty entry is a `400`, as laravel-json-api's
//! `AllowedCountableFields` rejects it.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_with_count_list_with_an_empty_entry_is_a_bad_request() {
    let app = app();
    app.get("/api/v1/posts?withCount=comments,")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount");
}
