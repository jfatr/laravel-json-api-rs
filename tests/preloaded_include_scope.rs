//! An include path leaves a model without the to-one relation the related type's scope hides,
//! even when the application had already loaded it: `Remark::scope` preloads the post,
//! `Post::scope` keeps the posts of the user in `x-tenant`, and remark 3's post belongs to
//! tenant 2. The model keeps every other relation the application loaded, such as its user.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::db;
use laravel::http::Request;
use laravel::model::{BelongsTo, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, to_one};
use serde_json::Value;

#[model(table = "comments")]
pub struct Remark {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
    #[belongs_to]
    pub post: BelongsTo<Post>,
    #[belongs_to]
    pub user: BelongsTo<User>,
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id", "user_id"])
            .attribute("postTitle", |remark: &Remark| {
                remark
                    .post
                    .try_loaded()
                    .map_or(Value::Null, |post| post.title.clone().into())
            })
            .attribute("userName", |remark: &Remark| {
                remark
                    .user
                    .try_loaded()
                    .map_or(Value::Null, |user| user.name.clone().into())
            })
            .relationship(to_one!("post", Remark::post))
    }

    fn scope(_: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(query.with((Remark::post, Remark::user)))
    }
}

fn app_with_remarks() -> Application {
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
                    server.resource::<Remark>();
                    server.resource::<Post>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn an_include_drops_a_preloaded_relation_the_scope_hides() {
    let app = app_with_remarks();
    let document = app
        .get("/api/v1/remarks/3?include=post")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        document["data"]["relationships"]["post"]["data"],
        Value::Null
    );
    assert_eq!(document["data"]["attributes"]["postTitle"], Value::Null);
}

#[tokio::test]
async fn a_preloaded_relation_the_scope_hides_is_dropped_without_an_include() {
    let app = app_with_remarks();
    let document = app
        .get("/api/v1/remarks/3")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        document["data"]["relationships"]["post"].get("data"),
        Some(&Value::Null),
        "{document}"
    );
    assert_eq!(document["data"]["attributes"]["postTitle"], Value::Null);
}

#[tokio::test]
async fn dropping_a_hidden_relation_keeps_the_other_preloads() {
    let app = app_with_remarks();
    for path in ["/api/v1/remarks/3?include=post", "/api/v1/remarks/3"] {
        let document = app
            .get(path)
            .header("x-tenant", "1")
            .await
            .assert_ok()
            .json();
        assert_eq!(
            document["data"]["attributes"]["userName"], "Ann",
            "{path}: {document}"
        );
    }
}
