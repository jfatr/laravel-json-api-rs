//! A quality value in `Accept` is a preference, not a media type parameter: the JSON:API media
//! type with only `q` is acceptable.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn a_quality_value_is_not_a_media_type_parameter() {
    let app = app();
    app.get("/api/v1/posts")
        .header("accept", "application/vnd.api+json;q=0.8")
        .await
        .assert_status(200);
}
