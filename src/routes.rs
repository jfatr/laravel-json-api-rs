//! Servers and the resource routes they register on the framework's router.

use crate::action::ActionRequest;
use crate::document::{JsonApiResponse, MEDIA_TYPE};
use crate::encoder;
use crate::error::JsonApiError;
use crate::negotiation;
use crate::pagination::{CursorPagination, CursorRequest, Pagination, Total, open, seal};
use crate::query::IncludeTree;
use crate::query::QueryParameters;
use crate::relationship::{BoxFuture, Linked, Mode, Relationship};
use crate::schema::{
    Action, Context, Naming, Resource, Schema, base_query, connection_of, key_of, parse_key,
    query_on, schema,
};
use laravel::axum::extract::Request as HttpRequest;
use laravel::db::{Builder, Decode, Expr, FromRow, Row, col};
use laravel::http::{IntoResponse, Method, Request, Response, StatusCode, header};
use laravel::model::{CreateBuilder, Fill, Model, UpdateBuilder};
use laravel::pagination::Paginator;
use laravel::routing::{Params, Router};
use laravel::validation::{InvalidInput, ValidatesRequest};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::{fmt, future::Future, marker::PhantomData, sync::Arc};

/// A JSON:API server: the URL path its resources live under, and its options.
///
/// ```ignore
/// pub fn routes(route: &mut Router) {
///     Server::new("/api/v1").routes(route, |server| {
///         server.resource::<Post>().store::<StorePost>().update::<UpdatePost>().destroy();
///         server.resource::<User>();
///     });
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Server {
    path: String,
    links: bool,
}

impl Server {
    /// A server whose resources live under `path`, such as `/api/v1`.
    pub fn new(path: impl Into<String>) -> Self {
        let path = path.into();
        let path = format!("/{}", path.trim_matches('/'));
        Self {
            path: if path == "/" { String::new() } else { path },
            links: true,
        }
    }

    /// Whether documents carry `links` members: the `self` link of each resource, the `self`
    /// and `related` links of each relationship, the pagination links and the top-level links a
    /// custom action adds with [`JsonApiResponse::with_links`]. On by default; the `Location`
    /// header of a `201` is sent either way.
    #[must_use]
    pub const fn links(mut self, links: bool) -> Self {
        self.links = links;
        self
    }

    /// Register the server's resource routes.
    pub fn routes(self, router: &mut Router, routes: impl FnOnce(&mut Resources<'_>)) {
        let server = Arc::new(self);
        let register = |router: &mut Router| {
            routes(&mut Resources {
                router,
                server: Arc::clone(&server),
                registered: Vec::new(),
            });
        };
        if server.path.is_empty() {
            register(router);
        } else {
            router.prefix(&server.path).group(register);
        }
    }

    /// The resources that `routes` registers, in its order, without adding a route to the
    /// application. Name the function that you pass to [`routes`](Self::routes), and a test can
    /// check a rule over all of them, such as that no index returns every row:
    ///
    /// ```ignore
    /// fn resources(server: &mut Resources<'_>) {
    ///     server.resource::<Post>();
    ///     server.resource::<Tag>();
    /// }
    ///
    /// for resource in Server::new("/api/v1").resources(resources) {
    ///     assert!(resource.default_page_size().is_some(), "{}", resource.kind());
    /// }
    /// ```
    pub fn resources(&self, routes: impl FnOnce(&mut Resources<'_>)) -> Vec<ResourceInfo> {
        let mut resources = Resources {
            router: &mut Router::default(),
            server: Arc::new(self.clone()),
            registered: Vec::new(),
        };
        routes(&mut resources);
        resources.registered
    }

    /// The server's URL as the request reached it: the origin and the request path without the
    /// `segments` that the route adds after the server's base (1 for `/posts`, 2 for
    /// `/posts/1`, …). Derived from the request, so a prefix of an outer route group stays.
    fn url(request: &Request, segments: usize) -> String {
        let mut path = request.path().trim_end_matches('/');
        for _ in 0..segments {
            path = path.rfind('/').map_or("", |slash| &path[..slash]);
        }
        format!("{}{path}", request.origin())
    }

    fn base_url(&self, request: &Request, segments: usize) -> Option<String> {
        self.links.then(|| Self::url(request, segments))
    }

    /// A custom action's response as the server's options allow it: without its top-level
    /// `links` when links are off, as the built-in routes leave them out.
    fn answer(&self, response: JsonApiResponse) -> JsonApiResponse {
        if self.links {
            response
        } else {
            response.without_links()
        }
    }
}

/// The `{id}` parameter of a route, read by name: a group the server is mounted under may
/// capture parameters of its own (`/tenants/{tenant}`), which a positional read would take.
#[derive(Deserialize)]
struct IdParameter {
    id: String,
}

/// The `{id}` and `{relationship}` parameters of a relationship route, read by name as
/// [`IdParameter`] reads `{id}`.
#[derive(Deserialize)]
struct RelationshipParameters {
    id: String,
    relationship: String,
}

/// Registers the resources of one [`Server`].
#[derive(Debug)]
pub struct Resources<'r> {
    router: &'r mut Router,
    server: Arc<Server>,
    registered: Vec<ResourceInfo>,
}

/// A resource that a [`Server`] registers, as [`Server::resources`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceInfo {
    kind: &'static str,
    pagination: Option<Pagination>,
}

impl ResourceInfo {
    /// The resource type, such as `posts`.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        self.kind
    }

    /// How the index paginates, or `None` when it always returns every resource.
    #[must_use]
    pub const fn pagination(&self) -> Option<&Pagination> {
        self.pagination.as_ref()
    }

    /// How many resources the index returns to a request without a `page` parameter, or `None`
    /// when it returns every one: the schema has no pagination, or paginates only when requested.
    #[must_use]
    pub fn default_page_size(&self) -> Option<u64> {
        self.pagination.as_ref()?.default_size()
    }
}

impl Resources<'_> {
    /// Register the read routes of `M`: the index and show routes, and the related resource and
    /// relationship routes of each relationship. Chain the write routes you want.
    pub fn resource<M: Resource>(&mut self) -> ResourceRoutes<'_, M> {
        let kind = M::TYPE;
        self.registered.push(ResourceInfo {
            kind,
            pagination: schema::<M>().pagination.clone(),
        });
        let server = &self.server;
        self.router.get(
            &format!("/{kind}"),
            with_server1(Arc::clone(server), |server, request: Request| async move {
                index::<M>(&server, &request).await
            }),
        );
        self.router.get(
            &format!("/{kind}/{{id}}"),
            with_server(
                Arc::clone(server),
                |server, Params(IdParameter { id }): Params<IdParameter>, request: Request| async move {
                    show::<M>(&server, &id, &request).await
                },
            ),
        );
        self.router.get(
            &format!("/{kind}/{{id}}/relationships/{{relationship}}"),
            with_server(
                Arc::clone(server),
                |server,
                 Params(RelationshipParameters {
                     id,
                     relationship: name,
                 }): Params<RelationshipParameters>,
                 request: Request| async move {
                    show_relationship::<M>(&server, &id, &name, &request).await
                },
            ),
        );
        self.router.get(
            &format!("/{kind}/{{id}}/{{relationship}}"),
            with_server(
                Arc::clone(server),
                |server,
                 Params(RelationshipParameters {
                     id,
                     relationship: name,
                 }): Params<RelationshipParameters>,
                 request: Request| async move {
                    show_related::<M>(&server, &id, &name, &request).await
                },
            ),
        );
        ResourceRoutes {
            router: &mut *self.router,
            server: Arc::clone(&self.server),
            writes: Arc::new(Writes::default()),
            actions_prefix: DEFAULT_ACTIONS_PREFIX.to_owned(),
            model: PhantomData,
        }
    }
}

/// Wrap a handler that receives the server and the request, so the route gets a JSON:API
/// response or error.
fn with_server1<F, Fut>(
    server: Arc<Server>,
    handler: F,
) -> impl Fn(HttpRequest) -> BoxFuture<'static, Response> + Clone
where
    F: Fn(Arc<Server>, Request) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<JsonApiResponse, JsonApiError>> + Send + 'static,
{
    move |request: HttpRequest| {
        let (server, handler) = (Arc::clone(&server), handler.clone());
        Box::pin(async move {
            match read_request(request).await {
                Ok(request) => respond(handler(server, request).await),
                Err(error) => error.into_response(),
            }
        })
    }
}

/// Like [`with_server1`], for a handler that also reads route parameters.
fn with_server<A, F, Fut>(
    server: Arc<Server>,
    handler: F,
) -> impl Fn(A, HttpRequest) -> BoxFuture<'static, Response> + Clone
where
    A: Send + 'static,
    F: Fn(Arc<Server>, A, Request) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<JsonApiResponse, JsonApiError>> + Send + 'static,
{
    move |parameters, request: HttpRequest| {
        let (server, handler) = (Arc::clone(&server), handler.clone());
        Box::pin(async move {
            match read_request(request).await {
                Ok(request) => respond(handler(server, parameters, request).await),
                Err(error) => error.into_response(),
            }
        })
    }
}

/// The framework's request, negotiated and with its body read by this crate rather than by
/// the framework's `Request` extractor, so a body that isn't JSON or is too large answers a
/// JSON:API error whatever the `Accept` header, as the PHP fork's `JsonDecoder` does.
async fn read_request(request: HttpRequest) -> Result<Request, JsonApiError> {
    let mut request = Request::from_http(request);
    negotiate(&request)?;
    request.load_input().await?;
    Ok(request)
}

