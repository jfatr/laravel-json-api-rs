//! laravel-rust runs a query outside a transaction once more when its connection drops. A create,
//! an update or a relationship write runs in one, so a connection lost halfway fails the request
//! once and keeps nothing; the built-in destroy deletes by key, so running it again is safe.
//!
//! SQLite has no connection to lose: these tests run on PostgreSQL and MySQL only. They commit to
//! tables of their own, since a lost connection would take the transaction that
//! `refresh_database` runs each test in.

#![allow(missing_docs)]

mod common;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::http::Request;
use laravel::model::{BelongsTo, BelongsToMany, HasMany, create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{
    Action, MEDIA_TYPE, Resource, Schema, Server, belongs_to_many, to_many, to_one,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

#[model(table = "lost_connection_notes")]
pub struct Note {
    pub id: i64,
    pub author_id: Option<i64>,
    pub title: String,
    #[belongs_to]
    pub author: BelongsTo<Option<Author>>,
    #[belongs_to_many(table = "lost_connection_note_tag")]
    pub tags: BelongsToMany<Tag>,
}

#[model(table = "lost_connection_authors")]
pub struct Author {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub notes: HasMany<Note>,
}

#[model(table = "lost_connection_tags")]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

/// The tables, each before the ones it refers to.
const TABLES: [&str; 4] = [
    "lost_connection_authors",
    "lost_connection_tags",
    "lost_connection_notes",
    "lost_connection_note_tag",
];

impl Resource for Author {
    const TYPE: &'static str = "authors";

    fn schema() -> Schema<Self> {
        Schema::new().relationship(to_many!(
            "notes",
            Author::notes,
            foreign_key = Note::author_id
        ))
    }
}

impl Resource for Tag {
    const TYPE: &'static str = "tags";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

impl Resource for Note {
    const TYPE: &'static str = "notes";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["author_id"])
            .relationship(to_one!(
                "author",
                Note::author,
                foreign_key = Note::author_id
            ))
            .relationship(belongs_to_many!("tags", Note::tags))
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

/// The server's id of the default connection's only physical connection.
async fn connection_id() -> laravel::Result<i64> {
    let connection = db::default_connection()?;
    let id = if connection.driver() == db::Driver::Postgres {
        connection.query("select pg_backend_pid()::bigint")
    } else {
        connection.query("select cast(connection_id() as signed)")
    }
    .scalar::<i64>()
    .await?;
    Ok(id.expect("a connection has an id"))
}

/// Close the physical connection `id` from the server's side.
async fn kill(id: i64) -> laravel::Result<()> {
    let admin = db::connection("admin")?;
    let kill = if admin.driver() == db::Driver::Postgres {
        format!("select pg_terminate_backend({id})")
    } else {
        format!("kill connection {id}")
    };
    admin.query(db::AssertSqlSafe(kill)).unprepared().await?;
    Ok(())
}

async fn drop_connection() -> laravel::Result<()> {
    kill(connection_id().await?).await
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
                    server
                        .resource::<Note>()
                        .update::<WriteNote>()
                        .update_relationships();
                    server.resource::<Author>().update_relationships();
                    server.resource::<Tag>();
                });
            });
        })
        .create();
    app.scope(async || {
        drop_tables().await?;
        let connection = db::default_connection()?;
        for name in &TABLES[..2] {
            connection
                .schema()
                .create(*name, |table| {
                    table.id();
                    table.string("name");
                })
                .await?;
        }
        connection
            .schema()
            .create("lost_connection_notes", |table| {
                table.id();
                table
                    .foreign_id("author_id")
                    .nullable()
                    .references("lost_connection_authors");
                table.string("title");
            })
            .await?;
        // No unique index: a link written twice would stay.
        connection
            .schema()
            .create("lost_connection_note_tag", |table| {
                table
                    .foreign_id("note_id")
                    .references("lost_connection_notes");
                table
                    .foreign_id("tag_id")
                    .references("lost_connection_tags");
            })
            .await?;
        create!(Note { title: "Rust" }).await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    Some((app, runs))
}

async fn drop_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    for name in TABLES.iter().rev() {
        connection.schema().drop_if_exists(*name).await?;
    }
    Ok(())
}

