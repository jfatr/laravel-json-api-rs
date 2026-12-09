//! Cursor pagination: `page[after]`, `page[before]` and `page[limit]`, with upstream's
//! `meta.page` and `first`/`prev`/`next` links.

mod common;
use laravel::Application;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel_json_api::{CursorPagination, Filter, Resource, Schema, Server};
use serde_json::Value;

/// An article: a row of the `posts` table.
#[model(table = "posts")]
pub struct Article {
    /// The key.
    pub id: i64,
    /// The author's user id.
    pub user_id: i64,
    /// The title.
    pub title: String,
    /// The body, if any.
    pub body: Option<String>,
    /// How many times it was viewed.
    pub view_count: i64,
    /// Whether it's published.
    pub published: bool,
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id", "body"])
            .filter(Filter::where_("published", Article::published))
            .sortable(["title", "viewCount"])
            .paginate(CursorPagination::new(3).max_limit(4))
    }
}

/// The same table with upstream's options: renamed keys, an ascending key and totals on the
/// first page.
#[model(table = "posts")]
pub struct Story {
    /// The key.
    pub id: i64,
    /// The author's user id.
    pub user_id: i64,
    /// The title.
    pub title: String,
    /// The body, if any.
    pub body: Option<String>,
    /// How many times it was viewed.
    pub view_count: i64,
    /// Whether it's published.
    pub published: bool,
}

impl Resource for Story {
    const TYPE: &'static str = "stories";

    fn schema() -> Schema<Self> {
        Schema::new().hidden(["user_id", "body"]).paginate(
            CursorPagination::new(2)
                .ascending()
                .with_total_on_first_page()
                .with_after_key("starting-after")
                .with_before_key("ending-before")
                .with_limit_key("size"),
        )
    }
}

async fn seed() -> laravel::Result<()> {
    create!(common::User {
        name: "Ann",
        email: "ann@example.com"
    })
    .await?;
    for (title, view_count, published) in [
        ("A", 10, true),
        ("B", 10, false),
        ("C", 20, true),
        ("D", 20, true),
        ("E", 30, false),
    ] {
        create!(Article {
            user_id: 1,
            title,
            body: None::<String>,
            view_count,
            published
        })
        .await?;
    }
    Ok(())
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(common::migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Article>();
                    server.resource::<Story>();
                });
                Server::new("/api/v2").routes(route, |server| {
                    server.resource::<Article>();
                });
            });
        })
        .create()
}

async fn get(app: &Application, uri: &str) -> Value {
    let response = app.get(uri).await;
    assert_eq!(
        response.status().as_u16(),
        200,
        "{uri}: {}",
        response.text()
    );
    response.json()
}

fn ids(document: &Value) -> Vec<&str> {
    document["data"]
        .as_array()
        .expect("data is a list")
        .iter()
        .map(|resource| resource["id"].as_str().expect("an id"))
        .collect()
}

/// The path and query of a link, to request it again.
fn link<'a>(document: &'a Value, name: &str) -> &'a str {
    let url = document["links"][name]
        .as_str()
        .unwrap_or_else(|| panic!("no {name} link in {document}"));
    &url[url.find("/api/v1").expect("a server URL")..]
}

async fn assert_bad_parameter(app: &Application, uri: &str, parameter: &str) {
    let response = app.get(uri).await;
    assert_eq!(
        response.status().as_u16(),
        400,
        "{uri}: {}",
        response.text()
    );
    let document: Value = response.json();
    assert_eq!(
        document["errors"][0]["source"]["parameter"], parameter,
        "{uri}: {document}"
    );
}

