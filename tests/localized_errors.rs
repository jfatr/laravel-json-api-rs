//! Under another language, an error document keeps its `status`, `title` and `source`: only the
//! `detail` of a validation error follows the locale, for the built-in routes, a custom action
//! and an error that the service provider renders.

#![allow(missing_docs)]

mod common;
use common::*;
use laravel::Application;
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::{Method, Next, Request, Response, middleware};
use laravel::lang;
use laravel::testing::prelude::*;
use laravel_json_api::{ActionRequest, JsonApiResponse, MEDIA_TYPE, Server};
use serde_json::Value;

#[derive(Debug)]
struct Translations;

impl ServiceProvider for Translations {
    fn register(&self, app: &mut Registrar) {
        app.translations(laravel::embed!("tests/lang"));
    }
}

#[middleware]
async fn localize(request: Request, next: Next) -> Response {
    if let Some(locale) = request.header("x-locale") {
        lang::set_locale(locale);
    }
    next.run(request).await
}

fn localized_app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_providers(|providers| {
            providers.add(Translations);
            providers.add(laravel_json_api::service_provider());
        })
        .with_middleware(|middleware, _| {
            middleware.append(localize);
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server
                        .resource::<Post>()
                        .store::<StorePost>()
                        .update::<UpdatePost>()
                        .action(Method::POST, "check", |request: ActionRequest| async move {
                            request.request().validate::<StorePost>().await?;
                            Ok::<_, laravel_json_api::JsonApiError>(JsonApiResponse::meta(
                                serde_json::Map::new(),
                            ))
                        });
                    server.resource::<User>();
                    server.resource::<Comment>();
                });
                route.post(
                    "/plain",
                    async |request: Request| -> laravel::Result<&'static str> {
                        request.validate::<StorePost>().await?;
                        Ok("valid")
                    },
                );
            });
        })
        .create()
}

/// The error objects of `response`, in the order of their pointers.
fn errors(response: &laravel::testing::TestResponse) -> Vec<Value> {
    let mut errors = response.json()["errors"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("not an error document: {}", response.text()));
    errors.sort_by_key(|error| error["source"]["pointer"].to_string());
    errors
}

fn unprocessable(pointer: &str, detail: &str) -> Value {
    json!({
        "status": "422",
        "title": "Unprocessable Entity",
        "detail": detail,
        "source": { "pointer": pointer },
    })
}

#[tokio::test]
async fn a_translated_validation_error_points_at_the_same_member() {
    let app = localized_app();
    let document = json!({ "data": {
        "type": "posts",
        "attributes": { "title": "A title longer than twenty", "published": true },
    } });
    for (locale, title, view_count, author) in [
        (
            "en",
            "The title field must not be greater than 20 characters.",
            "The view count field is required.",
            "The author field is required.",
        ),
        (
            "es",
            "El campo título no debe superar los 20 caracteres.",
            "El campo número de vistas es obligatorio.",
            "El campo autor es obligatorio.",
        ),
    ] {
        let response = app
            .post("/api/v1/posts")
            .json(document.clone())
            .header("content-type", MEDIA_TYPE)
            .header("x-locale", locale)
            .await;
        assert_eq!(response.status(), 422, "{locale}: {}", response.text());
        assert_eq!(response.header("content-type"), Some(MEDIA_TYPE));
        assert_eq!(
            errors(&response),
            [
                unprocessable("/data/attributes/title", title),
                unprocessable("/data/attributes/viewCount", view_count),
                unprocessable("/data/relationships/author", author),
            ],
            "{locale}"
        );
    }
}

#[tokio::test]
async fn an_update_translates_only_the_detail() {
    let response = localized_app()
        .patch("/api/v1/posts/1")
        .json(json!({ "data": {
            "type": "posts",
            "id": "1",
            "attributes": { "title": "A title longer than twenty" },
        } }))
        .header("content-type", MEDIA_TYPE)
        .header("x-locale", "es")
        .await;
    assert_eq!(response.status(), 422, "{}", response.text());
    assert_eq!(
        errors(&response),
        [unprocessable(
            "/data/attributes/title",
            "El campo título no debe superar los 20 caracteres."
        )]
    );
}

#[tokio::test]
async fn an_action_and_a_rendered_framework_error_keep_their_pointers() {
    let app = localized_app();
    for path in ["/api/v1/posts/-actions/check", "/plain"] {
        let response = app
            .post(path)
            .json(json!({ "title": "Zig", "published": true, "author": 1 }))
            .header("content-type", MEDIA_TYPE)
            .header("accept", MEDIA_TYPE)
            .header("x-locale", "es")
            .await;
        assert_eq!(response.status(), 422, "{path}: {}", response.text());
        assert_eq!(
            errors(&response),
            [unprocessable(
                "/view_count",
                "El campo número de vistas es obligatorio."
            )],
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_crates_own_errors_do_not_depend_on_the_locale() {
    let app = localized_app();
    for path in [
        "/api/v1/posts/99",
        "/api/v1/posts?include=nope",
        "/api/v1/posts?limit=1",
        "/missing",
    ] {
        let mut documents = Vec::new();
        for locale in ["en", "es"] {
            let response = app
                .get(path)
                .header("accept", MEDIA_TYPE)
                .header("x-locale", locale)
                .await;
            assert_eq!(response.header("content-type"), Some(MEDIA_TYPE), "{path}");
            documents.push((response.status(), response.json()));
        }
        assert_eq!(documents[0], documents[1], "{path}");
        assert!(documents[0].1["errors"][0]["title"].is_string(), "{path}");
    }
}
