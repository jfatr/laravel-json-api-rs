//! JSON:API error objects and the error documents that carry them.

use crate::document::{JSON_API_VERSION, MEDIA_TYPE};
use laravel::http::{IntoResponse, Response, StatusCode, header};
use laravel::validation::{InvalidInput, ValidationError};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fmt;

/// One JSON:API [error object](https://jsonapi.org/format/#error-objects).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ErrorObject {
    /// A unique identifier for this occurrence of the problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The HTTP status code, as a string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// An application-specific error code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// A short summary of the problem that doesn't change between occurrences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// An explanation specific to this occurrence of the problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// What part of the request caused the problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ErrorSource>,
    /// Non-standard meta-information.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

/// The `source` member of an [`ErrorObject`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ErrorSource {
    /// A JSON pointer into the request document, such as `/data/attributes/title`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    /// The query parameter that caused the error, such as `include`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameter: Option<String>,
    /// The request header that caused the error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
}

impl ErrorObject {
    /// An error with the status's reason as its title and `detail` as its detail.
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status: Some(status.as_u16().to_string()),
            title: status.canonical_reason().map(str::to_owned),
            detail: Some(detail.into()),
            ..Self::default()
        }
    }

    /// Point the error at a member of the request document.
    #[must_use]
    pub fn pointer(mut self, pointer: impl Into<String>) -> Self {
        self.source.get_or_insert_with(ErrorSource::default).pointer = Some(pointer.into());
        self
    }

    /// Point the error at a query parameter.
    #[must_use]
    pub fn parameter(mut self, parameter: impl Into<String>) -> Self {
        self.source
            .get_or_insert_with(ErrorSource::default)
            .parameter = Some(parameter.into());
        self
    }

    /// Point the error at a request header.
    #[must_use]
    pub fn header(mut self, header: impl Into<String>) -> Self {
        self.source.get_or_insert_with(ErrorSource::default).header = Some(header.into());
        self
    }

    /// Set an application-specific error code.
    #[must_use]
    pub fn code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
}

/// A failed JSON:API request: an HTTP status and the error objects of its error document.
///
/// It renders as `{"jsonapi": {...}, "errors": [...]}` with the `application/vnd.api+json`
/// content type. A [`laravel::Error`] converts into one, keeping its status, and so does a
/// [`ValidationError`], whose field errors become one error object per message.
#[derive(Debug, Clone)]
pub struct JsonApiError {
    status: StatusCode,
    errors: Vec<ErrorObject>,
}

impl JsonApiError {
    /// An error document with one error object.
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self::from_errors(status, [ErrorObject::new(status, detail)])
    }

    /// An error document with the given error objects.
    pub fn from_errors(status: StatusCode, errors: impl IntoIterator<Item = ErrorObject>) -> Self {
        Self {
            status,
            errors: errors.into_iter().collect(),
        }
    }

    /// A `400 Bad Request` caused by a query parameter.
    pub fn bad_parameter(parameter: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::from_errors(
            StatusCode::BAD_REQUEST,
            [ErrorObject::new(StatusCode::BAD_REQUEST, detail).parameter(parameter)],
        )
    }

    /// A `400 Bad Request` caused by a member of the request document.
    pub fn bad_document(pointer: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::from_errors(
            StatusCode::BAD_REQUEST,
            [ErrorObject::new(StatusCode::BAD_REQUEST, detail).pointer(pointer)],
        )
    }

    /// A `404 Not Found`.
    pub fn not_found() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "The requested resource does not exist.",
        )
    }

    /// A `403 Forbidden`.
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "This action is unauthorized.")
    }

    /// A `409 Conflict` caused by a member of the request document.
    pub fn conflict(pointer: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::from_errors(
            StatusCode::CONFLICT,
            [ErrorObject::new(StatusCode::CONFLICT, detail).pointer(pointer)],
        )
    }

    /// Field errors as a `422 Unprocessable Content`, one error object per message.
    ///
    /// `pointer` maps each field path that validation reported, such as `title` or `tags.0`, to
    /// the JSON pointer of the member that held it in the request document.
    pub fn invalid(invalid: &InvalidInput, pointer: impl Fn(&str) -> String) -> Self {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        let errors = invalid.errors().iter().flat_map(|(field, messages)| {
            let pointer = pointer(field);
            messages.iter().map(move |message| {
                ErrorObject::new(status, message.clone()).pointer(pointer.clone())
            })
        });
        Self::from_errors(status, errors)
    }

    /// Convert a validation error, mapping field paths to pointers with `pointer`.
    pub fn from_validation(error: ValidationError, pointer: impl Fn(&str) -> String) -> Self {
        match error {
            ValidationError::Invalid(invalid) => Self::invalid(&invalid, pointer),
            ValidationError::Failed(error) => error.into(),
        }
    }

    /// The error document of a framework error rendered with `status`, without reporting it.
    ///
    /// Field errors (`InvalidInput`) keep one error object per message. A `5xx` says
    /// "Server Error" unless the application runs in debug mode, as the framework's own error
    /// pages do. Any other status keeps the error's message as its detail, without the
    /// [context](laravel::Error::context) added to it, which is for developers.
    pub fn from_error(error: &laravel::Error, status: StatusCode) -> Self {
        if let Some(invalid) = error.downcast_ref::<InvalidInput>() {
            return Self::invalid(invalid, |field| format!("/{}", field.replace('.', "/")));
        }
        if status.is_server_error() {
            let detail = if debug() {
                error.to_string()
            } else {
                "Server Error".to_owned()
            };
            return Self::new(status, detail);
        }
        Self::new(status, client_message(error, status))
    }

    /// The HTTP status of the response.
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// The error objects of the document.
    pub fn errors(&self) -> &[ErrorObject] {
        &self.errors
    }

    /// The error document, as JSON.
    pub fn to_document(&self) -> Value {
        json!({ "jsonapi": { "version": JSON_API_VERSION }, "errors": self.errors })
    }
}

