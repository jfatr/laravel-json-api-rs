//! Pagination of the index: page-based (`page[number]`, `page[size]`) or cursor-based
//! (`page[after]`, `page[before]`, `page[limit]`).

use crate::error::JsonApiError;
use base64::Engine as _;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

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
        let size = read("size", self.default_size)?;
        if size > self.max_size {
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
/// value of the `next` or `prev` link back unchanged. The index orders by the requested sort, or
/// the schema's default sort, and then by the resource key (descending unless
/// [`ascending`](Self::ascending)) so every row has one place in the order; each sorted column
/// must be one that is never `NULL`.
///
/// The document's `meta.page` holds `perPage`, `from`, `to` and `hasMore` (and `total` when
/// counted), and its `links` hold `first`, and `prev` and `next` when those pages exist, when
/// links are on. `from` and `to` are the cursors before the first and after the last resource of
/// the page, `null` when no page lies in that direction.
///
/// A `page[after]` or `page[before]` that isn't a cursor of the index's current order, or a
/// cursor sent under the other name, is a `400` naming the parameter; the framework alone would
/// answer the first page instead. When a request sends both, `page[before]` wins, as upstream.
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
    /// The cursor, its parameter name, its column names, and whether it points before
    /// (`page[before]`) rather than after (`page[after]`).
    pub(crate) cursor: Option<RequestedCursor>,
    pub(crate) limit: u64,
}

/// A cursor a request sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestedCursor {
    pub(crate) text: String,
    /// `page[after]` or `page[before]`, with the configured key.
    pub(crate) parameter: String,
    pub(crate) columns: BTreeSet<String>,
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
            None => self.default_limit.max(1),
            Some(limit) => limit
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|limit| *limit >= 1)
                .ok_or_else(|| {
                    JsonApiError::bad_parameter(
                        format!("page[{}]", self.limit),
                        "Expected a whole number of at least 1.",
                    )
                })?,
        };
        if limit > self.max_limit {
            return Err(JsonApiError::bad_parameter(
                format!("page[{}]", self.limit),
                format!(
                    "The page limit must not be greater than {}.",
                    self.max_limit
                ),
            ));
        }
        // `page[before]` wins over `page[after]`, as in laravel-json-api's `Cursor`.
        let before = text(&self.before)?;
        let after = text(&self.after)?;
        let cursor = match (before, after) {
            (Some(text), _) => Some((text, &self.before, true)),
            (None, Some(text)) => Some((text, &self.after, false)),
            (None, None) => None,
        };
        let cursor = cursor
            .map(|(text, key, before)| {
                let parameter = format!("page[{key}]");
                match decode_cursor(text) {
                    Some((columns, points_to_next)) if points_to_next != before => {
                        Ok(RequestedCursor {
                            text: text.to_owned(),
                            parameter,
                            columns,
                            before,
                        })
                    }
                    Some(_) => Err(JsonApiError::bad_parameter(
                        parameter,
                        if before {
                            "This cursor points after a resource: send it as the after cursor."
                        } else {
                            "This cursor points before a resource: send it as the before cursor."
                        },
                    )),
                    None => Err(JsonApiError::bad_parameter(
                        parameter,
                        "Expected a cursor from a pagination link.",
                    )),
                }
            })
            .transpose()?;
        Ok(Some(CursorRequest { cursor, limit }))
    }
}

/// URL-safe base64 without padding, read with or without it: how the framework writes cursors.
const CURSOR: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The column names of a cursor and whether it points to the items after its row, or `None`
/// when `text` isn't a cursor.
///
/// laravel-rust reads cursor text that it can't decode, or that doesn't name every ordered
/// column, as a request for the first page, and has no public API to tell such text apart. A bad
/// cursor must be a `400` naming its parameter (JSON:API 1.0), so this reads the framework's
/// cursor format (URL-safe base64 of a JSON object of column values and `_pointsToNextItems`)
/// as far as needed to reject what it would ignore: anything but such an object, a direction
/// that doesn't match the parameter, and values it can't bind (`null`, lists, a typed value that
/// doesn't parse as its type). The routes then compare the columns with those of the cursors the
/// page returns.
pub(crate) fn decode_cursor(text: &str) -> Option<(BTreeSet<String>, bool)> {
    let json = CURSOR.decode(text).ok()?;
    let Value::Object(mut object) = serde_json::from_slice(&json).ok()? else {
        return None;
    };
    let Value::Bool(points_to_next) = object.remove("_pointsToNextItems")? else {
        return None;
    };
    let mut columns = BTreeSet::new();
    for (column, value) in object {
        let bindable = match &value {
            Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
            Value::Object(tagged) => tagged.len() == 1 && tagged.iter().all(parses_as_tagged),
            Value::Null | Value::Array(_) => false,
        };
        if !bindable {
            return None;
        }
        columns.insert(column);
    }
    Some((columns, points_to_next))
}

/// Whether a typed cursor value, such as `{"timestamp": "2026-11-04T02:41:00Z"}`, names a type
/// the framework writes and parses as that type, as the framework parses it to bind it.
fn parses_as_tagged((tag, value): (&String, &Value)) -> bool {
    use laravel::time::civil;
    let Some(text) = value.as_str() else {
        return false;
    };
    match tag.as_str() {
        "date" => text.parse::<civil::Date>().is_ok(),
        "time" => text.parse::<civil::Time>().is_ok(),
        "datetime" => text.parse::<civil::DateTime>().is_ok(),
        "timestamp" => text.parse::<laravel::time::Timestamp>().is_ok(),
        "decimal" => text.parse::<laravel::numeric::Decimal>().is_ok(),
        "uuid" => text.parse::<laravel::str::Uuid>().is_ok(),
        "ulid" => text.parse::<laravel::str::Ulid>().is_ok(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(json: &str) -> String {
        CURSOR.encode(json)
    }

    #[test]
    fn a_framework_cursor_decodes_to_its_columns_and_direction() {
        let text = encode(
            r#"{"created_at":{"timestamp":"2026-11-04T02:41:00Z"},"id":42,"slug":"a","_pointsToNextItems":false}"#,
        );
        let (columns, points_to_next) = decode_cursor(&text).expect("a cursor");
        assert_eq!(
            columns.into_iter().collect::<Vec<_>>(),
            ["created_at", "id", "slug"]
        );
        assert!(!points_to_next);
    }

    #[test]
    fn text_the_framework_would_ignore_is_no_cursor() {
        for json in [
            r#"{"id":1}"#,
            r#"[]"#,
            r#"{"_pointsToNextItems":"yes"}"#,
            r#"{"id":null,"_pointsToNextItems":true}"#,
            r#"{"id":[1],"_pointsToNextItems":true}"#,
            r#"{"at":{"timestamp":"yesterday"},"_pointsToNextItems":true}"#,
            r#"{"at":{"colour":"red"},"_pointsToNextItems":true}"#,
            r#"{"at":{"date":"2026-01-01","time":"10:00"},"_pointsToNextItems":true}"#,
        ] {
            assert_eq!(decode_cursor(&encode(json)), None, "{json}");
        }
        assert_eq!(decode_cursor("not a cursor"), None);
        assert_eq!(decode_cursor(""), None);
    }
}
