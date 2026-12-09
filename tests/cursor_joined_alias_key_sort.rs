//! A sort by a joined table's column that the framework reads under the name of a column of the
//! model (here its key) can't page by cursor: the alias shadows the model's column, so the sort
//! is a `400` on `sort` instead of pages that skip resources.

mod common;
use laravel::Application;
use laravel::db::{Builder, col};
use laravel::http::Request;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{CursorPagination, Resource, Schema, Server, Sort};
use serde_json::Value;

/// A review keyed by its reviewer; `view_count` holds the moderator's user id.
#[model(table = "posts")]
pub struct Review {
    /// The row's id.
    pub id: i64,
    /// The reviewer's user id, the resource key.
    #[key]
    pub user_id: i64,
    /// The title.
    pub title: String,
    /// The body, if any.
    pub body: Option<String>,
    /// The moderator's user id.
    pub view_count: i64,
    /// Whether it's published.
    pub published: bool,
}

impl Resource for Review {
    const TYPE: &'static str = "reviews";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["id", "body", "view_count"])
            .sort(Sort::column("moderator", "user.id"))
            .paginate(CursorPagination::new(2))
    }

    fn scope(_request: &Request, query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        Ok(query.join("users as user", col("user.id").eq(col("posts.view_count"))))
    }
}

async fn seed() -> laravel::Result<()> {
    for (name, email) in [
        ("Ann", "ann@example.com"),
        ("Bob", "bob@example.com"),
        ("Cy", "cy@example.com"),
    ] {
        create!(common::User { name, email }).await?;
    }
    for (user_id, title) in [(1, "A"), (2, "B"), (3, "C")] {
        create!(common::Post {
            user_id,
            title,
            body: None::<String>,
            view_count: 1,
            published: true
        })
        .await?;
    }
    Ok(())
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(common::migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Review>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_joined_sort_read_under_a_column_of_the_model_is_rejected() {
    let app = app();
    let response = app
        .get("/api/v1/reviews?sort=moderator&page[limit]=2")
        .await;
    assert_eq!(response.status().as_u16(), 400, "{}", response.text());
    let document: Value = response.json();
    assert_eq!(document["errors"][0]["source"]["parameter"], "sort");
}
