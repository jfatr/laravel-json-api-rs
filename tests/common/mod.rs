#![allow(dead_code, missing_docs)]

use laravel::http::Request;
use laravel::model::{BelongsTo, HasMany, create, model};
use laravel::validation::Sometimes;
use laravel::{Application, db};
use laravel_json_api::{
    Action, Filter, PagePagination, Resource, Schema, Server, Sort, to_many, to_one,
};

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[has_many]
    pub posts: HasMany<Post>,
}

#[model]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub view_count: i64,
    pub published: bool,
    #[belongs_to]
    pub user: BelongsTo<User>,
    #[has_many]
    pub comments: HasMany<Comment>,
}

#[model]
pub struct Comment {
    pub id: i64,
    pub post_id: i64,
    pub user_id: i64,
    pub body: String,
    #[belongs_to]
    pub post: BelongsTo<Post>,
    #[belongs_to]
    pub user: BelongsTo<User>,
}

impl Resource for User {
    const TYPE: &'static str = "users";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["email"])
            .relationship(
                to_many!("posts", User::posts)
                    .countable()
                    .count_as("total")
                    .dont_count_in_relationship(),
            )
            .filter(Filter::search("name", |text| User::name.contains(text)))
    }
}

impl Resource for Post {
    const TYPE: &'static str = "posts";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["user_id"])
            .attribute("excerpt", |post: &Post| {
                post.title.chars().take(2).collect::<String>().into()
            })
            .relationship(to_one!("author", Post::user))
            .relationship(to_many!("comments", Post::comments).countable())
            .filter(Filter::where_id_in())
            .filter(Filter::where_("published", Post::published))
            .filter(Filter::where_in("viewCount", Post::view_count))
            .filter(Filter::where_has("author", Post::user))
            .filter(Filter::search("search", |text| Post::title.contains(text)))
            .sortable(["title", "viewCount"])
            .sort(Sort::with_count("commentsCount", Post::comments))
            .sort(Sort::countable("comments"))
            .default_sort("id")
            .paginate(PagePagination::new(2).max_size(50).only_when_requested())
            .max_depth(2)
    }

    async fn authorize(action: Action<'_, Self>, request: &Request) -> laravel::Result<bool> {
        Ok(match action {
            Action::Destroy(_) => request.header("x-role") == Some("admin"),
            Action::ShowRelationship(_, "comments") => request.header("x-role") == Some("admin"),
            _ => true,
        })
    }

    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        let query = match request
            .header("x-tenant")
            .and_then(|tenant| tenant.parse::<i64>().ok())
        {
            Some(user) => query.filter(Post::user_id.eq(user)),
            None => query,
        };
        // A scope may window the query itself: `x-skip` skips that many posts, and `x-limit`
        // keeps that many.
        let query = match request
            .header("x-skip")
            .and_then(|skip| skip.parse::<u64>().ok())
        {
            Some(skip) => query.limit(100).offset(skip),
            None => query,
        };
        let query = match request
            .header("x-limit")
            .and_then(|limit| limit.parse::<u64>().ok())
        {
            Some(limit) => query.limit(limit),
            None => query,
        };
        // And it may eager-load a relation, whose linkage the resource objects then show.
        Ok(if request.header("x-with-author").is_some() {
            query.with(Post::user)
        } else {
            query
        })
    }
}

impl Resource for Comment {
    const TYPE: &'static str = "comments";

    fn schema() -> Schema<Self> {
        Schema::new()
            .hidden(["post_id", "user_id"])
            // `countable` on a to-one relationship has no effect: only to-many ones count.
            .relationship(to_one!("post", Comment::post).countable())
            .relationship(to_one!("author", Comment::user))
    }

