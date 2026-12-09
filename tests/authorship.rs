//! The README's store input: a post is created only in the logged-in user's name, checked by the
//! input's own rules against the session.

#![allow(missing_docs)]

mod common;
use common::{Comment, Post, User, migrations, seed};
use laravel::Application;
use laravel::auth::{Authenticatable, RememberToken, UserProvider};
use laravel::hash::PasswordHash;
use laravel::http::Request;
use laravel::testing::prelude::*;
use laravel::validation::{Rule, Rules, ValidatesRequest};
use laravel_json_api::Server;

const MEDIA_TYPE: &str = "application/vnd.api+json";

/// A logged-in user, with the id of a row of `users`.
#[derive(Clone, Authenticatable)]
struct Member {
    id: i64,
    password: Option<PasswordHash>,
    remember_token: Option<RememberToken>,
}

struct Members;

impl UserProvider for Members {
    type User = Member;

    async fn find(&self, id: &i64) -> laravel::Result<Option<Member>> {
        Ok(Some(member(*id)))
    }

    async fn find_for_login(&self, _: &str) -> laravel::Result<Option<Member>> {
        Ok(None)
    }

    async fn update_password(&self, _: &Member, _: &PasswordHash) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _: &Member, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

fn member(id: i64) -> Member {
    Member {
        id,
        password: None,
        remember_token: None,
    }
}

#[laravel::input(fills = Post)]
struct StoreOwnPost {
    #[validate(required, max_length(20))]
    title: String,
    #[validate(required)]
    view_count: i64,
    #[validate(required)]
    published: bool,
    #[validate(required)]
    #[fill(column = "user_id")]
    author: i64,
}

impl ValidatesRequest for StoreOwnPost {
    async fn authorize(request: &Request) -> laravel::Result<bool> {
        request.authenticated().await
    }

    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        let user: Option<Member> = request.user().await?;
        Ok(rules.field(
            "author",
            [Rule::one_of(user.map(|user| user.id.to_string()))],
        ))
    }
}

fn app() -> Application {
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", common::connection())
        .with_env("DATABASE_URL", common::url())
        .with_migrations(migrations())
        .refresh_database()
        .seed(common::fresh(seed))
        .with_services(|app| {
            app.instance(Members);
        })
        .with_auth(|auth, _| {
            auth.session::<Members>();
        })
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                Server::new("/api/v1").routes(route, |server| {
                    server.resource::<Post>().store::<StoreOwnPost>();
                    server.resource::<User>();
                    server.resource::<Comment>();
                });
            });
        })
        .create()
}

fn new_post(author: &str) -> serde_json::Value {
    json!({
        "data": {
            "type": "posts",
            "attributes": { "title": "Zig", "viewCount": 5, "published": true },
            "relationships": { "author": { "data": { "type": "users", "id": author } } }
        }
    })
}

#[tokio::test]
async fn a_user_cannot_create_a_post_in_another_users_name() {
    let app = app();
    app.post("/api/v1/posts")
        .acting_as(&member(1))
        .json(new_post("2"))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(422)
        .assert_json_path("errors.0.source.pointer", "/data/relationships/author");
    app.assert_database_missing("posts", json!({ "title": "Zig" }))
        .await;
}

#[tokio::test]
async fn a_user_creates_a_post_in_their_own_name() {
    let app = app();
    app.post("/api/v1/posts?include=author")
        .acting_as(&member(2))
        .json(new_post("2"))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(201)
        .assert_json_path("data.relationships.author.data.id", "2");
    app.assert_database_has("posts", json!({ "title": "Zig", "user_id": 2 }))
        .await;
}

#[tokio::test]
async fn a_guest_cannot_create_a_post() {
    app()
        .post("/api/v1/posts")
        .json(new_post("2"))
        .header("content-type", MEDIA_TYPE)
        .await
        .assert_status(403);
}
