//! Two skipped columns that the model's `rename_all` rule maps to one key don't stop the
//! resource from being read: that key never appears in the serialized object.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server};

#[model(table = "users")]
#[serde(rename_all = "PascalCase")]
pub struct Member {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub _private: Option<String>,
    #[serde(skip)]
    pub private_: Option<String>,
}

impl Resource for Member {
    const TYPE: &'static str = "members";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["email"])
    }
}

async fn seed() -> laravel::Result<()> {
    laravel::db::default_connection()?
        .schema()
        .alter("users", |table| {
            table.string("_private").nullable();
            table.string("private_").nullable();
        })
        .await?;
    create!(Member {
        name: "Ann",
        email: "ann@example.com"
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
async fn skipped_columns_sharing_an_absent_key_do_not_fail_the_read() {
    let app = members_app();
    let response = app.get("/api/v1/members/1").await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
}
