# laravel-json-api

[JSON:API](https://jsonapi.org/format/1.0/) servers for [laravel-rust](https://docs.rs/laravel-rust),
inspired by `laravel-json-api/laravel` and a fork of it.

You describe each `#[model]` as a resource type with a schema; the library registers the resource
routes on the framework's router and answers them with JSON:API documents: compound documents with
`included`, sparse fieldsets, filters, sorts, page and cursor pagination, relationship routes, validated
writes and error objects with `source.pointer`.

```toml
[dependencies]
laravel = { package = "laravel-rust", version = "0.7", features = ["database-sqlite"] }
laravel-json-api = "0.7"
```

Requires Rust 1.99 and laravel-rust 0.7. The dependency on laravel-rust is a caret
requirement, so it combines with any 0.7.x application.

## Example

```rust,ignore
use laravel::model::{BelongsTo, BelongsToMany, HasMany, model};
use laravel::http::Method;
use laravel::model::update;
use laravel::routing::Router;
use laravel::validation::{Rule, Rules, Sometimes, ValidatesRequest};
use laravel_json_api::{
    Action, ActionRequest, Filter, JsonApiError, JsonApiResponse, PagePagination, RenameAll, Resource, Schema,
    Server, Sort, belongs_to_many, to_many, to_one,
};
use serde_json::{Map, json};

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
    #[belongs_to_many]
    pub tags: BelongsToMany<Tag>,
}

impl Resource for Post {
    const TYPE: &'static str = "posts";

    fn schema() -> Schema<Self> {
        Schema::new()
            // Every serialized column except the key is an attribute, in camel case.
            .serde_rename_all(RenameAll::None) // the struct has no #[serde(rename_all)]
            .hidden(["user_id"])
            .attribute("excerpt", |post: &Post| post.title.chars().take(20).collect::<String>().into())
            // A declared foreign key makes a relationship writable through
            // `PATCH/POST/DELETE /posts/{id}/relationships/{name}`; a `belongs_to` one also gets
            // its linkage from the column without loading the relation.
            .relationship(to_one!("author", Post::user, foreign_key = Post::user_id))
            // For a `#[belongs_to(owner_key = ..)]` relation, name the related column too:
            // `to_one!("editor", Post::editor, foreign_key = Post::editor_code, owner_key = User::code)`.
            .relationship(to_many!("comments", Post::comments, foreign_key = Comment::post_id).countable()) // ?withCount=comments
            // Likewise `local_key = Post::code` for a `#[has_many(local_key = ..)]` relation.
            .relationship(belongs_to_many!("tags", Post::tags))
            .filter(Filter::where_id_in())
            .filter(Filter::where_("published", Post::published))
            .filter(Filter::where_has("author", Post::user))
            .filter(Filter::search("search", |text| Post::title.contains(text)))
            .sortable(["title", "viewCount"])
            .sort(Sort::countable_as("commentsCount", "comments")) // ?sort=-commentsCount
            .default_sort("-id")
            .paginate(PagePagination::new(15).max_size(100))
            // or by cursor: .paginate(laravel_json_api::CursorPagination::new(15).max_limit(100))
            .max_depth(2)
            // Per-resource `meta`, like `JsonApiResource::meta($request)`; an empty map leaves it out.
            .meta(|post: &Post, _request| Map::from_iter([("popular".to_owned(), json!(post.view_count > 100))]))
    }

    async fn authorize(action: Action<'_, Self>, request: &laravel::http::Request) -> laravel::Result<bool> {
        // Decide from the logged-in user (`User` implements `laravel::auth::Authenticatable`),
        // never from a header or anything else the client sends.
        Ok(match action {
            Action::Store => request.authenticated().await?,
            // A post's author and comments are fixed by how they were created (`StorePost` pins
            // the author to the logged-in user; a comment belongs to the post it was written on):
            // nobody hands a post to another user or takes a comment from someone else's post.
            Action::UpdateRelationship(_, "author" | "comments")
            | Action::AttachRelationship(_, "comments")
            | Action::DetachRelationship(_, "comments") => false,
            Action::Update(post)
            | Action::Destroy(post)
            | Action::UpdateRelationship(post, _)
            | Action::AttachRelationship(post, _)
            | Action::DetachRelationship(post, _) => {
                let user: Option<User> = request.user().await?;
                user.is_some_and(|user| user.id == post.user_id)
            }
            _ => true,
        })
    }

    fn scope(request: &laravel::http::Request, query: laravel::db::Builder<Self>) -> laravel::Result<laravel::db::Builder<Self>> {
        // Constrain every lookup: index, show, update, destroy, relationship routes, and the
        // posts that an include or a related route reaches from another type.
        Ok(query)
    }
}

