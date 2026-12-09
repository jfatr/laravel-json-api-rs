//! A server mounted inside a prefixed route group links to its resources under that prefix.

mod common;
use common::*;
use laravel::Application;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_json_api::Server;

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
                route.prefix("/tenant").group(|route| {
                    Server::new("/api/v1").routes(route, |server| {
                        server.resource::<Post>().store::<StorePost>();
                        server.resource::<User>();
                        server.resource::<Comment>();
                    });
                });
            });
        })
        .create()
}

async fn seed() -> laravel::Result<()> {
    create!(User {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    create!(Post {
        user_id: 1,
        title: "Rust",
        body: None::<String>,
        view_count: 1,
        published: true
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn links_keep_the_prefix_of_an_outer_route_group() {
    let app = tenant_app();
    app.get("/tenant/api/v1/posts/1")
        .await
        .assert_status(200)
        .assert_json_path("data.links.self", "http://localhost/tenant/api/v1/posts/1");
}

#[tokio::test]
async fn the_location_of_a_created_resource_keeps_the_prefix() {
    let app = tenant_app();
    app.post("/tenant/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true },
                "relationships": { "author": { "data": { "type": "users", "id": "1" } } }
            }
        }))
        .header("content-type", "application/vnd.api+json")
        .await
        .assert_status(201)
        .assert_header("location", "http://localhost/tenant/api/v1/posts/2");
}
