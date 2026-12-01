//! A struct-wide `rename_all = "kebab-case"` keeps a column whose name starts with an underscore.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server};

#[model(table = "users")]
#[serde(rename_all = "kebab-case")]
pub struct Member {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub _external_id: Option<String>,
}

impl Resource for Member {
    const TYPE: &'static str = "members";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["email"])
    }
}

async fn seed() -> laravel::Result<()> {
    laravel::db::default_connection()?
        .query("ALTER TABLE users ADD COLUMN _external_id TEXT")
        .unprepared()
        .await?;
    create!(Member {
        name: "Ann",
        email: "ann@example.com",
        _external_id: Some("A-1".to_owned())
    })
    .await?;
    Ok(())
}

fn members_app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_migrations(common::migrations())
        .refresh_database()
        .seed(seed)
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Member>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_kebab_case_column_with_a_leading_underscore_is_served() {
    let app = members_app();
    let response = app.get("/api/v1/members/1").await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
}
