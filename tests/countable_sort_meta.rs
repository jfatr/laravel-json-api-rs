//! A sort by a countable relationship writes the count it sorts by to the relationship's
//! `meta`, as laravel-json-api's `SortCountable` loads it with `withCount`, and reads that
//! count in the statement that orders the page.

mod common;
use common::*;
use laravel::db;
use laravel::testing::prelude::*;
use std::sync::{Arc, Mutex};

/// Record the SQL of every query the application runs from now on.
async fn record(app: &laravel::Application) -> Arc<Mutex<Vec<String>>> {
    let queries = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&queries);
    app.scope(async || {
        db::listen(move |query| recorded.lock().unwrap().push(query.sql.clone()));
    })
    .await;
    queries
}

/// The recorded queries that read the `comments` table.
fn comment_reads(queries: &Mutex<Vec<String>>) -> Vec<String> {
    queries
        .lock()
        .unwrap()
        .iter()
        .filter(|sql| sql.contains("comments"))
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_countable_sort_writes_the_count_to_the_relationship_meta() {
    let app = app();
    app.get("/api/v1/posts?sort=-comments")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 2)
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.1.relationships.comments.meta.count", 1)
        .assert_json_path("data.2.id", "2")
        .assert_json_path("data.2.relationships.comments.meta.count", 0);
}

#[tokio::test]
async fn a_countable_sort_reads_its_count_in_the_statement_that_orders_the_page() {
    let app = app();
    let queries = record(&app).await;
    app.get("/api/v1/posts?sort=-comments")
        .await
        .assert_status(200)
        .assert_json_path("data.0.relationships.comments.meta.count", 2);

    // One statement counts the comments, both to order the posts and to publish the count:
    // no later count query can disagree with the order.
    let reads = comment_reads(&queries);
    assert_eq!(reads.len(), 1, "{reads:#?}");
    assert!(reads[0].contains("json_api_count_0"), "{reads:#?}");
    assert!(reads[0].contains("order by"), "{reads:#?}");
    // The count appears once, ordered by its alias, so its bound values appear once too.
    assert_eq!(reads[0].matches("count(").count(), 1, "{reads:#?}");
    assert!(
        reads[0]
            .replace(['`', '"'], "")
            .contains("order by json_api_count_0 desc"),
        "{reads:#?}"
    );
}

#[tokio::test]
async fn a_countable_sort_applies_the_scope_window_once() {
    let app = app();
    app.get("/api/v1/posts?sort=-comments")
        .header("x-skip", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "3")
        .assert_json_path("data.0.relationships.comments.meta.count", 1)
        .assert_json_path("data.1.id", "2")
        .assert_json_path("data.1.relationships.comments.meta.count", 0)
        .assert_json_missing_path("data.2");
}

#[tokio::test]
async fn a_countable_sort_publishes_the_counts_of_each_page() {
    let app = app();
    app.get("/api/v1/posts?sort=-comments&page[number]=1&page[size]=2")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 2)
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.1.relationships.comments.meta.count", 1)
        .assert_json_path("meta.page.total", 3)
        .assert_json_path("meta.page.from", 1)
        .assert_json_path("meta.page.to", 2)
        .assert_json_path("meta.page.lastPage", 2);
    app.get("/api/v1/posts?sort=-comments&page[number]=2&page[size]=2")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "2")
        .assert_json_path("data.0.relationships.comments.meta.count", 0)
        .assert_json_path("meta.page.from", 3)
        .assert_json_path("meta.page.to", 3);
}

#[tokio::test]
async fn a_countable_sort_with_with_count_reads_the_count_once() {
    let app = app();
    let queries = record(&app).await;
    app.get("/api/v1/posts?sort=comments&withCount=comments")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "2")
        .assert_json_path("data.0.relationships.comments.meta.count", 0)
        .assert_json_path("data.2.id", "1")
        .assert_json_path("data.2.relationships.comments.meta.count", 2);

    let reads = comment_reads(&queries);
    assert_eq!(reads.len(), 1, "{reads:#?}");
}

#[tokio::test]
async fn a_countable_sort_keeps_the_scope_filters_and_other_sorts() {
    let app = app();
    app.get("/api/v1/posts?sort=-comments,title&filter[published]=true")
        .header("x-tenant", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 2)
        .assert_json_missing_path("data.1");
}

#[tokio::test]
async fn a_countable_sort_with_an_include_reads_the_included_resources() {
    let app = app();
    let document = app
        .get("/api/v1/posts?sort=-comments&include=comments")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .json();
    let linkage = &document["data"][0]["relationships"]["comments"]["data"];
    assert_eq!(linkage.as_array().map(Vec::len), Some(2), "{document:#}");
    assert_eq!(
        document["included"].as_array().map(Vec::len),
        Some(3),
        "{document:#}"
    );
}

#[tokio::test]
async fn a_countable_sort_pages_past_a_scope_limit() {
    let app = app();
    // The page's own limit replaces the scope's in the ordering statement; the models' read
    // keeps the whole page.
    app.get("/api/v1/posts?sort=-comments&page[number]=1&page[size]=2")
        .header("x-limit", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.1.id", "3")
        .assert_json_path("data.1.relationships.comments.meta.count", 1);
}

#[tokio::test]
async fn a_countable_sort_runs_the_scope_eager_loads() {
    let app = app();
    app.get("/api/v1/posts?sort=-comments")
        .header("x-with-author", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.author.data.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 2);
}

#[tokio::test]
async fn a_countable_sort_lists_the_related_scope_without_a_window() {
    let app = app();
    let queries = record(&app).await;
    app.get("/api/v1/posts?sort=-comments,title")
        .header("x-hide-commenter", "1")
        .await
        .assert_status(200)
        .assert_json_path("data.0.id", "1")
        .assert_json_path("data.0.relationships.comments.meta.count", 1);

    // The count keeps the scope's rows through a list of their keys, with no limit or offset,
    // which MySQL refuses in a list and which would cut the list for every post at once.
    let reads = comment_reads(&queries);
    assert_eq!(reads.len(), 1, "{reads:#?}");
    let statement = reads[0].to_lowercase();
    assert!(statement.contains(" in ("), "{statement}");
    assert!(!statement.contains("limit"), "{statement}");
    assert!(!statement.contains("offset"), "{statement}");
}