/// Content negotiation for every route, as JSON:API 1.0 requires: `415 Unsupported Media Type`
/// when `Content-Type` names the JSON:API media type with media type parameters, and
/// `406 Not Acceptable` when `Accept` lists the JSON:API media type only with media type
/// parameters (a `q` weight is not one). No `Accept`, `*/*` or the plain media type pass.
fn negotiate(request: &Request) -> Result<(), JsonApiError> {
    if let Some(value) = request.header(header::CONTENT_TYPE)
        && let (media_type, true) = negotiation::content_type(value)
        && negotiation::is_json_api(media_type)
    {
        return Err(unsupported_media_type(format!(
            "The {MEDIA_TYPE} content type must not carry media type parameters."
        )));
    }
    let ranges = negotiation::accept_ranges(request.headers());
    let mut instances = ranges
        .iter()
        .filter(|range| negotiation::is_json_api(range.media_type))
        .peekable();
    if instances.peek().is_none() || instances.any(|range| !range.has_parameters) {
        return Ok(());
    }
    Err(JsonApiError::from_errors(
        StatusCode::NOT_ACCEPTABLE,
        [crate::ErrorObject::new(
            StatusCode::NOT_ACCEPTABLE,
            format!("The Accept header must allow the {MEDIA_TYPE} media type without parameters."),
        )
        .header("Accept")],
    ))
}

fn unsupported_media_type(detail: String) -> JsonApiError {
    JsonApiError::from_errors(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        [
            crate::ErrorObject::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, detail)
                .header("Content-Type"),
        ],
    )
}

fn respond(result: Result<JsonApiResponse, JsonApiError>) -> Response {
    match result {
        Ok(response) => response.into_response(),
        Err(error) => error.into_response(),
    }
}

type CreateFn<M, I> = Arc<dyn Fn(I) -> BoxFuture<'static, laravel::Result<M>> + Send + Sync>;
type UpdateFn<M, I> = Arc<dyn Fn(M, I) -> BoxFuture<'static, laravel::Result<M>> + Send + Sync>;
type DeleteFn<M> = Arc<dyn Fn(M) -> BoxFuture<'static, laravel::Result<()>> + Send + Sync>;

/// The routes of one resource type, to which the write routes are added. The routes are
/// registered as each method runs, so the value may be dropped at any point, and
/// [`stores_on`](Self::stores_on) and [`writes_on`](Self::writes_on) apply to the write routes
/// registered after them.
pub struct ResourceRoutes<'r, M> {
    router: &'r mut Router,
    server: Arc<Server>,
    writes: Arc<Writes>,
    actions_prefix: String,
    model: PhantomData<fn() -> M>,
}

/// Where the write routes' callbacks write: the connection a create stores the resource on, when
/// [`ResourceRoutes::stores_on`] names one, and the further connections they write on.
#[derive(Debug, Default, Clone)]
struct Writes {
    stores_on: Option<String>,
    also: Vec<String>,
}

/// The path segment custom actions live under, as laravel-json-api's documentation registers
/// them with `->actions('-actions', ..)`.
const DEFAULT_ACTIONS_PREFIX: &str = "-actions";

type ActionFn = Arc<dyn Fn(ActionRequest) -> ActionFuture + Send + Sync>;
type ActionWithIdFn<M> = Arc<dyn Fn(ActionRequest, M) -> ActionFuture + Send + Sync>;
type ActionFuture = BoxFuture<'static, Result<JsonApiResponse, JsonApiError>>;

impl<M> fmt::Debug for ResourceRoutes<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceRoutes")
            .field("server", &self.server)
            .field("stores_on", &self.writes.stores_on)
            .field("writes_on", &self.writes.also)
            .field("actions_prefix", &self.actions_prefix)
            .finish_non_exhaustive()
    }
}

impl<M: Resource> ResourceRoutes<'_, M> {
    /// Create the resource on the connection `connection` in the `POST` route registered after
    /// this call, instead of the one the model declares (else the default one): `store` creates
    /// the model there, and a [`store_with`](Self::store_with) callback says with this where it
    /// creates it. The type's routes must read there for the request, through the model's
    /// connection or its [`Resource::scope`] (such as a tenant's connection), so the `Location`
    /// of the created resource leads to it: otherwise the route fails before writing. The create, its response and the check of the document's related ids then
    /// run where the created resource and its relations live: the related ids are looked up
    /// where its relations will query, and the create and the response run in one transaction
    /// on `connection`.
    ///
    /// ```ignore
    /// server.resource::<Post>().stores_on("archive").store::<StorePost>();
    /// ```
    #[must_use = "ResourceRoutes applies it to the write routes registered after it"]
    pub fn stores_on(mut self, connection: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.writes).stores_on = Some(connection.into());
        self
    }

    /// The further connections the callbacks of the write routes registered after this call
    /// (`store`, `update`, `destroy` and their `_with` forms) write on, besides the resource's
    /// own. Each runs a transaction around the callback and the response, nested inside the
    /// resource's, so a failure after the callback, such as a related type's
    /// [`Resource::scope`] refusing an include, rolls back what the callback wrote there too:
    /// every query the request runs on a connection with an open transaction joins it. The
    /// transactions commit one by one, innermost first, so a commit that fails after another
    /// one committed can't undo it.
    ///
    /// ```ignore
    /// server.resource::<Post>().writes_on(["audit"]).store_with(create_and_audit);
    /// ```
    #[must_use = "ResourceRoutes applies it to the write routes registered after it"]
    pub fn writes_on(mut self, connections: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Arc::make_mut(&mut self.writes)
            .also
            .extend(connections.into_iter().map(Into::into));
        self
    }

    /// Register `POST /type`, which validates the document's attributes and relationships as
    /// `I` and creates the model by filling its columns from `I`.
    ///
    /// `I` is usually a `#[laravel::input(fills = Model)]` struct. Its field names are the
    /// snake-case attribute names, and a relationship's field holds the related id, or the list
    /// of ids of a to-many relationship. A polymorphic relationship
    /// ([`morph_to!`](crate::morph_to)) fills two fields, as its columns are named: `{name}_type`,
    /// the morph name of the related model, and `{name}_id`.
    #[allow(clippy::return_self_not_must_use)]
    pub fn store<I>(self) -> Self
    where
        I: DeserializeOwned + ValidatesRequest + Fill<M> + Send + 'static,
    {
        let connection = self.writes.stores_on.clone();
        self.store_with(move |input: I| {
            // `query` is `M::query()` without `stores_on`: the model's own connection.
            let create: CreateBuilder<M> = query_on::<M>(connection.as_deref()).create().into();
            create.fill(input)
        })
    }

    /// Register `POST /type`, which validates the document as `I` and creates the model with
    /// `create`. A `create` that writes the model on another connection than the one it declares
    /// says so with [`stores_on`](Self::stores_on), and one that writes on further connections
    /// with [`writes_on`](Self::writes_on), so a failure after it rolls those writes back.
    #[allow(clippy::return_self_not_must_use)]
    pub fn store_with<I, F, Fut>(self, create: F) -> Self
    where
        I: DeserializeOwned + ValidatesRequest + Send + 'static,
        F: Fn(I) -> Fut + Send + Sync + 'static,
        Fut: std::future::IntoFuture<Output = laravel::Result<M>> + Send + 'static,
        Fut::IntoFuture: Send,
    {
        let create: CreateFn<M, I> = Arc::new(move |input| {
            let future = create(input).into_future();
            Box::pin(future)
        });
        let writes = Arc::clone(&self.writes);
        self.router.post(
            &format!("/{}", M::TYPE),
            with_server1(Arc::clone(&self.server), move |server, request: Request| {
                let (create, writes) = (Arc::clone(&create), Arc::clone(&writes));
                async move { store::<M, I>(&server, request, create, &writes).await }
            }),
        );
        self
    }

    /// Register `PATCH /type/{id}`, which validates the document as `I` and updates the
    /// model by filling its columns from `I`. Use `Sometimes` fields for partial updates.
    #[allow(clippy::return_self_not_must_use)]
    pub fn update<I>(self) -> Self
    where
        I: DeserializeOwned + ValidatesRequest + Fill<M> + Send + 'static,
    {
        self.update_with(|mut model: M, input: I| async move {
            UpdateBuilder::new(&mut model).fill(input).await?;
            Ok(model)
        })
    }

    /// Register `PATCH /type/{id}`, which validates the document as `I` and updates the
    /// model with `update`, which returns the updated model. An `update` that also writes on
    /// other connections than the model's says so with [`writes_on`](Self::writes_on).
    #[allow(clippy::return_self_not_must_use)]
    pub fn update_with<I, F, Fut>(self, update: F) -> Self
    where
        I: DeserializeOwned + ValidatesRequest + Send + 'static,
        F: Fn(M, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<M>> + Send + 'static,
    {
        let update: UpdateFn<M, I> = Arc::new(move |model, input| Box::pin(update(model, input)));
        let writes = Arc::clone(&self.writes);
        self.router.patch(
            &format!("/{}/{{id}}", M::TYPE),
            with_server(
                Arc::clone(&self.server),
                move |server, Params(IdParameter { id }): Params<IdParameter>, request: Request| {
                    let (update, writes) = (Arc::clone(&update), Arc::clone(&writes));
                    async move {
                        update_resource::<M, I>(&server, &id, request, update, &writes).await
                    }
                },
            ),
        );
        self
    }

    /// Register `DELETE /type/{id}`, which deletes the row by its key.
    ///
    /// The delete is a query by key, so it doesn't dispatch the model's `Deleted` event. Use
    /// [`destroy_with`](Self::destroy_with) with `model.delete()` when the model has hooks.
    #[allow(clippy::return_self_not_must_use)]
    pub fn destroy(self) -> Self {
        self.destroy_with(|model: M| async move {
            base_query::<M>()
                .filter(M::META.key.eq(key_of(&model).clone()))
                .delete()
                .await?;
            Ok(())
        })
    }

    /// Register `DELETE /type/{id}`, which deletes the model with `delete`. A `delete` that also
    /// writes on other connections than the model's says so with
    /// [`writes_on`](Self::writes_on): it then runs in a transaction on each.
    ///
    /// Without `writes_on`, `delete` runs in no transaction, and laravel-rust runs a query outside
    /// a transaction once more when its connection drops: a `delete` whose writes must not repeat,
    /// such as one that also inserts a row, opens a transaction around them.
    #[allow(clippy::return_self_not_must_use)]
    pub fn destroy_with<F, Fut>(self, delete: F) -> Self
    where
        F: Fn(M) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<()>> + Send + 'static,
    {
        let delete: DeleteFn<M> = Arc::new(move |model| Box::pin(delete(model)));
        let writes = Arc::clone(&self.writes);
        self.router.delete(
            &format!("/{}/{{id}}", M::TYPE),
            with_server(
                Arc::clone(&self.server),
                move |server, Params(IdParameter { id }): Params<IdParameter>, request: Request| {
                    let (delete, writes) = (Arc::clone(&delete), Arc::clone(&writes));
                    async move { destroy::<M>(&server, &id, &request, delete, &writes).await }
                },
            ),
        );
        self
    }

    /// Register `PATCH`, `POST` and `DELETE /type/{id}/relationships/{relationship}`, which
    /// replace the related resources of a relationship, and add them to or remove them from a
    /// to-many relationship, as JSON:API 1.0 §Updating Relationships describes.
    ///
    /// Only relationships that declare how to write them can be changed: a `#[belongs_to]`
    /// relationship with its foreign key (`to_one!(.., foreign_key = ..)`), a `#[morph_to]` one
    /// (`morph_to!`), a `#[has_many]` one
    /// with the related model's foreign key (`to_many!(.., foreign_key = ..)`) and a
    /// `#[belongs_to_many]` one ([`belongs_to_many!`](crate::belongs_to_many)). Any other
    /// answers `403`, and so do `POST` and `DELETE` on a to-one relationship, and a `PATCH` of a
    /// to-many relationship that holds resources the related type's [`Resource::scope`] hides
    /// (it can't be completely replaced). To attach or replace, the related resources must exist
    /// and be visible through that scope (`404`). `DELETE` unlinks every requested resource that
    /// is linked, visible or not, as the PHP package's detach does, and ignores the ones that no
    /// longer exist or aren't linked (JSON:API 1.0: they are already missing), so its answer
    /// tells nothing about resources the scope hides.
    ///
    /// The write checks what it wrote, in the transaction: a `POST` or `PATCH` whose resource the
    /// relation still doesn't hold (a relation `filter` the row doesn't meet) or a `DELETE` whose
    /// resource it still holds answers `403` and rolls back. `PATCH` reads the row back in the transaction
    /// and answers `204` when the relationship holds exactly the requested resources, and `200`
    /// with its linkage, as the relationship route renders it, otherwise; `POST` and `DELETE`
    /// answer `204`. A `#[belongs_to]` write goes through the model's update (hooks, events,
    /// `updated_at`), a `#[has_many]` write is a mass update of the related rows (no hooks or
    /// events), and a `#[belongs_to_many]` write goes through the relation's `attach` and
    /// `detach`.
    ///
    /// Each write runs in a database transaction on the connection the resource was read from
    /// (the one its model declares, or one its [`Resource::scope`] picks) and on the one its
    /// relation queries the related model on; the related type's [`Resource::scope`] only decides
    /// what the request sees, and never picks the connection a write runs on. The resource is
    /// found and authorized before the transaction and no row is locked, as for `update` and
    /// `destroy`: an application that changes keys concurrently locks them itself.
    #[allow(clippy::return_self_not_must_use)]
    pub fn update_relationships(self) -> Self {
        let uri = format!("/{}/{{id}}/relationships/{{relationship}}", M::TYPE);
        let route = |mode: Mode| {
            with_server(
                Arc::clone(&self.server),
                move |server,
                      Params(RelationshipParameters {
                          id,
                          relationship: name,
                      }): Params<RelationshipParameters>,
                      request: Request| async move {
                    write_relationship::<M>(&server, &id, &name, &request, mode).await
                },
            )
        };
        let (replace, attach, detach) = (
            route(Mode::Replace),
            route(Mode::Attach),
            route(Mode::Detach),
        );
        self.router.patch(&uri, replace);
        self.router.post(&uri, attach);
        self.router.delete(&uri, detach);
        self
    }
}

