//! Relationship writes through a relation that refers to a column other than the key
//! (`#[has_many(local_key = ..)]` and `#[belongs_to(owner_key = ..)]`), or that a `filter`
//! narrows.

#![allow(missing_docs)]

mod common;

use laravel::model::{BelongsTo, HasMany, create, model};
use laravel::testing::prelude::*;
use laravel::{Application, db};
use laravel_json_api::{Resource, Schema, Server, to_many, to_one};

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[model]
pub struct Member {
    pub id: i64,
    pub code: Option<i64>,
    pub name: String,
    #[has_many(local_key = "code", foreign_key = "member_code")]
    pub badges: HasMany<Badge>,
    #[has_many(local_key = "code", foreign_key = "member_code", filter = Badge::name.ne("bronze"))]
    pub shiny: HasMany<Badge>,
}

#[model]
pub struct Badge {
    pub id: i64,
    pub member_code: Option<i64>,
    pub name: String,
    #[belongs_to(foreign_key = "member_code", owner_key = "code")]
    pub member: BelongsTo<Option<Member>>,
}

impl Resource for Member {
    const TYPE: &'static str = "members";

    fn schema() -> Schema<Self> {
        Schema::new()
            .relationship(to_many!(
                "badges",
                Member::badges,
                foreign_key = Badge::member_code,
                local_key = Member::code
            ))
            .relationship(to_many!(
                "shiny",
                Member::shiny,
                foreign_key = Badge::member_code,
                local_key = Member::code
            ))
    }
}

impl Resource for Badge {
    const TYPE: &'static str = "badges";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["member_code"]).relationship(to_one!(
            "member",
            Badge::member,
            foreign_key = Badge::member_code,
            owner_key = Member::code
        ))
    }
}

db::migrations!(fn migrations = "tests/relationship_keys_migrations");

fn app() -> Application {
    common::application_with(
        migrations(),
        seed,
        |route: &mut laravel::routing::Router| {
            Server::new("/api").routes(route, |server| {
                server.resource::<Member>().update_relationships();
                server.resource::<Badge>().update_relationships();
            });
        },
        |_: &mut laravel::config::Config, _: &laravel::config::Env| {},
    )
}

/// Members 1 (code 2), 2 (code 1) and 3 (no code), so ids and codes differ; badge 1 belongs to
/// member 1 (code 2), badge 2 to nobody, badge 3 to member 2 (code 1).
async fn seed() -> laravel::Result<()> {
    for (code, name) in [(Some(2_i64), "Ann"), (Some(1), "Bob"), (None, "Cid")] {
        create!(Member { code, name }).await?;
    }
    for (member_code, name) in [(Some(2_i64), "gold"), (None, "silver"), (Some(1), "bronze")] {
        create!(Badge { member_code, name }).await?;
    }
    Ok(())
}

fn badges(ids: &[&str]) -> serde_json::Value {
    json!({ "data": ids.iter().map(|id| json!({ "type": "badges", "id": id })).collect::<Vec<_>>() })
}

