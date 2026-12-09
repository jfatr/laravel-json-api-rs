//! A resource created on the connection `stores_on` names answers `201` with a `Location` that
//! leads to it: `posts` on `secondary` starts empty, so the new article takes id 1 there, which
//! on the default connection is the seeded article `Rust`. `Article::scope` reads `secondary`
//! for `x-db: secondary`; without it the type's routes read the default connection, so the
//! create fails before writing instead of answering a `Location` that names another article.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::model;
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server};

#[model(table = "posts")]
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
        Schema::new().hidden(["user_id"])
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-db") {
            Some("secondary") => query.connection("secondary"),
            _ => query,
        })
    }
}

#[laravel::input(fills = Article)]
#[derive(Debug)]
#[validate(anyone)]
pub struct FillArticle {
    #[validate(required)]
    pub title: String,
    #[validate(required)]
    pub user_id: i64,
    #[validate(required)]
    pub view_count: i64,
    #[validate(required)]
    pub published: bool,
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.add_connection("secondary", connection);
        })
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(|| async {
            seed().await?;
            db::connection("secondary")?
                .schema()
                .create("posts", |table| {
                    table.id();
                    table.big_integer("user_id");
                    table.string("title");
                    table.text("body").nullable();
                    table.big_integer("view_count");
                    table.boolean("published");
                })
                .await
        }))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server
                        .resource::<Article>()
                        .stores_on("secondary")
                        .store::<FillArticle>();
                });
            });
        })
        .create()
}

fn zig() -> serde_json::Value {
    json!({ "data": { "type": "articles", "attributes": {
        "title": "Zig", "user_id": 1, "view_count": 0, "published": true,
    } } })
}

#[tokio::test]
async fn the_location_of_a_resource_created_on_another_connection_leads_to_it() {
    let app = app();
    let response = app
        .post("/api/v1/articles")
        .json(zig())
        .header("content-type", "application/vnd.api+json")
        .header("x-db", "secondary")
        .await;
    assert_eq!(response.status(), 201, "{}", response.text());
    let location = response
        .header("location")
        .expect("a 201 has a Location")
        .to_owned();
    let path = location.trim_start_matches("http://localhost");
    let shown = app.get(path).header("x-db", "secondary").await;
    assert_eq!(
        shown.json()["data"]["attributes"]["title"],
        "Zig",
        "{location}: {}",
        shown.text()
    );
}

#[tokio::test]
async fn a_create_on_a_connection_the_routes_do_not_read_fails_before_writing() {
    let app = app();
    let response = app
        .post("/api/v1/articles")
        .json(zig())
        .header("content-type", "application/vnd.api+json")
        .await;
    assert_eq!(response.status(), 500, "{}", response.text());
    app.assert_database_empty("posts")
        .connection("secondary")
        .await;
    app.assert_database_missing("posts", json!({ "title": "Zig" }))
        .await;
}
