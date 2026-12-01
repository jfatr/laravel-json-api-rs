//! Index, show, includes, sparse fieldsets, filters, sorts, pagination and relationship routes.

mod common;
use common::*;
use laravel::testing::prelude::*;
use laravel_json_api::Server;
use serde_json::Value;

fn ids(document: &Value) -> Vec<&str> {
    document["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["id"].as_str().unwrap())
        .collect()
}

fn included(document: &Value) -> Vec<String> {
    document["included"]
        .as_array()
        .map(|resources| {
            resources
                .iter()
                .map(|resource| {
                    format!(
                        "{}:{}",
                        resource["type"].as_str().unwrap(),
                        resource["id"].as_str().unwrap()
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn index_serializes_resource_objects() {
    let app = app();
    let response = app.get("/api/v1/posts").await;
    response
        .assert_ok()
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("jsonapi.version", "1.0")
        .assert_json_path("data.0.type", "posts")
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.attributes.title", "Rust")
        .assert_json_path("data.0.attributes.viewCount", 10)
        .assert_json_path("data.0.attributes.excerpt", "Ru")
        .assert_json_path("data.0.links.self", "http://localhost/api/v1/posts/1")
        .assert_json_path(
            "data.0.relationships.author.links.related",
            "http://localhost/api/v1/posts/1/author",
        )
        .assert_json_missing_path("data.0.attributes.user_id")
        .assert_json_missing_path("data.0.attributes.userId")
        .assert_json_missing_path("data.0.attributes.id")
        .assert_json_missing_path("data.0.relationships.author.data")
        .assert_json_missing_path("included");
    assert_eq!(ids(&response.json()), ["1", "2", "3"]);
}

#[tokio::test]
async fn show_returns_one_resource_and_404s_for_missing_ids() {
    let app = app();
    app.get("/api/v1/posts/3")
        .await
        .assert_ok()
        .assert_json_path("data.id", "3")
        .assert_json_path("data.attributes.title", "Go");
    for path in ["/api/v1/posts/99", "/api/v1/posts/abc"] {
        app.get(path)
            .await
            .assert_status(404)
            .assert_header("content-type", "application/vnd.api+json")
            .assert_json_path("errors.0.status", "404");
    }
}

#[tokio::test]
async fn includes_build_a_compound_document_with_each_resource_once() {
    let app = app();
    let document = app
        .get("/api/v1/posts?include=author,comments.author")
        .await
        .assert_ok()
        .json();
    assert_eq!(
        included(&document),
        [
            "users:1",
            "users:2",
            "comments:1",
            "comments:2",
            "comments:3"
        ]
    );
    assert_eq!(
        document["data"][0]["relationships"]["author"]["data"]["id"],
        "1"
    );
    assert_eq!(
        document["data"][1]["relationships"]["comments"]["data"],
        serde_json::json!([])
    );
    let comment = &document["included"][2];
    assert_eq!(comment["relationships"]["author"]["data"]["id"], "2");
    assert!(comment["relationships"]["post"].get("data").is_none());
}

#[tokio::test]
async fn primary_data_never_repeats_in_included() {
    let app = app();
    let document = app
        .get("/api/v1/posts/1?include=comments.post")
        .await
        .assert_ok()
        .json();
    assert_eq!(document["data"]["id"], "1");
    assert_eq!(included(&document), ["comments:1", "comments:2"]);
    assert_eq!(
        document["included"][0]["relationships"]["post"]["data"]["id"],
        "1"
    );
}

#[tokio::test]
async fn include_paths_are_validated_against_relationships_and_depth() {
    let app = app();
    for (path, parameter) in [
        ("/api/v1/posts?include=secrets", "include"),
        ("/api/v1/posts?include=comments.post.author", "include"),
        ("/api/v1/users?include=posts.author", "include"),
    ] {
        app.get(path)
            .await
            .assert_status(400)
            .assert_json_path("errors.0.source.parameter", parameter);
    }
}

#[tokio::test]
async fn sparse_fieldsets_limit_attributes_and_relationships() {
    let app = app();
    let document = app
        .get("/api/v1/posts/1?include=author&fields[posts]=title,author&fields[users]=name")
        .await
        .assert_ok()
        .json();
    let attributes = document["data"]["attributes"].as_object().unwrap();
    assert_eq!(attributes.keys().collect::<Vec<_>>(), ["title"]);
    let relationships = document["data"]["relationships"].as_object().unwrap();
    assert_eq!(relationships.keys().collect::<Vec<_>>(), ["author"]);
    assert!(document["included"][0].get("relationships").is_none());
    for query in [
        "fields[posts]=password",
        "fields[ghosts]=title",
        "fields=title",
    ] {
        app.get(format!("/api/v1/posts?{query}"))
            .await
            .assert_status(400);
    }
}

#[tokio::test]
async fn filters_narrow_the_index() {
    let app = app();
    for (query, expected) in [
        ("filter[published]=true", vec!["1", "3"]),
        ("filter[published]=false", vec!["2"]),
        ("filter[id]=1,3", vec!["1", "3"]),
        ("filter[viewCount]=10,20", vec!["1", "3"]),
        ("filter[author]=2", vec!["3"]),
        ("filter[author][id]=1", vec!["1", "2"]),
        ("filter[search]=p", vec!["2"]),
        ("filter[search]=%25", vec![]),
    ] {
        let document = app
            .get(format!("/api/v1/posts?{query}"))
            .await
            .assert_ok()
            .json();
        assert_eq!(ids(&document), expected, "{query}");
    }
    app.get("/api/v1/posts?filter[secret]=1")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "filter");
    app.get("/api/v1/posts?filter[published]=maybe")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "filter[published]");
}

#[tokio::test]
async fn sorts_follow_the_request_and_fall_back_to_the_default() {
    let app = app();
    for (query, expected) in [
        ("", vec!["1", "2", "3"]),
        ("sort=-viewCount", vec!["2", "3", "1"]),
        ("sort=title", vec!["3", "2", "1"]),
        ("sort=-id", vec!["3", "2", "1"]),
    ] {
        let document = app
            .get(format!("/api/v1/posts?{query}"))
            .await
            .assert_ok()
            .json();
        assert_eq!(ids(&document), expected, "{query}");
    }
    app.get("/api/v1/posts?sort=body")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "sort");
}

#[tokio::test]
async fn pages_carry_meta_and_links() {
    let app = app();
    let document = app
        .get("/api/v1/posts?filter[published]=true&page[number]=1&page[size]=1")
        .await
        .assert_ok()
        .json();
    assert_eq!(ids(&document), ["1"]);
    assert_eq!(
        document["meta"]["page"],
        serde_json::json!({ "currentPage": 1, "perPage": 1, "from": 1, "to": 1, "total": 2, "lastPage": 2 })
    );
    let next = document["links"]["next"].as_str().unwrap();
    assert!(
        next.starts_with("http://localhost/api/v1/posts?filter%5Bpublished%5D=true&"),
        "{next}"
    );
    assert!(
        next.ends_with("page%5Bnumber%5D=2&page%5Bsize%5D=1"),
        "{next}"
    );
    assert!(document["links"].get("prev").is_none());

    let document = app
        .get("/api/v1/posts?page[number]=2")
        .await
        .assert_ok()
        .json();
    assert_eq!(ids(&document), ["3"]);
    assert_eq!(document["meta"]["page"]["perPage"], 2);

    for query in [
        "page[size]=0",
        "page[size]=51",
        "page[number]=x",
        "page[offset]=1",
    ] {
        app.get(format!("/api/v1/posts?{query}"))
            .await
            .assert_status(400);
    }
    app.get("/api/v1/users?page[number]=1")
        .await
        .assert_status(400);
}

#[tokio::test]
async fn related_routes_return_the_related_resources() {
    let app = app();
    app.get("/api/v1/posts/3/author")
        .await
        .assert_ok()
        .assert_json_path("data.type", "users")
        .assert_json_path("data.id", "2")
        .assert_json_path("links.self", "http://localhost/api/v1/posts/3/author");
    let document = app
        .get("/api/v1/posts/1/comments?include=author")
        .await
        .assert_ok()
        .json();
    assert_eq!(ids(&document), ["1", "2"]);
    assert_eq!(included(&document), ["users:2", "users:1"]);
    app.get("/api/v1/posts/2/comments")
        .await
        .assert_ok()
        .assert_json_path("data", serde_json::json!([]));
    app.get("/api/v1/posts/1/secrets").await.assert_status(404);
    app.get("/api/v1/posts/1/comments?include=secrets")
        .await
        .assert_status(400);
}

#[tokio::test]
async fn relationship_routes_return_linkage() {
    let app = app();
    app.get("/api/v1/posts/1/relationships/author")
        .await
        .assert_ok()
        .assert_json_path("data", serde_json::json!({ "type": "users", "id": "1" }))
        .assert_json_path("links.related", "http://localhost/api/v1/posts/1/author");
    app.get("/api/v1/users/2/relationships/posts")
        .await
        .assert_ok()
        .assert_json_path("data", serde_json::json!([{ "type": "posts", "id": "3" }]));
}

#[tokio::test]
async fn relationship_routes_validate_their_parameters() {
    let app = app();
    app.get("/api/v1/posts/1/relationships/author?include=author")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "include");
    app.get("/api/v1/posts/1/relationships/author?fields[users]=password")
        .await
        .assert_status(400)
        .assert_json_path("errors.0.source.parameter", "fields[users]");
    app.get("/api/v1/posts/1/relationships/author?fields[users]=name")
        .await
        .assert_ok();
}

#[tokio::test]
async fn accept_must_allow_the_media_type_without_parameters() {
    let app = app();
    app.get("/api/v1/posts")
        .header("accept", "application/vnd.api+json; ext=bulk")
        .await
        .assert_status(406)
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("errors.0.source.header", "Accept");
    for accept in [
        "application/vnd.api+json",
        "*/*",
        "application/vnd.api+json; ext=bulk, application/vnd.api+json",
    ] {
        app.get("/api/v1/posts")
            .header("accept", accept)
            .await
            .assert_ok();
    }
}

#[tokio::test]
async fn framework_errors_are_json_api_when_json_api_is_the_preferred_type() {
    let app = app();
    app.get("/api/v1/ghosts")
        .header("accept", "application/vnd.api+json")
        .await
        .assert_status(404)
        .assert_header("content-type", "application/vnd.api+json")
        .assert_json_path("errors.0.status", "404");
    // As the PHP fork's ExceptionParser: neither the path nor a less preferred type decides.
    for accept in ["text/html", "text/html, application/vnd.api+json;q=0.5"] {
        let response = app.get("/api/v1/ghosts").header("accept", accept).await;
        response.assert_status(404);
        assert_ne!(
            response.header("content-type"),
            Some("application/vnd.api+json"),
            "{accept}"
        );
    }
}

#[tokio::test]
async fn single_resource_routes_reject_sort_and_page() {
    let app = app();
    for (path, parameter) in [
        ("/api/v1/posts/1?sort=title", "sort"),
        ("/api/v1/posts/1/comments?page[number]=1", "page"),
        ("/api/v1/posts/1/relationships/comments?sort=id", "sort"),
    ] {
        app.get(path)
            .header("x-role", "admin")
            .await
            .assert_status(400)
            .assert_json_path("errors.0.source.parameter", parameter);
    }
}

#[tokio::test]
async fn authorization_and_scope_apply_to_reads() {
    let app = app();
    app.get("/api/v1/posts/1/relationships/comments")
        .await
        .assert_status(403)
        .assert_json_path("errors.0.status", "403");
    app.get("/api/v1/posts/1/relationships/comments")
        .header("x-role", "admin")
        .await
        .assert_ok();
    let document = app
        .get("/api/v1/posts")
        .header("x-tenant", "2")
        .await
        .assert_ok()
        .json();
    assert_eq!(ids(&document), ["3"]);
    app.get("/api/v1/posts/1")
        .header("x-tenant", "2")
        .await
        .assert_status(404);
}

#[tokio::test]
async fn links_can_be_turned_off() {
    let app = app_with(Server::new("api/v1/").links(false));
    let document = app
        .get("/api/v1/posts?page[number]=1&include=author")
        .await
        .assert_ok()
        .json();
    let post = &document["data"][0];
    assert!(post.get("links").is_none());
    assert_eq!(
        post["relationships"],
        serde_json::json!({ "author": { "data": { "type": "users", "id": "1" } } })
    );
    assert!(document.get("links").is_none());
    assert!(document["meta"]["page"].is_object());
}
