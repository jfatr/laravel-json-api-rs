//! Content negotiation: a JSON:API content type with media type parameters is unsupported.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_content_type_with_parameters_is_unsupported() {
    let app = app();
    app.post("/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true },
                "relationships": { "author": { "data": { "type": "users", "id": "2" } } }
            }
        }))
        .header("content-type", "application/vnd.api+json; charset=utf-8")
        .await
        .assert_status(415)
        .assert_header("content-type", "application/vnd.api+json");
    app.assert_database_count("posts", 3).await;
}