impl<M: Resource> ResourceRoutes<'_, M> {
    /// Change the path segment that the custom actions registered after it live under,
    /// `-actions` by default (`/posts/-actions/search`), as `->actions($prefix, ..)` does in
    /// laravel-json-api; an empty prefix puts them right below the resource (`/posts/search`).
    ///
    /// The router matches the method with the path, as Laravel's does: an action takes its path
    /// for its own method only. Every other method reaches whatever route of the resource the
    /// path also matches, and a route of the same method gives the path to the action. With an
    /// empty prefix, a type action whose uri spells an id leaves `GET`, `HEAD` and the registered
    /// `PATCH` and `DELETE` to that resource, and a `POST` action with an id named like a
    /// relationship leaves `GET` to its related resource route, which a `GET` action takes.
    /// With the default prefix, `GET` on a one-segment type action that doesn't answer it
    /// (`/posts/-actions/search`) reaches the related resource route with `-actions` as the id:
    /// a `404` unless a resource has that id and a relationship that name.
    #[must_use]
    pub fn actions_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.actions_prefix = prefix.into().trim_matches('/').to_owned();
        self
    }

    /// Register a custom action on the resource type: `method /type/-actions/{uri}`, like
    /// `$actions->post('search')` in laravel-json-api. `uri` is one or more literal path
    /// segments, such as `search`.
    ///
    /// The route negotiates the content type, reads the body and checks the query parameter
    /// names as the built-in routes do, and every error is a JSON:API error document. The
    /// handler authorizes the request itself and answers with a [`JsonApiResponse`], such as
    /// [`JsonApiResponse::collection`]. It runs its own queries, too: to keep the type's
    /// [`Resource::scope`] (a tenant's rows), it starts them from
    /// `M::scope(request.request(), M::query())?`, as [`action_with_id`](Self::action_with_id)
    /// does for the model it receives. A handler that writes and answers with
    /// [`JsonApiResponse::resource`] or [`JsonApiResponse::collection`] calls
    /// [`ActionRequest::validate_query`] for that type first: those encoders check `include` and
    /// `fields` only when they encode, after the write. [`JsonApiResponse::meta`] reads neither.
    ///
    /// ```ignore
    /// server.resource::<Post>().action(Method::GET, "published", |request: ActionRequest| async move {
    ///     let posts = Post::scope(request.request(), Post::query())?
    ///         .filter(Post::published.eq(true))
    ///         .get()
    ///         .await?;
    ///     JsonApiResponse::collection(&request, posts).await
    /// });
    /// ```
    #[allow(clippy::return_self_not_must_use)]
    pub fn action<F, Fut>(self, method: Method, uri: &str, handler: F) -> Self
    where
        F: Fn(ActionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<JsonApiResponse, JsonApiError>> + Send + 'static,
    {
        let handler: ActionFn = Arc::new(move |request| Box::pin(handler(request)));
        let (path, segments) = self.action_path(false, uri);
        self.router.on(
            &[method],
            &path,
            with_server1(Arc::clone(&self.server), move |server, request: Request| {
                let handler = Arc::clone(&handler);
                async move {
                    let request = action_request(&server, request, segments)?;
                    handler(request)
                        .await
                        .map(|response| server.answer(response))
                }
            }),
        );
        self
    }

    /// Register a custom action on one resource: `method /type/{id}/-actions/{uri}`, like
    /// `$actions->withId()->post('publish')` in laravel-json-api. The handler receives the
    /// model, found through [`Resource::scope`] as the show route finds it: an id that names no
    /// resource the request may see is a `404` before the handler runs, once the query parameter
    /// names are checked. The handler authorizes the request itself, as [`action`](Self::action)
    /// says. A handler that writes and answers with [`JsonApiResponse::resource`] or
    /// [`JsonApiResponse::collection`] calls [`ActionRequest::validate_query`] for that type
    /// before writing; one that answers with [`JsonApiResponse::meta`] has nothing to check.
    ///
    /// The route runs the handler in no transaction, unlike the built-in writes. A handler whose
    /// answer can still fail after it writes, such as when a related type's [`Resource::scope`]
    /// refuses an include, writes and encodes inside the framework's transaction on the
    /// connection the model lives on (`laravel::db::transaction` for the default one): the
    /// [`JsonApiError`] it returns there comes back with its status as the write rolls back.
    ///
    /// ```ignore
    /// server.resource::<Post>().action_with_id(Method::POST, "publish", |request: ActionRequest, mut post: Post| async move {
    ///     if !Post::authorize(Action::Update(&post), request.request()).await? {
    ///         return Err(JsonApiError::forbidden());
    ///     }
    ///     request.validate_query::<Post>()?;
    ///     // A failed encoding rolls the write back and answers with its own status.
    ///     let response = laravel::db::transaction(async |_| {
    ///         update!(post { published: true }).await?;
    ///         Ok(JsonApiResponse::resource(&request, post).await?)
    ///     })
    ///     .await?;
    ///     Ok(response)
    /// });
    /// ```
    #[allow(clippy::return_self_not_must_use)]
    pub fn action_with_id<F, Fut>(self, method: Method, uri: &str, handler: F) -> Self
    where
        F: Fn(ActionRequest, M) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<JsonApiResponse, JsonApiError>> + Send + 'static,
    {
        let handler: ActionWithIdFn<M> =
            Arc::new(move |request, model| Box::pin(handler(request, model)));
        let (path, segments) = self.action_path(true, uri);
        self.router.on(
            &[method],
            &path,
            with_server(
                Arc::clone(&self.server),
                move |server, Params(IdParameter { id }): Params<IdParameter>, request: Request| {
                    let handler = Arc::clone(&handler);
                    async move {
                        // The query string is checked before the lookup, as `show` does.
                        let request = action_request(&server, request, segments)?;
                        let model = find::<M>(&id, request.request()).await?;
                        handler(request, model)
                            .await
                            .map(|response| server.answer(response))
                    }
                },
            ),
        );
        self
    }

    /// The route path of an action and how many segments it adds after the server's base.
    fn action_path(&self, with_id: bool, uri: &str) -> (String, usize) {
        let mut segments = vec![M::TYPE];
        if with_id {
            segments.push("{id}");
        }
        segments.extend(
            [self.actions_prefix.as_str(), uri]
                .into_iter()
                .flat_map(|part| part.split('/'))
                .filter(|segment| !segment.is_empty()),
        );
        (format!("/{}", segments.join("/")), segments.len())
    }
}

