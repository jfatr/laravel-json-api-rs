//! Pagination of the index: page-based (`page[number]`, `page[size]`) or cursor-based
//! (`page[after]`, `page[before]`, `page[limit]`).

use crate::error::JsonApiError;
use base64::Engine as _;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// How a schema paginates its index: [`PagePagination`] or [`CursorPagination`].
///
/// [`Schema::paginate`](crate::Schema::paginate) takes either strategy directly; this enum is
/// what it stores.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Pagination {
    /// Page-based pagination with `page[number]` and `page[size]`.
    Page(PagePagination),
    /// Cursor-based pagination with `page[after]`, `page[before]` and `page[limit]`.
    Cursor(CursorPagination),
}

impl Pagination {
    /// The size of the page that a request without a `page` parameter gets, or `None` when it
    /// gets every resource.
    pub(crate) fn default_size(&self) -> Option<u64> {
        let (default, max, always) = match self {
            Self::Page(page) => (page.default_size, page.max_size, page.always),
            Self::Cursor(cursor) => (cursor.default_limit, cursor.max_limit, cursor.always),
        };
        always.then_some(default.min(max).max(1))
    }
}

impl From<PagePagination> for Pagination {
    fn from(pagination: PagePagination) -> Self {
        Self::Page(pagination)
    }
}

impl From<CursorPagination> for Pagination {
    fn from(pagination: CursorPagination) -> Self {
        Self::Cursor(pagination)
    }
}

/// Page-based pagination: `page[number]` (from 1) and `page[size]`.
///
/// The index paginates with the framework's paginator, so each page runs a count query and a
/// page query. The document's `meta.page` holds `currentPage`, `perPage`, `from`, `to`, `total`
/// and `lastPage`, and its `links` hold `first`, `prev`, `next` and `last` when links are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePagination {
    pub(crate) default_size: u64,
    pub(crate) max_size: u64,
    pub(crate) always: bool,
}

impl PagePagination {
    /// Pages of `default_size` resources, when the request doesn't send `page[size]`.
    pub const fn new(default_size: u64) -> Self {
        Self {
            default_size,
            max_size: 250,
            always: true,
        }
    }

    /// The largest `page[size]` a request may ask for; a larger size is a `400`. Defaults to 250.
    #[must_use]
    pub const fn max_size(mut self, max_size: u64) -> Self {
        self.max_size = max_size;
        self
    }

    /// Paginate only when the request sends a `page` parameter, and return every resource
    /// otherwise. By default every index response is paginated.
    #[must_use]
    pub const fn only_when_requested(mut self) -> Self {
        self.always = false;
        self
    }

    /// The page number and size a request asks for, or `None` when it shouldn't paginate.
    pub(crate) fn resolve(
        &self,
        page: &Map<String, Value>,
    ) -> Result<Option<(u64, u64)>, JsonApiError> {
        if page.is_empty() && !self.always {
            return Ok(None);
        }
        for name in page.keys() {
            if name != "number" && name != "size" {
                return Err(JsonApiError::bad_parameter(
                    format!("page[{name}]"),
                    "Pagination accepts page[number] and page[size].",
                ));
            }
        }
        let read = |name: &str, default: u64| -> Result<u64, JsonApiError> {
            match page.get(name) {
                None => Ok(default),
                Some(value) => value
                    .as_str()
                    .and_then(|text| text.trim().parse::<u64>().ok())
                    .filter(|number| *number >= 1)
                    .ok_or_else(|| {
                        JsonApiError::bad_parameter(
                            format!("page[{name}]"),
                            "Expected a whole number of at least 1.",
                        )
                    }),
            }
        };
        let number = read("number", 1)?;
        let size = read("size", self.default_size.min(self.max_size).max(1))?;
        // The configured default never answers a `400` for a parameter the client didn't send.
        if page.contains_key("size") && size > self.max_size {
            return Err(JsonApiError::bad_parameter(
                "page[size]",
                format!("The page size must not be greater than {}.", self.max_size),
            ));
        }
        if number
            .checked_sub(1)
            .and_then(|offset| offset.checked_mul(size))
            .is_none_or(|offset| offset > i64::MAX as u64)
        {
            return Err(JsonApiError::bad_parameter(
                "page[number]",
                "The page number is too large.",
            ));
        }
        Ok(Some((number, size)))
    }
}

