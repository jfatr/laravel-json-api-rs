//! A hidden column whose `rename_all` key is the field name of a skipped column stays hidden:
//! its value never comes out under the skipped column's name.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{RenameAll, Resource, Schema, Server};

#[model(table = "users")]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub _secret: Option<String>,
    #[serde(skip)]
    pub secret: Option<String>,
}

impl Resource for Account {
    const TYPE: &'static str = "accounts";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["_secret"])
    }
}

/// The same model with its rule declared: camelCase gives `_secret` and `secret` one key.
#[model(table = "users")]
#[serde(rename_all = "camelCase")]
pub struct DeclaredAccount {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub _secret: Option<String>,
    #[serde(skip)]
    pub secret: Option<String>,
}

impl Resource for DeclaredAccount {
    const TYPE: &'static str = "declared-accounts";

    fn schema() -> Schema<Self> {
        Schema::new()
            .serde_rename_all(RenameAll::CamelCase)
            .hidden(["_secret"])
    }
}

async fn seed() -> laravel::Result<()> {
    laravel::db::default_connection()?
        .schema()
        .alter("users", |table| {
            table.string("_secret").nullable();
            table.string("secret").nullable();
        })
        .await?;
    create!(Account {
        name: "Ann",
        email: "ann@example.com",
        _secret: Some("top-secret".to_owned())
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
                    server.resource::<DeclaredAccount>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_hidden_column_is_not_exposed_under_a_skipped_columns_name() {
    let app = accounts_app();
    let response = app.get("/api/v1/accounts/1").await;
    let body = response.text();
    assert!(!body.contains("top-secret"), "{body}");
}

#[tokio::test]
async fn with_the_rule_declared_the_collision_still_fails_without_leaking() {
    let app = accounts_app();
    let response = app.get("/api/v1/declared-accounts/1").await;
    let body = response.text();
    assert_eq!(response.status().as_u16(), 500, "{body}");
    assert!(!body.contains("top-secret"), "{body}");
}