/// `POST /posts`: attributes and relationship ids, in snake case, validated and filled.
#[laravel::input(fills = Post)]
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

impl ValidatesRequest for StorePost {
    async fn authorize(request: &laravel::http::Request) -> laravel::Result<bool> {
        request.authenticated().await
    }

    // The author must be the logged-in user, so nobody creates a post in another user's name:
    // another id is a `422` pointing at `/data/relationships/author`.
    async fn rules(&self, request: &laravel::http::Request, rules: Rules) -> laravel::Result<Rules> {
        let user: Option<User> = request.user().await?;
        Ok(rules.field("author", [Rule::one_of(user.map(|user| user.id.to_string()))]))
    }
}

/// `PATCH /posts/{id}`: `Sometimes` fields update only what the document sends.
#[laravel::input(fills = Post)]
#[validate(anyone)]
pub struct UpdatePost {
    #[validate(max_length(255))]
    pub title: Sometimes<String>,
}

// Render the framework's own errors (invalid JSON body, 405, 404) as JSON:API error documents
// when the client prefers JSON:API, as the PHP fork's ExceptionParser does.
// Application::configure().with_providers(|providers| { providers.add(laravel_json_api::service_provider()); })

/// A custom action on one resource: the model comes found through `Resource::scope` (or a `404`).
async fn publish(request: ActionRequest, mut post: Post) -> Result<JsonApiResponse, JsonApiError> {
    // The handler authorizes the action itself, here as `PATCH /posts/{id}` would be.
    if !Post::authorize(Action::Update(&post), request.request()).await? {
        return Err(JsonApiError::forbidden());
    }
    // Check `include` and `fields` before writing: the encoder checks them only after.
    request.validate_query::<Post>()?;
    // Written and encoded in one transaction: a failed encoding (a related type's scope refusing
    // an include) rolls the write back and answers with its own status.
    let response = laravel::db::transaction(async |_| {
        update!(post { published: true }).await?;
        // Encoded as `show` encodes it: links, `include`, `fields` and per-resource meta.
        Ok(JsonApiResponse::resource(&request, post).await?)
    })
    .await?;
    Ok(response.with_meta(Map::from_iter([("published".to_owned(), json!(true))])))
}

pub fn routes(route: &mut Router) {
    Server::new("/api/v1").routes(route, |server| {
        server
            .resource::<Post>()
            .store::<StorePost>()
            .update::<UpdatePost>()
            .destroy()
            .update_relationships()
            .action_with_id(Method::POST, "publish", publish)
            .action(Method::GET, "count", |request: ActionRequest| async move {
                // An action runs its own queries: starting from `Resource::scope` keeps its rows.
                let total = Post::scope(request.request(), Post::query())?.count().await?;
                Ok(JsonApiResponse::meta(Map::from_iter([("total".to_owned(), json!(total))])))
            });
        // A write callback that also writes on another connection declares it, so a failure
        // after the write rolls that back too: `stores_on("name")` for the connection a create
        // stores the resource on, `writes_on(["audit"])` for further ones.
        // server.resource::<Post>().writes_on(["audit"]).store_with(create_and_audit);
        server.resource::<User>();
        server.resource::<Comment>();
        server.resource::<Tag>();
    });
}
```

That registers, under `/api/v1`:

| Route | Action |
| --- | --- |
| `GET /posts` | index: `include`, `fields[type]`, `sort`, `filter[..]`, `page[number]` and `page[size]` (or `page[after]`, `page[before]` and `page[limit]` with cursor pagination), `withCount` |
| `GET /posts/{id}` | show, with `include`, `fields` and `withCount` |
| `GET /posts/{id}/{relationship}` | the related resources, with `include`, `fields` and `withCount` |
| `GET /posts/{id}/relationships/{relationship}` | the relationship's linkage |
| `POST /posts` | store (opt-in with `store` or `store_with`) |
| `PATCH /posts/{id}` | update (opt-in with `update` or `update_with`) |
| `DELETE /posts/{id}` | destroy (opt-in with `destroy` or `destroy_with`) |
| `PATCH /posts/{id}/relationships/{relationship}` | replace the related resources: `204`, or `200` with the new linkage when it differs from the request (opt-in with `update_relationships`) |
| `POST /posts/{id}/relationships/{relationship}` | add to a to-many relationship, `204` (opt-in with `update_relationships`) |
| `DELETE /posts/{id}/relationships/{relationship}` | remove from a to-many relationship, `204` (opt-in with `update_relationships`) |
| `POST /posts/{id}/-actions/publish` | a custom action on one post (`action_with_id`) |
| `GET /posts/-actions/count` | a custom action on the type (`action`) |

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
  `hidden` fields, named after the Rust field with `Naming` (camel case by default), plus
  computed `attribute`s. A `#[serde(skip)]` field never leaves the server. A struct-wide
  `#[serde(rename_all = "…")]` is understood: declare it with
  `Schema::serde_rename_all(RenameAll::CamelCase)` (or `RenameAll::None` for a model without
  one), as the PHP package declares names in the schema. Undeclared, the rule is inferred from the
  serialized model and used only when the mapping is unambiguous; a model whose keys could belong
  to two columns (a `#[serde(skip)]` field next to another that a rule maps to its name) fails
  with an error asking for the declaration, and so does a declared rule that still leaves two
  fields under one key. A field-level `#[serde(rename = "…")]` is not supported on an exposed model: the
  framework doesn't publish the renamed key, so serving the model fails with an error naming
  the key it can't place, and two fields that end up under one key fail the same way. A field
  renamed to exactly another column's name can't be detected at all, so keep a value private
  with `#[serde(skip)]` on its own field (or `hidden`), never by renaming. Expose a value under
  another name with `Schema::attribute`.
