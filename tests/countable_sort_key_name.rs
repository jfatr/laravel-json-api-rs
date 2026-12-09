//! A countable sort reads its rows by position, so a model whose key column is named like the
//! sort's count column still reads its page.

#![allow(missing_docs)]

mod common;
use common::migrations;
use laravel::model::{HasMany, create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server, Sort, to_many};

#[model]
pub struct Tally {
    #[key]
    pub json_api_count_0: i64,
    #[has_many(foreign_key = "tally_id")]
    pub marks: HasMany<Mark>,
}

#[model]
pub struct Mark {
    pub id: i64,
    pub tally_id: i64,
}

impl Resource for Tally {
    const TYPE: &'static str = "tallies";

    fn schema() -> Schema<Self> {
        Schema::new()
            .relationship(to_many!("marks", Tally::marks).countable())
            .sort(Sort::countable("marks"))
    }
}

impl Resource for Mark {
    const TYPE: &'static str = "marks";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

async fn seed() -> laravel::Result<()> {
    for key in [10, 20] {
        create!(Tally {
            json_api_count_0: key
        })
        .await?;
    }
    for tally_id in [10, 10, 20] {
        create!(Mark { tally_id }).await?;
    }
    Ok(())
}

fn app() -> laravel::Application {
    let server = Server::new("/api/v1");
    laravel::Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                server.routes(route, |server| {
                    server.resource::<Tally>();
                    server.resource::<Mark>();
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_countable_sort_reads_a_key_named_like_its_count_column() {
    let app = app();
    app.get("/api/v1/tallies?sort=-marks")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "10")
        .assert_json_path("data.0.relationships.marks.meta.count", 2)
        .assert_json_path("data.1.id", "20")
        .assert_json_path("data.1.relationships.marks.meta.count", 1);
}
