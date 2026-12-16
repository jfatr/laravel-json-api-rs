//! An action registered right below the resource (`actions_prefix("")`) takes its path only for
//! its own method, as the `actions_prefix` docs say: the router matches the method with the path,
//! so the read routes whose paths it spells still answer the other methods, and `HEAD` reaches
//! them as `GET` does. A `GET` action still takes its path from the read route.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::http::Method;
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Server};
use serde_json::Map;

fn meta(name: &str) -> JsonApiResponse {
    let mut meta = Map::new();
    meta.insert("action".to_owned(), name.into());
    JsonApiResponse::meta(meta)
}

#[tokio::test]
async fn an_action_without_prefix_takes_its_path_for_its_own_method_only() {
    let app = application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server
                .resource::<Post>()
                .actions_prefix("")
                .action(Method::POST, "1", |_: ActionRequest| async {
                    Ok(meta("type"))
                })
                .action_with_id(Method::POST, "author", |_: ActionRequest, _: Post| async {
                    Ok(meta("resource"))
                })
                .action_with_id(Method::GET, "comments", |_: ActionRequest, _: Post| async {
                    Ok(meta("comments"))
                });
            server.resource::<User>();
            server.resource::<Comment>();
        });
    });

    // The type action answers its own method on the path of the resource whose id it spells…
    app.post("/api/v1/posts/1")
        .await
        .assert_status(200)
        .assert_json_path("meta.action", "type");
    // …and that resource still answers `GET` and `HEAD`.
    app.get("/api/v1/posts/1")
        .header("accept", "application/vnd.api+json")
        .await
        .assert_status(200)
        .assert_json_path("data.id", "1");
    app.get("/api/v1/posts/2")
        .await
        .assert_status(200)
        .assert_json_path("data.id", "2");
    let head = app.request(Method::HEAD, "/api/v1/posts/1").await;
    assert_eq!(head.status(), 200, "{}", head.text());
    assert!(head.text().is_empty(), "{}", head.text());

    // The action with an id answers its method beside the relationship of the same name, whose
    // related resource route still answers `GET`.
    app.post("/api/v1/posts/1/author")
        .await
        .assert_status(200)
        .assert_json_path("meta.action", "resource");
    app.get("/api/v1/posts/1/author")
        .await
        .assert_status(200)
        .assert_json_path("data.type", "users");

    // A `GET` action still takes the path it spells from the route of the same method.
    app.get("/api/v1/posts/1/comments")
        .await
        .assert_status(200)
        .assert_json_path("meta.action", "comments");

    // A method neither registers is still a JSON:API `405`.
    let response = app
        .request(Method::PUT, "/api/v1/posts/1/author")
        .header("accept", "application/vnd.api+json")
        .await;
    assert_eq!(response.status(), 405, "{}", response.text());
    response.assert_json_path("errors.0.status", "405");
}