/// Cursor-based pagination, as `CursorPagination` in laravel-json-api: `page[after]`,
/// `page[before]` and `page[limit]`.
///
/// The index pages with the framework's cursor paginator, so a page runs one query (two with
/// [`with_total`](Self::with_total)) and never an offset, which suits large or changing
/// collections. A cursor is opaque text, as upstream: send the `page[after]` or `page[before]`
/// value of the `next` or `prev` link back unchanged. Each cursor wraps the framework's cursor
/// together with the sort order and the direction it belongs to, encrypted and authenticated with
/// the application's `APP_KEY` (`laravel::crypt`), so a client can't alter it and the
/// application needs a key. The index orders by the requested sort, or
/// the schema's default sort, and then by the resource key (descending unless
/// [`ascending`](Self::ascending)) so every row has one place in the order; each sorted column
/// must be one that is never `NULL`.
///
/// The document's `meta.page` holds `perPage`, `from`, `to` and `hasMore` (and `total` when
/// counted), and its `links` hold `first`, and `prev` and `next` when those pages exist, when
/// links are on. `from` and `to` are the cursors before the first and after the last resource of
/// the page, `null` when no page lies in that direction.
///
/// A `page[after]` or `page[before]` that isn't a cursor this index wrote, belongs to another sort
/// order (other sort fields or directions), or is sent under the other name, is a `400` naming
/// the parameter; the framework alone would answer the first page instead. When a request sends
/// both, `page[before]` wins, as upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPagination {
    pub(crate) default_limit: u64,
    pub(crate) max_limit: u64,
    pub(crate) always: bool,
    pub(crate) descending: bool,
    pub(crate) key_sort: bool,
    pub(crate) total: Total,
    pub(crate) after: String,
    pub(crate) before: String,
    pub(crate) limit: String,
}

/// When a cursor page counts every matching resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Total {
    Never,
    FirstPage,
    Always,
}

/// The page a cursor-paginated request asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CursorRequest {
    /// The cursor the request sent, if any.
    pub(crate) cursor: Option<RequestedCursor>,
    pub(crate) limit: u64,
}

/// A cursor a request sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestedCursor {
    pub(crate) text: String,
    /// `page[after]` or `page[before]`, with the configured key.
    pub(crate) parameter: String,
    /// Whether it came as `page[before]` rather than `page[after]`.
    pub(crate) before: bool,
}

impl CursorPagination {
    /// Pages of `default_limit` resources, when the request doesn't send `page[limit]`.
    pub fn new(default_limit: u64) -> Self {
        Self {
            default_limit,
            max_limit: 250,
            always: true,
            descending: true,
            key_sort: true,
            total: Total::Never,
            after: "after".to_owned(),
            before: "before".to_owned(),
            limit: "limit".to_owned(),
        }
    }

    /// The largest `page[limit]` a request may ask for; a larger limit is a `400`. Defaults to 250.
    #[must_use]
    pub const fn max_limit(mut self, max_limit: u64) -> Self {
        self.max_limit = max_limit;
        self
    }

    /// Paginate only when the request sends a `page` parameter, and return every resource
    /// otherwise. By default every index response is paginated.
    #[must_use]
    pub const fn only_when_requested(mut self) -> Self {
        self.always = false;
        self
    }

    /// Order by the resource key ascending after the sort, instead of descending (upstream's
    /// `withAscending`).
    #[must_use]
    pub const fn ascending(mut self) -> Self {
        self.descending = false;
        self
    }

    /// Don't append the resource key to the order (upstream's `withoutKeySort`). The sorts must
    /// then give every row its own place, or pages may skip or repeat rows.
    #[must_use]
    pub const fn without_key_sort(mut self) -> Self {
        self.key_sort = false;
        self
    }

    /// Count every matching resource into `meta.page.total` on each page (upstream's
    /// `withTotal`). Off by default: counting costs a second query.
    #[must_use]
    pub const fn with_total(mut self) -> Self {
        self.total = Total::Always;
        self
    }

    /// Count every matching resource into `meta.page.total` on the first page only, the one
    /// requested without a cursor (upstream's `withTotalOnFirstPage`).
    #[must_use]
    pub const fn with_total_on_first_page(mut self) -> Self {
        self.total = Total::FirstPage;
        self
    }

    /// Read the "after" cursor from `page[{key}]` instead of `page[after]` (upstream's
    /// `withAfterKey`). Give each of the three keys a distinct, non-empty name.
    #[must_use]
    pub fn with_after_key(mut self, key: impl Into<String>) -> Self {
        self.after = key.into();
        self
    }

    /// Read the "before" cursor from `page[{key}]` instead of `page[before]` (upstream's
    /// `withBeforeKey`).
    #[must_use]
    pub fn with_before_key(mut self, key: impl Into<String>) -> Self {
        self.before = key.into();
        self
    }

