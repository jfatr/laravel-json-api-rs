#![doc = include_str!("../README.md")]

mod document;
mod encoder;
mod error;
mod filter;
mod pagination;
mod query;
mod relationship;
mod routes;
mod schema;
mod sort;

pub use document::{
    Included, JSON_API_VERSION, JsonApiResponse, MEDIA_TYPE, ResourceObject, identifier,
};
pub use error::{ErrorObject, ErrorSource, JsonApiError};
pub use filter::Filter;
pub use pagination::PagePagination;
pub use query::{IncludeTree, QueryParameters, SortField};
#[doc(hidden)]
pub use relationship::__one;
pub use relationship::{LoadedMany, LoadedOne, OneValue, Relationship};
pub use routes::{ResourceRoutes, Resources, Server};
pub use schema::{Action, Naming, Resource, Schema};
pub use sort::Sort;
