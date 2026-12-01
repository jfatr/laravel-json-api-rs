# laravel-json-api

[JSON:API](https://jsonapi.org/format/1.0/) servers for [laravel-rust](https://docs.rs/laravel-rust),
inspired by `laravel-json-api/laravel` and a fork of it.

You describe each `#[model]` as a resource type with a schema; the library registers the resource
routes on the framework's router and answers them with JSON:API documents: compound documents with
`included`, sparse fieldsets, filters, sorts, page-based pagination, relationship routes, validated
writes and error objects with `source.pointer`.

```toml
[dependencies]
laravel = { package = "laravel-rust", version = "0.1", features = ["database-sqlite"] }
laravel-json-api = { git = "…" }
```

Requires Rust 1.99 and laravel-rust 0.1.1 or later. The dependency on laravel-rust is a caret
requirement, so it combines with any 0.1.x application from 0.1.1 on.

## Example

```rust,ignore
use laravel::model::{BelongsTo, HasMany, model};
use laravel::routing::Router;
use laravel::validation::Sometimes;
use laravel_json_api::{Action, Filter, PagePagination, Resource, Schema, Server, to_many, to_one};

#[model]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub view_count: i64,
    pub published: bool,
    #[belongs_to]
    pub user: BelongsTo<User>,
    #[has_many]
    pub comments: HasMany<Comment>,
}

impl Resource for Post {
    const TYPE: &'static str = "posts";

    fn schema() -> Schema<Self> {
        Schema::new()
            // Every serialized column except the key is an attribute, in camel case.
            .hidden(["user_id"])
            .attribute("excerpt", |post: &Post| post.title.chars().take(20).collect::<String>().into())
            .relationship(to_one!("author", Post::user))
            .relationship(to_many!("comments", Post::comments))
            .filter(Filter::where_id_in())
            .filter(Filter::where_("published", Post::published))
            .filter(Filter::where_has("author", Post::user))
            .filter(Filter::search("search", |text| Post::title.contains(text)))
            .sortable(["title", "viewCount"])
            .default_sort("-id")
            .paginate(PagePagination::new(15).max_size(100))
            .max_depth(2)
    }

    async fn authorize(action: Action<'_, Self>, request: &laravel::http::Request) -> laravel::Result<bool> {
        Ok(match action {
            Action::Store | Action::Update(_) | Action::Destroy(_) => request.header("x-role") == Some("admin"),
            _ => true,
        })
    }

    fn scope(request: &laravel::http::Request, query: laravel::db::Builder<Self>) -> laravel::Result<laravel::db::Builder<Self>> {
        // Constrain every lookup: index, show, update, destroy and relationship routes.
        Ok(query)
    }
}

/// `POST /posts`: attributes and relationship ids, in snake case, validated and filled.
#[laravel::input(fills = Post)]
#[validate(anyone)]
pub struct StorePost {
    #[validate(required, max_length(255))]
    pub title: String,
    #[validate(required)]
    pub view_count: i64,
    #[validate(required)]
    pub published: bool,
    #[validate(required)]
    #[fill(column = "user_id")]
    pub author: i64,
}

/// `PATCH /posts/{id}`: `Sometimes` fields update only what the document sends.
#[laravel::input(fills = Post)]
#[validate(anyone)]
pub struct UpdatePost {
    #[validate(max_length(255))]
    pub title: Sometimes<String>,
}

pub fn routes(route: &mut Router) {
    Server::new("/api/v1").routes(route, |server| {
        server.resource::<Post>().store::<StorePost>().update::<UpdatePost>().destroy();
        server.resource::<User>();
        server.resource::<Comment>();
    });
}
```

That registers, under `/api/v1`:

| Route | Action |
| --- | --- |
| `GET /posts` | index: `include`, `fields[type]`, `sort`, `filter[..]`, `page[number]`, `page[size]` |
| `GET /posts/{id}` | show, with `include` and `fields` |
| `GET /posts/{id}/{relationship}` | the related resources, with `include` and `fields` |
| `GET /posts/{id}/relationships/{relationship}` | the relationship's linkage |
| `POST /posts` | store (opt-in with `store` or `store_with`) |
| `PATCH /posts/{id}` | update (opt-in with `update` or `update_with`) |
| `DELETE /posts/{id}` | destroy (opt-in with `destroy` or `destroy_with`) |

```http
GET /api/v1/posts?include=author,comments.author&fields[users]=name&sort=-viewCount&filter[published]=true&page[size]=2
```

```json
{
  "jsonapi": { "version": "1.0" },
  "data": [{
    "type": "posts", "id": "1",
    "attributes": { "title": "Rust", "viewCount": 10, "published": true, "excerpt": "Rust" },
    "relationships": {
      "author": { "links": { "self": "…/posts/1/relationships/author", "related": "…/posts/1/author" },
                  "data": { "type": "users", "id": "1" } },
      "comments": { "links": { … }, "data": [{ "type": "comments", "id": "1" }] }
    },
    "links": { "self": "http://localhost/api/v1/posts/1" }
  }],
  "included": [{ "type": "users", "id": "1", "attributes": { "name": "Ann" } }, …],
  "meta": { "page": { "currentPage": 1, "perPage": 2, "from": 1, "to": 2, "total": 3, "lastPage": 2 } },
  "links": { "first": "…", "next": "…", "last": "…" }
}
```

## How it works

- **Schemas** are built once per process from `Resource::schema` and cached by type.
- **Attributes** are the model's columns as its `Serialize` writes them, minus the key and the
  `hidden` fields, renamed with `Naming` (camel case by default), plus computed `attribute`s. A
  `#[serde(skip)]` field never leaves the server.
- **Relationships** wrap the model's relation methods. `to_one!` and `to_many!` read the relation
  field (`BelongsTo<T>`, `BelongsTo<Option<T>>`, `HasOne`, `HasMany`, `BelongsToMany`, …), so
  linkage is written for every relationship that is loaded and left out otherwise.
- **Includes** load one level at a time with `ModelList::load` — one query per relationship per
  level, never per row — and are validated against the relationships and `max_depth` (1 by
  default, as upstream). A resource reached by several paths is included once, with the linkage of
  every path merged, and a resource that is also primary data is never repeated in `included`
  (the fix of upstream issues #120, #124 and #254 that the PHP fork carries).
- **Filters** take typed columns and parse the query string text into the column's type, so a
  value that doesn't parse is a `400` naming `filter[name]` instead of a database error.
  `Filter::custom` receives the native `Builder<M>` for anything else.
- **Writes** check the document (`415` without the JSON:API content type, `409` for a type or id
  mismatch, `403` for client-generated ids), then flatten `data.attributes` and the relationship
  ids into the request input with `Request::transform_input`, and validate it with the framework's
  own `Request::validate::<I>()`. So `#[validate(..)]` rules, `authorize`, `Sometimes` and `Fill`
  behave exactly as in any other handler. Field errors come back as `422` error objects whose
  `source.pointer` is `/data/attributes/{name}` or `/data/relationships/{name}`.
- **Errors** are JSON:API error documents with the `application/vnd.api+json` content type. A
  `laravel::Error` keeps its status; a `5xx` is reported and says "Server Error" outside debug
  mode.
- **Links** are on by default; `Server::links(false)` turns every `links` member off (the
  `Location` header of a `201` is still sent), like `jsonapi.links` in the PHP fork.

## Compared with laravel-json-api (PHP)

| Feature | PHP | This crate |
| --- | --- | --- |
| Resource objects, `included`, sparse fieldsets | ✓ | ✓ |
| Include path validation, `maxDepth` | ✓ | ✓ |
| Filters `WhereIdIn`, `WhereIdNotIn`, `Where`, `WhereIn`, `WhereNotIn`, `WhereHas`, custom | ✓ | ✓ (`where_has` takes ids) |
| Sorts by attribute, custom sorts, default sort | ✓ | ✓ |
| Page pagination with meta and links | ✓ | ✓ |
| Cursor pagination | ✓ | — |
| Authorizers per action, including related/relationship reads | ✓ | ✓ (`Resource::authorize`) |
| `indexQuery` / `relatableQuery` scoping | ✓ | Partial: `Resource::scope` applies to every lookup of the type, not yet to included or related resources |
| Store / update / destroy with validation and `source.pointer` | ✓ | ✓ |
| Relationship writes (`PATCH`/`POST`/`DELETE …/relationships/x`) | ✓ | — |
| Linkage of an unloaded `belongs_to` from its foreign key | ✓ | — (linkage only when loaded) |
| `withCount` / countable relationships, meta per resource | ✓ | — |
| Polymorphic (`morph_to`) relationships | ✓ | — |
| Content negotiation on `Accept` (`406`) | ✓ | — (`415` on writes only) |
| Hash ids, soft deletes, field-level `readOnly`/`fillUsing` | ✓ | — (use the input type and `store_with`/`update_with`) |
| Multiple servers / versions | ✓ | ✓ (one `Server` per prefix) |

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The integration tests in `tests/` boot a laravel-rust application on in-memory SQLite and drive
it through the framework's test client.
