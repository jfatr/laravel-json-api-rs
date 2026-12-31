//! Two comments hold post 1, and the third holds post 3. Checking distinct keys must
//! still hide every occurrence, even after a request whose scope kept all the posts.

#![allow(missing_docs)]

mod common;

use laravel::testing::prelude::*;
use serde_json::Value;

#[tokio::test]
async fn each_request_checks_every_copy_of_a_post() {
    let app = common::app();
    let path = "/api/v1/comments?sort=id&include=post&fields[comments]=post";
    app.get(path)
        .await
        .assert_ok()
        .assert_json_count_at("included", 2);

    let document = app
        .get(path)
        .header("x-tenant", "2")
        .await
        .assert_ok()
        .json();
    for index in [0, 1] {
        assert_eq!(
            document["data"][index]["relationships"]["post"].get("data"),
            Some(&Value::Null)
        );
    }
    assert_eq!(
        document["data"][2]["relationships"]["post"]["data"]["id"],
        "3"
    );
    assert_eq!(document["included"].as_array().unwrap().len(), 1);
    assert_eq!(document["included"][0]["id"], "3");
}