- **Relationships** wrap the model's relation methods. `to_one!` and `to_many!` read the relation
  field (`BelongsTo<T>`, `BelongsTo<Option<T>>`, `HasOne`, `HasMany`, `BelongsToMany`, …), so
  linkage is written for every relationship that is loaded and left out otherwise.
- **Polymorphic relationships**: `morph_to!` exposes a `#[morph_to]` relation, whose related
  resource has the type each row's type column names, like the PHP package's `MorphTo`. The
  relation's `#[morph]` enum is the morph map: each variant's resource type is its model's
  `Resource::TYPE`, and the name the type column stores is the model's morph name
  (`#[model(morph = "..")]`, else the struct's name in snake case).

  ```rust,ignore
  #[morph]
  pub enum Bankable {
      Person(Person),
      Manager(Manager),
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

  // In `Bank::schema()`; leaving a variant out of the list doesn't compile.
  .relationship(morph_to!(
      "bankable",
      Bank::bankable,
      type_column = Bank::bankable_type,
      id_column = Bank::bankable_id,
      Bankable { Person, Manager }
  ))
  ```

  `include=bankable` loads each type with one query (plus the scope check below) and includes each
  resource under its own type; without it the linkage is read from the two columns. An include
  path below the relationship (`bankable.company`) is valid when one of the types accepts it, and
  applies to the resources of those types only; so are `include`, `fields` and `withCount` on the
  related resource route. A document that names a type the relationship doesn't list is a `422`.
  A write's validated input receives two fields, named after the relationship as the columns are:
  `bankable_type`, the morph name of the document's type, and `bankable_id` (both `null` for
  `null`). No attribute can set them. laravel-rust doesn't validate a `MorphType` field, so the
  input takes the name as text and a write callback (`store_with`, `update_with`) parses it:

  ```rust,ignore
  #[laravel::input(fills = Bank)]
  #[validate(authenticated)]
  pub struct StoreBank {
      #[validate(required)]
      pub iban: String,
      #[fill(skip)]
      pub bankable_type: Option<String>,
      pub bankable_id: Option<i64>,
  }

  async fn store_bank(input: StoreBank) -> laravel::Result<Bank> {
      let bankable_type = input.bankable_type.as_deref().and_then(MorphType::parse);
      create!(Bank { bankable_type, ..input }).await
  }
  ```

  With `update_relationships`, `PATCH …/relationships/bankable` sets both columns through the
  model's update, or to `NULL` for `null` when they are `Option`s (`403` otherwise). No foreign key
  keeps a polymorphic target from being deleted: declare the field `MorphTo<Option<Bankable>>`, so
  a row whose target is gone loads as `null` instead of failing the response. A row whose type
  column holds a name the enum doesn't list can't be read at all (laravel-rust fails the query).
  The inverse `#[morph_one]` and `#[morph_many]` relations have one related type, so `to_one!` and
  `to_many!` expose them, read-only. A to-many relationship that mixes types (the PHP package's
  `MorphToMany`) has no equivalent yet.
