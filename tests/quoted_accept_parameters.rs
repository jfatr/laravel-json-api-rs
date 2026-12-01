//! A comma inside a quoted media type parameter of `Accept` doesn't start another media range.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_quoted_comma_in_an_accept_parameter_is_not_another_range() {
    let app = app();
    app.get("/api/v1/posts")
        .header(
            "accept",
            "application/vnd.api+json; ext=\"x, application/vnd.api+json, x\"",
        )
        .await
        .assert_status(406);
}