/// The request of a custom action, with its query parameters checked.
fn action_request(
    server: &Server,
    request: Request,
    segments: usize,
) -> Result<ActionRequest, JsonApiError> {
    let parameters = parameters(&request)?;
    let base_url = server.base_url(&request, segments);
    Ok(ActionRequest::new(request, parameters, base_url))
}

async fn authorize(
    allowed: impl Future<Output = laravel::Result<bool>>,
) -> Result<(), JsonApiError> {
    if allowed.await? {
        Ok(())
    } else {
        Err(JsonApiError::forbidden())
    }
}

fn parameters(request: &Request) -> Result<QueryParameters, JsonApiError> {
    QueryParameters::from_query(request.uri().query().unwrap_or_default())
}

/// The parameters of a route that answers one resource, its related resources or a
/// relationship: these routes neither sort nor paginate, so `sort` and `page` are a `400`, as
/// the PHP fork's single-resource query does.
fn single_parameters(request: &Request) -> Result<QueryParameters, JsonApiError> {
    let parameters = parameters(request)?;
    if !parameters.sort.is_empty() {
        return Err(JsonApiError::bad_parameter(
            "sort",
            "This route does not support sorting.",
        ));
    }
    if !parameters.page.is_empty() {
        return Err(JsonApiError::bad_parameter(
            "page",
            "This route is not paginated.",
        ));
    }
    Ok(parameters)
}

async fn find<M: Resource>(id: &str, request: &Request) -> Result<M, JsonApiError> {
    let key = parse_key::<M>(id).ok_or_else(JsonApiError::not_found)?;
    M::scope(request, base_query::<M>())?
        .filter(M::META.key.eq(key))
        .first()
        .await?
        .ok_or_else(JsonApiError::not_found)
}

pub(crate) fn document(data: Value, included: Vec<Value>) -> Map<String, Value> {
    let mut document = Map::new();
    document.insert("data".to_owned(), data);
    if !included.is_empty() {
        document.insert("included".to_owned(), Value::Array(included));
    }
    document
}

