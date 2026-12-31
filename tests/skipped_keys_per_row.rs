//! A `skip_serializing_if` column makes the serialized keys vary from row to row: each row is
//! encoded from its own keys, whatever the rows encoded before it had.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Resource, Schema, Server};
use serde_json::{Map, Value};

#[model]
pub struct Sheet {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub third_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fourth_note: Option<String>,
}

impl Resource for Sheet {
    const TYPE: &'static str = "sheets";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["third_note"])
    }
}

/// With `foo-bar` serialized only `kebab-case` fits, and `name` is the column `name`. Without it
/// every rule fits, and under `camelCase` the key `name` could be `_name` too.
#[model]
#[serde(rename_all = "kebab-case")]
pub struct Card {
    pub id: i64,
    pub name: String,
    #[serde(skip)]
    pub _name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foo_bar: Option<String>,
}

impl Resource for Card {
    const TYPE: &'static str = "cards";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

laravel::db::migrations!(fn migrations = "tests/skipped_keys_per_row_migrations");

/// The note of the sheet number `sheet` in the column number `column`: the sheets hold every
/// combination of notes.
fn note(sheet: usize, column: usize) -> Option<String> {
    (sheet & (1 << column) != 0).then(|| format!("{sheet}.{column}"))
}

async fn seed() -> laravel::Result<()> {
    for sheet in 0..16 {
        create!(Sheet {
            first_note: note(sheet, 0),
            second_note: note(sheet, 1),
            third_note: note(sheet, 2),
            fourth_note: note(sheet, 3)
        })
        .await?;
    }
    for foo_bar in [Some("x".to_owned()), None] {
        create!(Card {
            name: "Ace",
            _name: Some("secret".to_owned()),
            foo_bar
        })
        .await?;
    }
    Ok(())
}

fn app() -> Application {
    common::application(migrations(), seed, |route| {
        Server::new("/api/v1").routes(route, |server| {
            server.resource::<Sheet>();
            server.resource::<Card>();
        });
    })
}

#[tokio::test]
async fn each_row_has_the_attributes_it_serializes() {
    let app = app();
    // Twice, so the second index reads what the first one remembered.
    for _ in 0..2 {
        let document: Value = app.get("/api/v1/sheets").await.assert_ok().json();
        let data = document["data"].as_array().unwrap();
        assert_eq!(data.len(), 16);
        for (sheet, resource) in data.iter().enumerate() {
            // The third note is hidden.
            let expected: Map<String, Value> =
                [(0, "firstNote"), (1, "secondNote"), (3, "fourthNote")]
                    .into_iter()
                    .filter_map(|(column, name)| {
                        Some((name.to_owned(), Value::String(note(sheet, column)?)))
                    })
                    .collect();
            // Compared as text, which tells the order of the members too.
            let attributes = resource.get("attributes").map(Value::to_string);
            let expected = (!expected.is_empty()).then(|| Value::Object(expected).to_string());
            assert_eq!(attributes, expected, "sheet {sheet}");
        }
    }
}

#[tokio::test]
async fn an_ambiguous_row_fails_after_an_unambiguous_one() {
    let app = app();
    for _ in 0..2 {
        app.get("/api/v1/cards/1")
            .await
            .assert_ok()
            .assert_json_path("data.attributes.name", "Ace")
            .assert_json_path("data.attributes.fooBar", "x");
        let response = app.get("/api/v1/cards/2").await;
        assert_eq!(response.status(), 500, "{}", response.text());
    }
}
