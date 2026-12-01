//! A model without `rename_all` whose skipped `_label` field would map to `label` under
//! `camelCase` is still served: its rule keeps the field names, so only `label` names that key.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{RenameAll, Resource, Schema, Server};

#[model(table = "users")]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub label: Option<String>,
    #[serde(skip)]
    pub _label: Option<String>,
}

impl Resource for Account {
    const TYPE: &'static str = "accounts";

    fn schema() -> Schema<Self> {
        Schema::new().serde_rename_all(RenameAll::None)
    }
}

async fn seed() -> laravel::Result<()> {
    laravel::db::default_connection()?
        .schema()
        .alter("users", |table| {
            table.string("label").nullable();
            table.string("_label").nullable();
        })
        .await?;
    create!(Account {
        name: "Ann",
        email: "ann@example.com",
        label: Some("visible".to_owned())
    })
    .await?;
    Ok(())
}

fn accounts_app() -> Application {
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
                    server.resource::<Account>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_skipped_underscore_field_does_not_block_a_model_without_rename_all() {
    let app = accounts_app();
    let response = app.get("/api/v1/accounts/1").await;
    let body = response.text();
    assert_eq!(response.status(), 200, "{body}");
    let document: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(document["data"]["attributes"]["label"], "visible", "{body}");
}
