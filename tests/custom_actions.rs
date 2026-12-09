//! Custom actions (`/type/-actions/{uri}`, `/type/{id}/-actions/{uri}`), the public response
//! encoders and per-resource meta.

#![allow(missing_docs)]

mod common;
use common::{Comment, User, migrations, seed};
use laravel::Application;
use laravel::db;
use laravel::http::{Method, Request};
use laravel::model::{BelongsTo, HasMany, model, update};
use laravel::testing::prelude::*;
use laravel_json_api::{
    ActionRequest, JsonApiError, JsonApiResponse, Resource, Schema, Server, to_many, to_one,
};
use serde_json::{Map, Value};

#[model(table = "posts")]
pub struct Article {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[belongs_to]
    pub user: BelongsTo<User>,
    #[has_many(foreign_key = "post_id")]
    pub remarks: HasMany<Comment>,
}

fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => unreachable!("the tests pass objects"),
    }
}

impl Resource for Article {
    const TYPE: &'static str = "articles";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .relationship(to_one!("author", Article::user))
            .relationship(to_many!("remarks", Article::remarks).countable())
            .meta(|article: &Article, request: &Request| {
                if article.published {
                    map(json!({ "state": "live", "viewer": request.header("x-viewer") }))
                } else {
                    Map::new()
                }
            })
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        Ok(
            match request
                .header("x-tenant")
                .and_then(|tenant| tenant.parse::<i64>().ok())
            {
                Some(user) => query.filter(Article::user_id.eq(user)),
                None => query,
            },
        )
    }
}

async fn published(request: ActionRequest) -> Result<JsonApiResponse, JsonApiError> {
    let articles = Article::query()
        .filter(Article::published.eq(true))
        .get()
        .await?;
    let count = articles.len();
    Ok(JsonApiResponse::collection(&request, articles)
        .await?
        .with_meta(map(json!({ "count": count })))
        .with_links(map(json!({ "about": "https://example.com/published" }))))
}

async fn publish(
    request: ActionRequest,
    mut article: Article,
) -> Result<JsonApiResponse, JsonApiError> {
    if request.request().header("x-role") != Some("editor") {
        return Err(JsonApiError::forbidden());
    }
    request.validate_query::<Article>()?;
    update!(article { published: true }).await?;
    JsonApiResponse::resource(&request, article).await
}

fn app_with(server: Server) -> Application {
    Application::configure()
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
                    server
                        .resource::<Article>()
                        .action(Method::GET, "published", published)
                        .action_with_id(Method::POST, "publish", publish)
                        .action(
                            Method::GET,
                            "repeated",
                            |request: ActionRequest| async move {
                                // Two queries whose results overlap: articles 1 and 3, then 1 again.
                                let mut articles = Article::query()
                                    .filter(Article::published.eq(true))
                                    .get()
                                    .await?;
                                articles.extend(
                                    Article::query().filter(Article::id.eq(1)).get().await?,
                                );
                                JsonApiResponse::collection(&request, articles).await
                            },
                        )
                        .action(Method::GET, "stats", |_: ActionRequest| async {
                            Ok(JsonApiResponse::meta(map(json!({ "total": 3 }))))
                        })
                        .actions_prefix("")
                        .action_with_id(
                            Method::GET,
                            "preview",
                            |request: ActionRequest, article: Article| async move {
                                JsonApiResponse::resource(&request, article).await
                            },
                        );
                    server.resource::<User>();
                });
            });
        })
        .create()
}

fn app() -> Application {
    app_with(Server::new("/api/v1"))
}

#[tokio::test]
async fn a_collection_action_answers_a_compound_document() {
    let app = app();
    let response = app
        .get("/api/v1/articles/-actions/published?include=author&fields[users]=name")
        .header("x-viewer", "ann")
        .await;
    response
        .assert_ok()
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("jsonapi.version", "1.0")
        .assert_json_path("data.0.type", "articles")
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.0.links.self", "http://localhost/api/v1/articles/1")
        .assert_json_path("data.0.relationships.author.data.id", "1")
        .assert_json_path("data.0.meta.state", "live")
        .assert_json_path("data.0.meta.viewer", "ann")
        .assert_json_path("included.0.type", "users")
        .assert_json_path("included.0.attributes.name", "Ann")
        .assert_json_path("meta.count", 2)
        .assert_json_path("links.about", "https://example.com/published")
        .assert_json_missing_path("included.0.relationships");
}

#[tokio::test]
async fn a_collection_action_rejects_bad_query_parameters_as_json_api_errors() {
    let app = app();
    app.get("/api/v1/articles/-actions/published?include=comments")
        .await
        .assert_status(400)
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("errors.0.source.parameter", "include");
    app.get("/api/v1/articles/-actions/published?limit=1")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "limit");
    app.get("/api/v1/articles/-actions/published")
        .header("accept", "application/vnd.api+json; ext=bulk")
        .await
        .assert_status(406)
        .assert_json_path("errors.0.status", "406");
}