impl From<laravel::Error> for JsonApiError {
    /// Convert with the error's own status. A `5xx` is reported, as the framework reports the
    /// failures it renders itself. A `JsonApiError` the framework error carries, such as one a
    /// custom action's `?` turned into the framework's error inside `laravel::db::transaction`,
    /// comes back as it was, with its status and `source`, unless the framework error was given
    /// another status (`Error::new(503, ..)`), which it keeps. laravel-rust doesn't publish
    /// whether a status was given, so `Error::new(500, ..)` reads as the `500` that `?` leaves.
    fn from(error: laravel::Error) -> Self {
        let status = error.status();
        if let Some(inner) = error.downcast_ref::<Self>()
            && (status == StatusCode::INTERNAL_SERVER_ERROR || status == inner.status)
        {
            return inner.clone();
        }
        let converted = Self::from_error(&error, status);
        if status.is_server_error() {
            laravel::report(error);
        }
        converted
    }
}

impl From<ValidationError> for JsonApiError {
    fn from(error: ValidationError) -> Self {
        Self::from_validation(error, |field| format!("/{}", field.replace('.', "/")))
    }
}

/// The detail of a client error: its message without any context, which is for developers.
///
/// Laravel's own context entries are peeled off `Display` with `Error::chain`, which lists them
/// first. When a single error remains (an `abort`, a typed error without source or context),
/// its message is the detail. When more remain, the public API can't tell a context wrapped
/// inside the error (`anyhow`'s) or a source from the error that set the status, so the detail
/// is the status's reason phrase rather than text a developer meant to keep private.
fn client_message(error: &laravel::Error, status: StatusCode) -> String {
    let full = error.to_string();
    let entries: Vec<String> = error.chain().map(ToString::to_string).collect();
    let mut rest = full.as_str();
    let mut index = 0;
    while index < entries.len() && rest != entries[index] {
        match rest.strip_prefix(&format!("{}: ", entries[index])) {
            Some(after) => {
                rest = after;
                index += 1;
            }
            None => break,
        }
    }
    if index + 1 == entries.len() && rest == entries[index] {
        rest.to_owned()
    } else {
        status.canonical_reason().unwrap_or("Error").to_owned()
    }
}

/// Whether the application runs in debug mode; `false` outside an application.
fn debug() -> bool {
    laravel::context::Context::current().is_some() && laravel::config().app.debug
}

impl fmt::Display for JsonApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = self
            .errors
            .first()
            .and_then(|error| error.detail.as_deref().or(error.title.as_deref()))
            .unwrap_or("JSON:API error");
        write!(f, "{} {detail}", self.status.as_u16())
    }
}

impl std::error::Error for JsonApiError {}

impl IntoResponse for JsonApiError {
    fn into_response(self) -> Response {
        let body = self.to_document().to_string();
        let mut response = (self.status, body).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static(MEDIA_TYPE),
        );
        response
    }
}