    /// Read the page size from `page[{key}]` instead of `page[limit]` (upstream's
    /// `withLimitKey`).
    #[must_use]
    pub fn with_limit_key(mut self, key: impl Into<String>) -> Self {
        self.limit = key.into();
        self
    }

    /// The cursor and limit a request asks for, or `None` when it shouldn't paginate.
    pub(crate) fn resolve(
        &self,
        page: &Map<String, Value>,
    ) -> Result<Option<CursorRequest>, JsonApiError> {
        if page.is_empty() && !self.always {
            return Ok(None);
        }
        for name in page.keys() {
            if *name != self.after && *name != self.before && *name != self.limit {
                return Err(JsonApiError::bad_parameter(
                    format!("page[{name}]"),
                    format!(
                        "Pagination accepts page[{}], page[{}] and page[{}].",
                        self.after, self.before, self.limit
                    ),
                ));
            }
        }
        let text = |name: &str| -> Result<Option<&str>, JsonApiError> {
            page.get(name)
                .map(|value| {
                    value.as_str().ok_or_else(|| {
                        JsonApiError::bad_parameter(
                            format!("page[{name}]"),
                            "Expected a single value.",
                        )
                    })
                })
                .transpose()
        };
        let limit = match text(&self.limit)? {
            // The configured default never answers a `400` for a parameter the client didn't send.
            None => self.default_limit.min(self.max_limit).max(1),
            Some(limit) => limit
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|limit| (1..=self.max_limit).contains(limit))
                .ok_or_else(|| {
                    JsonApiError::bad_parameter(
                        format!("page[{}]", self.limit),
                        format!("Expected a whole number from 1 to {}.", self.max_limit),
                    )
                })?,
        };
        // `page[before]` wins over `page[after]`, as in laravel-json-api's `Cursor`.
        let before = text(&self.before)?;
        let after = text(&self.after)?;
        let cursor = match (before, after) {
            (Some(text), _) => Some((text, &self.before, true)),
            (None, Some(text)) => Some((text, &self.after, false)),
            (None, None) => None,
        };
        let cursor = cursor.map(|(text, key, before)| RequestedCursor {
            text: text.to_owned(),
            parameter: format!("page[{key}]"),
            before,
        });
        Ok(Some(CursorRequest { cursor, limit }))
    }
}

/// URL-safe base64 without padding, read with or without it, so a cursor goes into a query
/// string as it is.
const URL_SAFE: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The cursor this library publishes: the framework's cursor, with the sort order and the
/// direction it belongs to. The framework's cursor records neither reliably, and a client could
/// forge one with values of any type, which would reach the database.
#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    /// The index and ordering the cursor was written for, such as `/api/v1/posts:viewCount|-id`.
    order: String,
    /// Whether it points before its row (`page[before]`) rather than after it.
    before: bool,
    /// The framework's cursor text.
    cursor: String,
}

/// Wrap one of the framework's cursors for `order` and direction, encrypted and authenticated
/// with the application's key, in URL-safe base64.
pub(crate) fn seal(order: &str, before: bool, cursor: String) -> laravel::Result<String> {
    let payload = laravel::crypt::encrypt(Envelope {
        order: order.to_owned(),
        before,
        cursor,
    })?;
    // `encrypt` writes standard base64, whose `+`, `/` and `=` a query string would escape.
    let bytes = STANDARD
        .decode(&payload)
        .map_err(|error| laravel::Error::msg(format!("unexpected encrypted payload: {error}")))?;
    Ok(URL_SAFE.encode(bytes))
}

/// The framework's cursor inside a cursor this library sealed for `order` (the index and its
/// ordering) and `before`.
///
/// # Errors
///
/// A `400` naming `parameter` when the text isn't a cursor this application sealed, points the
/// other way, or belongs to another ordering.
pub(crate) fn open(
    text: &str,
    parameter: &str,
    before: bool,
    order: &str,
) -> Result<String, JsonApiError> {
    let envelope = URL_SAFE
        .decode(text)
        .ok()
        .and_then(|bytes| laravel::crypt::decrypt::<Envelope>(&STANDARD.encode(bytes)).ok())
        .ok_or_else(|| {
            JsonApiError::bad_parameter(parameter, "Expected a cursor from a pagination link.")
        })?;
    if envelope.before != before {
        return Err(JsonApiError::bad_parameter(
            parameter,
            if before {
                "This cursor points after a resource: send it as the after cursor."
            } else {
                "This cursor points before a resource: send it as the before cursor."
            },
        ));
    }
    if envelope.order != order {
        return Err(JsonApiError::bad_parameter(
            parameter,
            "This cursor belongs to another index or sort order.",
        ));
    }
    Ok(envelope.cursor)
}
