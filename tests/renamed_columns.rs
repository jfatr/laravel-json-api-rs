//! Attributes are the columns as the model serializes them: a struct-wide `rename_all` keeps
//! every column, and a field-level rename the crate can't map fails loudly instead of dropping
//! the column.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{RenameAll, Resource, Schema, Server};

#[model(table = "users")]
pub struct Person {
    pub id: i64,
    #[serde(rename = "headline")]
    pub name: String,
    pub email: String,
}

#[model(table = "posts")]
#[serde(rename_all = "camelCase")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .serde_rename_all(RenameAll::CamelCase)
            .hidden(["user_id"])
    }
}

impl Resource for Person {
    const TYPE: &'static str = "people";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["email"])
    }
}

async fn seed() -> laravel::Result<()> {
    create!(Person {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    create!(Article {
        user_id: 1,
        title: "Rust",
        body: None::<String>,
        view_count: 7,
        published: true
    })
    .await?;
    Ok(())
}

fn people_app() -> Application {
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
                    server.resource::<Person>();
                    server.resource::<Article>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_struct_wide_rename_keeps_every_column() {
    let app = people_app();
    app.get("/api/v1/articles/1?fields[articles]=viewCount,title")
        .await
        .assert_status(200)
        .assert_json_path("data.attributes.viewCount", 7)
        .assert_json_path("data.attributes.title", "Rust")
        .assert_json_missing_path("data.attributes.userId");
}

#[tokio::test]
async fn a_field_level_rename_fails_instead_of_dropping_the_column() {
    let app = people_app();
    app.get("/api/v1/people/1")
        .await
        .assert_status(500)
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("errors.0.status", "500");
}
