//! An id under a relationship name the schema does not declare is a client error, never a
//! database failure.

mod common;
use common::*;
use laravel::testing::prelude::*;

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[tokio::test]
async fn a_missing_resource_under_an_undeclared_name_is_a_client_error() {
    let app = app();
    let response = app
        .post("/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true },
                "relationships": { "Author": { "data": { "type": "users", "id": 99 } } }
            }
        }))
        .header("content-type", MEDIA_TYPE)
        .await;
    assert!(
        response.status().is_client_error(),
        "expected a client error, got {}: {}",
        response.status(),
        response.text()
    );
    app.assert_database_count("posts", 3).await;
}
