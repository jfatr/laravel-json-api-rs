//! Custom actions: the request their handlers receive and the documents they answer with.

use crate::document::JsonApiResponse;
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::QueryParameters;
use crate::routes::document;
use crate::schema::{Context, Resource};
use laravel::http::Request;
use serde_json::Value;

/// The request of a custom action registered with
/// [`ResourceRoutes::action`](crate::ResourceRoutes::action) or
/// [`ResourceRoutes::action_with_id`](crate::ResourceRoutes::action_with_id): the framework's
/// request, already negotiated and with its body read, its JSON:API query parameters and the
/// server's URL, which [`JsonApiResponse::resource`] and [`JsonApiResponse::collection`] use to
/// encode documents as the built-in routes do.
#[derive(Debug)]
pub struct ActionRequest {
    request: Request,
    parameters: QueryParameters,
    base_url: Option<String>,
}

impl ActionRequest {
    pub(crate) const fn new(
        request: Request,
        parameters: QueryParameters,
        base_url: Option<String>,
    ) -> Self {
        Self {
            request,
            parameters,
            base_url,
        }
    }

    /// The framework's request: headers, input (`json`, `validate`), the authenticated user.
    pub const fn request(&self) -> &Request {
        &self.request
    }

    /// The framework's request, mutably, such as to transform its input before validating it.
    pub const fn request_mut(&mut self) -> &mut Request {
        &mut self.request
    }

    /// The framework's request, without the JSON:API data.
    pub fn into_request(self) -> Request {
        self.request
    }

    /// The request's JSON:API query parameters: `include`, `fields`, `sort`, `page` and
    /// `filter`. Only `include` and `fields` are applied by the encoders; the handler decides what
    /// the others mean.
    pub const fn parameters(&self) -> &QueryParameters {
        &self.parameters
    }

    /// The server's URL as the request reached it, such as `http://localhost/api/v1`, or `None`
    /// when the server's links are off.
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    fn context<M: Resource>(
        &self,
    ) -> Result<(Context<'_>, crate::query::IncludeTree), JsonApiError> {
        Context::for_request::<M>(&self.request, &self.parameters, self.base_url.clone())
    }
}

impl JsonApiResponse {
    /// A `200 OK` whose primary data is `model`, encoded as the show route encodes it: its
    /// links, the request's `include` paths in `included` and its sparse fieldsets, like
    /// `DataResponse::make($model)` in laravel-json-api.
    ///
    /// # Errors
    ///
    /// A `400` when `include` or `fields` isn't valid for `M`, and the database error of
    /// loading the included resources.
    pub async fn resource<M: Resource>(
        request: &ActionRequest,
        model: M,
    ) -> Result<Self, JsonApiError> {
        let (context, tree) = request.context::<M>()?;
        let (data, included) = encoder::compound(vec![model], &tree, &request.request, &context).await?;
        let data = data.into_iter().next().unwrap_or(Value::Null);
        Ok(Self::ok(Value::Object(document(data, included))))
    }

    /// A `200 OK` whose primary data is `models`, encoded as [`resource`](Self::resource)
    /// encodes one, like `DataResponse::make($models)` in laravel-json-api. The models are
    /// neither sorted nor paginated: the handler does that.
    ///
    /// # Errors
    ///
    /// A `400` when `include` or `fields` isn't valid for `M`, and the database error of
    /// loading the included resources.
    pub async fn collection<M: Resource>(
        request: &ActionRequest,
        models: Vec<M>,
    ) -> Result<Self, JsonApiError> {
        let (context, tree) = request.context::<M>()?;
        let (data, included) = encoder::compound(models, &tree, &request.request, &context).await?;
        Ok(Self::ok(Value::Object(document(
            Value::Array(data),
            included,
        ))))
    }
}
