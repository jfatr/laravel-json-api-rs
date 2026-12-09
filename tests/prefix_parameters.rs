//! A server mounted under a route group whose prefix captures a parameter still serves the
//! routes that take a resource id.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::http::Method;
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Server};

fn tenant_app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.prefix("/tenants/{tenant}").group(|route| {
                    Server::new("/api/v1").routes(route, |server| {
                        server
                            .resource::<Post>()
                            .update::<UpdatePost>()
                            .destroy()
                            .update_relationships()
                            .action_with_id(
                                Method::GET,
                                "preview",
                                |request: ActionRequest, post: Post| async move {
                                    JsonApiResponse::resource(&request, post).await
                                },
                            );
                        server.resource::<User>();
                        server.resource::<Comment>();
                    });
                });
            });
        })
        .create()
}

#[tokio::test]
async fn an_action_with_an_id_finds_the_model_under_a_prefix_with_parameters() {
    tenant_app()
        .get("/tenants/acme/api/v1/posts/1/-actions/preview")
        .await
        .assert_status(200)
        .assert_json_path("data.id", "1");
}

#[tokio::test]
async fn the_routes_with_an_id_read_it_by_name_under_a_prefix_with_parameters() {
    let app = tenant_app();
    app.get("/tenants/acme/api/v1/posts/1")
        .await
        .assert_status(200)
        .assert_json_path("data.id", "1");
    app.get("/tenants/acme/api/v1/posts/1/author")
        .await
        .assert_status(200)
        .assert_json_path("data.id", "1");
    app.get("/tenants/acme/api/v1/posts/1/relationships/author")
        .await
        .assert_status(200)
        .assert_json_path("data.type", "users");
    app.patch("/tenants/acme/api/v1/posts/1")
        .json(
            json!({ "data": { "type": "posts", "id": "1", "attributes": { "title": "Rust 2" } } }),
        )
        .header("content-type", "application/vnd.api+json")
        .await
        .assert_status(200)
        .assert_json_path("data.attributes.title", "Rust 2");
    app.delete("/tenants/acme/api/v1/posts/2")
        .header("x-role", "admin")
        .await
        .assert_status(204);
}

#[tokio::test]
async fn relationship_writes_read_their_parameters_by_name_under_a_prefix_with_parameters() {
    // `author` declares no foreign key, so the write is refused with a JSON:API `403`; before the
    // route read its parameters by name, the prefix's `{tenant}` made it a `500`.
    tenant_app()
        .patch("/tenants/acme/api/v1/posts/1/relationships/author")
        .json(json!({ "data": { "type": "users", "id": "2" } }))
        .header("content-type", "application/vnd.api+json")
        .await
        .assert_status(403)
        .assert_json_path("errors.0.status", "403");
}
