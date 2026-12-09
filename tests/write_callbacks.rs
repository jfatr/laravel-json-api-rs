//! Errors returned by the callbacks of `store_with` and `update_with`.

mod common;
use common::*;
use laravel::Application;
use laravel::testing::prelude::*;
use laravel::validation::InvalidInput;
use laravel_json_api::Server;

fn app_with_failing_callbacks() -> Application {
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
                    server.resource::<Post>().store_with(|_: StorePost| async {
                        Err::<Post, _>(
                            InvalidInput::new()
                                .with("view_count", "The view count is taken.")
                                .into(),
                        )
                    });
                    server.resource::<User>();
                });
            });
        })
        .create()
}

async fn seed() -> laravel::Result<()> {
    laravel::model::create!(User {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn callback_field_errors_point_at_the_document_members() {
    let app = app_with_failing_callbacks();
    app.post("/api/v1/posts")
        .json(json!({
            "data": {
                "type": "posts",
                "attributes": { "title": "Zig", "viewCount": 5, "published": true },
                "relationships": { "author": { "data": { "type": "users", "id": "1" } } }
            }
        }))
        .header("content-type", "application/vnd.api+json")
        .await
        .assert_status(422)
        .assert_json_path("errors.0.source.pointer", "/data/attributes/viewCount");
}
