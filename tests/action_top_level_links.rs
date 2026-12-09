//! `Server::links(false)` also removes the top-level `links` a custom action adds.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::http::Method;
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Server};
use serde_json::{Map, Value};

fn app_without_links() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").links(false).routes(route, |server| {
                    server.resource::<Post>().action(
                        Method::GET,
                        "featured",
                        |request: ActionRequest| async move {
                            let posts = Post::query().get().await?;
                            let mut links = Map::new();
                            links.insert(
                                "about".to_owned(),
                                Value::from("https://example.com/featured"),
                            );
                            Ok(JsonApiResponse::collection(&request, posts)
                                .await?
                                .with_links(links))
                        },
                    );
                    server.resource::<User>();
                    server.resource::<Comment>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn links_off_removes_the_top_level_links_of_an_action() {
    app_without_links()
        .get("/api/v1/posts/-actions/featured")
        .await
        .assert_ok()
        .assert_json_missing_path("links");
}
