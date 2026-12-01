//! Page-based pagination with `page[number]` and `page[size]`.

use crate::error::JsonApiError;
use serde_json::{Map, Value};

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
