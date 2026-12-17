//! Polymorphic to-one relationships: a `#[morph_to]` relation whose related type changes from row
//! to row.

#![allow(missing_docs)]

mod common;

use laravel::http::Request;
use laravel::model::{
    BelongsTo, HasMany, MorphMany, MorphTo, MorphType, create, model, morph, update,
};
use laravel::testing::prelude::*;
use laravel::validation::Sometimes;
use laravel::{Application, db};
use laravel_json_api::{Resource, Schema, Server, morph_to, to_many, to_one};
use serde_json::Value;

const MEDIA_TYPE: &str = "application/vnd.api+json";

#[morph]
pub enum Bankable {
    Person(Person),
    Manager(Manager),
    Quote(Quote),
}

#[model]
pub struct Bank {
    pub id: i64,
    pub iban: String,
    pub bankable_type: Option<MorphType<Bankable>>,
    pub bankable_id: Option<i64>,
    #[morph_to]
    pub bankable: MorphTo<Option<Bankable>>,
}

/// A relation that can't be empty, exposed under another name.
#[model]
pub struct Badge {
    pub id: i64,
    pub owner_type: MorphType<Bankable>,
    pub owner_id: i64,
    #[morph_to]
    pub owner: MorphTo<Bankable>,
}

#[model]
pub struct Company {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub people: HasMany<Person>,
}

#[model(table = "people")]
pub struct Person {
    pub id: i64,
    pub company_id: i64,
    pub name: String,
    #[belongs_to]
    pub company: BelongsTo<Company>,
    #[morph_many(Bank::bankable)]
    pub banks: MorphMany<Bank>,
}

/// Lives on another connection, and its morph name isn't its struct's.
#[model(connection = "central", morph = "boss")]
pub struct Manager {
    pub id: i64,
    pub name: String,
}

#[model]
pub struct Quote {
    pub id: i64,
    pub number: String,
}

impl Resource for Bank {
    const TYPE: &'static str = "banks";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["bankable_type", "bankable_id"])
            .attribute("holdsBankable", |bank: &Self| {
                bank.bankable
                    .try_loaded()
                    .is_some_and(Option::is_some)
                    .into()
            })
            .relationship(morph_to!(
                "bankable",
                Bank::bankable,
                type_column = Bank::bankable_type,
                id_column = Bank::bankable_id,
                Bankable {
                    Person,
                    Manager,
                    Quote,
                }
            ))
            .max_depth(3)
    }

    /// `x-with-bankable` loads the relation itself.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(match request.header("x-with-bankable") {
            Some(_) => query.with(Bank::bankable),
            None => query,
        })
    }
}

impl Resource for Badge {
    const TYPE: &'static str = "badges";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["owner_type", "owner_id"])
            .relationship(
                morph_to!(
                    "holder",
                    Badge::owner,
                    type_column = Badge::owner_type,
                    id_column = Badge::owner_id,
                    Bankable {
                        Person,
                        Manager,
                        Quote
                    }
                )
                .not_includable(),
            )
    }
}

impl Resource for Company {
    const TYPE: &'static str = "companies";

    fn schema() -> Schema<Self> {
        Schema::new()
            .relationship(to_many!("people", Company::people))
            .max_depth(3)
    }
}

impl Resource for Person {
    const TYPE: &'static str = "persons";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["company_id"])
            .relationship(to_one!("company", Person::company))
            .relationship(to_many!("banks", Person::banks).countable())
            .max_depth(2)
    }

    /// `x-hide-person` hides one person, and `x-refuse-persons` refuses the request.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        if request.header("x-refuse-persons").is_some() {
            laravel::abort!(403, "Persons are off limits.");
        }
        Ok(
            match request
                .header("x-hide-person")
                .and_then(|id| id.parse::<i64>().ok())
            {
                Some(id) => query.filter(Person::id.ne(id)),
                None => query,
            },
        )
    }
}

impl Resource for Manager {
    const TYPE: &'static str = "managers";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

impl Resource for Quote {
    const TYPE: &'static str = "quotes";

