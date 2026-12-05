//! Sorts: what each name in the `sort` query parameter orders the index query by.

use crate::schema::{Resource, Schema};
use laravel::db::{Builder, col};
use laravel::http::Request;
use laravel::model::{Model, Relation};
use std::{fmt, sync::Arc};

type Apply<M> = Arc<dyn Fn(Builder<M>, bool) -> Builder<M> + Send + Sync>;

/// How a sort orders the query.
enum Order<M> {
    /// With a callback.
    Apply(Apply<M>),
    /// By the count of the schema's relationship of this name.
    Countable(String),
}

impl<M> Clone for Order<M> {
    fn clone(&self) -> Self {
        match self {
            Self::Apply(apply) => Self::Apply(Arc::clone(apply)),
            Self::Countable(relationship) => Self::Countable(relationship.clone()),
        }
    }
}

/// A sort a resource allows, by its public name, such as `sort=-createdAt`.
///
/// A request that names a sort the schema doesn't list gets a `400`.
#[must_use]
pub struct Sort<M> {
    pub(crate) name: String,
    /// The column a [`Sort::column`] orders by, so cursor pagination knows whether the order
    /// already holds the key.
    pub(crate) column: Option<String>,
    /// Whether the sort orders by a relation count, which no cursor can page by.
    pub(crate) by_count: bool,
    order: Order<M>,
}

impl<M> Clone for Sort<M> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            column: self.column.clone(),
            by_count: self.by_count,
            order: self.order.clone(),
        }
    }
}

impl<M> fmt::Debug for Sort<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sort")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl<M: Model> Sort<M> {
    /// Sort by a column, such as `Sort::column("createdAt", "created_at")`.
    pub fn column(name: impl Into<String>, column: impl Into<String>) -> Self {
        let column = column.into();
        let ordered = column.clone();
        let mut sort = Self::custom(name, move |query, descending| {
            let column = col(&ordered);
            query.order_by(if descending {
                column.desc()
            } else {
                column.asc()
            })
        });
        sort.column = Some(column);
        sort
    }

    /// Sort with a callback that receives the query and whether the request asked for
    /// descending order, such as a sort by a subquery or a relation count.
    ///
    /// With [`CursorPagination`](crate::CursorPagination) the callback must order by columns,
    /// never expressions, and must not order by the resource key unless the pagination uses
    /// [`without_key_sort`](crate::CursorPagination::without_key_sort): the library can't see
    /// what a custom sort orders by, and the framework's cursor refuses a column ordered twice.
    pub fn custom(
        name: impl Into<String>,
        apply: impl Fn(Builder<M>, bool) -> Builder<M> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            column: None,
            by_count: false,
            order: Order::Apply(Arc::new(apply)),
        }
    }

    /// Sort by the number of related rows of a relation, such as
    /// `Sort::with_count("commentsCount", Post::comments)` for `sort=-commentsCount`, as
    /// laravel-json-api's `SortWithCount` does. The relationship needn't be in the schema, and
    /// the count isn't written to the document; use [`Sort::countable`] for that.
    ///
    /// The count is a subquery on the relation alone: the related type's
    /// [`Resource::scope`](crate::Resource::scope) doesn't constrain it. A cursor can't page
    /// by a count, so with [`CursorPagination`](crate::CursorPagination) a cursor page sorted by
    /// it is a `400`.
    pub fn with_count<F: Relation<M>>(name: impl Into<String>, relation: F) -> Self {
        let mut sort = Self::custom(name, move |query, descending| {
            let count = relation.count();
            query.order_by(if descending {
                count.desc()
            } else {
                count.asc()
            })
        });
        sort.by_count = true;
        sort
    }

    /// Sort by the number of related resources of the schema's relationship named
    /// `relationship`, such as `Sort::countable("comments")` for `sort=-comments`, as
    /// laravel-json-api's `SortCountable` does. Use [`Sort::countable_as`] to give the sort
    /// another name. When the relationship is [countable](crate::Relationship::countable), each
    /// resource's relationship `meta` also carries the count, as with `withCount`, read in the
    /// statement that orders the page so that the two always agree. A sort whose
    /// relationship the schema doesn't declare fails the request with a `500`.
    ///
    /// The count keeps the related resources that the related type's
    /// [`Resource::scope`](crate::Resource::scope) keeps for the request, as the relationship's
    /// linkage and includes do. A cursor can't page by a count, so with
    /// [`CursorPagination`](crate::CursorPagination) a cursor page sorted by it is a `400`.
    pub fn countable(relationship: impl Into<String>) -> Self {
        let relationship = relationship.into();
        Self::countable_as(relationship.clone(), relationship)
    }

    /// Like [`Sort::countable`], with the sort named `name`, such as
    /// `Sort::countable_as("commentsCount", "comments")`.
    pub fn countable_as(name: impl Into<String>, relationship: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            column: None,
            by_count: true,
            order: Order::Countable(relationship.into()),
        }
    }

    /// The public name, as the `sort` parameter spells it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The schema relationship a [`Sort::countable`] sort orders by.
    pub(crate) fn counted_relationship(&self) -> Option<&str> {
        match &self.order {
            Order::Countable(relationship) => Some(relationship),
            Order::Apply(_) => None,
        }
    }
}

impl<M: Resource> Sort<M> {
    /// Order `query` by this sort. A [`Sort::countable`] sort counts the related resources
    /// that the related type's scope keeps for `request`.
    pub(crate) fn apply(
        &self,
        query: Builder<M>,
        descending: bool,
        schema: &Schema<M>,
        request: &Request,
    ) -> laravel::Result<Builder<M>> {
        match &self.order {
            Order::Apply(apply) => Ok(apply(query, descending)),
            Order::Countable(name) => {
                let relationship = schema.relationship_named(name).ok_or_else(|| {
                    laravel::Error::msg(format!(
                        "the {} sort of {} counts the {name} relationship, which the schema \
                         doesn't declare",
                        self.name,
                        M::TYPE
                    ))
                })?;
                let count = relationship.inner.count_expr(request)?;
                Ok(query.order_by(if descending {
                    count.desc()
                } else {
                    count.asc()
                }))
            }
        }
    }
}
