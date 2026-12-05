//! Countable relationships: the `withCount` parameter, `meta.count` on relationship objects and
//! relationship routes, and sorts by a relationship count.

mod common;
use common::*;
use laravel::testing::prelude::*;

#[tokio::test]
async fn with_count_writes_the_count_to_each_relationship_meta() {
    let app = app();
    let response = app.get("/api/v1/posts?withCount=comments").await;
    response.assert_status(200);
    let document = response.json();
    let counts: Vec<_> = document["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|post| post["relationships"]["comments"]["meta"]["count"].clone())
        .collect();
    assert_eq!(counts, [json!(2), json!(0), json!(1)]);
}

#[tokio::test]
async fn without_with_count_relationships_have_no_meta() {
    let app = app();
    let document = app.get("/api/v1/posts/1").await.json();
    assert!(
        document["data"]["relationships"]["comments"]
            .get("meta")
            .is_none()
    );
}

#[tokio::test]
async fn with_count_works_on_show_and_with_includes() {
    let app = app();
    let response = app
        .get("/api/v1/posts/1?withCount=comments&include=comments")
        .await;
    response
        .assert_status(200)
        .assert_json_path("data.relationships.comments.meta.count", 2)
        .assert_json_path("data.relationships.comments.data.1.id", "2");
    // Included resources aren't counted.
    let document = response.json();
    assert!(
        document["included"]
            .as_array()
            .unwrap()
            .iter()
            .all(|comment| comment["relationships"]["post"].get("meta").is_none())
    );
}

#[tokio::test]
async fn count_as_names_the_meta_member() {
    let app = app();
    app.get("/api/v1/users/1?withCount=posts")
        .await
        .assert_status(200)
        .assert_json_path("data.relationships.posts.meta.total", 2);
}

#[tokio::test]
async fn a_sparse_fieldset_without_the_relationship_leaves_the_count_out() {
    let app = app();
    let document = app
        .get("/api/v1/posts/1?withCount=comments&fields[posts]=title")
        .await
        .json();
    assert!(document["data"].get("relationships").is_none());
}

#[tokio::test]
async fn the_count_matches_the_related_data_whatever_the_related_scope() {
    let app = app();
    for route in [
        "/api/v1/posts/1/comments",
        "/api/v1/posts/1/relationships/comments",
    ] {
        let document = app
            .get(route)
            .header("x-role", "admin")
            .header("x-hide-commenter", "2")
            .await
            .json();
        let identifiers = document["data"].as_array().unwrap().len();
        assert_eq!(document["meta"]["count"], json!(identifiers), "{route}");
    }
}

#[tokio::test]
async fn a_countable_to_one_relationship_stays_uncountable() {
    let app = app();
    let document = app.get("/api/v1/comments/1/post").await;
    document.assert_status(200);
    assert!(document.json().get("meta").is_none());
    app.get("/api/v1/comments?withCount=post")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.detail", "Field post is not countable.");
}

#[tokio::test]
async fn uncountable_relationships_are_bad_requests() {
    let app = app();
    app.get("/api/v1/posts?withCount=author")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount")
        .assert_json_path("errors.0.detail", "Field author is not countable.");
    app.get("/api/v1/posts/1?withCount=comments,foo,author")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount")
        .assert_json_path("errors.0.detail", "Fields author, foo are not countable.");
    app.get("/api/v1/posts?withCount[]=comments")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount");
}

#[tokio::test]
async fn the_related_route_counts_the_relationship_and_the_related_type() {
    let app = app();
    app.get("/api/v1/posts/1/comments")
        .await
        .assert_status(200)
        .assert_json_path("meta.count", 2);
    // `withCount` on a related route names relationships of the related type.
    app.get("/api/v1/users/1/posts?withCount=comments")
        .await
        .assert_status(200)
        .assert_json_path("data.0.relationships.comments.meta.count", 2)
        .assert_json_path("data.1.relationships.comments.meta.count", 0);
    app.get("/api/v1/users/1/posts?withCount=posts")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount");
}

#[tokio::test]
async fn the_relationship_route_counts_the_relationship() {
    let app = app();
    app.get("/api/v1/posts/1/relationships/comments")
        .header("x-role", "admin")
        .await
        .assert_status(200)
        .assert_json_path("meta.count", 2);
    app.get("/api/v1/posts/1/relationships/comments?withCount=comments")
        .header("x-role", "admin")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount");
}

#[tokio::test]
async fn dont_count_in_relationship_leaves_the_route_meta_out() {
    let app = app();
    let document = app.get("/api/v1/users/1/posts").await.json();
    assert!(document.get("meta").is_none());
    let document = app.get("/api/v1/users/1/relationships/posts").await.json();
    assert!(document.get("meta").is_none());
}

#[tokio::test]
async fn sorts_by_a_relationship_count() {
    let app = app();
    for (sort, ids) in [
        ("-commentsCount", ["1", "3", "2"]),
        ("commentsCount", ["2", "3", "1"]),
        ("-comments", ["1", "3", "2"]),
        ("comments", ["2", "3", "1"]),
    ] {
        let document = app.get(format!("/api/v1/posts?sort={sort}")).await.json();
        let found: Vec<_> = document["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|post| post["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(found, ids, "{sort}");
    }
}