    fn schema() -> Schema<Self> {
        Schema::new()
    }
}

/// The type field holds the related model's morph name, which the crate took from the enum.
#[laravel::input(fills = Bank)]
#[validate(anyone)]
#[derive(Debug)]
pub struct StoreBank {
    #[validate(required)]
    pub iban: String,
    #[fill(skip)]
    pub bankable_type: Option<String>,
    pub bankable_id: Option<i64>,
}

#[laravel::input(fills = Bank)]
#[validate(anyone)]
#[derive(Debug)]
pub struct UpdateBank {
    pub iban: Sometimes<String>,
    #[fill(skip)]
    pub bankable_type: Sometimes<Option<String>>,
    pub bankable_id: Sometimes<Option<i64>>,
}

/// The fields follow the relationship's name.
#[laravel::input(fills = Badge)]
#[validate(anyone)]
#[derive(Debug)]
pub struct StoreBadge {
    #[validate(required)]
    #[fill(skip)]
    pub holder_type: String,
    #[validate(required)]
    #[fill(column = "owner_id")]
    pub holder_id: i64,
}

async fn store_bank(input: StoreBank) -> laravel::Result<Bank> {
    let bankable_type = input.bankable_type.as_deref().and_then(MorphType::parse);
    create!(Bank {
        bankable_type,
        ..input
    })
    .await
}

async fn update_bank(mut bank: Bank, input: UpdateBank) -> laravel::Result<Bank> {
    let bankable_type = match input.bankable_type.present() {
        Some(name) => name.as_deref().and_then(MorphType::parse),
        None => bank.bankable_type,
    };
    update!(bank {
        bankable_type,
        ..input
    })
    .await?;
    Ok(bank)
}

async fn store_badge(input: StoreBadge) -> laravel::Result<Badge> {
    let owner_type = MorphType::parse(&input.holder_type).expect("the crate checked the type");
    create!(Badge {
        owner_type,
        ..input
    })
    .await
}

db::migrations!(fn migrations = "tests/morph_to_migrations");

fn app() -> Application {
    common::application_with(
        migrations(),
        seed,
        |route| {
            Server::new("/api").routes(route, |server| {
                server
                    .resource::<Bank>()
                    .store_with(store_bank)
                    .update_with(update_bank)
                    .update_relationships();
                server
                    .resource::<Badge>()
                    .store_with(store_badge)
                    .update_relationships();
                server.resource::<Company>();
                server.resource::<Person>();
                server.resource::<Manager>();
                server.resource::<Quote>();
            });
        },
        |config: &mut laravel::config::Config, _: &laravel::config::Env| {
            // One pooled connection keeps the in-memory database alive between queries.
            let mut central = laravel::config::database::ConnectionConfig::new("sqlite::memory:");
            central.max_connections = 1;
            config
                .database
                .connections
                .insert("central".into(), central);
        },
    )
}

/// Bank 1 belongs to person 1, bank 2 to manager 1, bank 3 to quote 1, bank 4 to nothing, bank 5
/// to person 1 again and bank 6 to a quote that doesn't exist. Every related id is 1, so only the
/// type tells the resources apart. Badge 1 belongs to person 2.
async fn seed() -> laravel::Result<()> {
    let central = db::connection("central")?;
    for statement in [
        "CREATE TABLE managers (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        "INSERT INTO managers (id, name) VALUES (1, 'Mia')",
    ] {
        central.query(statement).statement().await?;
    }
    create!(Company { name: "Acme" }).await?;
    for name in ["Ann", "Bob"] {
        create!(Person {
            company_id: 1,
            name
        })
        .await?;
    }
    create!(Quote { number: "Q-1" }).await?;
    for (iban, bankable_type, bankable_id) in [
        ("ES1", Some(MorphType::of::<Person>()), Some(1)),
        ("ES2", Some(MorphType::of::<Manager>()), Some(1)),
        ("ES3", Some(MorphType::of::<Quote>()), Some(1)),
        ("ES4", None, None),
        ("ES5", Some(MorphType::of::<Person>()), Some(1)),
        ("ES6", Some(MorphType::of::<Quote>()), Some(99)),
    ] {
        create!(Bank {
            iban,
            bankable_type,
            bankable_id
        })
        .await?;
    }
    create!(Badge {
        owner_type: MorphType::of::<Person>(),
        owner_id: 2
    })
    .await?;
    Ok(())
}

fn link(kind: &str, id: &str) -> Value {
    json!({ "type": kind, "id": id })
}

/// The linkage of `bankable` in each resource of `data`, in order.
fn bankables(document: &Value) -> Vec<Value> {
    document["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|bank| bank["relationships"]["bankable"]["data"].clone())
        .collect()
}

fn included(document: &Value) -> Vec<Value> {
    let mut included: Vec<Value> = document["included"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|resource| {
            link(
                resource["type"].as_str().unwrap(),
                resource["id"].as_str().unwrap(),
            )
        })
        .collect();
    included.sort_by_key(Value::to_string);
    included
}

fn bank(id: Option<&str>, bankable: Value) -> Value {
    let mut data = json!({
        "type": "banks",
        "attributes": { "iban": "ES9" },
        "relationships": { "bankable": { "data": bankable } }
    });
    if let Some(id) = id {
        data["id"] = id.into();
    }
    json!({ "data": data })
}

#[tokio::test]
async fn the_index_includes_each_related_resource_under_its_own_type() {
    let app = app();
    let document = app.get("/api/banks?sort=id&include=bankable").await;
    document.assert_ok();
    let document = document.json();
    assert_eq!(
        bankables(&document),
        [
            link("persons", "1"),
            link("managers", "1"),
            link("quotes", "1"),
            Value::Null,
            link("persons", "1"),
            // The row no longer exists.
            Value::Null,
        ]
    );
    // Three resources with the same id, and person 1 once.
    assert_eq!(
        included(&document),
        [
            link("managers", "1"),
            link("persons", "1"),
            link("quotes", "1")
        ]
    );
    let attributes = |kind: &str| {
        document["included"]
            .as_array()
            .unwrap()
            .iter()
            .find(|resource| resource["type"] == kind)
            .unwrap()["attributes"]
            .clone()
    };
    assert_eq!(attributes("persons"), json!({ "name": "Ann" }));
    assert_eq!(attributes("managers"), json!({ "name": "Mia" }));
    assert_eq!(attributes("quotes"), json!({ "number": "Q-1" }));
}

#[tokio::test]
async fn show_includes_the_related_resource_and_links_it_from_the_columns_otherwise() {
    let app = app();
    app.get("/api/banks/2?include=bankable")
        .await
        .assert_ok()
        .assert_json_path("data.relationships.bankable.data", link("managers", "1"))
        .assert_json_path("included.0.type", "managers")
        .assert_json_path("included.0.attributes.name", "Mia");
    app.get("/api/banks/4?include=bankable")
        .await
        .assert_ok()
        .assert_json_path("data.relationships.bankable.data", Value::Null);
    let document = app.get("/api/banks?sort=id").await.assert_ok().json();
    assert_eq!(
        bankables(&document)[..4],
        [
            link("persons", "1"),
            link("managers", "1"),
            link("quotes", "1"),
            Value::Null
        ]
    );
    assert!(document.get("included").is_none_or(|all| all == &json!([])));
}

#[tokio::test]
async fn an_include_path_needs_only_one_of_the_types_to_accept_it() {
    let app = app();
    let document = app
        .get("/api/banks?sort=id&include=bankable.company,bankable.banks")
        .await
        .assert_ok()
        .json();
    // Banks 1 and 5 are primary data, so they aren't repeated.
    assert_eq!(
        included(&document),
        [
            link("companies", "1"),
            link("managers", "1"),
            link("persons", "1"),
            link("quotes", "1")
        ]
    );
    for path in ["bankable.nope", "bankable.company.nope"] {
        app.get(format!("/api/banks?include={path}"))
            .await
            .assert_status(400)
            .assert_json_path("errors.0.source.parameter", "include")
            .assert_json_path(
                "errors.0.detail",
                format!("Include path {path} is not allowed."),
            );
    }
    // Below another relationship too.
    let document = app
        .get("/api/companies/1?include=people.banks.bankable")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        included(&document),
        [
            link("banks", "1"),
            link("banks", "5"),
            link("persons", "1"),
            link("persons", "2")
        ]
    );
    app.get("/api/badges/1?include=holder")
        .await
        .assert_status(400);
}

#[tokio::test]
async fn sparse_fieldsets_apply_to_every_type() {
    let app = app();
    let document = app
        .get("/api/banks/1?include=bankable&fields[persons]=company&fields[quotes]=number")
        .await
        .assert_ok()
        .json();
    assert!(document["included"][0].get("attributes").is_none());
    app.get("/api/banks/1?fields[quotes]=nope")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "fields[quotes]");
}

