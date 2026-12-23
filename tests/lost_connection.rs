//! laravel-rust runs a query outside a transaction once more when its connection drops. A create
//! or an update runs in one, so a connection lost halfway fails the request once and keeps
//! nothing; the built-in destroy deletes by key, so running it again is safe.
//!
//! SQLite has no connection to lose: these tests run on PostgreSQL and MySQL only. They commit to
//! a table of their own, since a lost connection would take the transaction that
//! `refresh_database` runs each test in.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{Action, MEDIA_TYPE, Resource, Schema, Server};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[model(table = "lost_connection_notes")]
pub struct Note {
    pub id: i64,
    pub title: String,
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
    }

    /// Drops the connection before the write when the request sends `x-drop`.
    async fn authorize(_: Action<'_, Self>, request: &Request) -> laravel::Result<bool> {
        if request.header("x-drop").is_some() {
            drop_connection().await?;
        }
        Ok(true)
    }
}

#[laravel::input(fills = Note)]
#[derive(Debug)]
#[validate(anyone)]
pub struct WriteNote {
    #[validate(required)]
    pub title: String,
}

/// Close the default connection's only physical connection from the server's side.
async fn drop_connection() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    let postgres = connection.driver() == db::Driver::Postgres;
    let id = if postgres {
        connection
            .query("select pg_backend_pid()::bigint")
            .scalar::<i64>()
            .await?
    } else {
        connection
            .query("select cast(connection_id() as signed)")
            .scalar::<i64>()
            .await?
    }
    .expect("a connection has an id");
    let kill = if postgres {
        format!("select pg_terminate_backend({id})")
    } else {
        format!("kill connection {id}")
    };
    db::connection("admin")?
        .query(db::AssertSqlSafe(kill))
        .unprepared()
        .await?;
    Ok(())
}

/// The application, with one note, and the number of times its create and update callbacks ran;
/// `None` on SQLite.
async fn app() -> Option<(Application, Arc<AtomicUsize>)> {
    if common::connection() == "sqlite" {
        return None;
    }
    let runs = Arc::new(AtomicUsize::new(0));
    let (creates, updates) = (Arc::clone(&runs), Arc::clone(&runs));
    let app = Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_config(|config, _| {
            for name in [common::connection(), "admin"] {
                let mut connection = ConnectionConfig::new(common::url());
                connection.max_connections = 1;
                config.database.add_connection(name, connection);
            }
        })
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                Server::new("/api").routes(route, |server| {
                    server
                        .resource::<Note>()
                        .store_with(move |input: WriteNote| {
                            creates.fetch_add(1, Ordering::SeqCst);
                            async move {
                                create!(Note { title: "first" }).await?;
                                drop_connection().await?;
                                create!(Note { title: input.title }).await
                            }
                        })
                        .destroy();
                });
                Server::new("/lost").routes(route, |server| {
                    server.resource::<Note>().update_with(
                        move |mut note: Note, input: WriteNote| {
                            updates.fetch_add(1, Ordering::SeqCst);
                            async move {
                                laravel::model::update!(note { title: input.title }).await?;
                                drop_connection().await?;
                                note.fresh().await?.ok_or_else(|| laravel::abort(404))
                            }
                        },
                    );
                });
                Server::new("/kept").routes(route, |server| {
                    server.resource::<Note>().update::<WriteNote>();
                });
            });
        })
        .create();
    app.scope(async || {
        let connection = db::default_connection()?;
        connection
            .schema()
            .drop_if_exists("lost_connection_notes")
            .await?;
        connection
            .schema()
            .create("lost_connection_notes", |table| {
                table.id();
                table.string("title");
            })
            .await?;
        create!(Note { title: "Rust" }).await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    Some((app, runs))
}

/// The titles the table holds; drops the table.
async fn finish(app: &Application) -> Vec<String> {
    app.scope(async || {
        let notes = Note::query().order_by(Note::id.asc()).get().await?;
        db::default_connection()?
            .schema()
            .drop_if_exists("lost_connection_notes")
            .await?;
        Ok::<_, laravel::Error>(notes.into_iter().map(|note| note.title).collect())
    })
    .await
    .unwrap()
}

fn document(id: Option<&str>) -> serde_json::Value {
    let mut document = json!({ "data": { "type": "notes", "attributes": { "title": "Zig" } } });
    if let Some(id) = id {
        document["data"]["id"] = json!(id);
    }
    document
}

#[tokio::test]
async fn a_connection_lost_during_a_create_keeps_nothing_and_runs_it_once() {
    let Some((app, runs)) = app().await else {
        return;
    };
    let response = app
        .post("/api/notes")
        .json(document(None))
        .header("content-type", MEDIA_TYPE)
        .await;
    assert_eq!(response.status(), 500, "{}", response.text());
    assert_eq!(response.header("content-type"), Some(MEDIA_TYPE));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(finish(&app).await, ["Rust"]);
}

#[tokio::test]
async fn a_connection_lost_during_an_update_keeps_nothing_and_runs_it_once() {
    let Some((app, runs)) = app().await else {
        return;
    };
    let response = app
        .patch("/lost/notes/1")
        .json(document(Some("1")))
        .header("content-type", MEDIA_TYPE)
        .await;
    assert_eq!(response.status(), 500, "{}", response.text());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(finish(&app).await, ["Rust"]);
}

#[tokio::test]
async fn a_connection_lost_before_a_write_does_not_fail_it() {
    let Some((app, _)) = app().await else {
        return;
    };
    let updated = app
        .patch("/kept/notes/1")
        .json(document(Some("1")))
        .header("content-type", MEDIA_TYPE)
        .header("x-drop", "1")
        .await;
    assert_eq!(updated.status(), 200, "{}", updated.text());
    updated.assert_json_path("data.attributes.title", "Zig");
    let deleted = app
        .delete("/api/notes/1")
        .header("content-type", MEDIA_TYPE)
        .header("x-drop", "1")
        .await;
    assert_eq!(deleted.status(), 204, "{}", deleted.text());
    assert!(finish(&app).await.is_empty());
}
