//! Servers and the resource routes they register on the framework's router.

use crate::document::{JsonApiResponse, MEDIA_TYPE};
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::QueryParameters;
use crate::relationship::BoxFuture;
use crate::schema::{Action, Context, Naming, Resource, Schema, parse_key, schema};
use laravel::db::Builder;
use laravel::http::{IntoResponse, Request, Response, StatusCode, header};
use laravel::model::{CreateBuilder, Fill, UpdateBuilder};
use laravel::routing::{Params, Router};
use laravel::validation::ValidatesRequest;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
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
    /// and `related` links of each relationship and the pagination links. On by default; the
    /// `Location` header of a `201` is sent either way.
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
            });
        };
        if server.path.is_empty() {
            register(router);
        } else {
            router.prefix(&server.path).group(register);
        }
    }

    fn url(&self, request: &Request) -> String {
        format!("{}{}", request.origin(), self.path)
    }

    fn base_url(&self, request: &Request) -> Option<String> {
        self.links.then(|| self.url(request))
    }
}

/// Registers the resources of one [`Server`].
#[derive(Debug)]
pub struct Resources<'r> {
    router: &'r mut Router,
    server: Arc<Server>,
}

impl Resources<'_> {
    /// Register the read routes of `M`: the index and show routes, and the related resource and
    /// relationship routes of each relationship. Chain the write routes you want.
    pub fn resource<M: Resource>(&mut self) -> ResourceRoutes<'_, M> {
        let kind = M::TYPE;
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
                |server, Params(id): Params<String>, request: Request| async move {
                    show::<M>(&server, &id, &request).await
                },
            ),
        );
        self.router.get(
            &format!("/{kind}/{{id}}/relationships/{{relationship}}"),
            with_server(
                Arc::clone(server),
                |server, Params((id, name)): Params<(String, String)>, request: Request| async move {
                    show_relationship::<M>(&server, &id, &name, &request).await
                },
            ),
        );
        self.router.get(
            &format!("/{kind}/{{id}}/{{relationship}}"),
            with_server(
                Arc::clone(server),
                |server, Params((id, name)): Params<(String, String)>, request: Request| async move {
                    show_related::<M>(&server, &id, &name, &request).await
                },
            ),
        );
        ResourceRoutes {
            router: &mut *self.router,
            server: Arc::clone(&self.server),
            model: PhantomData,
        }
    }
}

/// Wrap a handler that receives the server and the request, so the route gets a JSON:API
/// response or error.
fn with_server1<F, Fut>(
    server: Arc<Server>,
    handler: F,
) -> impl Fn(Request) -> BoxFuture<'static, Response> + Clone
where
    F: Fn(Arc<Server>, Request) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<JsonApiResponse, JsonApiError>> + Send + 'static,
{
    move |request| {
        let future = handler(Arc::clone(&server), request);
        Box::pin(async move { respond(future.await) })
    }
}

/// Like [`with_server1`], for a handler that also reads route parameters.
fn with_server<A, B, F, Fut>(
    server: Arc<Server>,
    handler: F,
) -> impl Fn(A, B) -> BoxFuture<'static, Response> + Clone
where
    F: Fn(Arc<Server>, A, B) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<JsonApiResponse, JsonApiError>> + Send + 'static,
{
    move |a, b| {
        let future = handler(Arc::clone(&server), a, b);
        Box::pin(async move { respond(future.await) })
    }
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
/// registered as each method runs, so the value may be dropped at any point.
pub struct ResourceRoutes<'r, M> {
    router: &'r mut Router,
    server: Arc<Server>,
    model: PhantomData<fn() -> M>,
}