/// The titles the notes hold; drops the tables.
async fn finish(app: &Application) -> Vec<String> {
    app.scope(async || {
        let notes = Note::query().order_by(Note::id.asc()).get().await?;
        drop_tables().await?;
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

/// Every note's author, and every link of a note to a tag, as `note:tag`.
async fn links(app: &Application) -> (Vec<Option<i64>>, Vec<String>) {
    app.scope(async || {
        let notes = Note::query().order_by(Note::id.asc()).get().await?;
        let mut tags = Vec::new();
        for row in db::default_connection()?
            .query("select note_id, tag_id from lost_connection_note_tag order by note_id, tag_id")
            .select()
            .await?
        {
            tags.push(format!(
                "{}:{}",
                row.try_get::<i64>("note_id")?,
                row.try_get::<i64>("tag_id")?
            ));
        }
        Ok::<_, laravel::Error>((notes.iter().map(|note| note.author_id).collect(), tags))
    })
    .await
    .unwrap()
}

/// Loses the connection right after the first row a relationship route writes, for every way of
/// writing one, then sends the same request again on a working connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_lost_during_a_relationship_write_keeps_nothing_and_runs_it_once() {
    let one = |kind: &str, id: &str| json!({ "data": { "type": kind, "id": id } });
    let many = |kind: &str, id: &str| json!({ "data": [{ "type": kind, "id": id }] });
    // Note 1 has author 1 and tag 1; note 2 has none.
    let cases = [
        (
            "PATCH",
            "notes/1/relationships/author",
            one("authors", "2"),
            vec![Some(2), None],
            vec!["1:1"],
        ),
        (
            "PATCH",
            "authors/1/relationships/notes",
            many("notes", "2"),
            vec![None, Some(1)],
            vec!["1:1"],
        ),
        (
            "POST",
            "authors/1/relationships/notes",
            many("notes", "2"),
            vec![Some(1), Some(1)],
            vec!["1:1"],
        ),
        (
            "DELETE",
            "authors/1/relationships/notes",
            many("notes", "1"),
            vec![None, None],
            vec!["1:1"],
        ),
        (
            "PATCH",
            "notes/1/relationships/tags",
            many("tags", "2"),
            vec![Some(1), None],
            vec!["1:2"],
        ),
        (
            "POST",
            "notes/1/relationships/tags",
            many("tags", "2"),
            vec![Some(1), None],
            vec!["1:1", "1:2"],
        ),
        (
            "DELETE",
            "notes/1/relationships/tags",
            many("tags", "1"),
            vec![Some(1), None],
            vec![],
        ),
    ];
    for (method, path, document, authors, tags) in cases {
        let Some((app, _)) = app().await else {
            return;
        };
        // The connection to close after the next write (0: none), and the writes that ran.
        let target = Arc::new(AtomicI64::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let (armed, ran) = (Arc::clone(&target), Arc::clone(&writes));
        app.scope(async || {
            for name in ["Ann", "Bob"] {
                create!(Author { name }).await?;
                create!(Tag { name }).await?;
            }
            create!(Note { title: "Go" }).await?;
            let connection = db::default_connection()?;
            connection
                .query("update lost_connection_notes set author_id = 1 where id = 1")
                .statement()
                .await?;
            connection
                .query("insert into lost_connection_note_tag (note_id, tag_id) values (1, 1)")
                .statement()
                .await?;
            target.store(connection_id().await?, Ordering::SeqCst);
            connection.listen(move |query| {
                let verb = query.sql.trim_start().get(..6).unwrap_or_default();
                if !["insert", "update", "delete"]
                    .iter()
                    .any(|write| verb.eq_ignore_ascii_case(write))
                {
                    return;
                }
                ran.fetch_add(1, Ordering::SeqCst);
                let id = armed.swap(0, Ordering::SeqCst);
                if id != 0 {
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(kill(id))
                    })
                    .unwrap();
                }
            });
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
        let send = async || {
            let path = format!("/kept/{path}");
            match method {
                "PATCH" => app.patch(&path),
                "POST" => app.post(&path),
                _ => app.delete(&path),
            }
            .json(document.clone())
            .header("content-type", MEDIA_TYPE)
            .await
        };

        let lost = send().await;
        assert_eq!(lost.status(), 500, "{method} {path}: {}", lost.text());
        assert_eq!(lost.header("content-type"), Some(MEDIA_TYPE));
        assert_eq!(target.load(Ordering::SeqCst), 0, "{method} {path}");
        assert_eq!(writes.load(Ordering::SeqCst), 1, "{method} {path}");
        assert_eq!(
            links(&app).await,
            (vec![Some(1), None], vec!["1:1".to_owned()]),
            "{method} {path}"
        );

        let kept = send().await;
        assert_eq!(kept.status(), 204, "{method} {path}: {}", kept.text());
        let tags = tags.into_iter().map(str::to_owned).collect();
        assert_eq!(links(&app).await, (authors, tags), "{method} {path}");
        finish(&app).await;
    }
}

#[tokio::test]
async fn a_connection_lost_before_a_relationship_write_does_not_fail_it() {
    let Some((app, _)) = app().await else {
        return;
    };
    app.scope(async || create!(Tag { name: "Ann" }).await)
        .await
        .unwrap();
    let response = app
        .post("/kept/notes/1/relationships/tags")
        .json(json!({ "data": [{ "type": "tags", "id": "1" }] }))
        .header("content-type", MEDIA_TYPE)
        .header("x-drop", "1")
        .await;
    assert_eq!(response.status(), 204, "{}", response.text());
    assert_eq!(links(&app).await.1, ["1:1"]);
    finish(&app).await;
}