async fn index<M: Resource>(
    server: &Server,
    request: &Request,
) -> Result<JsonApiResponse, JsonApiError> {
    let parameters = parameters(request)?;
    let (mut context, tree) =
        Context::for_request::<M>(request, &parameters, server.base_url(request, 1))?;
    authorize(M::authorize(Action::Index, request)).await?;
    let schema = schema::<M>();

    let mut query = M::scope(request, base_query::<M>())?;
    for (name, value) in &parameters.filter {
        let filter = schema
            .filters
            .iter()
            .find(|filter| filter.name == *name)
            .ok_or_else(|| {
                JsonApiError::bad_parameter(
                    "filter",
                    format!("Filter parameter {name} is not allowed."),
                )
            })?;
        query = filter.apply(query, value)?;
    }
    let sorts = if parameters.sort.is_empty() {
        &schema.default_sort
    } else {
        &parameters.sort
    };
    // The cursor page the request asks for, if any: the sort checks below exist for
    // `cursor_paginate` alone, so an index that pages by cursor only when asked skips them.
    let cursor_request = match &schema.pagination {
        Some(Pagination::Cursor(pagination)) => pagination.resolve(&parameters.page)?,
        _ => None,
    };
    let cursor_paginated = cursor_request.is_some();
    // The column each sort fills in a row, by the name the row holds it under: `cursor_paginate`
    // refuses two orders a row holds under one name.
    let mut ordered: Vec<(&str, String)> = Vec::new();
    // Whether a sort orders by the model's own key, which then needs no tie-breaker.
    let mut key_sorted = false;
    // The ordering a cursor is sealed for: each sort's direction, name and, for a column sort,
    // the column it orders by, so remapping a sort to another column refuses its old cursors.
    let mut order = Vec::with_capacity(sorts.len());
    // The relationships the page is sorted by the count of, in the order of their aliases.
    let mut sorted_relationships: Vec<(&str, &crate::Relationship<M>)> = Vec::new();
    for (index, field) in sorts.iter().enumerate() {
        let sort = schema
            .sorts
            .iter()
            .find(|sort| sort.name == field.name)
            .ok_or_else(|| {
                JsonApiError::bad_parameter(
                    "sort",
                    format!("Sort parameter {} is not allowed.", field.name),
                )
            })?;
        // A cursor reads the value of each sorted column from the last row: a count is no
        // column of the model.
        if cursor_paginated && sort.by_count {
            return Err(JsonApiError::bad_parameter(
                "sort",
                format!(
                    "Sort parameter {} can't page by cursor: it orders by a relationship count.",
                    field.name
                ),
            ));
        }
        // A repeated name orders its column twice, whatever the sort orders by.
        if cursor_paginated && sorts[..index].iter().any(|seen| seen.name == field.name) {
            return Err(JsonApiError::bad_parameter(
                "sort",
                format!("Sort parameter {} is repeated.", field.name),
            ));
        }
        let direction = if field.descending { "-" } else { "" };
        order.push(match &sort.column {
            Some(column) => format!("{direction}{}={column}", field.name),
            None => format!("{direction}{}", field.name),
        });
        if let Some(source) = &sort.column {
            let own = own_column::<M>(source);
            if own == Some(M::META.key.name()) {
                key_sorted = true;
            }
            let column = row_column::<M>(source);
            // The framework reads another table's column under an alias; one that names a column
            // of the model shadows it in every row, so no ordering pages by it.
            if cursor_paginated
                && own.is_none()
                && M::META.columns.iter().any(|model| model.name == column)
            {
                return Err(JsonApiError::bad_parameter(
                    "sort",
                    format!(
                        "Sort parameter {} can't page by cursor: its column is read as {column}, a column of {}.",
                        field.name,
                        M::TYPE
                    ),
                ));
            }
            if cursor_paginated
                && let Some((other, _)) = ordered.iter().find(|(_, seen)| *seen == column)
            {
                return Err(JsonApiError::bad_parameter(
                    "sort",
                    format!(
                        "Sort parameters {other} and {} order by the same column.",
                        field.name
                    ),
                ));
            }
            ordered.push((&field.name, column));
        }
        // A sort by a relationship's count orders by the count the ordering statement selects
        // once, under an alias, so the expression and its bound values appear once
        // (PostgreSQL's `distinct` refuses an order by an expression it doesn't select). A
        // countable relationship also writes that count, as laravel-json-api's `SortCountable`
        // loads it with `withCount`.
        if let Some(name) = sort.counted_relationship()
            && let Some(relationship) = schema.relationship_named(name)
        {
            if relationship.is_countable() && !context.counts.iter().any(|counted| counted == name)
            {
                context.counts.push(name.to_owned());
            }
            let position = match sorted_relationships
                .iter()
                .position(|(sorted, _)| *sorted == name)
            {
                Some(position) => position,
                None => {
                    sorted_relationships.push((name, relationship));
                    sorted_relationships.len() - 1
                }
            };
            let count = col(count_alias::<M>(position));
            query = query.order_by(if field.descending {
                count.desc()
            } else {
                count.asc()
            });
        } else {
            query = sort.apply(query, field.descending)?;
        }
    }
    let order = order.join(",");
    // Each count is built for the query every sort has ordered: a count is a subquery of the
    // index, so it checks the connection the index reads, which a later custom sort may change.
    let sorted_counts = sorted_relationships
        .iter()
        .map(|(name, relationship)| {
            Ok((
                (*name).to_owned(),
                relationship.inner.count_expr(request, &query)?,
            ))
        })
        .collect::<laravel::Result<Vec<_>>>()?;

    let url = context
        .base_url
        .as_ref()
        .map(|base| format!("{base}/{}", M::TYPE));
    let (models, known, page) = match &schema.pagination {
        None if parameters.page.is_empty() => {
            let read = read_page(query, &sorted_counts, None).await?;
            (read.models, read.known, None)
        }
        None => {
            return Err(JsonApiError::bad_parameter(
                "page",
                "This resource is not paginated.",
            ));
        }
        Some(Pagination::Page(pagination)) => {
            let page = pagination.resolve(&parameters.page)?;
            let read = read_page(query, &sorted_counts, page).await?;
            let page = read.page.map(|(number, size, meta, last_page)| {
                let links = url
                    .as_deref()
                    .map(|url| page_links(url, request, number, size, last_page));
                (meta, links)
            });
            (read.models, read.known, page)
        }
        Some(Pagination::Cursor(pagination)) => match cursor_request {
            None => {
                let read = read_page(query, &sorted_counts, None).await?;
                (read.models, read.known, None)
            }
            Some(page) => {
                let (models, meta, links) = cursor_page::<M>(
                    query,
                    pagination,
                    page,
                    // A cursor belongs to one index, by the host and path it's mounted at (an
                    // outer route group's domain and prefix included), and one ordering.
                    &format!(
                        "{}{}:{order}",
                        request.host().to_ascii_lowercase(),
                        request.path().trim_end_matches('/')
                    ),
                    key_sorted,
                    url.as_deref(),
                    request,
                )
                .await?;
                (models, Vec::new(), Some((meta, links)))
            }
        },
    };

    let (data, included) = encoder::compound(models, &tree, request, &context, &known).await?;
    let mut document = document(Value::Array(data), included);
    if let Some((meta, links)) = page {
        document.insert("meta".to_owned(), json!({ "page": meta }));
        if let Some(links) = links {
            document.insert("links".to_owned(), links);
        }
    }
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

/// The resources of one page of the index, the counts that the statement that ordered them
/// read, and, when the request asks for a page, its number, size, `meta.page` and last page.
struct IndexPage<M> {
    models: Vec<M>,
    known: Vec<(String, Vec<u64>)>,
    page: Option<(u64, u64, Value, u64)>,
}

/// Read the index `query`, the page `page` of it (number and size) when the request asks for
/// one. A sort by countable relationships, in `sorted`, reads each count in the statement that
/// orders the page.
async fn read_page<M: Resource>(
    query: Builder<M>,
    sorted: &[(String, Expr)],
    page: Option<(u64, u64)>,
) -> laravel::Result<IndexPage<M>> {
    if sorted.is_empty() {
        return Ok(match page {
            None => IndexPage {
                models: query.get().await?,
                known: Vec::new(),
                page: None,
            },
            Some((number, size)) => {
                let paginator = query.paginate(size).page(number).await?;
                let meta = page_meta(&paginator, number, size);
                let last_page = paginator.last_page();
                IndexPage {
                    models: paginator.into_items(),
                    known: Vec::new(),
                    page: Some((number, size, meta, last_page)),
                }
            }
        });
    }
    // The published count of a sorted relationship comes from the statement that orders the
    // page, as `SortCountable` reads it with `withCount`: a count of its own could disagree with
    // the order after a concurrent write. The statement selects the model's columns, as the
    // model query does, so a `distinct` query can still order by them, and names each count
    // with an alias no column of the model has ([`count_alias`]), which the sorts order by. Its
    // rows are read by position ([`KeyCounts`]).
    let rows = query
        .clone()
        .select_column(M::META.key)
        .add_select(
            M::META
                .columns
                .iter()
                .map(|column| format!("{}.{}", M::META.table, column.name))
                .collect::<Vec<_>>(),
        )
        .add_select(
            sorted
                .iter()
                .enumerate()
                .map(|(index, (_, count))| count.clone().alias(count_alias::<M>(index)))
                .collect::<Vec<_>>(),
        );
    let (rows, page) = match page {
        None => (rows.get::<KeyCounts<M>>().await?, None),
        Some((number, size)) => {
            let paginator = rows.paginate::<KeyCounts<M>>(size).page(number).await?;
            let meta = page_meta(&paginator, number, size);
            let last_page = paginator.last_page();
            (
                paginator.into_items(),
                Some((number, size, meta, last_page)),
            )
        }
    };
    let (models, known) = counted_models(&query, rows, sorted).await?;
    Ok(IndexPage {
        models,
        known,
        page,
    })
}

/// The alias the statement that orders an index sorted by countable relationships selects the
/// count of the sorted relationship at `position` under, which the sorts order by:
/// `json_api_count_<position>`, with as many more `_` before the position as it takes for no
/// column of the model to start with the prefix, so the alias never names a column.
fn count_alias<M: Model>(position: usize) -> String {
    let mut prefix = String::from("json_api_count_");
    while M::META
        .columns
        .iter()
        .any(|column| column.name.starts_with(prefix.as_str()))
    {
        prefix.push('_');
    }
    format!("{prefix}{position}")
}

/// A row of the statement that orders an index sorted by countable relationships: the
/// model's key, the model's columns, then the count of each sorted relationship in the order of
/// the sorts.
struct KeyCounts<M: Model> {
    key: M::Key,
    counts: Vec<u64>,
}

impl<M: Model<Key: Decode>> FromRow for KeyCounts<M> {
    fn from_row(row: &Row) -> laravel::Result<Self> {
        // Read by position, never by name: the model's columns may have any name.
        let key = row.try_get(0)?;
        // The counts follow the key and the model's columns.
        let first = 1 + M::META.columns.len();
        let total = row.column_names().len();
        if total <= first {
            return Err(laravel::Error::msg(
                "a countable sort's row doesn't end with the count columns it selected",
            ));
        }
        let counts = (first..total)
            .map(|index| {
                // A count is never negative.
                row.try_get::<i64>(index)
                    .map(|count| u64::try_from(count).unwrap_or_default())
            })
            .collect::<laravel::Result<_>>()?;
        Ok(Self { key, counts })
    }
}

/// The keys of a page are read through the model query in chunks of at most this many, to stay
/// below every database's limit of bound values.
const KEY_CHUNK: usize = 500;

/// The models of `rows`, read through `query` so that its eager loads run, in the rows' order,
/// and the count of each sorted relationship for each model, by relationship name.
///
/// Only the key set bounds the read: the rows already hold the query's window. A row whose
/// model `query` no longer finds, because a concurrent write deleted it or moved it out of the
/// query, drops from the page; the order and the counts of the others still come from one
/// statement.
async fn counted_models<M: Resource>(
    query: &Builder<M>,
    rows: Vec<KeyCounts<M>>,
    sorted: &[(String, Expr)],
) -> laravel::Result<(Vec<M>, Vec<(String, Vec<u64>)>)> {
    let keys: Vec<M::Key> = rows.iter().map(|row| row.key.clone()).collect();
    let mut found = HashMap::with_capacity(keys.len());
    for chunk in keys.chunks(KEY_CHUNK) {
        let models = query
            .clone()
            .unordered()
            .offset(0)
            // Replaces a limit of the scope: the keys bound the read, and a join of the scope
            // may repeat a model's row any number of times. `i64::MAX` is a limit every
            // supported database accepts.
            .limit(i64::MAX as u64)
            .find_many(chunk.to_vec())
            .await?;
        found.extend(
            models
                .into_iter()
                .map(|model| (M::META.key.get(&model).clone(), model)),
        );
    }
    let mut models = Vec::with_capacity(rows.len());
    let mut known: Vec<(String, Vec<u64>)> = sorted
        .iter()
        .map(|(name, _)| (name.clone(), Vec::with_capacity(rows.len())))
        .collect();
    for (key, row) in keys.into_iter().zip(rows) {
        if let Some(model) = found.remove(&key) {
            models.push(model);
            for ((_, counts), count) in known.iter_mut().zip(row.counts) {
                counts.push(count);
            }
        }
    }
    Ok((models, known))
}

/// The `meta.page` member of a page.
fn page_meta<T>(paginator: &Paginator<T>, number: u64, size: u64) -> Value {
    let count = paginator.items().len() as u64;
    json!({
        "currentPage": paginator.current_page(),
        "perPage": paginator.per_page(),
        "from": (count > 0).then(|| (number - 1) * size + 1),
        "to": (count > 0).then(|| (number - 1) * size + count),
        "total": paginator.total(),
        "lastPage": paginator.last_page(),
    })
}

/// The name a row of the index holds a sorted column under, as `cursor_paginate` reads it: a
/// column of the model's own table under its name, and another table's column under the alias
/// `{table}_{column}` the framework selects it as (`users.id` is `users_id`).
fn row_column<M: Resource>(column: &str) -> String {
    match column.rsplit_once('.') {
        None => column.to_owned(),
        Some((table, name)) if table == M::META.table => name.to_owned(),
        Some((table, name)) => {
            let table = table.rsplit('.').next().unwrap_or(table);
            format!("{table}_{name}")
        }
    }
}

/// The name of `column` when it's a column of the model's own table: unqualified or qualified
/// by the model's table.
fn own_column<M: Resource>(column: &str) -> Option<&str> {
    match column.rsplit_once('.') {
        None => Some(column),
        Some((table, name)) if table == M::META.table => Some(name),
        Some(_) => None,
    }
}

/// The request's query parameters other than `page[..]`, which every pagination link keeps.
fn kept_parameters(request: &Request) -> Vec<(String, String)> {
    let query = request.uri().query().unwrap_or_default();
    form_urlencoded::parse(query.as_bytes())
        .filter(|(key, _)| !key.starts_with("page["))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

/// `url` with the request's other parameters and the `page` parameters.
fn page_link(url: &str, kept: &[(String, String)], page: &[(&str, &str)]) -> Value {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(kept);
    serializer.extend_pairs(page);
    Value::String(format!("{url}?{}", serializer.finish()))
}

/// The `first`, `prev`, `next` and `last` links of a page, keeping the request's other
/// parameters.
fn page_links(url: &str, request: &Request, number: u64, size: u64, last: u64) -> Value {
    let kept = kept_parameters(request);
    let size = size.to_string();
    let link = |page: u64| {
        page_link(
            url,
            &kept,
            &[("page[number]", &page.to_string()), ("page[size]", &size)],
        )
    };
    let last = last.max(1);
    let mut links = Map::new();
    links.insert("first".to_owned(), link(1));
    if number > 1 {
        links.insert("prev".to_owned(), link((number - 1).min(last)));
    }
    if number < last {
        links.insert("next".to_owned(), link(number + 1));
    }
    links.insert("last".to_owned(), link(last));
    Value::Object(links)
}

/// One cursor page of the sorted index query: its resources, `meta.page`, and the `first`,
/// `prev` and `next` links when the server writes links.
///
/// `sorts` names the index by its mounted host and path and its requested sorts, such as
/// `localhost/tenant/api/v1/posts:viewCount=view_count`; with the
/// key this function appends, it is the ordering every cursor of the page is sealed for.
async fn cursor_page<M: Resource>(
    mut query: Builder<M>,
    pagination: &CursorPagination,
    page: CursorRequest,
    sorts: &str,
    key_sorted: bool,
    url: Option<&str>,
    request: &Request,
) -> Result<(Vec<M>, Value, Option<Value>), JsonApiError> {
    let counted = match pagination.total {
        Total::Always => true,
        Total::FirstPage => page.cursor.is_none(),
        Total::Never => false,
    };
    let total = if counted {
        // `cursor_paginate` drops the query's limit and offset (a scope's included), so the total
        // must too. Only the framework's page paginator counts without them; page 2 of
        // `u64::MAX` rows starts past any row a table can hold, so it fetches none: one COUNT.
        Some(query.clone().paginate(u64::MAX).page(2).await?.total())
    } else {
        None
    };
    if pagination.key_sort && !key_sorted {
        // The model's own key column: in a query that joins another table, the cursor then
        // compares the model's key, never an ambiguous `id`.
        let key = M::META.key;
        query = query.order_by(if pagination.descending {
            key.desc()
        } else {
            key.asc()
        });
    }
    // The ordering a cursor belongs to: the sorts, then the key this function appends.
    let key_appended = pagination.key_sort && !key_sorted;
    let order = format!(
        "{sorts}|{}",
        if !key_appended {
            String::new()
        } else if pagination.descending {
            format!("-{}", M::META.key.name())
        } else {
            M::META.key.name().to_owned()
        }
    );
    let requested = page
        .cursor
        .as_ref()
        .map(|cursor| open(&cursor.text, &cursor.parameter, cursor.before, &order))
        .transpose()?;
    // An empty cursor is no cursor: the first page, never the request's own `cursor` parameter.
    let text = requested.as_deref().unwrap_or("");
    let paginator = query.cursor_paginate(page.limit).cursor(text).await?;

    if let Some(cursor) = &page.cursor {
        // An authentic cursor the framework still ignores (the schema changed what a
        // `Sort::custom` orders by, which the order string can't name): an "after" cursor it
        // accepts never gives the first page, and a "before" one always leaves a page after it,
        // though a "before" cursor it ignores can too.
        let ignored = if cursor.before {
            !paginator.has_more_pages()
        } else {
            paginator.on_first_page()
        };
        if ignored {
            return Err(JsonApiError::bad_parameter(
                cursor.parameter.clone(),
                "This cursor does not belong to the requested sort order.",
            ));
        }
    }
    let previous = paginator
        .previous_cursor()
        .map(|cursor| seal(&order, true, cursor))
        .transpose()?;
    let next = paginator
        .next_cursor()
        .map(|cursor| seal(&order, false, cursor))
        .transpose()?;

    let mut meta = json!({
        "perPage": paginator.per_page(),
        "from": previous,
        "to": next,
        "hasMore": paginator.has_more_pages(),
    });
    if let Some(total) = total {
        meta["total"] = json!(total);
    }
    let links = url.map(|url| {
        let kept = kept_parameters(request);
        let limit = paginator.per_page().to_string();
        let limit = (format!("page[{}]", pagination.limit), limit);
        let mut links = Map::new();
        links.insert(
            "first".to_owned(),
            page_link(url, &kept, &[(&limit.0, &limit.1)]),
        );
        if !paginator.items().is_empty() {
            let before = format!("page[{}]", pagination.before);
            let after = format!("page[{}]", pagination.after);
            for (name, key, cursor) in [("prev", &before, &previous), ("next", &after, &next)] {
                if let Some(cursor) = cursor {
                    links.insert(
                        name.to_owned(),
                        page_link(url, &kept, &[(key, cursor), (&limit.0, &limit.1)]),
                    );
                }
            }
        }
        Value::Object(links)
    });
    Ok((paginator.into_items(), meta, links))
}

async fn show<M: Resource>(
    server: &Server,
    id: &str,
    request: &Request,
) -> Result<JsonApiResponse, JsonApiError> {
    let parameters = single_parameters(request)?;
    let (context, tree) =
        Context::for_request::<M>(request, &parameters, server.base_url(request, 2))?;
    let model = find::<M>(id, request).await?;
    authorize(M::authorize(Action::Show(&model), request)).await?;
    let (data, included) = encoder::compound(vec![model], &tree, request, &context, &[]).await?;
    let data = data.into_iter().next().unwrap_or(Value::Null);
    Ok(JsonApiResponse::ok(Value::Object(document(data, included))))
}

async fn show_related<M: Resource>(
    server: &Server,
    id: &str,
    name: &str,
    request: &Request,
) -> Result<JsonApiResponse, JsonApiError> {
    let schema = schema::<M>();
    let relationship = schema
        .relationship_named(name)
        .ok_or_else(JsonApiError::not_found)?;
    let parameters = single_parameters(request)?;
    let (context, tree) =
        relationship
            .inner
            .related_context(request, &parameters, server.base_url(request, 3))?;
    let mut model = find::<M>(id, request).await?;
    authorize(M::authorize(Action::ShowRelated(&model, name), request)).await?;
    relationship
        .load_alone(std::slice::from_mut(&mut model), request, &context)
        .await?;
    let (data, included) = relationship
        .inner
        .related(&model, &tree, request, &context)
        .await?;
    let meta = relationship_meta(relationship, &mut model, request).await?;
    let mut document = document(data, included);
    if let Some(meta) = meta {
        document.insert("meta".to_owned(), meta);
    }
    if let Some(base) = &context.base_url {
        document.insert(
            "links".to_owned(),
            json!({ "self": format!("{base}/{}/{id}/{name}", M::TYPE) }),
        );
    }
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

async fn show_relationship<M: Resource>(
    server: &Server,
    id: &str,
    name: &str,
    request: &Request,
) -> Result<JsonApiResponse, JsonApiError> {
    let schema = schema::<M>();
    let relationship = schema
        .relationship_named(name)
        .ok_or_else(JsonApiError::not_found)?;
    let parameters = single_parameters(request)?;
    if !parameters.include.is_empty() {
        return Err(JsonApiError::bad_parameter(
            "include",
            "Relationship routes do not support include.",
        ));
    }
    if !parameters.with_count.is_empty() {
        return Err(JsonApiError::bad_parameter(
            crate::query::WITH_COUNT,
            "Relationship routes do not support withCount.",
        ));
    }
    // Validates `fields`, though this route answers resource identifiers, and records the
    // related resources the related type's scope hides.
    let (context, _) = relationship
        .inner
        .related_context(request, &parameters, None)?;
    let model = find::<M>(id, request).await?;
    authorize(M::authorize(
        Action::ShowRelationship(&model, name),
        request,
    ))
    .await?;
    let document =
        relationship_document(server, relationship, model, request, &context, true).await?;
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

/// The top-level `meta` of a related resource or relationship route: the relationship's count,
/// when it is countable in its routes, as laravel-json-api's `QueryToMany` loads it.
async fn relationship_meta<M: Resource>(
    relationship: &Relationship<M>,
    model: &mut M,
    request: &Request,
) -> laravel::Result<Option<Value>> {
    if !relationship.is_countable_in_relationship() {
        return Ok(None);
    }
    let counts = relationship
        .counts(std::slice::from_mut(model), request)
        .await?;
    Ok(counts.first().map(|count| relationship.count_meta(*count)))
}

/// Reject a write whose body isn't a JSON:API document.
fn require_media_type(request: &Request) -> Result<(), JsonApiError> {
    // Media type parameters are rejected for every request by `negotiate`, before the handler.
    let value = request.header(header::CONTENT_TYPE).unwrap_or_default();
    if negotiation::is_json_api(negotiation::content_type(value).0) {
        return Ok(());
    }
    Err(unsupported_media_type(format!(
        "The request body must be a JSON:API document with the {MEDIA_TYPE} content type."
    )))
}

/// Check the request document's `data` member: a resource object of type `M`, whose id is
/// `id` for an update and absent for a create, and whose relationship members hold identifiers
/// of the related type that name existing resources the related type's scope keeps, looked up
/// where the relations of the resource query: it is, or for a create will be, on
/// `parent_connection`.
async fn check_document<M: Resource>(
    request: &Request,
    id: Option<&str>,
    parent_connection: Option<&str>,
) -> Result<(), JsonApiError> {
    let document = request_document(request)?;
    let data = document
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            JsonApiError::bad_document("/data", "The data member must be a resource object.")
        })?;
    match data.get("type").and_then(Value::as_str) {
        None => {
            return Err(JsonApiError::bad_document(
                "/data/type",
                "The type member is required.",
            ));
        }
        Some(kind) if kind != M::TYPE => {
            return Err(JsonApiError::conflict(
                "/data/type",
                format!(
                    "The type {kind} does not match the resource type {}.",
                    M::TYPE
                ),
            ));
        }
        Some(_) => {}
    }
    let given = match data.get("id") {
        None => None,
        Some(Value::String(given)) => Some(given.as_str()),
        Some(_) => {
            return Err(JsonApiError::bad_document(
                "/data/id",
                "The id member must be a string.",
            ));
        }
    };
    match (id, given) {
        (None, Some(_)) => {
            return Err(JsonApiError::from_errors(
                StatusCode::FORBIDDEN,
                [crate::ErrorObject::new(
                    StatusCode::FORBIDDEN,
                    "Client-generated ids are not supported.",
                )
                .pointer("/data/id")],
            ));
        }
        (Some(_), None) => {
            return Err(JsonApiError::bad_document(
                "/data/id",
                "The id member is required.",
            ));
        }
        (Some(expected), Some(given)) if expected != given => {
            return Err(JsonApiError::conflict(
                "/data/id",
                format!("The id {given} does not match the resource id {expected}."),
            ));
        }
        _ => {}
    }
    for member in ["attributes", "relationships"] {
        if data.get(member).is_some_and(|value| !value.is_object()) {
            return Err(JsonApiError::bad_document(
                format!("/data/{member}"),
                format!("The {member} member must be an object."),
            ));
        }
    }
    if let Some(Value::Object(relationships)) = data.get("relationships") {
        check_relationships::<M>(relationships, request, parent_connection).await?;
    }
    Ok(())
}

/// Check each relationship member: the schema declares it (exact name, as the PHP fork's
/// `RelationshipsValidator` does), and its `data` holds resource identifiers (one or null for a
/// to-one relationship, a list for a to-many one) of the related type, which name existing
/// resources that the related type's [`Resource::scope`] keeps for the request: a resource the
/// scope hides, such as another tenant's, does not exist for it. They are looked up where the
/// relations of a resource on `parent_connection` query.
async fn check_relationships<M: Resource>(
    relationships: &Map<String, Value>,
    request: &Request,
    parent_connection: Option<&str>,
) -> Result<(), JsonApiError> {
    let schema = schema::<M>();
    for (name, member) in relationships {
        let Some(relationship) = schema.relationship_named(name) else {
            // The member that holds it, as the fork's `memberFieldNotSupported`.
            return Err(JsonApiError::bad_document(
                "/data/relationships",
                format!("The {name} relationship is not recognised."),
            ));
        };
        let data = member.get("data").ok_or_else(|| {
            JsonApiError::bad_document(
                format!("/data/relationships/{name}"),
                "A relationship member must have a data member.",
            )
        })?;
        check_linkage(
            relationship,
            data,
            &format!("/data/relationships/{name}/data"),
            request,
            parent_connection,
            true,
        )
        .await?;
    }
    Ok(())
}

/// Check the resource linkage `data` of `relationship`, found at `pointer`: one resource
/// identifier or null for a to-one relationship, a list for a to-many one, of a related type
/// (`422`), each naming a resource the request can see (`404`), looked up where the relation of
/// a resource on `parent_connection` queries. Unless `must_exist`, an id whose row doesn't exist at all is left out
/// instead, and one the related scope hides is kept for the writer to judge. Returns the
/// resources it names.
async fn check_linkage<M: Resource>(
    relationship: &Relationship<M>,
    data: &Value,
    pointer: &str,
    request: &Request,
    parent_connection: Option<&str>,
    must_exist: bool,
) -> Result<Vec<Linked>, JsonApiError> {
    let name = &relationship.name;
    let identifiers: Vec<(String, &Value)> = match (relationship.inner.is_many(), data) {
        (true, Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (format!("{pointer}/{index}"), item))
            .collect(),
        (false, Value::Null) => vec![],
        (false, Value::Object(_)) => vec![(pointer.to_owned(), data)],
        (true, _) => {
            return Err(JsonApiError::bad_document(
                pointer,
                "A to-many relationship expects a list of resource identifiers.",
            ));
        }
        (false, _) => {
            return Err(JsonApiError::bad_document(
                pointer,
                "A to-one relationship expects a resource identifier or null.",
            ));
        }
    };
    let related_types = relationship.related_types();
    let mut linked: Vec<Linked> = Vec::with_capacity(identifiers.len());
    for (at, identifier) in &identifiers {
        let (Some(kind), Some(id)) = (
            identifier.get("type").and_then(Value::as_str),
            identifier.get("id").and_then(Value::as_str),
        ) else {
            return Err(JsonApiError::bad_document(
                at.clone(),
                "A resource identifier must have string type and id members.",
            ));
        };
        let Some(kind) = related_types.iter().find(|related| **related == kind) else {
            return Err(JsonApiError::from_errors(
                StatusCode::UNPROCESSABLE_ENTITY,
                [crate::ErrorObject::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!(
                        "The {name} relationship accepts {} resources.",
                        related_types.join(", ")
                    ),
                )
                .pointer(format!("{at}/type"))],
            ));
        };
        linked.push((kind, id.to_owned()));
    }
    if !must_exist {
        // Removing a resource that is already gone succeeds (JSON:API 1.0 §Deleting from to-many).
        // One the related scope hides goes on to the writer, which unlinks it whether the scope
        // shows it or not, as the PHP package's detach does.
        let absent = relationship
            .inner
            .missing(linked.clone(), None, parent_connection)
            .await?;
        return Ok(linked
            .into_iter()
            .filter(|link| !absent.contains(link))
            .collect());
    }
    let missing = relationship
        .inner
        .missing(linked.clone(), Some(request), parent_connection)
        .await?;
    if let Some(position) = linked.iter().position(|link| missing.contains(link)) {
        let (kind, id) = &linked[position];
        return Err(JsonApiError::from_errors(
            StatusCode::NOT_FOUND,
            [crate::ErrorObject::new(
                StatusCode::NOT_FOUND,
                format!("The related resource {kind} {id} does not exist."),
            )
            .pointer(identifiers[position].0.clone())],
        ));
    }
    Ok(linked)
}

/// Replace the request's input with the document's attributes and relationship ids alone, as
/// fields named the way validation and filling expect them. Every other member of the body is
/// dropped, and an attribute named `id`, `type` or like a relationship is not a valid member,
/// since attributes and relationships share one namespace.
fn flatten_input<M: Resource>(request: &mut Request) {
    request.transform_input(|input| {
        let Some(Value::Object(data)) = input.remove("data") else {
            return;
        };
        input.clear();
        let schema = schema::<M>();
        let relationship_inputs: Vec<String> = schema
            .relationships
            .iter()
            .flat_map(|relationship| {
                let field = schema.naming.input(&relationship.name);
                relationship.inner.input_fields(&field)
            })
            .collect();
        if let Some(Value::Object(attributes)) = data.get("attributes") {
            for (name, value) in attributes {
                let field = schema.naming.input(name);
                if name == "id"
                    || name == "type"
                    || schema.relationship_named(name).is_some()
                    || relationship_inputs.contains(&field)
                {
                    continue;
                }
                input.insert(field, value.clone());
            }
        }
        if let Some(Value::Object(relationships)) = data.get("relationships") {
            for (name, member) in relationships {
                // check_relationships rejected every member the schema doesn't declare.
                let Some(relationship) = schema.relationship_named(name) else {
                    continue;
                };
                let Some(data) = member.get("data") else {
                    continue;
                };
                input.extend(relationship.inner.inputs(&schema.naming.input(name), data));
            }
        }
    });
}

/// The JSON pointer of the document member that a validated input field came from.
fn pointer<M: Resource>(schema: &Schema<M>, field: &str) -> String {
    let mut segments = field.split('.');
    let first = segments.next().unwrap_or_default();
    if first == "id" {
        return "/data/id".to_owned();
    }
    if let Some(relationship) = schema.relationships.iter().find(|relationship| {
        let field = schema.naming.input(&relationship.name);
        relationship.name == first
            || relationship
                .inner
                .input_fields(&field)
                .iter()
                .any(|field| field == first)
    }) {
        return format!("/data/relationships/{}", relationship.name);
    }
    let attribute = match schema.naming {
        Naming::CamelCase => laravel::str::Str::camel(first),
        Naming::AsIs => first.to_owned(),
    };
    let mut pointer = format!("/data/attributes/{attribute}");
    for segment in segments {
        pointer.push('/');
        pointer.push_str(segment);
    }
    pointer
}

async fn validate<M: Resource, I>(request: &Request) -> Result<I, JsonApiError>
where
    I: DeserializeOwned + ValidatesRequest + Send,
{
    let schema = schema::<M>();
    request
        .validate::<I>()
        .await
        .map_err(|error| JsonApiError::from_validation(error, |field| pointer(&schema, field)))
}

/// The JSON:API error of a write callback's failure: field errors (`InvalidInput`) point at
/// the document member they came from, as validation errors do.
fn write_error<M: Resource>(error: laravel::Error) -> JsonApiError {
    match error.downcast_ref::<InvalidInput>() {
        Some(invalid) => {
            let schema = schema::<M>();
            JsonApiError::invalid(invalid, |field| pointer(&schema, field))
        }
        None => error.into(),
    }
}

/// Encode one model as the primary data of a response, with the request's includes.
async fn single<M: Resource>(
    model: M,
    request: &Request,
    context: &Context<'_>,
    tree: &IncludeTree,
) -> Result<Map<String, Value>, JsonApiError> {
    let (data, included) = encoder::compound(vec![model], tree, request, context, &[]).await?;
    Ok(document(
        data.into_iter().next().unwrap_or(Value::Null),
        included,
    ))
}

async fn store<M: Resource, I>(
    server: &Server,
    mut request: Request,
    create: CreateFn<M, I>,
    writes: &Writes,
) -> Result<JsonApiResponse, JsonApiError>
where
    I: DeserializeOwned + ValidatesRequest + Send,
{
    require_media_type(&request)?;
    // Validated before anything is written: a bad include must not answer 400 after a create.
    let parameters = single_parameters(&request)?;
    Context::for_request::<M>(&request, &parameters, None)?;
    authorize(M::authorize(Action::Store, &request)).await?;
    if let Some(name) = writes.stores_on.as_deref() {
        // The `Location` and the resource's links name it where the type's routes read it.
        if !reads_on::<M>(&request, name)? {
            return Err(laravel::Error::msg(format!(
                "`stores_on(\"{name}\")` creates {} resources on a connection their routes don't read for this request",
                M::TYPE
            ))
            .into());
        }
    }
    let connection = writes.stores_on.as_deref().or(M::META.connection);
    check_document::<M>(&request, None, connection).await?;
    flatten_input::<M>(&mut request);
    let input = validate::<M, I>(&request).await?;
    let (location, document) = in_transaction(connection, &writes.also, async {
        let model = create(input).await.map_err(write_error::<M>)?;
        let location = format!(
            "{}/{}/{}",
            Server::url(&request, 1),
            M::TYPE,
            key_of(&model)
        );
        let (context, tree) =
            Context::for_request::<M>(&request, &parameters, server.base_url(&request, 1))?;
        Ok((location, single(model, &request, &context, &tree).await?))
    })
    .await?;
    Ok(
        JsonApiResponse::with_status(StatusCode::CREATED, Value::Object(document))
            .location(location),
    )
}

async fn update_resource<M: Resource, I>(
    server: &Server,
    id: &str,
    mut request: Request,
    update: UpdateFn<M, I>,
    writes: &Writes,
) -> Result<JsonApiResponse, JsonApiError>
where
    I: DeserializeOwned + ValidatesRequest + Send,
{
    require_media_type(&request)?;
    let parameters = single_parameters(&request)?;
    Context::for_request::<M>(&request, &parameters, None)?;
    let model = find::<M>(id, &request).await?;
    authorize(M::authorize(Action::Update(&model), &request)).await?;
    let connection = connection_of(&model).map(str::to_owned);
    check_document::<M>(&request, Some(id), connection.as_deref()).await?;
    flatten_input::<M>(&mut request);
    let input = validate::<M, I>(&request).await?;
    let document = in_transaction(connection.as_deref(), &writes.also, async {
        let model = update(model, input).await.map_err(write_error::<M>)?;
        let (context, tree) =
            Context::for_request::<M>(&request, &parameters, server.base_url(&request, 2))?;
        single(model, &request, &context, &tree).await
    })
    .await?;
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

/// Run `write`, the write of a resource and the response document that follows it, in one
/// transaction on `connection`, where the resource is written (`None`: the default one), as
/// upstream's model hydrator does, and in one more on each connection of `also` that the
/// application declared its callback writes on: JSON:API 1.0 asks a request to succeed or fail
/// as a whole, so a failure after the write, such as a related type's scope refusing an
/// include, rolls the write back. Every query this task runs on those connections joins their
/// transactions.
async fn in_transaction<T: Send>(
    connection: Option<&str>,
    also: &[String],
    write: impl Future<Output = Result<T, JsonApiError>> + Send,
) -> Result<T, JsonApiError> {
    let handles =
        ordered(std::iter::once(connection).chain(also.iter().map(|name| Some(name.as_str()))))?;
    // The framework rolls back on an error of its own type: keep the JSON:API error aside and
    // return it, with its status and source, once the transactions are rolled back.
    let mut failure = None;
    let result = nest(
        &handles,
        Box::pin(async {
            match write.await {
                Ok(value) => Ok(value),
                Err(error) => {
                    failure = Some(error);
                    Err(laravel::Error::msg("the write was rolled back"))
                }
            }
        }),
    )
    .await;
    match (result, failure) {
        (_, Some(error)) => Err(error),
        (Ok(value), None) => Ok(value),
        (Err(error), None) => Err(error.into()),
    }
}

/// Whether the routes of `M` read, for this request, on the connection named `name`: the model's
/// own connection (else the default one) through `M::scope`, which may move the query.
fn reads_on<M: Resource>(request: &Request, name: &str) -> laravel::Result<bool> {
    let own = M::META.connection.map_or_else(
        || laravel::db::manager().default_connection_name(),
        str::to_owned,
    );
    // `Builder`'s `Debug` prints the connection: a query that already runs on `name` prints the
    // same once pinned to it.
    let reads = M::scope(request, base_query::<M>().connection(own))?;
    let printed = format!("{reads:?}");
    Ok(printed == format!("{:?}", reads.connection(name)))
}

/// The connections named by `names` (`None`: the default one), once each, in name order: every
/// route that holds transactions on several connections opens them in this one order, so two
/// requests never each hold one connection while they wait for the other's.
fn ordered<'a>(
    names: impl IntoIterator<Item = Option<&'a str>>,
) -> laravel::Result<Vec<laravel::db::Connection>> {
    ordered_names(names, &laravel::db::manager().default_connection_name())
        .iter()
        .map(|name| laravel::db::connection(name))
        .collect()
}

/// `names`, with `None` read as `default`, sorted and without repeats.
fn ordered_names<'a>(
    names: impl IntoIterator<Item = Option<&'a str>>,
    default: &str,
) -> Vec<String> {
    let names: std::collections::BTreeSet<String> = names
        .into_iter()
        .map(|name| name.unwrap_or(default).to_owned())
        .collect();
    names.into_iter().collect()
}