impl<M> fmt::Debug for ResourceRoutes<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceRoutes")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl<M: Resource> ResourceRoutes<'_, M> {
    /// Register `POST /type`, which validates the document's attributes and relationships as
    /// `I` and creates the model by filling its columns from `I`.
    ///
    /// `I` is usually a `#[laravel::input(fills = Model)]` struct. Its field names are the
    /// snake-case attribute names, and a relationship's field holds the related id, or the list
    /// of ids of a to-many relationship.
    #[allow(clippy::return_self_not_must_use)]
    pub fn store<I>(self) -> Self
    where
        I: DeserializeOwned + ValidatesRequest + Fill<M> + Send + 'static,
    {
        self.store_with(|input: I| CreateBuilder::<M>::new().fill(input))
    }

    /// Register `POST /type`, which validates the document as `I` and creates the model with
    /// `create`.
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
        self.router.post(
            &format!("/{}", M::TYPE),
            with_server1(Arc::clone(&self.server), move |server, request: Request| {
                let create = Arc::clone(&create);
                async move { store::<M, I>(&server, request, create).await }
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
    /// model with `update`, which returns the updated model.
    #[allow(clippy::return_self_not_must_use)]
    pub fn update_with<I, F, Fut>(self, update: F) -> Self
    where
        I: DeserializeOwned + ValidatesRequest + Send + 'static,
        F: Fn(M, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<M>> + Send + 'static,
    {
        let update: UpdateFn<M, I> = Arc::new(move |model, input| Box::pin(update(model, input)));
        self.router.patch(
            &format!("/{}/{{id}}", M::TYPE),
            with_server(
                Arc::clone(&self.server),
                move |server, Params(id): Params<String>, request: Request| {
                    let update = Arc::clone(&update);
                    async move { update_resource::<M, I>(&server, &id, request, update).await }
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
                .filter(M::META.key.eq(M::META.key.get(&model).clone()))
                .delete()
                .await?;
            Ok(())
        })
    }

    /// Register `DELETE /type/{id}`, which deletes the model with `delete`.
    #[allow(clippy::return_self_not_must_use)]
    pub fn destroy_with<F, Fut>(self, delete: F) -> Self
    where
        F: Fn(M) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<()>> + Send + 'static,
    {
        let delete: DeleteFn<M> = Arc::new(move |model| Box::pin(delete(model)));
        self.router.delete(
            &format!("/{}/{{id}}", M::TYPE),
            with_server(
                Arc::clone(&self.server),
                move |server, Params(id): Params<String>, request: Request| {
                    let delete = Arc::clone(&delete);
                    async move { destroy::<M>(&server, &id, &request, delete).await }
                },
            ),
        );
        self
    }
}

/// The query that every lookup of `M` starts from: what `M::query()` returns, which `#[model]`
/// generates as an inherent function, so generic code reaches it through the same helper.
fn base_query<M: Resource>() -> Builder<M> {
    laravel::model::__query::<M>()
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

async fn find<M: Resource>(id: &str, request: &Request) -> Result<M, JsonApiError> {
    let key = parse_key::<M>(id).ok_or_else(JsonApiError::not_found)?;
    M::scope(request, base_query::<M>())?
        .filter(M::META.key.eq(key))
        .first()
        .await?
        .ok_or_else(JsonApiError::not_found)
}

fn document(data: Value, included: Vec<Value>) -> Map<String, Value> {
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
    let (context, tree) = Context::for_request::<M>(&parameters, server.base_url(request))?;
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
    for field in sorts {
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
        query = sort.apply(query, field.descending);
    }

    let page = match &schema.pagination {
        Some(pagination) => pagination.resolve(&parameters.page)?,
        None if parameters.page.is_empty() => None,
        None => {
            return Err(JsonApiError::bad_parameter(
                "page",
                "This resource is not paginated.",
            ));
        }
    };
    let (models, page) = match page {
        None => (query.get().await?, None),
        Some((number, size)) => {
            let paginator = query.paginate(size).page(number).await?;
            let meta = json!({
                "currentPage": paginator.current_page(),
                "perPage": paginator.per_page(),
                "from": (!paginator.items().is_empty()).then(|| (number - 1) * size + 1),
                "to": (!paginator.items().is_empty()).then(|| (number - 1) * size + paginator.items().len() as u64),
                "total": paginator.total(),
                "lastPage": paginator.last_page(),
            });
            let links = context.base_url.as_ref().map(|base| {
                page_links(
                    &format!("{base}/{}", M::TYPE),
                    request,
                    number,
                    size,
                    paginator.last_page(),
                )
            });
            (paginator.into_items(), Some((meta, links)))
        }
    };

    let (data, included) = encoder::compound(models, &tree, &context).await?;
    let mut document = document(Value::Array(data), included);
    if let Some((meta, links)) = page {
        document.insert("meta".to_owned(), json!({ "page": meta }));
        if let Some(links) = links {
            document.insert("links".to_owned(), links);
        }
    }
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

/// The `first`, `prev`, `next` and `last` links of a page, keeping the request's other
/// parameters.
fn page_links(url: &str, request: &Request, number: u64, size: u64, last: u64) -> Value {
    let query = request.uri().query().unwrap_or_default();
    let kept: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes())
        .filter(|(key, _)| !key.starts_with("page["))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let link = |page: u64| {
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        serializer.extend_pairs(&kept);
        serializer.append_pair("page[number]", &page.to_string());
        serializer.append_pair("page[size]", &size.to_string());
        Value::String(format!("{url}?{}", serializer.finish()))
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

async fn show<M: Resource>(
    server: &Server,
    id: &str,
    request: &Request,
) -> Result<JsonApiResponse, JsonApiError> {
    let parameters = parameters(request)?;
    let (context, tree) = Context::for_request::<M>(&parameters, server.base_url(request))?;
    let model = find::<M>(id, request).await?;
    authorize(M::authorize(Action::Show(&model), request)).await?;
    let (data, included) = encoder::compound(vec![model], &tree, &context).await?;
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
    let parameters = parameters(request)?;
    let (context, tree) = relationship
        .inner
        .related_context(&parameters, server.base_url(request))?;
    let mut model = find::<M>(id, request).await?;
    authorize(M::authorize(Action::ShowRelated(&model, name), request)).await?;
    relationship
        .inner
        .load(std::slice::from_mut(&mut model))
        .await?;
    let (data, included) = relationship.inner.related(&model, &tree, &context).await?;
    let mut document = document(data, included);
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
    let mut model = find::<M>(id, request).await?;
    authorize(M::authorize(
        Action::ShowRelationship(&model, name),
        request,
    ))
    .await?;
    relationship
        .inner
        .load(std::slice::from_mut(&mut model))
        .await?;
    let mut document = Map::new();
    document.insert(
        "data".to_owned(),
        relationship.inner.linkage(&model).unwrap_or(Value::Null),
    );
    if let Some(base) = server.base_url(request) {
        let url = format!("{base}/{}/{id}", M::TYPE);
        document.insert(
            "links".to_owned(),
            json!({ "self": format!("{url}/relationships/{name}"), "related": format!("{url}/{name}") }),
        );
    }
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

/// Reject a write whose body isn't a JSON:API document.
fn require_media_type(request: &Request) -> Result<(), JsonApiError> {
    let content_type = request.header(header::CONTENT_TYPE).unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if media_type.eq_ignore_ascii_case(MEDIA_TYPE) {
        return Ok(());
    }
    Err(JsonApiError::from_errors(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        [crate::ErrorObject::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!(
                "The request body must be a JSON:API document with the {MEDIA_TYPE} content type."
            ),
        )
        .header("Content-Type")],
    ))
}

/// Check the request document's `data` member: a resource object of type `M`, whose id is
/// `id` for an update and absent for a create.
fn check_document<M: Resource>(request: &Request, id: Option<&str>) -> Result<(), JsonApiError> {
    let document: Value = request
        .json()
        .map_err(|_| JsonApiError::bad_document("/", "The request body must be a JSON object."))?;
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
        (None, Some(_)) => Err(JsonApiError::from_errors(
            StatusCode::FORBIDDEN,
            [crate::ErrorObject::new(
                StatusCode::FORBIDDEN,
                "Client-generated ids are not supported.",
            )
            .pointer("/data/id")],
        )),
        (Some(_), None) => Err(JsonApiError::bad_document(
            "/data/id",
            "The id member is required.",
        )),
        (Some(expected), Some(given)) if expected != given => Err(JsonApiError::conflict(
            "/data/id",
            format!("The id {given} does not match the resource id {expected}."),
        )),
        _ => Ok(()),
    }
}

/// Replace the request's `data` input with the document's attributes and relationship ids, as
/// fields named the way validation and filling expect them.
fn flatten_input<M: Resource>(request: &mut Request) {
    request.transform_input(|input| {
        let Some(Value::Object(data)) = input.remove("data") else {
            return;
        };
        let schema = schema::<M>();
        if let Some(Value::Object(attributes)) = data.get("attributes") {
            for (name, value) in attributes {
                input.insert(schema.naming.input(name), value.clone());
            }
        }
        if let Some(Value::Object(relationships)) = data.get("relationships") {
            for (name, relationship) in relationships {
                let id = |identifier: &Value| {
                    let id = identifier.get("id").cloned().unwrap_or(Value::Null);
                    match schema.relationship_named(name) {
                        Some(relationship) => relationship.inner.input_id(&id),
                        None => id,
                    }
                };
                let ids = match relationship.get("data") {
                    Some(Value::Array(items)) => Value::Array(items.iter().map(id).collect()),
                    Some(Value::Null) => Value::Null,
                    Some(item) => id(item),
                    None => continue,
                };
                input.insert(schema.naming.input(name), ids);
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
        schema.naming.input(&relationship.name) == first || relationship.name == first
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

/// Encode one model as the primary data of a response, with the request's includes.
async fn single<M: Resource>(
    server: &Server,
    model: M,
    request: &Request,
) -> Result<Map<String, Value>, JsonApiError> {
    let parameters = parameters(request)?;
    let (context, tree) = Context::for_request::<M>(&parameters, server.base_url(request))?;
    let (data, included) = encoder::compound(vec![model], &tree, &context).await?;
    Ok(document(
        data.into_iter().next().unwrap_or(Value::Null),
        included,
    ))
}

async fn store<M: Resource, I>(
    server: &Server,
    mut request: Request,
    create: CreateFn<M, I>,
) -> Result<JsonApiResponse, JsonApiError>
where
    I: DeserializeOwned + ValidatesRequest + Send,
{
    require_media_type(&request)?;
    parameters(&request)?;
    authorize(M::authorize(Action::Store, &request)).await?;
    check_document::<M>(&request, None)?;
    flatten_input::<M>(&mut request);
    let input = validate::<M, I>(&request).await?;
    let model = create(input).await?;
    let location = format!(
        "{}/{}/{}",
        server.url(&request),
        M::TYPE,
        M::META.key.get(&model)
    );
    let document = single(server, model, &request).await?;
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
) -> Result<JsonApiResponse, JsonApiError>
where
    I: DeserializeOwned + ValidatesRequest + Send,
{
    require_media_type(&request)?;
    parameters(&request)?;
    let model = find::<M>(id, &request).await?;
    authorize(M::authorize(Action::Update(&model), &request)).await?;
    check_document::<M>(&request, Some(id))?;
    flatten_input::<M>(&mut request);
    let input = validate::<M, I>(&request).await?;
    let model = update(model, input).await?;
    let document = single(server, model, &request).await?;
    Ok(JsonApiResponse::ok(Value::Object(document)))
}

async fn destroy<M: Resource>(
    _server: &Server,
    id: &str,
    request: &Request,
    delete: DeleteFn<M>,
) -> Result<JsonApiResponse, JsonApiError> {
    let model = find::<M>(id, request).await?;
    authorize(M::authorize(Action::Destroy(&model), request)).await?;
    delete(model).await?;
    Ok(JsonApiResponse::no_content())
}
