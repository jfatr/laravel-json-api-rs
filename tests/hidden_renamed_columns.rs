//! A hidden column never reaches the response, even when its serialized key looks like the
//! name of another column.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server};

#[model(table = "users")]
pub struct Contact {
    pub id: i64,
    #[serde(skip)]
    pub name: String,
    #[serde(rename = "Name")]
    pub email: String,
}

impl Resource for Contact {
    const TYPE: &'static str = "contacts";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["email"])
    }
}

async fn seed() -> laravel::Result<()> {
    create!(Contact {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    Ok(())
}

fn contacts_app() -> Application {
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
                    server.resource::<Contact>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_hidden_column_is_not_served_under_another_name() {
    let app = contacts_app();
    let response = app.get("/api/v1/contacts/1").await;
    assert!(
        !response.text().contains("ann@example.com"),
        "the hidden email was served: {}",
        response.text()
    );
}
