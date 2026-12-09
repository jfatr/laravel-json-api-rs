//! The linkage of a relationship the application loads itself, here through its own scope,
//! follows the related type's scope like an include does: `Post::scope` keeps the posts of the
//! user in `x-tenant`, and note 3's post belongs to tenant 2.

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
pub struct Note {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
    #[belongs_to]
    pub post: BelongsTo<Post>,
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id", "user_id"])
            .relationship(to_one!("post", Note::post))
    }

    fn scope(_: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(query.with(Note::post))
    }
}

fn app_with_notes() -> Application {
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
                    server.resource::<Note>();
                    server.resource::<Post>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_preloaded_relationship_hides_scoped_out_linkage() {
    let app = app_with_notes();
    let document = app
        .get("/api/v1/notes/3")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        document["data"]["relationships"]["post"]["data"],
        Value::Null
    );
}