#[tokio::test]
async fn the_related_and_relationship_routes_answer_the_rows_type() {
    let app = app();
    app.get("/api/banks/1/bankable?include=company&withCount=banks")
        .await
        .assert_ok()
        .assert_json_path("data.type", "persons")
        .assert_json_path("data.relationships.banks.meta.count", 2)
        .assert_json_path("included.0.type", "companies");
    // The parameters of another type are valid, and don't apply to this one.
    app.get("/api/banks/3/bankable?include=company&withCount=banks")
        .await
        .assert_ok()
        .assert_json_path("data.type", "quotes")
        .assert_json_path("data.attributes.number", "Q-1");
    app.get("/api/banks/3/bankable?include=nope")
        .await
        .assert_status(400);
    app.get("/api/banks/4/bankable")
        .await
        .assert_ok()
        .assert_json_path("data", Value::Null);
    app.get("/api/banks/2/relationships/bankable")
        .await
        .assert_ok()
        .assert_json_path("data", link("managers", "1"));
}

#[tokio::test]
async fn each_types_scope_hides_its_resources() {
    let app = app();
    for (uri, loaded) in [
        ("/api/banks?sort=id&include=bankable", false),
        ("/api/banks?sort=id", false),
        ("/api/banks?sort=id", true),
    ] {
        let request = app.get(uri).header("x-hide-person", "1");
        let request = if loaded {
            request.header("x-with-bankable", "1")
        } else {
            request
        };
        let document = request.await.assert_ok().json();
        assert_eq!(
            bankables(&document)[..3],
            [Value::Null, link("managers", "1"), link("quotes", "1")],
            "{uri}"
        );
        assert!(!included(&document).contains(&link("persons", "1")));
        assert_eq!(document["data"][0]["attributes"]["holdsBankable"], false);
    }
    // Left out of the response, the relation is unloaded all the same.
    app.get("/api/banks/1?fields[banks]=holdsBankable")
        .header("x-hide-person", "1")
        .header("x-with-bankable", "1")
        .await
        .assert_ok()
        .assert_json_path("data.attributes.holdsBankable", false);
    app.get("/api/banks/1/bankable")
        .header("x-hide-person", "1")
        .await
        .assert_ok()
        .assert_json_path("data", Value::Null);
    // A type's refusal answers the same whatever the row refers to.
    for id in [1, 3, 4] {
        app.get(format!("/api/banks/{id}?include=bankable"))
            .header("x-refuse-persons", "1")
            .await
            .assert_status(403);
    }
}

