//! Two relationships over the same to-one relation, `post` and its alias `article`, each read
//! `null` when the related type's scope hides the post the application preloaded, whichever the
//! request asks for: `Remark::scope` preloads the post, `Post::scope` keeps the posts of the
//! user in `x-tenant`, and remark 3's post belongs to tenant 2.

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
            .relationship(to_one!("post", Remark::post))
            .relationship(to_one!("article", Remark::post))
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
async fn an_alias_reads_null_when_the_scope_hides_the_shared_relation() {
    let app = app_with_remarks();
    let document = app
        .get("/api/v1/remarks/3?fields[remarks]=article")
        .header("x-tenant", "1")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        document["data"]["relationships"]["article"].get("data"),
        Some(&Value::Null),
        "{document}"
    );
}

/// Remark 3's relationships `post` and `article` as `query` asks for them, for tenant `tenant`.
async fn relationships(app: &Application, query: &str, tenant: &str) -> Value {
    let document = app
        .get(format!("/api/v1/remarks/3?{query}"))
        .header("x-tenant", tenant)
        .await
        .assert_ok()
        .json();
    document["data"]["relationships"].clone()
}

#[tokio::test]
async fn both_aliases_read_the_same_linkage_whatever_the_request_names() {
    let app = app_with_remarks();
    for query in [
        "fields[remarks]=post,article",
        "include=post&fields[remarks]=post,article",
        "include=article&fields[remarks]=post,article",
    ] {
        let hidden = relationships(&app, query, "1").await;
        let shown = relationships(&app, query, "2").await;
        for name in ["post", "article"] {
            assert_eq!(
                hidden[name].get("data"),
                Some(&Value::Null),
                "{query}: {hidden}"
            );
            assert_eq!(shown[name]["data"]["type"], "posts", "{query}: {shown}");
        }
    }
}
