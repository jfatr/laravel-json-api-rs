//! The service provider that renders the framework's own errors on JSON:API requests as
//! JSON:API error documents.

use crate::error::JsonApiError;
use crate::negotiation;
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Request, Response, header};
use std::{fmt, sync::Arc};

type Accept = Arc<dyn Fn(&laravel::Error, &Request) -> bool + Send + Sync>;

/// Renders the errors the framework answers a JSON:API request with as JSON:API error
/// documents, as `ExceptionParser::renderer()` does in laravel-json-api.
///
/// The resource routes answer their own errors as JSON:API documents. Some failures happen
/// before a route's handler runs, and the framework renders them: a body that isn't valid JSON
/// or is too large (`400`, `413`), a method a resource doesn't register (`405`), a path no
/// route matches (`404`). This provider registers a responder (`Errors::respond`) that rewrites
/// those responses into JSON:API error documents, keeping their status and headers (such as
/// `Allow`).
///
/// It decides as the PHP fork's `ExceptionParser::isRenderable`: by default, only when the
/// request's most preferred `Accept` type is `application/vnd.api+json`. The opt-ins
/// [`accepts_all`](Self::accepts_all), [`accepts_json`](Self::accepts_json) and
/// [`accept`](Self::accept) widen it, like `acceptsAll()`, `acceptsJson()` and `accept()`.
///
/// Add it with
/// `Application::configure().with_providers(|providers| { providers.add(laravel_json_api::service_provider()); })`.
#[derive(Clone, Default)]
pub struct JsonApiServiceProvider {
    all: bool,
    json: bool,
    accept: Vec<Accept>,
}

impl fmt::Debug for JsonApiServiceProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonApiServiceProvider")
            .field("all", &self.all)
            .field("json", &self.json)
            .field("accept", &self.accept.len())
            .finish()
    }
}

/// The provider that renders the framework's errors on JSON:API requests as JSON:API documents,
/// with the PHP fork's default rule.
#[must_use]
pub fn service_provider() -> JsonApiServiceProvider {
    JsonApiServiceProvider::new()
}

impl JsonApiServiceProvider {
    /// The provider with the default rule: the most preferred `Accept` type is JSON:API.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Render every error as a JSON:API document, whatever the request, as `acceptsAll()`.
    #[must_use = "the provider is a builder: use the returned provider"]
    pub fn accepts_all(mut self) -> Self {
        self.all = true;
        self
    }

    /// Also render the errors of requests whose preferred `Accept` type is JSON (`/json` or
    /// `+json`), as `acceptsJson()` with Laravel's `wantsJson()`.
    #[must_use = "the provider is a builder: use the returned provider"]
    pub fn accepts_json(mut self) -> Self {
        self.json = true;
        self
    }

    /// Also render the errors for which `accept` returns `true`, as `accept(Closure)`; for
    /// example, every request whose path starts with the API's prefix.
    #[must_use = "the provider is a builder: use the returned provider"]
    pub fn accept(
        mut self,
        accept: impl Fn(&laravel::Error, &Request) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.accept.push(Arc::new(accept));
        self
    }

    fn renders(&self, error: &laravel::Error, request: &Request) -> bool {
        // The same Accept parser as the routes' negotiation: quoted strings and `q` weights.
        let preferred = negotiation::preferred_range(request.headers());
        self.all
            // As the fork, exact equality: the JSON:API media type without parameters.
            || preferred
                .as_ref()
                .is_some_and(|range| negotiation::is_json_api(range.media_type) && !range.has_parameters)
            || (self.json && preferred.as_ref().is_some_and(negotiation::AcceptRange::is_json))
            || self.accept.iter().any(|accept| accept(error, request))
    }
}

impl ServiceProvider for JsonApiServiceProvider {
    fn register(&self, app: &mut Registrar) {
        let provider = self.clone();
        app.errors().respond(move |response, error, request| {
            if !provider.renders(error, request) {
                return response;
            }
            let mut rendered = JsonApiError::from_error(error, response.status()).into_response();
            for name in response.headers().keys() {
                if name == header::CONTENT_TYPE
                    || name == header::CONTENT_LENGTH
                    || rendered.headers().contains_key(name)
                {
                    continue;
                }
                for value in response.headers().get_all(name) {
                    rendered.headers_mut().append(name.clone(), value.clone());
                }
            }
            Response::from_http(rendered.into_http())
        });
    }
}
