//! Write callbacks that write on another connection than the one the model declares take part in
//! the request's transaction when the routes say where they write: `stores_on` names the
//! connection a create stores the resource on, and `writes_on` further connections a callback
//! writes on. A related type's scope that refuses the include (`Remark::scope` answers `403` to
//! `x-deny`) then rolls back every write of the request. `Article::scope` reads `secondary` for
//! `x-db: secondary`, so the articles created there are the ones its routes read.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{HasMany, UpdateBuilder, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, ResourceRoutes, Schema, Server, to_many};
use serde_json::Value;

#[model(table = "posts")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[has_many(foreign_key = "post_id")]
    pub remarks: HasMany<Remark>,
}

#[model(table = "comments")]
pub struct Remark {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_many!("remarks", Article::remarks))
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-db") {
            Some("secondary") => query.connection("secondary"),
            _ => query,
        })
    }
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["post_id", "user_id"])
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        if request.header("x-deny").is_some() {
            return Err(laravel::abort(403));
        }
        Ok(query)
    }
}

#[laravel::input]
#[validate(anyone)]
#[derive(Debug)]
pub struct StoreArticle {
    #[validate(required)]
    pub title: String,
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

/// Creates the article on `secondary`.
async fn create_on_secondary(input: StoreArticle) -> laravel::Result<Article> {
    let id = db::table("posts")
        .connection("secondary")
        .insert_get_id(
            db::values! { user_id: 1, title: input.title, view_count: 0, published: true },
            "id",
        )
        .await?;
    Ok(Article::query()
        .connection("secondary")
        .find(id)
        .await?
        .expect("the article was just created"))
}

/// Renames the article and records the change on `secondary`.
async fn update_and_record(mut article: Article, input: StoreArticle) -> laravel::Result<Article> {
    UpdateBuilder::new(&mut article)
        .set(Article::title, input.title.clone())
        .await?;
    db::table("posts")
        .connection("secondary")
        .insert(db::values! { user_id: 1, title: input.title, view_count: 0, published: true })
        .await?;
    Ok(article)
}

/// An application with a `secondary` connection holding empty `posts` and `comments` tables,
/// whose article routes `routes` registers.
fn app(routes: fn(ResourceRoutes<'_, Article>)) -> Application {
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
                .await?;
            db::connection("secondary")?
                .schema()
                .create("comments", |table| {
                    table.id();
                    table.big_integer("post_id");
                    table.big_integer("user_id");
                    table.string("body");
                })
                .await?;
            Ok(())
        }))
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                Server::new("/api/v1").routes(route, move |server| {
                    routes(server.resource::<Article>());
                    server.resource::<Remark>();
                });
            });
        })
        .create()
}

async fn post(app: &Application, document: Value, deny: bool) -> laravel::testing::TestResponse {
    let request = app
        .post("/api/v1/articles?include=remarks")
        .json(document)
        .header("content-type", "application/vnd.api+json")
        .header("x-db", "secondary");
    if deny {
        request.header("x-deny", "1").await
    } else {
        request.await
    }
}

#[tokio::test]
async fn a_failing_include_rolls_back_a_custom_create_on_the_declared_connection() {
    let app = app(|routes| {
        routes
            .stores_on("secondary")
            .store_with(create_on_secondary);
    });
    let document = json!({ "data": { "type": "articles", "attributes": { "title": "Zig" } } });
    let response = post(&app, document, true).await;
    assert_eq!(response.status(), 403, "{}", response.text());
    app.assert_database_empty("posts")
        .connection("secondary")
        .await;
}

#[tokio::test]
async fn a_create_looks_up_related_ids_where_its_relations_will_query() {
    let app = app(|routes| {
        routes
            .stores_on("secondary")
            .store_with(create_on_secondary);
    });
    // Remark 1 exists on the default connection alone.
    let document = json!({ "data": {
        "type": "articles",
        "attributes": { "title": "Zig" },
        "relationships": { "remarks": { "data": [{ "type": "remarks", "id": "1" }] } },
    } });
    let response = post(&app, document, false).await;
    assert_eq!(response.status(), 404, "{}", response.text());
    assert_eq!(
        response.json()["errors"][0]["source"]["pointer"],
        "/data/relationships/remarks/data/0"
    );
    app.assert_database_empty("posts")
        .connection("secondary")
        .await;
}

#[tokio::test]
async fn store_creates_the_resource_on_the_declared_connection() {
    let app = app(|routes| {
        routes.stores_on("secondary").store::<FillArticle>();
    });
    let document = json!({ "data": { "type": "articles", "attributes": {
        "title": "Zig", "user_id": 1, "view_count": 0, "published": true,
    } } });
    let response = post(&app, document.clone(), true).await;
    assert_eq!(response.status(), 403, "{}", response.text());
    app.assert_database_empty("posts")
        .connection("secondary")
        .await;
    app.assert_database_count("posts", 3).await;

    let response = post(&app, document, false).await;
    assert_eq!(response.status(), 201, "{}", response.text());
    app.assert_database_has("posts", json!({ "title": "Zig" }))
        .connection("secondary")
        .await;
    app.assert_database_missing("posts", json!({ "title": "Zig" }))
        .await;
}

#[tokio::test]
async fn a_failing_include_rolls_back_an_update_on_a_declared_connection() {
    let app = app(|routes| {
        routes
            .writes_on(["secondary"])
            .update_with(update_and_record);
    });
    let response = app
        .patch("/api/v1/articles/1?include=remarks")
        .json(
            json!({ "data": { "type": "articles", "id": "1", "attributes": { "title": "Zig" } } }),
        )
        .header("content-type", "application/vnd.api+json")
        .header("x-deny", "1")
        .await;
    assert_eq!(response.status(), 403, "{}", response.text());
    app.assert_database_empty("posts")
        .connection("secondary")
        .await;
    app.assert_database_has("posts", json!({ "id": 1, "title": "Rust" }))
        .await;
}
