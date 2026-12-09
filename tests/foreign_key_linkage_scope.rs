//! The linkage a `belongs_to` relationship reads from its declared foreign key, without loading
//! the relation, follows the related type's scope like a loaded one: `Post::scope` keeps the
//! posts of the user in `x-tenant`, and remark 3's post belongs to tenant 2.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::model::{BelongsTo, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, to_one};
use serde_json::{Value, json};

#[model(table = "comments")]
pub struct Remark {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
    #[belongs_to]
    pub post: BelongsTo<Post>,
}

impl Resource for Remark {
    const TYPE: &'static str = "remarks";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id", "user_id"])
            .relationship(to_one!("post", Remark::post, foreign_key = Remark::post_id))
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

/// The `post` linkage of remark 3 in `path`'s primary data for the user in `x-tenant`.
async fn post_of(app: &Application, path: &str, tenant: &str) -> Option<Value> {
    let document = app
        .get(path)
        .header("x-tenant", tenant)
        .await
        .assert_ok()
        .json();
    let data = &document["data"];
    let remark = match data.as_array() {
        Some(remarks) => remarks.iter().find(|remark| remark["id"] == "3")?,
        None => data,
    };
    remark["relationships"]["post"].get("data").cloned()
}

#[tokio::test]
async fn foreign_key_linkage_hides_what_the_scope_hides() {
    let app = app_with_remarks();
    assert_eq!(
        post_of(&app, "/api/v1/remarks/3", "1").await,
        Some(Value::Null)
    );
    assert_eq!(
        post_of(&app, "/api/v1/remarks", "1").await,
        Some(Value::Null)
    );
    assert_eq!(
        post_of(&app, "/api/v1/remarks/3", "2").await,
        Some(json!({ "type": "posts", "id": "3" }))
    );
    assert_eq!(
        post_of(&app, "/api/v1/remarks/3?include=post", "1").await,
        Some(Value::Null)
    );
}