- **Countable relationships**: `.countable()` on a to-many relationship (it can't be counted by
  default, as upstream, and a to-one relationship never is) lets the implementation-specific `withCount` parameter name it, such as
  `?withCount=comments,tags` on the index, show, store, update and related resource routes. Each
  primary resource then carries the count in the relationship object's `meta`
  (`"comments": { "meta": { "count": 2 }, … }`); included resources aren't counted. A name that
  isn't a countable relationship is a `400` whose `source.parameter` is `withCount` ("Field foo is
  not countable."), and so is an empty entry (`withCount=comments,`), as upstream. The related resource and relationship routes of a countable relationship add
  the count to their top-level `meta` (the relationship route itself rejects `withCount` with a `400`), unless `.dont_count_in_relationship()` turns that off
  (`.always_count_in_relationship()` is the default). `.count_as("total")` names the meta member
  of that relationship instead of `count`: the PHP `countAs` renames the Eloquent attribute, which
  has no counterpart here, while the member's name is global there (`withCountMetaKey`). Counts
  run one `ModelList::load_count` query per relationship and follow the relation as its linkage
  and includes load it, under the related type's `Resource::scope` for the request: they count
  every related resource the scope's clauses keep, without the scope's order, offset or limit,
  as the framework's `load_count` does (a scope's limit applies to linkage and includes per
  parent). Models read from several
  connections, such as a custom action's answer, are counted and loaded on each one's own. Like
  upstream's eager loads, they're separate queries, so a write between them can make a count
  differ from the included or linked resources. `Sort::with_count("commentsCount", Post::comments)`
  (`SortWithCount`) and `Sort::countable("comments")` / `Sort::countable_as(name, "comments")`
  (`SortCountable`) order the index by a relation count (`Sort::with_count` counts the relation
  alone; `Sort::countable` counts what the related type's `Resource::scope` keeps, as its
  linkage shows); a `Sort::countable` sort also writes the
  count to each resource's relationship `meta`, as upstream's `SortCountable` loads it with
  `withCount`. That count is a column of the statement that orders the page, so it always agrees
  with the order, even with `withCount` naming the same relationship. The models are then read by
  key through the same query, so its eager loads run; one that a concurrent write deleted or
  moved out of the query in between drops from the page. The page is read twice because
  laravel-rust 0.7 can't add a column to a model query, nor run a model query's eager loads on
  rows another query read; with either, one statement could read the models and their counts.
  The statement orders by the count's alias (`json_api_count_<n>`, with more `_` if a column of
  the model starts with that), and the count is a subquery on the connection the index reads
  (where the parent type's scope and the sorts put it), so a count sort fails with a `500` when
  the related rows aren't there: the related type names another connection, or its scope moves
  its query. The count keeps the related scope's rows through a list of their keys, so a count
  sort also fails with a `500` when that scope has a limit or an offset (which would cut the list
  for every parent at once) or changes the query of a relation of a type to its own table, an
  order included (where the framework renames the table's columns inside the list), and doesn't
  support a scope grouping by
  a column other than the key. Every `Sort::countable` selects its count, so it works on a
  `distinct` index; `Sort::with_count`, like `Sort::custom`, orders by an expression it doesn't
  select, which PostgreSQL refuses there. The tests run on SQLite: the behaviour of count sorts
  on PostgreSQL and MySQL follows from those databases' rules, but isn't tested.
  A cursor reads each sorted value from a model column, so a cursor page sorted by either count
  is a `400` on `sort`. The relationship write routes reject `withCount` too, and their
  linkage answers carry no count.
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
  mode. Add `laravel_json_api::service_provider()` to the application so the errors the
  framework renders before a route's handler runs (a body that isn't JSON or is too large, a
  method a resource doesn't register, a path no route matches) are JSON:API documents too, as
  `ExceptionParser::renderer()` does in the PHP package. It decides as the fork's
  `ExceptionParser::isRenderable`: by default only when the request's most preferred `Accept`
  type is `application/vnd.api+json`; `service_provider().accepts_all()`, `.accepts_json()` and
  `.accept(|error, request| …)` widen it like `acceptsAll()`, `acceptsJson()` and `accept()`.
- **Content negotiation** follows JSON:API 1.0: any request whose `Content-Type` names the
  JSON:API media type with media type parameters is a `415`, and so is a write whose body isn't
  a JSON:API document; a request whose `Accept` lists the media type only with parameters is a
  `406`.
- **Request documents** are checked before validation: a `type` or `id` that doesn't match is a
  `409`, a client-generated id a `403`, a relationship member the schema doesn't declare a `400`,
  a related identifier of another type a `422` and one that names no resource the related scope
  shows a `404`, as the fork's spec validators do. A body that isn't a JSON object, or that holds
  both `data` and `errors`, is a `400` pointing at the whole document (`""`).
- **Relationship writes** (`update_relationships`) follow JSON:API 1.0 §Updating Relationships
  and the PHP package's `UpdateRelationship`, `AttachRelationship` and `DetachRelationship`
  actions. laravel-rust doesn't publish a relation's foreign key, so a relationship says how it
  is written: `belongs_to_many!` writes the join table through the relation's `attach` (which
  skips resources already linked) and `detach`. Like the PHP package, `attach` reads the linked
  rows and then inserts the missing ones, so two requests that link the same resource at the
  same time can both insert it: give the join table a unique key on its two columns
  (`table.unique(["post_id", "tag_id"])`) to keep links distinct (the losing request then fails
  with the database's error, which the crate doesn't turn into a success).
  `to_one!(.., foreign_key = Post::user_id)` sets the parent's column through the model's update
  (hooks, events, `updated_at`), to `NULL` for `null` when it is an `Option` (add
  `owner_key = User::code` for a `#[belongs_to(owner_key = ..)]` relation).
  `to_many!(.., foreign_key = Comment::post_id)` sets the related rows' column to the parent's
  key (add `local_key = Post::code` for a `#[has_many(local_key = ..)]` relation, which answers
  `403` while the parent's column is `NULL`), and to `NULL` for the rows it removes, as mass
  updates without hooks or events, on the rows of the relation. A relationship declared without
  one answers `403`, and so do `POST`/`DELETE` on a to-one relationship, removals that a
  non-`Option` column can't express, and a `PATCH` of a to-many relationship that holds
  resources the related scope hides (it can't be completely replaced).
  The document is checked like a write's relationship member (`422` for another type, `404` for
  a resource that doesn't exist or, to attach or replace, that the related scope hides), on the
  connection the relation queries. `DELETE` unlinks every requested resource that is linked,
  whether the related scope shows it or not, as the PHP package's detach does (its repository
  applies no `indexQuery`), and ignores the ones that no longer exist or aren't linked
  (JSON:API: they are already missing): it answers `204` either way, so it reveals nothing
  about hidden resources. The related scope decides only what a request sees; it never picks the
  rows or the connection a write changes. The resource is found through `Resource::scope`, each
  method is authorized with its own `Action`, and the write runs in a database transaction on
  the connection the resource was read from and the one its relation uses. In that transaction
  the write checks what it wrote: a `POST` or `PATCH` whose resource the relation still doesn't
  hold (a relation `filter` the row doesn't meet) or a `DELETE` whose resource it still holds answers
  `403` and rolls back, and `PATCH` reads the row back and answers `204` when the relationship
  holds exactly the requested resources, and `200` with the linkage the relationship route shows
  otherwise. Like `update` and `destroy`, and the PHP package, the write locks no rows: an
  application that changes keys concurrently locks them itself. A resource without
  `update_relationships` answers `405` on these routes.
- **Cursor pagination** (`CursorPagination`, as upstream's) pages with the framework's
  `cursor_paginate`: one query per page, no offset. The index orders by the requested (or
  default) sort and then by the key, descending unless `.ascending()` (`.without_key_sort()` drops
  it), so each sorted column must never be `NULL`. A repeated sort (`sort=id,-id`) or two sorts on
  one column (`posts.id` and `id`) is a `400` on `sort`; a sort on the qualified key counts as the
  key, and one on another table's `id` doesn't. A `Sort::column` on another table's column that the framework reads under
  the name of a column of the model (`user.id` is read as `user_id`) is a `400` on `sort` too. These `sort` checks apply only when the request pages by cursor:
  an `.only_when_requested()` index sorts an unpaginated request by them. A `Sort::custom` must order by columns, not expressions, and not by the key
  unless the pagination uses `.without_key_sort()`: the library can't see what it orders by.
  For the same reason, the orders a `Resource::scope` adds, which lead the cursor's ordering, must
  be the same for every request to the index and must order neither by the key (unless the
  pagination uses `.without_key_sort()`) nor by a column a sort orders by.
  Cursors are opaque, as upstream: `page[after]` takes the cursor of the `next` link and
  `page[before]` that of the `prev` link. Each wraps the framework's cursor with the index (the host
  and path it's mounted at, an outer route group's domain and prefix included), sort order (with the column each `Sort::column` orders by) and direction it belongs to, encrypted and authenticated with the application's `APP_KEY`
  (`laravel::crypt`) and written in URL-safe base64, so the application needs a key. `meta.page`
  holds `perPage`, `from`, `to`, `hasMore` and, with `.with_total()` or
  `.with_total_on_first_page()`, `total`; `links` hold `first`, `prev` and `next`, never `last`.
  `.with_after_key(..)`, `.with_before_key(..)` and `.with_limit_key(..)` rename the parameters,
  and `.max_limit(..)` bounds `page[limit]` (250 by default; a larger default is lowered to it).
  Differences with upstream: a cursor this index didn't write (another type, server, host,
  route group, sort order or direction; a scope's orders aren't part of it, see above), or one sent under the other name is a `400` naming the parameter (laravel-rust alone
  would answer the first page, and an upstream cursor can be edited by the client); `from` and
  `to` are `null` when no page lies in that direction; and a `page[before]` response links `next`
  too. When a request sends both cursors, `page[before]` wins, as upstream.
- **Single-resource routes** (show, related, relationship, store, update, destroy) reject `sort`
  and `page` with a `400`; only the index sorts and paginates.
- **Query parameter names** follow JSON:API 1.0: names made only of a-z are reserved for the
  specification, so one the crate doesn't know (`?limit=1`) is a `400`, and so is a name that
  isn't a legal member name (`?_x=1`); an implementation-specific name, with a character outside
  a-z (`?fooBar=1`, `?0=x`), is ignored. The PHP package ignores unknown names instead.
- **Includes and authorization**: as in laravel-json-api (and its fork), `include` does not
  consult `Action::ShowRelated` or `Action::ShowRelationship`; those guard their own routes.
  Whether a relationship can be included is decided in the schema: `.not_includable()` (the
  fork's `cannotEagerLoad()`) rejects include paths through it. The fork's per-request
  `hidden(fn($request))` has no equivalent yet.
- **Scoping related resources**: `Resource::scope` constrains the primary resources and, like
  `relatableQuery`, every related resource of its type that an include, a related route or a
  relationship route loads, so an include never shows a row the scope hides (another tenant's),
  and a write that links one answers `404`, as for a resource that doesn't exist.
  A to-many relationship loads only what the scope keeps; a to-one relationship is loaded and
  then checked against the scope, on the connection the post came from, with one more query
  (none when the scope adds no clause), so a `BelongsTo<Post>` that can't be empty still loads.
  The model is then left without a hidden post, so a computed attribute can't read it; its
  linkage reads `null` and it is left out of `included`. A to-one relation the application loads
  itself (a scope's `.with(..)`, a write callback) is checked too and, when hidden, unloaded from
  the model, which keeps its other relations, whatever the sparse fieldset asks for (`to_one!`
  sets `Relationship::unloads`); a to-many
  relation the application loads itself is checked for its linkage only, and so is the linkage a
  `belongs_to` with a declared `foreign_key` reads from an unloaded model. A scope that refuses
  the request (an error) refuses an empty relationship too, so the status never tells whether a
  resource is linked. A scope that reads the request body sees the document as sent when a
  write's related ids are checked, and the flattened input that validation reads once the
  response loads its includes. The scope belongs to the related type: a per-relationship
  `relatableQuery` on the parent schema has no equivalent yet.
- **Writes are atomic**: a create or an update writes the resource and builds its response in
  one transaction on the resource's connection, as upstream's model hydrator does, so a failure
  after the write (a scope refusing an include) rolls it back. A custom callback that creates the
  resource on another connection says so with `stores_on("name")` (which `store` follows too, and
  where a create's related ids are looked up), and one that also writes on other connections with
  `writes_on(["name"])`: each gets a nested transaction around the callback and the response. They
  commit one by one, so it isn't a two-phase commit. Both apply to the write routes registered
  after them.
- **Lost database connections**: laravel-rust runs a query once more when its connection drops,
  except inside a transaction. Creates, updates and relationship writes run in one, so a lost
  connection fails the request with a `500` and never applies the write twice. The built-in
  `destroy` deletes by key, which is safe to repeat. A `destroy_with` callback without `writes_on`
  and a custom action run in no transaction, so a write of theirs can be applied twice when the
  database committed it before the connection dropped: open a transaction around the ones that
  must not repeat.
- **Localization**: validation messages and field labels come in the request's language
  (`laravel::lang::set_locale`, `lang/*.json`), as the `detail` of each error. `status`, `title`
  and `source` don't depend on the language, and the crate's own details are in English.
- **Custom actions** (`action`, `action_with_id`) live under `-actions`, the prefix
  laravel-json-api's documentation registers them with (`->actions('-actions', ..)`);
  `actions_prefix("")` puts the actions registered after it right below the resource. The router
  matches the method with the path, as Laravel's does: an action takes its path for its own method
  only. Every other method reaches whatever route of the resource the path also matches, and a
  route of the same method gives the path to the action. With an empty prefix, a type action whose
  uri spells an id leaves `GET`, `HEAD` and the registered `PATCH` and `DELETE` to that resource,
  and a `POST` action with an id named like a relationship leaves `GET` to its related resource
  route, which a `GET` action takes. With the default prefix, `GET` on a one-segment type action
  that doesn't answer it (`/posts/-actions/search`) reaches the related resource route with
  `-actions` as the id: a `404` unless a resource has that id and a relationship that name. They
  negotiate the content type, read the body and check query parameter names as the built-in
  routes do, and their errors are JSON:API documents. The handler gets an `ActionRequest`
  (the framework's request, the query parameters and the server URL) and authorizes it itself,
  as an upstream controller action does. It runs its own queries too, so it starts them from
  `Resource::scope` (`Post::scope(request.request(), Post::query())?`) to keep the type's
  constraints; `action_with_id` finds its model through the scope. `JsonApiResponse::resource` and `::collection`
  (upstream's `DataResponse`) encode the answer with the request's `include` and `fields`,
  each resource once (a model passed twice keeps its first position);
  `::meta` (`MetaResponse`) carries top-level meta only; `.with_meta(..)` and `.with_links(..)`
  add top-level members. A handler that writes and answers with `resource` or `collection` calls
  `ActionRequest::validate_query::<R>()` for that type first, so a bad `include` is a `400`
  before anything is saved; a meta-only answer has nothing to check. Unlike the built-in writes,
  an action runs in no transaction: a handler whose answer can still fail after it writes (a
  related type's `Resource::scope` refusing an include) writes and encodes inside the framework's
  transaction on the connection the model lives on (`laravel::db::transaction` for the default
  one), and the `JsonApiError` it returns there keeps its status as the write rolls back.
- **Links** are on by default; `Server::links(false)` turns every `links` member off, those a custom action adds with `.with_links(..)` included (the
  `Location` header of a `201` is still sent), like `jsonapi.links` in the PHP fork.

## Compared with laravel-json-api (PHP)

| Feature | PHP | This crate |
| --- | --- | --- |
| Resource objects, `included`, sparse fieldsets | ✓ | ✓ |
| Include path validation, `maxDepth` | ✓ | ✓ |
| Filters `WhereIdIn`, `WhereIdNotIn`, `Where`, `WhereIn`, `WhereNotIn`, `WhereHas`, custom | ✓ | ✓ (`where_has` takes ids) |
| Sorts by attribute, custom sorts, default sort | ✓ | ✓ |
| Page pagination with meta and links | ✓ | ✓ |
| Cursor pagination | ✓ | ✓ (`CursorPagination`; cursors are encrypted and bound to the sort order, a foreign one is a `400`) |
| Authorizers per action, including related/relationship reads | ✓ | ✓ (`Resource::authorize`) |
| `indexQuery` / `relatableQuery` scoping | ✓ | ✓ `Resource::scope` applies to every lookup of the type the library makes, included and related resources too (a custom action's own queries start from it themselves); no per-relationship hook |
| Store / update / destroy with validation and `source.pointer` | ✓ | ✓ |
| Relationship writes (`PATCH`/`POST`/`DELETE …/relationships/x`) | ✓ | ✓ (`update_relationships`; `belongs_to_many!`, or a declared `foreign_key` for `belongs_to`, with `owner_key` when the relation has one, and `has_many`, with `local_key` when the relation has one) |
| Related identifiers in a request document checked for type (`422`) and existence (`404`) | ✓ | ✓ (existence under the related type's `Resource::scope`) |
| Linkage of an unloaded `belongs_to` from its foreign key | ✓ | ✓ with a declared `foreign_key` that holds the related key (otherwise, and with `owner_key`, linkage only when loaded); `null` when the related type's `Resource::scope` hides it |
| `withCount` / countable relationships (`countable`, `countAs`, `alwaysCountInRelationship`, `SortWithCount`, `SortCountable`) | ✓ | ✓ (`count_as` names the meta member; counts under the related type's `Resource::scope`; a count sort can't page by cursor) |
| Meta per resource (`JsonApiResource::meta`) | ✓ | ✓ (`Schema::meta`); per-resource `links` — |
| Custom actions (`$actions->post('search')`, `->withId()->post('publish')`) | ✓ | ✓ (`action`, `action_with_id`, under `-actions`; a handler that writes and answers with `resource`/`collection` calls `ActionRequest::validate_query::<R>()` first) |
| `DataResponse`, `MetaResponse`, `withMeta`, `withLinks` | ✓ | ✓ (`JsonApiResponse::resource`, `::collection`, `::meta`, `.with_meta`, `.with_links`) |
| Polymorphic to-one relationships (`MorphTo`) | ✓ | ✓ (`morph_to!`; the types come from the `#[morph]` enum; a write's input receives `{name}_type` and `{name}_id`) |
| Polymorphic to-many relationships that mix types (`MorphToMany`) | ✓ | — |
| Content negotiation (`415` with media type parameters, `406` on `Accept`) | ✓ | ✓ |
| Unknown reserved query parameters (`?limit=1`) answer `400` | — (ignored) | ✓ (JSON:API 1.0 MUST) |
| Framework errors rendered as JSON:API (`ExceptionParser::renderer()`) | ✓ | ✓ (`service_provider()`, with `.accepts_all()`, `.accepts_json()` and `.accept(..)` for `acceptsAll()`, `acceptsJson()` and `accept()`) |
| `canEagerLoad(closure)` / per-request `hidden($request)` on fields | ✓ | Partial: `not_includable()` only, fixed per schema |
| Hash ids, soft deletes, field-level `readOnly`/`fillUsing` | ✓ | — (use the input type and `store_with`/`update_with`) |
| Custom writes on other connections rolled back with the request | — (one transaction on the model's connection) | ✓ (`stores_on`, `writes_on`) |
| Attribute names declared per field (`Str::make('ticketNumber', column)`) | ✓ | Partial: names come from the Rust fields through `Naming`; the model's serde `rename_all` is declared with `serde_rename_all` |
| Multiple servers / versions | ✓ | ✓ (one `Server` per prefix) |
| Listing the registered resources and their pagination (`ServerRepository`, `schemas()`) | ✓ | ✓ (`Server::resources`) |

## Changelog

### Unreleased

- `Server::resources` lists the resources that a server registers, with their pagination, so a test of the
  application can check a rule over all of them, such as that no index returns every row by default.

### 0.7.0

- Requires Laravel Rust 0.7. Upgrade your application and this package together.

### 0.6.0

- Requires laravel-rust 0.5: the public API takes and returns laravel-rust types (models, query
  builders, routes), so an application moves to both together. The crate's API doesn't change.
- With laravel-rust 0.5, validation messages follow the request's language, and only the `detail`
  of an error changes with it.
- With laravel-rust 0.5, a `PATCH` whose input fills `updated_at` stores the time it sends, even
  when it equals the stored one; before, that case stored the current time.
- With laravel-rust 0.5, a query outside a transaction runs once more after a lost connection.
  The writes of the built-in routes stay safe; see "Lost database connections" for `destroy_with`
  and custom actions.

### 0.5.1

- Added `morph_to!`, `Relationship::morph_to` and `MorphTypes`: a polymorphic to-one relationship
  through a `#[morph_to]` relation, whose related resource has the type each row's type column
  names. It can be included, shown, filled on store and update, and replaced on its relationship
  route.
- Added `Relationship::related_types`, every type a relationship accepts. `related_type` returns
  the first of them.

### 0.5.0

- Requires laravel-rust 0.4. Its router matches the method with the path, as Laravel's does, so
  an action takes its path for its own method only and every other method reaches the resource's
  route on that path. With `actions_prefix("")`, a type action whose uri spells an id no longer
  answers `405` to `GET`, `HEAD`, `PATCH` and `DELETE /type/{id}`, which reach show, update and
  destroy, and an action with an id no longer hides the relationship route of the same name for
  the other methods. With the default prefix, `GET` on a type action's path that the action
  doesn't answer (`/type/-actions/search`) reaches the related resource route, a `404` instead of
  a `405`. `HEAD` reaches every `GET` route.
- The relationships of a custom action's answer that mixes models from several connections load
  and count through the framework, which now reads each model's relations on its own connection;
  the crate's own per-connection grouping is gone. No behaviour change.

### 0.4.1

- Parsing the query parameters allocates less: `include` and `withCount` drop repeated names
  without rescanning the list (a hash set past eight names), and `filter` and `page` are moved
  out of the parsed query instead of cloned. No behaviour change.

### 0.4.0

- Requires laravel-rust 0.3: the public API takes and returns laravel-rust types (models, query
  builders, routes), so an application moves to both together. No other change.

### 0.3.1

- docs.rs builds the documentation with the `sqlite` feature, so laravel-rust has a database
  driver to build with. No code change.

### 0.3.0

- Added `ResourceRoutes::stores_on` and `ResourceRoutes::writes_on`: the connections the write
  routes registered after them write on, each in a transaction around the write and its
  response. **Migration:** a `store_with` callback that creates the resource on another
  connection than the model declares must say `stores_on(..)`, and a `store_with`,
  `update_with` or `destroy_with` callback that also writes on other connections must say
  `writes_on([..])`; otherwise those writes are kept when the request fails after them, as in
  0.2.
- Added `Relationship::unloads` and `UnloadOne`: `to_one!` sets it, so a to-one resource the
  related type's `Resource::scope` hides is unloaded from the model, even when the application
  loaded it. A relationship built with `Relationship::to_one`, `belongs_to` or
  `belongs_to_owner_key` without it keeps such a resource in the model, as in 0.2.
- A related type's `Resource::scope` that returns an error now refuses an empty relationship too:
  an empty to-one in a response, and `data: null` or `data: []` in a relationship write.
- A scope that moves its query to another connection hides the rows of the connection checked.
- A relationship `PATCH` answers `204` when the relationship stores exactly the requested
  resources, even where the related scope keeps some of them out of the answer.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The integration tests in `tests/` boot a laravel-rust application on in-memory SQLite and drive
it through the framework's test client. The same tests run on PostgreSQL or MySQL when a server URL
is set, with the driver's feature and one thread (every test refreshes the one server database):

```sh
POSTGRES_URL=postgres://postgres:postgres@localhost/json_api \
    cargo test --features postgres -- --test-threads=1
MYSQL_URL=mysql://root:root@localhost/json_api \
    cargo test --features mysql -- --test-threads=1
```
