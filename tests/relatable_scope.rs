//! Related resources follow their type's `Resource::scope`, as laravel-json-api's
//! `relatableQuery` does: an include, a related route or a relationship route never shows a
//! resource the scope hides, and a write can't link one. `Post::scope` keeps the posts of the
//! user in `x-tenant`.

mod common;
use common::*;
use laravel::testing::prelude::*;
use serde_json::Value;

fn included(document: &Value) -> Vec<(String, String)> {
    document["included"]
        .as_array()
        .map(|resources| {
            resources
                .iter()
                .map(|resource| {
                    (
                        resource["type"].as_str().unwrap_or_default().to_owned(),
                        resource["id"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_to_many_include_hides_scoped_out_resources() {
    let app = app();
    let document = app
        .get("/api/v1/users?include=posts")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        document["data"][0]["relationships"]["posts"]["data"],
        json!([{ "type": "posts", "id": "1" }, { "type": "posts", "id": "2" }])
    );
    assert_eq!(
        document["data"][1]["relationships"]["posts"]["data"],
        json!([])
    );
    assert_eq!(
        included(&document),
        [
            ("posts".to_owned(), "1".to_owned()),
            ("posts".to_owned(), "2".to_owned())
        ]
    );
}

#[tokio::test]
async fn a_to_one_include_hides_scoped_out_resources() {
    let app = app();
    // `Comment::post` is a `BelongsTo<Post>` that can't be empty: comment 3's post belongs to
    // tenant 2, so it reads as empty rather than failing.
    let document = app
        .get("/api/v1/comments?include=post")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    let linkage: Vec<&Value> = document["data"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|comment| &comment["relationships"]["post"]["data"])
        .collect();
    assert_eq!(
        linkage,
        [
            &json!({ "type": "posts", "id": "1" }),
            &json!({ "type": "posts", "id": "1" }),
            &Value::Null
        ]
    );
    assert_eq!(included(&document), [("posts".to_owned(), "1".to_owned())]);
}

#[tokio::test]
async fn a_single_resource_include_hides_scoped_out_resources() {
    let app = app();
    // User 1 wrote comments on post 1 (tenant 1) and post 3 (tenant 2).
    let document = app
        .get("/api/v1/comments/3?include=post")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        document["data"]["relationships"]["post"]["data"],
        Value::Null
    );
    assert!(included(&document).is_empty());
}

#[tokio::test]
async fn related_routes_hide_scoped_out_resources() {
    let app = app();
    app.get("/api/v1/users/2/posts")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .assert_json_path("data", json!([]));
    app.get("/api/v1/users/2/posts")
        .header("x-tenant", "2")
        .await
        .assert_ok()
        .assert_json_path("data.0.id", "3");
    app.get("/api/v1/comments/3/post")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .assert_json_path("data", Value::Null);
    app.get("/api/v1/comments/3/post")
        .header("x-tenant", "2")
        .await
        .assert_ok()
        .assert_json_path("data.id", "3");
}

#[tokio::test]
async fn relationship_routes_hide_scoped_out_resources() {
    let app = app();
    app.get("/api/v1/users/2/relationships/posts")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .assert_json_path("data", json!([]));
    app.get("/api/v1/comments/3/relationships/post")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .assert_json_path("data", Value::Null);
    app.get("/api/v1/comments/3/relationships/post")
        .await
        .assert_ok()
        .assert_json_path("data", json!({ "type": "posts", "id": "3" }));
}

/// `POST /comments`: a body and the ids of its post and author.
#[laravel::input(fills = Comment)]
#[validate(anyone)]
struct StoreComment {
    #[validate(required)]
    pub body: String,
    #[validate(required)]
    #[fill(column = "post_id")]
    pub post: i64,
    #[validate(required)]
    #[fill(column = "user_id")]
    pub author: i64,
}

fn app_with_comment_store() -> laravel::Application {
    laravel::Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                laravel_json_api::Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Post>();
                    server.resource::<User>();
                    server.resource::<Comment>().store::<StoreComment>();
                });
            });
        })
        .create()
}

fn new_comment(post: &str) -> Value {
    json!({
        "data": {
            "type": "comments",
            "attributes": { "body": "Mine" },
            "relationships": {
                "post": { "data": { "type": "posts", "id": post } },
                "author": { "data": { "type": "users", "id": "1" } }
            }
        }
    })
}

#[tokio::test]
async fn a_write_cannot_link_a_scoped_out_resource() {
    let app = app_with_comment_store();
    app.post("/api/v1/comments")
        .json(new_comment("3"))
        .header("content-type", "application/vnd.api+json")
        .header("x-tenant", "1")
        .await
        .assert_status(404)
        .assert_json_path("errors.0.source.pointer", "/data/relationships/post/data");
    app.assert_database_count("comments", 3).await;
    app.post("/api/v1/comments")
        .json(new_comment("3"))
        .header("content-type", "application/vnd.api+json")
        .header("x-tenant", "2")
        .await
        .assert_status(201)
        .assert_json_path("data.id", "4");
}
