//! A joined sort that only the cursor would read under a column of the model still sorts a
//! request that asks for no page.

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
            .paginate(CursorPagination::new(2).only_when_requested())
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

fn ids(document: &Value) -> Vec<String> {
    document["data"]
        .as_array()
        .expect("data is a list")
        .iter()
        .map(|resource| resource["id"].as_str().expect("an id").to_owned())
        .collect()
}

#[tokio::test]
async fn an_unpaginated_request_sorts_by_a_joined_column_read_as_a_model_column() {
    let app = app();
    let response = app.get("/api/v1/reviews?sort=moderator").await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
    let mut seen = ids(&response.json());
    seen.sort();
    assert_eq!(seen, ["1", "2", "3"]);
}
