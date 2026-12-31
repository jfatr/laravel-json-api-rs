#![doc = include_str!("../README.md")]

mod action;
mod document;
mod encoder;
mod error;
mod filter;
mod morph;
mod negotiation;
mod pagination;
mod provider;
mod query;
mod relationship;
mod routes;
mod schema;
mod sort;

pub use action::ActionRequest;
pub use document::{
    Included, JSON_API_VERSION, JsonApiResponse, MEDIA_TYPE, ResourceObject, identifier,
};
pub use error::{ErrorObject, ErrorSource, JsonApiError};
pub use filter::Filter;
pub use morph::{MorphTypes, MorphVariant};
pub use pagination::{CursorPagination, PagePagination, Pagination};
pub use provider::{JsonApiServiceProvider, service_provider};
pub use query::{IncludeTree, QueryParameters, SortField};
#[doc(hidden)]
pub use relationship::__one;
pub use relationship::{
    CountOf, LoadedMany, LoadedOne, OneValue, Relationship, SyncRelation, UnloadOne,
};
pub use routes::{ResourceInfo, ResourceRoutes, Resources, Server};
pub use schema::{Action, Naming, RenameAll, Resource, Schema};
pub use sort::Sort;
