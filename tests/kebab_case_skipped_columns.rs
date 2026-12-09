//! A model's `rename_all` rule is inferred from distinct keys: skipped columns whose names differ
//! only by underscores don't make another rule look like the model's.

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
    pub foo_bar: Option<String>,
    #[serde(skip)]
    pub _name: Option<String>,
    #[serde(skip)]
    pub name_: Option<String>,
}

impl Resource for Member {
    const TYPE: &'static str = "members";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["email"])
    }
}

laravel::db::migrations!(fn migrations = "tests/kebab_case_skipped_columns_migrations");

async fn seed() -> laravel::Result<()> {
    create!(Member {
        name: "Ann",
        email: "ann@example.com",
        foo_bar: Some("x".to_owned()),
        _name: Some("a".to_owned()),
        name_: Some("b".to_owned())
    })
    .await?;
    Ok(())
}

fn members_app() -> Application {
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
                    server.resource::<Member>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn skipped_columns_do_not_change_the_inferred_rule() {
    let app = members_app();
    let response = app.get("/api/v1/members/1").await;
    assert_eq!(response.status().as_u16(), 200, "{}", response.text());
}