#[tokio::test]
async fn pages_forward_by_the_key_descending() {
    let app = app();
    let first = get(&app, "/api/v1/articles?page[limit]=2").await;
    assert_eq!(ids(&first), ["5", "4"]);
    let meta = &first["meta"]["page"];
    assert_eq!(meta["perPage"], 2);
    assert_eq!(meta["hasMore"], true);
    assert!(meta["from"].is_null(), "{meta}");
    assert!(meta["to"].is_string(), "{meta}");
    assert!(meta.get("total").is_none(), "{meta}");
    assert!(first["links"].get("prev").is_none(), "{}", first["links"]);
    assert_eq!(link(&first, "first"), "/api/v1/articles?page%5Blimit%5D=2");
    assert!(link(&first, "next").contains("page%5Bafter%5D="));

    let second = get(&app, link(&first, "next")).await;
    assert_eq!(ids(&second), ["3", "2"]);
    assert_eq!(second["meta"]["page"]["hasMore"], true);
    assert!(second["meta"]["page"]["from"].is_string());

    let third = get(&app, link(&second, "next")).await;
    assert_eq!(ids(&third), ["1"]);
    assert_eq!(third["meta"]["page"]["hasMore"], false);
    assert!(third["meta"]["page"]["to"].is_null());
    assert!(third["links"].get("next").is_none(), "{}", third["links"]);
    assert!(link(&third, "prev").contains("page%5Bbefore%5D="));
}

#[tokio::test]
async fn pages_backward_with_before_cursors() {
    let app = app();
    let first = get(&app, "/api/v1/articles?page[limit]=2").await;
    let second = get(&app, link(&first, "next")).await;
    let third = get(&app, link(&second, "next")).await;

    let back = get(&app, link(&third, "prev")).await;
    assert_eq!(ids(&back), ["3", "2"]);
    assert_eq!(back["meta"]["page"]["hasMore"], true);
    let start = get(&app, link(&back, "prev")).await;
    assert_eq!(ids(&start), ["5", "4"]);
    assert!(start["links"].get("prev").is_none(), "{}", start["links"]);
    assert!(start["meta"]["page"]["from"].is_null());
    assert_eq!(ids(&get(&app, link(&start, "next")).await), ["3", "2"]);
}

#[tokio::test]
async fn sorts_come_first_and_the_key_breaks_ties() {
    let app = app();
    let first = get(&app, "/api/v1/articles?sort=viewCount&page[limit]=2").await;
    assert_eq!(ids(&first), ["2", "1"]);
    assert!(link(&first, "next").contains("sort=viewCount"));
    let second = get(&app, link(&first, "next")).await;
    assert_eq!(ids(&second), ["4", "3"]);
    let third = get(&app, link(&second, "next")).await;
    assert_eq!(ids(&third), ["5"]);
    assert_eq!(ids(&get(&app, link(&third, "prev")).await), ["4", "3"]);

    // A sort by the key itself isn't ordered twice.
    let by_id = get(&app, "/api/v1/articles?sort=id&page[limit]=2").await;
    assert_eq!(ids(&by_id), ["1", "2"]);
    assert_eq!(ids(&get(&app, link(&by_id, "next")).await), ["3", "4"]);
}

#[tokio::test]
async fn links_keep_the_other_parameters() {
    let app = app();
    let first = get(
        &app,
        "/api/v1/articles?filter[published]=true&page[limit]=2",
    )
    .await;
    assert_eq!(ids(&first), ["4", "3"]);
    let next = link(&first, "next");
    assert!(next.contains("filter%5Bpublished%5D=true"), "{next}");
    assert_eq!(ids(&get(&app, next).await), ["1"]);
}

#[tokio::test]
async fn the_limit_defaults_and_is_bounded() {
    let app = app();
    let page = get(&app, "/api/v1/articles").await;
    assert_eq!(ids(&page), ["5", "4", "3"]);
    assert_eq!(page["meta"]["page"]["perPage"], 3);
    assert_eq!(
        ids(&get(&app, "/api/v1/articles?page[limit]=4").await).len(),
        4
    );
    for limit in ["0", "5", "x", "-1", ""] {
        assert_bad_parameter(
            &app,
            &format!("/api/v1/articles?page[limit]={limit}"),
            "page[limit]",
        )
        .await;
    }
}

