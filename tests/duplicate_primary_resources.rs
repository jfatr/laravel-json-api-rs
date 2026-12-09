//! A collection that receives the same model twice encodes it once, and includes only the
//! resources its relationship data links to.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::http::Method;
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, Server};

fn app_with_copies() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Post>().action(
                        Method::GET,
                        "copies",
                        |request: ActionRequest| async move {
                            let first = Post::query().filter(Post::id.eq(1)).first().await?;
                            let mut second = Post::query().filter(Post::id.eq(1)).first().await?;
                            if let Some(second) = second.as_mut() {
                                second.user_id = 2;
                            }
                            let posts = first.into_iter().chain(second).collect::<Vec<_>>();
                            JsonApiResponse::collection(&request, posts).await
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
async fn a_dropped_copy_adds_no_included_resource() {
    app_with_copies()
        .get("/api/v1/posts/-actions/copies?include=author")
        .await
        .assert_ok()
        .assert_json_count_at("data", 1)
        .assert_json_path("data.0.relationships.author.data.id", "1")
        .assert_json_count_at("included", 1);
}
