//! The resource identifiers of a create document must name the related type.

mod common;
use common::*;
use laravel::testing::prelude::*;

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[tokio::test]
async fn a_relationship_identifier_of_another_type_is_rejected() {
    let app = app();
    let response = app
        .post("/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true },
                "relationships": { "author": { "data": { "type": "posts", "id": "2" } } }
            }
        }))
        .header("content-type", MEDIA_TYPE)
        .await;
    assert!(
        response.status().is_client_error(),
        "expected a client error, got {}",
        response.status()
    );
    app.assert_database_count("posts", 3).await;
}