#[tokio::test]
async fn store_receives_both_columns_from_the_identifier() {
    let app = app();
    app.post("/api/banks?include=bankable")
        .json(bank(None, link("managers", "1")))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(201)
        .assert_json_path("data.relationships.bankable.data", link("managers", "1"))
        .assert_json_path("included.0.attributes.name", "Mia");
    app.assert_database_has(
        "banks",
        json!({ "id": 7, "bankable_type": "boss", "bankable_id": 1 }),
    )
    .await;
    app.post("/api/banks")
        .json(bank(None, Value::Null))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(201)
        .assert_json_path("data.relationships.bankable.data", Value::Null);
    app.post("/api/badges")
        .json(json!({ "data": {
            "type": "badges",
            "relationships": { "holder": { "data": link("quotes", "1") } }
        } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(201)
        .assert_json_path("data.relationships.holder.data", link("quotes", "1"));
    app.assert_database_has("badges", json!({ "owner_type": "quote", "owner_id": 1 }))
        .await;
}

#[tokio::test]
async fn update_changes_the_type_and_clears_it() {
    let app = app();
    app.patch("/api/banks/1")
        .json(bank(Some("1"), link("quotes", "1")))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_ok()
        .assert_json_path("data.relationships.bankable.data", link("quotes", "1"));
    app.assert_database_has(
        "banks",
        json!({ "id": 1, "bankable_type": "quote", "bankable_id": 1 }),
    )
    .await;
    app.patch("/api/banks/1")
        .json(bank(Some("1"), Value::Null))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_ok()
        .assert_json_path("data.relationships.bankable.data", Value::Null);
    // A document without the relationship leaves it as it was.
    app.patch("/api/banks/2")
        .json(json!({ "data": { "type": "banks", "id": "2", "attributes": { "iban": "X" } } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_ok()
        .assert_json_path("data.relationships.bankable.data", link("managers", "1"));
}

#[tokio::test]
async fn a_document_names_an_existing_resource_of_a_listed_type() {
    let app = app();
    for (identifier, status, pointer) in [
        // A type of the server that the relationship doesn't list, and one nobody declares.
        (
            link("companies", "1"),
            422,
            "/data/relationships/bankable/data/type",
        ),
        (
            link("boss", "1"),
            422,
            "/data/relationships/bankable/data/type",
        ),
        (
            link("managers", "2"),
            404,
            "/data/relationships/bankable/data",
        ),
        (
            link("quotes", "x"),
            404,
            "/data/relationships/bankable/data",
        ),
        (
            json!({ "id": "1" }),
            400,
            "/data/relationships/bankable/data",
        ),
        (
            json!([link("quotes", "1")]),
            400,
            "/data/relationships/bankable/data",
        ),
    ] {
        app.post("/api/banks")
            .json(bank(None, identifier.clone()))
            .header("content-type", MEDIA_TYPE)
            .await
            .assert_status(status)
            .assert_json_path("errors.0.source.pointer", pointer);
        app.patch("/api/banks/1")
            .json(bank(Some("1"), identifier))
            .header("content-type", MEDIA_TYPE)
            .await
            .assert_status(status);
    }
    app.post("/api/banks")
        .json(bank(None, link("companies", "1")))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_json_path(
            "errors.0.detail",
            "The bankable relationship accepts persons, managers, quotes resources.",
        );
    // One its type's scope hides doesn't exist for the request.
    app.post("/api/banks")
        .json(bank(None, link("persons", "1")))
        .header("content-type", MEDIA_TYPE)
        .header("x-hide-person", "1")
        .await
        .assert_status(404);
    app.assert_database_count("banks", 6).await;
}

#[tokio::test]
async fn attributes_never_set_the_columns() {
    let app = app();
    app.post("/api/banks")
        .json(json!({ "data": {
            "type": "banks",
            "attributes": { "iban": "ES9", "bankableType": "person", "bankable_id": 99 }
        } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(201)
        .assert_json_path("data.relationships.bankable.data", Value::Null);
    // A missing relationship is an error on the relationship.
    let document = app
        .post("/api/badges")
        .json(json!({ "data": { "type": "badges", "attributes": { "holderId": 1 } } }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(422)
        .json();
    for error in document["errors"].as_array().unwrap() {
        assert_eq!(error["source"]["pointer"], "/data/relationships/holder");
    }
}

#[tokio::test]
async fn the_relationship_route_replaces_the_related_resource() {
    let app = app();
    let patch = |uri: &str, data: Value| {
        app.patch(uri)
            .json(json!({ "data": data }))
            .header("content-type", MEDIA_TYPE)
    };
    // The same id under another type is a change.
    patch("/api/banks/1/relationships/bankable", link("managers", "1"))
        .await
        .assert_status(204);
    app.assert_database_has(
        "banks",
        json!({ "id": 1, "bankable_type": "boss", "bankable_id": 1 }),
    )
    .await;
    patch("/api/banks/1/relationships/bankable", Value::Null)
        .await
        .assert_status(204);
    app.assert_database_has(
        "banks",
        json!({ "id": 1, "bankable_type": null, "bankable_id": null }),
    )
    .await;
    patch(
        "/api/banks/1/relationships/bankable",
        link("companies", "1"),
    )
    .await
    .assert_status(422)
    .assert_json_path("errors.0.source.pointer", "/data/type");
    patch("/api/banks/1/relationships/bankable", link("persons", "9"))
        .await
        .assert_status(404);
    // Columns that can't be `NULL` can't be cleared.
    patch("/api/badges/1/relationships/holder", Value::Null)
        .await
        .assert_status(403);
    app.post("/api/banks/2/relationships/bankable")
        .json(json!({ "data": [link("quotes", "1")] }))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
}

#[test]
fn the_relationship_lists_its_types() {
    let relationship = morph_to!(
        "bankable",
        Bank::bankable,
        type_column = Bank::bankable_type,
        id_column = Bank::bankable_id,
        Bankable {
            Person,
            Manager,
            Quote
        }
    );
    assert_eq!(
        relationship.related_types(),
        ["persons", "managers", "quotes"]
    );
    assert!(!relationship.countable().is_countable());
}