/// Run `write` inside one transaction on each of `connections`, the first outermost.
fn nest<'a, T: Send + 'a>(
    connections: &'a [laravel::db::Connection],
    write: BoxFuture<'a, laravel::Result<T>>,
) -> BoxFuture<'a, laravel::Result<T>> {
    Box::pin(async move {
        match connections.split_first() {
            None => write.await,
            Some((first, rest)) => {
                first
                    .transaction(async move |_| nest(rest, write).await)
                    .await
            }
        }
    })
}

async fn destroy<M: Resource>(
    _server: &Server,
    id: &str,
    request: &Request,
    delete: DeleteFn<M>,
    writes: &Writes,
) -> Result<JsonApiResponse, JsonApiError> {
    single_parameters(request)?;
    let model = find::<M>(id, request).await?;
    authorize(M::authorize(Action::Destroy(&model), request)).await?;
    if writes.also.is_empty() {
        delete(model).await.map_err(write_error::<M>)?;
    } else {
        let connection = connection_of(&model).map(str::to_owned);
        in_transaction(connection.as_deref(), &writes.also, async {
            delete(model).await.map_err(write_error::<M>)
        })
        .await?;
    }
    Ok(JsonApiResponse::no_content())
}

/// The resource linkage document of `name` for the model with key `id`, as the relationship
/// route answers it, without the related resources the related type's scope hides. With
/// `counted`, the top-level `meta` holds the relationship's count ([`relationship_meta`]).
async fn relationship_document<M: Resource>(
    server: &Server,
    relationship: &Relationship<M>,
    mut model: M,
    request: &Request,
    context: &Context<'_>,
    counted: bool,
) -> laravel::Result<Map<String, Value>> {
    relationship
        .load_alone(std::slice::from_mut(&mut model), request, context)
        .await?;
    let mut document = Map::new();
    document.insert(
        "data".to_owned(),
        relationship
            .inner
            .linkage(&model, &relationship.name, context)
            .unwrap_or(Value::Null),
    );
    if counted && let Some(meta) = relationship_meta(relationship, &mut model, request).await? {
        document.insert("meta".to_owned(), meta);
    }
    if let Some(base) = server.base_url(request, 4) {
        let (name, id) = (&relationship.name, key_of(&model));
        let url = format!("{base}/{}/{id}", M::TYPE);
        document.insert(
            "links".to_owned(),
            json!({ "self": format!("{url}/relationships/{name}"), "related": format!("{url}/{name}") }),
        );
    }
    Ok(document)
}