#[tokio::test]
async fn an_action_with_an_id_receives_the_scoped_model() {
    let app = app();
    app.post("/api/v1/articles/2/-actions/publish")
        .header("x-role", "editor")
        .await
        .assert_ok()
        .assert_json_path("data.id", "2")
        .assert_json_path("data.attributes.published", true)
        .assert_json_path("data.links.self", "http://localhost/api/v1/articles/2")
        .assert_json_path("data.meta.state", "live");
    app.get("/api/v1/articles/2")
        .await
        .assert_ok()
        .assert_json_path("data.attributes.published", true);
}

#[tokio::test]
async fn an_action_with_an_id_404s_for_missing_or_scoped_out_resources() {
    let app = app();
    for (path, tenant) in [
        ("/api/v1/articles/99/-actions/publish", "1"),
        ("/api/v1/articles/abc/-actions/publish", "1"),
        // Article 3 belongs to user 2: the scope hides it from tenant 1.
        ("/api/v1/articles/3/-actions/publish", "1"),
    ] {
        app.post(path)
            .header("x-role", "editor")
            .header("x-tenant", tenant)
            .await
            .assert_status(404)
            .assert_header("content-type", "application/vnd.api+json")
            .assert_json_path("errors.0.status", "404");
    }
}

#[tokio::test]
async fn an_action_error_is_a_json_api_error_document() {
    let app = app();
    app.post("/api/v1/articles/2/-actions/publish")
        .await
        .assert_status(403)
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("errors.0.status", "403");
    app.get("/api/v1/articles/2")
        .await
        .assert_json_path("data.attributes.published", false);
}

#[tokio::test]
async fn a_meta_response_has_only_top_level_meta() {
    let response = app().get("/api/v1/articles/-actions/stats").await;
    response
        .assert_ok()
        .assert_json_path("meta.total", 3)
        .assert_json_path("jsonapi.version", "1.0")
        .assert_json_missing_path("data");
}

#[tokio::test]
async fn an_empty_actions_prefix_puts_actions_below_the_resource() {
    let app = app();
    app.get("/api/v1/articles/1/preview")
        .await
        .assert_ok()
        .assert_json_path("data.id", "1")
        .assert_json_path("data.links.self", "http://localhost/api/v1/articles/1");
    // The routes registered before the prefix changed keep theirs.
    app.get("/api/v1/articles/-actions/stats").await.assert_ok();
}

#[tokio::test]
async fn resources_without_meta_leave_the_member_out() {
    let app = app();
    app.get("/api/v1/articles/2")
        .await
        .assert_ok()
        .assert_json_missing_path("data.meta");
    app.get("/api/v1/articles/1")
        .await
        .assert_json_path("data.meta.state", "live")
        .assert_json_path("data.meta.viewer", Value::Null);
}

#[tokio::test]
async fn action_links_follow_the_server_options() {
    let response = app_with(Server::new("/api/v1").links(false))
        .get("/api/v1/articles/-actions/published")
        .await;
    response
        .assert_ok()
        .assert_json_missing_path("data.0.links")
        .assert_json_missing_path("data.0.relationships.author.links")
        .assert_json_missing_path("links");
}

#[tokio::test]
async fn a_bad_include_answers_400_before_the_action_writes() {
    let app = app();
    app.post("/api/v1/articles/2/-actions/publish?include=comments")
        .header("x-role", "editor")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "include");
    app.get("/api/v1/articles/2")
        .await
        .assert_json_path("data.attributes.published", false);
}

#[tokio::test]
async fn an_action_with_an_id_checks_the_query_before_finding_the_model() {
    app()
        .post("/api/v1/articles/99/-actions/publish?limit=1")
        .header("x-role", "editor")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "limit");
}

#[tokio::test]
async fn a_collection_holds_each_resource_once() {
    app()
        .get("/api/v1/articles/-actions/repeated?include=author")
        .await
        .assert_ok()
        .assert_json_count_at("data", 2)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.1.id", "3")
        .assert_json_count_at("included", 2);
}

#[tokio::test]
async fn a_collection_writes_the_counts_with_count_asks_for() {
    // Article 1 has two comments and article 3 one; the repeated article 1 is one resource,
    // with its own count.
    app()
        .get("/api/v1/articles/-actions/repeated?withCount=remarks")
        .await
        .assert_ok()
        .assert_json_count_at("data", 2)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.remarks.meta.count", 2)
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.1.relationships.remarks.meta.count", 1);
}

#[tokio::test]
async fn a_resource_writes_the_counts_with_count_asks_for() {
    app()
        .get("/api/v1/articles/1/preview?withCount=remarks")
        .await
        .assert_ok()
        .assert_json_path("data.relationships.remarks.meta.count", 2);
}

#[tokio::test]
async fn a_bad_with_count_answers_400_before_the_action_writes() {
    let app = app();
    app.post("/api/v1/articles/2/-actions/publish?withCount=author")
        .header("x-role", "editor")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "withCount");
    app.get("/api/v1/articles/2")
        .await
        .assert_json_path("data.attributes.published", false);
}