#[tokio::test]
async fn has_many_writes_use_the_local_key() {
    let app = app();
    // Member 1 gets badge 2: its column holds member 1's code, 2, not its id.
    app.post("/api/members/1/relationships/badges")
        .json(badges(&["2"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("badges", json!({ "id": 2, "member_code": 2 }))
        .await;
    app.get("/api/members/1/relationships/badges")
        .await
        .assert_status(200)
        .assert_json_path("data", badges(&["1", "2"])["data"].clone());

    // Member 2 holds exactly badge 1 afterwards; badge 3 leaves it.
    app.patch("/api/members/2/relationships/badges")
        .json(badges(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("badges", json!({ "id": 1, "member_code": 1 }))
        .await;
    app.assert_database_has("badges", json!({ "id": 3, "member_code": null }))
        .await;

    // Detaching clears only rows of the relation.
    app.delete("/api/members/1/relationships/badges")
        .json(badges(&["1", "2"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("badges", json!({ "id": 1, "member_code": 1 }))
        .await;
    app.assert_database_has("badges", json!({ "id": 2, "member_code": null }))
        .await;
}

#[tokio::test]
async fn has_many_writes_refuse_a_parent_without_a_local_key() {
    let app = app();
    app.post("/api/members/3/relationships/badges")
        .json(badges(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.patch("/api/members/3/relationships/badges")
        .json(badges(&["1"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.assert_database_has("badges", json!({ "id": 1, "member_code": 2 }))
        .await;
}

#[tokio::test]
async fn belongs_to_writes_use_the_owner_key() {
    let app = app();
    // Badge 2 gets member 2, whose code is 1.
    app.patch("/api/badges/2/relationships/member")
        .json(json!({ "data": { "type": "members", "id": "2" } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("badges", json!({ "id": 2, "member_code": 1 }))
        .await;
    app.get("/api/badges/2/relationships/member")
        .await
        .assert_status(200)
        .assert_json_path("data", json!({ "type": "members", "id": "2" }));

    // The column doesn't hold the related id, so an unloaded relation has no linkage.
    app.get("/api/badges/2")
        .await
        .assert_status(200)
        .assert_json_path(
            "data.relationships.member",
            json!({ "links": {
                "self": "http://localhost/api/badges/2/relationships/member",
                "related": "http://localhost/api/badges/2/member"
            } }),
        );
}

#[tokio::test]
async fn writes_are_checked_against_what_the_relation_holds() {
    let app = app();
    // The relation leaves bronze badges out, so attaching badge 3 can't put it in: refused, and
    // the foreign key it wrote is rolled back.
    app.post("/api/members/1/relationships/shiny")
        .json(badges(&["2", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403)
        .assert_json_path("errors.0.status", "403");
    app.assert_database_has("badges", json!({ "id": 2, "member_code": null }))
        .await;
    app.assert_database_has("badges", json!({ "id": 3, "member_code": 1 }))
        .await;

    // A replace is held to the same rule: refused, and nothing it wrote is kept.
    app.patch("/api/members/1/relationships/shiny")
        .json(badges(&["2", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.assert_database_has("badges", json!({ "id": 1, "member_code": 2 }))
        .await;
    app.assert_database_has("badges", json!({ "id": 2, "member_code": null }))
        .await;
}

#[tokio::test]
async fn a_replace_keeps_rows_the_relation_cannot_hold_with_their_owner() {
    let app = app();
    // Badge 3 is bronze, which `shiny` leaves out, and belongs to member 2 (code 1). Replacing
    // member 1's shiny badges with it can't put it in the relationship, so it must stay member
    // 2's.
    app.patch("/api/members/1/relationships/shiny")
        .json(badges(&["2", "3"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
    app.assert_database_has("badges", json!({ "id": 3, "member_code": 1 }))
        .await;
}

#[tokio::test]
async fn a_replace_is_checked_against_the_stored_local_key() {
    // MySQL can't run this trigger: one can't update its own table, and `CREATE TRIGGER` commits
    // the test's transaction, after which the application's transactions fail.
    if common::connection() == "mysql" {
        return;
    }
    // Giving badge 2 to member 1 (code 2) renumbers member 1 to code 4, and its badges with it.
    let app = common::application_with(
        migrations(),
        || async {
            seed().await?;
            let connection = db::default_connection()?;
            let statements: &[&'static str] = if connection.driver() == db::Driver::Postgres {
                &[
                    "CREATE FUNCTION renumber() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN UPDATE members SET code = 4 WHERE code = 2; UPDATE badges SET member_code = 4 WHERE member_code = 2; RETURN NULL; END'",
                    "CREATE TRIGGER renumber AFTER UPDATE OF member_code ON badges FOR EACH ROW WHEN (NEW.id = 2 AND NEW.member_code = 2) EXECUTE FUNCTION renumber()",
                ]
            } else {
                &[
                    "CREATE TRIGGER renumber AFTER UPDATE OF member_code ON badges WHEN NEW.id = 2 AND NEW.member_code = 2 BEGIN UPDATE members SET code = 4 WHERE code = 2; UPDATE badges SET member_code = 4 WHERE member_code = 2; END",
                ]
            };
            for &statement in statements {
                connection.query(statement).statement().await?;
            }
            Ok(())
        },
        |route: &mut laravel::routing::Router| {
            Server::new("/api").routes(route, |server| {
                server.resource::<Member>().update_relationships();
            });
        },
        |_: &mut laravel::config::Config, _: &laravel::config::Env| {},
    );
    // The stored relationship holds exactly badge 2, under the new code.
    app.patch("/api/members/1/relationships/badges")
        .json(badges(&["2"]))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(204);
    app.assert_database_has("badges", json!({ "id": 2, "member_code": 4 }))
        .await;
}
