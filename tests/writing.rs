//! Store, update and destroy routes, request documents and validation errors.

mod common;
use common::*;
use laravel::testing::prelude::*;

const MEDIA_TYPE: &str = "application/vnd.api+json";

fn new_post() -> serde_json::Value {
    json!({
        "data": {
            "type": "posts",
            "attributes": { "title": "Zig", "body": "Fast", "viewCount": 5, "published": true },
            "relationships": { "author": { "data": { "type": "users", "id": "2" } } }
        }
    })
}

#[tokio::test]
async fn store_creates_the_resource_from_attributes_and_relationships() {
    let app = app();
    app.post("/api/v1/posts?include=author")
        .json(new_post())
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(201)
        .assert_header("location", "http://localhost/api/v1/posts/4")
        .assert_header("content-type", MEDIA_TYPE)
        .assert_json_path("data.id", "4")
        .assert_json_path("data.attributes.title", "Zig")
        .assert_json_path("data.attributes.viewCount", 5)
        .assert_json_path("data.relationships.author.data.id", "2")
        .assert_json_path("included.0.attributes.name", "Bob");
    app.assert_database_has(
        "posts",
        json!({ "id": 4, "user_id": 2, "title": "Zig", "view_count": 5 }),
    )
    .await;
}

#[tokio::test]
async fn validation_errors_point_at_the_document_members() {
    let app = app();
    let response = app
        .post("/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "A title that is far too long", "published": true }
            }
        }))
        .header("content-type", MEDIA_TYPE)
        .await;
    response
        .assert_status(422)
        .assert_header("content-type", MEDIA_TYPE);
    let document = response.json();
    let mut pointers: Vec<&str> = document["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| error["source"]["pointer"].as_str().unwrap())
        .collect();
    pointers.sort_unstable();
    assert_eq!(
        pointers,
        [
            "/data/attributes/title",
            "/data/attributes/viewCount",
            "/data/relationships/author"
        ]
    );
    assert_eq!(document["errors"][0]["status"], "422");
    app.assert_database_count("posts", 3).await;
}

#[tokio::test]
async fn request_documents_are_checked_before_validation() {
    let app = app();
    let cases = [
        (
            json!({ "data": { "type": "users", "attributes": {} } }),
            409,
            "/data/type",
        ),
        (json!({ "data": { "attributes": {} } }), 400, "/data/type"),
        (json!({ "data": [] }), 400, "/data"),
        (
            json!({ "data": { "type": "posts", "id": "9", "attributes": {} } }),
            403,
            "/data/id",
        ),
    ];
    for (body, status, pointer) in cases {
        app.post("/api/v1/posts")
            .json(body)
            .header("content-type", MEDIA_TYPE)
            .await
            .assert_status(status)
            .assert_json_path("errors.0.source.pointer", pointer);
    }
    app.post("/api/v1/posts")
        .json(new_post())
        .await
        .assert_status(415)
        .assert_json_path("errors.0.source.header", "Content-Type");
}

#[tokio::test]
async fn update_changes_only_the_sent_attributes() {
    let app = app();
    app.patch("/api/v1/posts/1")
        .json(
            json!({ "data": { "type": "posts", "id": "1", "attributes": { "body": "Updated" } } }),
        )
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_ok()
        .assert_json_path("data.attributes.title", "Rust")
        .assert_json_path("data.attributes.body", "Updated");
    app.assert_database_has(
        "posts",
        json!({ "id": 1, "title": "Rust", "body": "Updated" }),
    )
    .await;

    app.patch("/api/v1/posts/1")
        .json(json!({ "data": { "type": "posts", "id": "2", "attributes": {} } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(409)
        .assert_json_path("errors.0.source.pointer", "/data/id");
    app.patch("/api/v1/posts/1")
        .json(json!({ "data": { "type": "posts", "id": "1", "attributes": { "title": "x".repeat(30) } } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(422)
        .assert_json_path("errors.0.source.pointer", "/data/attributes/title");
    app.patch("/api/v1/posts/99")
        .json(json!({ "data": { "type": "posts", "id": "99", "attributes": {} } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(404);
    app.patch("/api/v1/posts/3")
        .json(json!({ "data": { "type": "posts", "id": "3", "attributes": { "body": "x" } } }))
        .header("content-type", MEDIA_TYPE)
        .header("x-tenant", "1")
        .await
        .assert_status(404);
}

#[tokio::test]
async fn destroy_is_authorized_and_deletes_the_row() {
    let app = app();
    app.delete("/api/v1/posts/2")
        .await
        .assert_status(403)
        .assert_json_path("errors.0.detail", "This action is unauthorized.");
    app.assert_database_count("posts", 3).await;
    app.delete("/api/v1/posts/2")
        .header("x-role", "admin")
        .await
        .assert_status(204);
    app.assert_database_missing("posts", json!({ "id": 2 }))
        .await;
    app.delete("/api/v1/posts/2")
        .header("x-role", "admin")
        .await
        .assert_status(404);
}

#[tokio::test]
async fn unknown_reserved_query_parameters_reject_a_delete() {
    let app = app();
    app.delete("/api/v1/posts/2?limit=1")
        .header("x-role", "admin")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "limit");
    app.assert_database_count("posts", 3).await;
}

#[tokio::test]
async fn resources_without_write_routes_reject_writes() {
    let app = app();
    let response = app
        .post("/api/v1/users")
        .json(json!({ "data": { "type": "users", "attributes": { "name": "Eve" } } }))
        .header("content-type", MEDIA_TYPE)
        .header("accept", MEDIA_TYPE)
        .await;
    response
        .assert_status(405)
        .assert_header("content-type", MEDIA_TYPE)
        .assert_json_path("errors.0.status", "405")
        .assert_header_present("allow");
}

#[tokio::test]
async fn query_parameters_are_validated_before_anything_is_written() {
    let app = app();
    app.post("/api/v1/posts?include=secrets")
        .json(new_post())
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "include");
    app.assert_database_count("posts", 3).await;
    app.patch("/api/v1/posts/1?fields[posts]=password")
        .json(
            json!({ "data": { "type": "posts", "id": "1", "attributes": { "title": "Changed" } } }),
        )
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "fields[posts]");
    app.assert_database_has("posts", json!({ "id": 1, "title": "Rust" }))
        .await;
}

#[tokio::test]
async fn undeclared_relationship_members_are_rejected() {
    let app = app();
    app.patch("/api/v1/posts/1")
        .json(
            json!({ "data": { "type": "posts", "id": "1", "attributes": {},
            "relationships": { "title": { "data": { "type": "users", "id": "1" } } } } }),
        )
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.pointer", "/data/relationships");
    app.assert_database_has("posts", json!({ "id": 1, "title": "Rust" }))
        .await;
    app.post("/api/v1/posts?sort=title")
        .json(new_post())
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "sort");
    app.assert_database_count("posts", 3).await;
}

#[tokio::test]
async fn only_the_document_data_reaches_validation_and_filling() {
    let app = app();
    app.patch("/api/v1/posts/1")
        .json(
            json!({ "title": "Outside", "data": { "type": "posts", "id": "1", "attributes": {} } }),
        )
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_ok()
        .assert_json_path("data.attributes.title", "Rust");
    let mut body = new_post();
    body["data"]["relationships"] = json!({});
    body["data"]["attributes"]["author"] = json!(1);
    app.post("/api/v1/posts")
        .json(body)
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(422)
        .assert_json_path("errors.0.source.pointer", "/data/relationships/author");
    app.assert_database_count("posts", 3).await;
}