#[tokio::test]
async fn bad_cursors_and_page_parameters_are_400s() {
    let app = app();
    let first = get(&app, "/api/v1/articles?page[limit]=2").await;
    let after = first["meta"]["page"]["to"].as_str().unwrap().to_owned();
    let second = get(
        &app,
        &format!("/api/v1/articles?page[limit]=2&page[after]={after}"),
    )
    .await;
    let before = second["meta"]["page"]["from"].as_str().unwrap().to_owned();

    for (uri, parameter) in [
        (
            "/api/v1/articles?page[after]=nope".to_owned(),
            "page[after]",
        ),
        (
            "/api/v1/articles?page[before]=e30".to_owned(),
            "page[before]",
        ),
        ("/api/v1/articles?page[after]=".to_owned(), "page[after]"),
        // A cursor under the other name.
        (
            format!("/api/v1/articles?page[before]={after}"),
            "page[before]",
        ),
        (
            format!("/api/v1/articles?page[after]={before}"),
            "page[after]",
        ),
        // A cursor of another sort order.
        (
            format!("/api/v1/articles?sort=viewCount&page[after]={after}"),
            "page[after]",
        ),
        (
            format!("/api/v1/articles?sort=viewCount&page[before]={before}"),
            "page[before]",
        ),
        ("/api/v1/articles?page[number]=1".to_owned(), "page[number]"),
        (
            "/api/v1/articles?page[after][x]=1".to_owned(),
            "page[after]",
        ),
    ] {
        assert_bad_parameter(&app, &uri, parameter).await;
    }
}

#[tokio::test]
async fn before_wins_over_after() {
    let app = app();
    let first = get(&app, "/api/v1/articles?page[limit]=2").await;
    let second = get(&app, link(&first, "next")).await;
    let before = second["meta"]["page"]["from"].as_str().unwrap();
    let page = get(
        &app,
        &format!("/api/v1/articles?page[limit]=2&page[before]={before}&page[after]=ignored"),
    )
    .await;
    assert_eq!(ids(&page), ["5", "4"]);
}

#[tokio::test]
async fn keys_direction_and_totals_are_configurable() {
    let app = app();
    let first = get(&app, "/api/v1/stories").await;
    assert_eq!(ids(&first), ["1", "2"]);
    assert_eq!(first["meta"]["page"]["total"], 5);
    assert_eq!(link(&first, "first"), "/api/v1/stories?page%5Bsize%5D=2");
    let next = link(&first, "next");
    assert!(next.contains("page%5Bstarting-after%5D="), "{next}");

    let second = get(&app, next).await;
    assert_eq!(ids(&second), ["3", "4"]);
    assert!(second["meta"]["page"].get("total").is_none());
    let prev = link(&second, "prev");
    assert!(prev.contains("page%5Bending-before%5D="), "{prev}");
    assert_eq!(ids(&get(&app, prev).await), ["1", "2"]);

    assert_bad_parameter(&app, "/api/v1/stories?page[after]=x", "page[after]").await;
}

#[tokio::test]
async fn a_cursor_belongs_to_one_index() {
    let app = app();
    // `articles?sort=id` and `stories?sort=id` order by the same text: the index tells them apart.
    let articles = get(&app, "/api/v1/articles?sort=id&page[limit]=2").await;
    let after = articles["meta"]["page"]["to"].as_str().unwrap();
    assert_bad_parameter(
        &app,
        &format!("/api/v1/stories?sort=id&page[starting-after]={after}"),
        "page[starting-after]",
    )
    .await;

    // The same type under another server is another index.
    let first = get(&app, "/api/v1/articles?page[limit]=2").await;
    let after = first["meta"]["page"]["to"].as_str().unwrap();
    assert_bad_parameter(
        &app,
        &format!("/api/v2/articles?page[limit]=2&page[after]={after}"),
        "page[after]",
    )
    .await;
    assert_eq!(
        ids(&get(
            &app,
            &format!("/api/v1/articles?page[limit]=2&page[after]={after}")
        )
        .await),
        ["3", "2"]
    );
}
