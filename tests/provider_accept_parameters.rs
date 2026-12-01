//! The provider's default rule compares the preferred `Accept` type with its media type
//! parameters, as the PHP fork's `isRenderable` does with Symfony's acceptable content types:
//! `application/vnd.api+json` with a parameter is not the JSON:API media type.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_preferred_json_api_type_with_parameters_does_not_render_framework_errors() {
    let app = app();
    let response = app
        .get("/api/v1/ghosts")
        .header(
            "accept",
            r#"application/vnd.api+json;profile="urn:example""#,
        )
        .await;
    response.assert_status(404);
    assert_ne!(
        response.header("content-type"),
        Some("application/vnd.api+json")
    );
}
