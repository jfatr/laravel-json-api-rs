//! Two fields that the model's rename rule maps to one key can't be told apart: serving the
//! model fails loudly instead of giving one field's value to the other.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server};

#[model(table = "users")]
#[serde(rename_all = "PascalCase")]
pub struct Account {
    pub id: i64,
    #[serde(skip)]
    pub name: String,
    pub email: String,
    pub _name: Option<String>,
}

impl Resource for Account {
    const TYPE: &'static str = "accounts";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["_name"])
    }
}

async fn seed() -> laravel::Result<()> {
    laravel::db::default_connection()?
        .schema()
        .alter("users", |table| {
            table.string("_name").nullable();
        })
        .await?;
    create!(Account {
        name: "Ann",
        email: "ann@example.com",
        _name: Some("secret".to_owned())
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
async fn fields_serialized_under_one_key_fail_instead_of_leaking() {
    let app = accounts_app();
    let response = app.get("/api/v1/accounts/1").await;
    assert_eq!(response.status().as_u16(), 500, "{}", response.text());
    assert!(!response.text().contains("secret"), "{}", response.text());
}