async fn write_relationship<M: Resource>(
    server: &Server,
    id: &str,
    name: &str,
    request: &Request,
    mode: Mode,
) -> Result<JsonApiResponse, JsonApiError> {
    let schema = schema::<M>();
    let relationship = schema
        .relationship_named(name)
        .ok_or_else(JsonApiError::not_found)?;
    require_media_type(request)?;
    let parameters = single_parameters(request)?;
    if !parameters.include.is_empty() {
        return Err(JsonApiError::bad_parameter(
            "include",
            "Relationship routes do not support include.",
        ));
    }
    if !parameters.with_count.is_empty() {
        return Err(JsonApiError::bad_parameter(
            crate::query::WITH_COUNT,
            "Relationship routes do not support withCount.",
        ));
    }
    let (context, _) = relationship
        .inner
        .related_context(request, &parameters, None)?;
    let mut model = find::<M>(id, request).await?;
    let action = match mode {
        Mode::Replace => Action::UpdateRelationship(&model, name),
        Mode::Attach => Action::AttachRelationship(&model, name),
        Mode::Detach => Action::DetachRelationship(&model, name),
    };
    authorize(M::authorize(action, request)).await?;
    if !relationship.inner.writable() {
        return Err(forbidden(format!(
            "The {name} relationship cannot be modified."
        )));
    }
    if mode != Mode::Replace && !relationship.inner.is_many() {
        return Err(forbidden(format!(
            "The {name} relationship is to-one: it can only be replaced."
        )));
    }
    let document = request_document(request)?;
    let data = document.get("data").ok_or_else(|| {
        JsonApiError::bad_document("", "The request document must have a data member.")
    })?;
    let linked = check_linkage(
        relationship,
        data,
        "/data",
        request,
        connection_of(&model),
        mode != Mode::Detach,
    )
    .await?;
    let requested: HashSet<Linked> = linked.iter().cloned().collect();
    let connections = relationship.inner.connections(&model);
    // The writer decides what the request may change and checks what it wrote; a refusal, before
    // or after writing, leaves the transaction as an error, so nothing it wrote is kept. A
    // `PATCH` answers what the row stored in this transaction holds: it is read back inside the
    // transaction, which reads the writer, and rendered as the relationship route renders it.
    // `None` answers `204`.
    let write = async || -> laravel::Result<Option<Map<String, Value>>> {
        if let Err(detail) = relationship
            .inner
            .write(&mut model, request, mode, linked)
            .await?
        {
            return Err(Refused(detail).into());
        }
        if mode != Mode::Replace {
            return Ok(None);
        }
        let stored = crate::relationship::stored(&model).await?;
        // JSON:API 1.0 §Responses: 204 when the relationship holds exactly what was requested,
        // even where the scope keeps part of it out of the answer.
        if relationship.inner.stored_links(stored.clone()).await? == requested {
            return Ok(None);
        }
        relationship_document(server, relationship, stored, request, &context, false)
            .await
            .map(Some)
    };
    let handles = ordered(connections.iter().map(Option::as_deref))?;
    let written = nest(&handles, Box::pin(write())).await;
    let written = written.map_err(|error| match error.downcast_ref::<Refused>() {
        Some(Refused(detail)) => forbidden(detail.clone()),
        None => JsonApiError::from(error),
    })?;
    let Some(document) = written else {
        return Ok(JsonApiResponse::no_content());
    };
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

/// The request body as a JSON:API document: a JSON object (`400` pointing at the whole document,
/// `""`) that doesn't hold both `data` and `errors` (JSON:API 1.0 §Top Level).
fn request_document(request: &Request) -> Result<Map<String, Value>, JsonApiError> {
    let Ok(Value::Object(document)) = request.json::<Value>() else {
        return Err(JsonApiError::bad_document(
            "",
            "The request body must be a JSON object.",
        ));
    };
    if document.contains_key("data") && document.contains_key("errors") {
        return Err(JsonApiError::bad_document(
            "",
            "The data and errors members must not coexist in the same document.",
        ));
    }
    Ok(document)
}

/// A writer's refusal carried out of the write's transaction, which rolls it back.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn forbidden(detail: String) -> JsonApiError {
    JsonApiError::from_errors(
        StatusCode::FORBIDDEN,
        [crate::ErrorObject::new(StatusCode::FORBIDDEN, detail)],
    )
}

#[cfg(test)]
mod tests {
    use super::ordered_names;

    #[test]
    fn transactions_open_in_one_order_whatever_the_declaration() {
        let forward = ordered_names([Some("b"), None, Some("a"), Some("b")], "main");
        let backward = ordered_names([Some("a"), Some("main"), Some("b")], "main");
        assert_eq!(forward, ["a", "b", "main"]);
        assert_eq!(forward, backward);
    }
}
