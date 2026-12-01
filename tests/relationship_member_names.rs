//! A relationship member whose name the schema does not declare never reaches the input, so an
//! identifier of another type can't set a relationship's foreign key through a near name.

mod common;
use common::*;
use laravel::testing::prelude::*;

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[tokio::test]
async fn an_undeclared_relationship_name_does_not_set_the_author() {
    let app = app();
    let response = app
        .post("/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true },
                "relationships": { "Author": { "data": { "type": "posts", "id": 2 } } }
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
