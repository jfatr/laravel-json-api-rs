//! An `updated_at` that a write's input fills is stored as the client sent it, even when it equals
//! the stored one; a write that doesn't fill it stamps the current time.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Sometimes;
use laravel_json_api::{MEDIA_TYPE, Resource, Schema, Server};
use serde_json::Value;

const IMPORTED: &str = "2020-01-01T00:00:00Z";

#[model]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

#[laravel::input(fills = Note)]
#[derive(Debug)]
#[validate(anyone)]
pub struct StoreNote {
    #[validate(required)]
    pub title: String,
    #[validate(required)]
    pub updated_at: Timestamp,
}

#[laravel::input(fills = Note)]
#[derive(Debug)]
#[validate(anyone)]
pub struct UpdateNote {
    pub title: Sometimes<String>,
    pub updated_at: Sometimes<Timestamp>,
}

laravel::db::migrations!(fn migrations = "tests/updated_at_migrations");

fn app() -> Application {
    common::application(
        migrations(),
        || async {
            let imported: Timestamp = IMPORTED.parse().expect("a valid time");
            create!(Note {
                title: "Rust",
                updated_at: imported
            })
            .await?;
            Ok(())
        },
        |route| {
            Server::new("/api").routes(route, |server| {
                server
                    .resource::<Note>()
                    .store::<StoreNote>()
                    .update::<UpdateNote>();
            });
        },
    )
}

fn time(document: &Value) -> Timestamp {
    document["data"]["attributes"]["updatedAt"]
        .as_str()
        .and_then(|time| time.parse().ok())
        .unwrap_or_else(|| panic!("no updatedAt: {document}"))
}

/// The `updatedAt` that `PATCH /api/notes/1` answers and the one the row then stores.
async fn patch(app: &Application, attributes: Value) -> [Timestamp; 2] {
    let response = app
        .patch("/api/notes/1")
        .json(json!({ "data": { "type": "notes", "id": "1", "attributes": attributes } }))
        .header("content-type", MEDIA_TYPE)
        .await;
    assert_eq!(response.status(), 200, "{}", response.text());
    let stored = app.get("/api/notes/1").await;
    [time(&response.json()), time(&stored.json())]
}

#[tokio::test]
async fn an_update_keeps_the_updated_at_it_is_given() {
    let app = app();
    let imported: Timestamp = IMPORTED.parse().unwrap();
    // The stored time, sent back along with a change.
    assert_eq!(
        patch(&app, json!({ "title": "Zig", "updatedAt": IMPORTED })).await,
        [imported; 2]
    );
    let later = "2021-01-01T00:00:00Z";
    assert_eq!(
        patch(&app, json!({ "title": "Go", "updatedAt": later })).await,
        [later.parse().unwrap(); 2]
    );
}

#[tokio::test]
async fn an_update_without_updated_at_stamps_the_current_time() {
    let app = app();
    let [answered, stored] = patch(&app, json!({ "title": "Zig" })).await;
    assert_eq!(answered, stored);
    assert!(stored > "2026-01-01T00:00:00Z".parse().unwrap(), "{stored}");
}

#[tokio::test]
async fn a_create_keeps_the_updated_at_it_is_given() {
    let app = app();
    let response = app
        .post("/api/notes")
        .json(json!({ "data": {
            "type": "notes",
            "attributes": { "title": "Zig", "updatedAt": IMPORTED },
        } }))
        .header("content-type", MEDIA_TYPE)
        .await;
    assert_eq!(response.status(), 201, "{}", response.text());
    assert_eq!(time(&response.json()), IMPORTED.parse().unwrap());
}