    /// Hides the comments of the user the `x-hide-commenter` header names. `x-comment-limit`
    /// windows the query, `x-comment-order` orders it, and `x-comment-db` moves it to the
    /// connection it names.
    fn scope(request: &Request, query: db::Builder<Self>) -> laravel::Result<db::Builder<Self>> {
        let query = match request
            .header("x-hide-commenter")
            .and_then(|user| user.parse::<i64>().ok())
        {
            Some(user) => query.filter(Comment::user_id.ne(user)),
            None => query,
        };
        let query = match request
            .header("x-comment-limit")
            .and_then(|limit| limit.parse::<u64>().ok())
        {
            Some(limit) => query.limit(limit),
            None => query,
        };
        let query = if request.header("x-comment-order").is_some() {
            query.order_by(Comment::body.desc())
        } else {
            query
        };
        Ok(match request.header("x-comment-db") {
            Some(connection) => query.connection(connection),
            None => query,
        })
    }
}

#[laravel::input(fills = Post)]
#[validate(anyone)]
pub struct StorePost {
    #[validate(required, max_length(20))]
    pub title: String,
    pub body: Option<String>,
    #[validate(required)]
    pub view_count: i64,
    #[validate(required)]
    pub published: bool,
    #[validate(required)]
    #[fill(column = "user_id")]
    pub author: i64,
}

#[laravel::input(fills = Post)]
#[validate(anyone)]
pub struct UpdatePost {
    #[validate(max_length(20))]
    pub title: Sometimes<String>,
    pub body: Sometimes<Option<String>>,
}

db::migrations!(pub fn migrations = "tests/migrations");

pub fn app() -> Application {
    app_with(Server::new("/api/v1"))
}

pub fn app_with(server: Server) -> Application {
    application(migrations(), seed, move |route| {
        server.routes(route, |server| {
            server
                .resource::<Post>()
                .store::<StorePost>()
                .update::<UpdatePost>()
                .destroy();
            server.resource::<User>();
            server.resource::<Comment>();
        });
    })
}

/// A test application on in-memory SQLite with `migrations`, seeded by `seed`, the crate's
/// service provider and the routes that `routes` registers.
pub fn application<S, F>(
    migrations: db::Migrations,
    seed: S,
    routes: impl FnOnce(&mut laravel::routing::Router) + 'static,
) -> Application
where
    S: FnOnce() -> F + Send + 'static,
    F: std::future::Future<Output = laravel::Result<()>> + Send + 'static,
{
    application_with(migrations, seed, routes, |_, _| {})
}

/// [`application`], with `configure` run on the configuration, such as to add a connection.
pub fn application_with<S, F>(
    migrations: db::Migrations,
    seed: S,
    routes: impl FnOnce(&mut laravel::routing::Router) + 'static,
    configure: impl FnOnce(&mut laravel::config::Config, &laravel::config::Env) + 'static,
) -> Application
where
    S: FnOnce() -> F + Send + 'static,
    F: std::future::Future<Output = laravel::Result<()>> + Send + 'static,
{
    Application::configure()
        .for_testing("./")
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_config(configure)
        .with_migrations(migrations)
        .refresh_database()
        .seed(seed)
        .with_providers(|providers| {
            providers.add(laravel_json_api::service_provider());
        })
        .with_routing(move |routing, _| {
            routing.routes(routes);
        })
        .create()
}

pub async fn seed() -> laravel::Result<()> {
    for (name, email) in [("Ann", "ann@example.com"), ("Bob", "bob@example.com")] {
        create!(User { name, email }).await?;
    }
    for (user_id, title, view_count, published) in [
        (1, "Rust", 10, true),
        (1, "PHP", 30, false),
        (2, "Go", 20, true),
    ] {
        create!(Post {
            user_id,
            title,
            body: None::<String>,
            view_count,
            published
        })
        .await?;
    }
    for (post_id, user_id, body) in [(1, 2, "Nice"), (1, 1, "Thanks"), (3, 1, "Hmm")] {
        create!(Comment {
            post_id,
            user_id,
            body
        })
        .await?;
    }
    Ok(())
}
