//! The provider reads `Accept` with the same media ranges as the routes: a comma inside a quoted
//! parameter doesn't make up a more preferred type.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_quoted_comma_does_not_outrank_the_preferred_json_api_type() {
    let app = app();
    app.get("/api/v1/ghosts")
        .header(
            "accept",
            "application/vnd.api+json;q=0.9, text/html; note=\"x, text/plain, y\";q=0.2",
        )
        .await
        .assert_status(404)
        .assert_header("content-type", "application/vnd.api+json");
}
