//! Sorts: what each name in the `sort` query parameter orders the index query by.

use laravel::db::{Builder, col};
use laravel::model::Model;
use std::{fmt, sync::Arc};

type Apply<M> = Arc<dyn Fn(Builder<M>, bool) -> Builder<M> + Send + Sync>;

/// A sort a resource allows, by its public name, such as `sort=-createdAt`.
///
/// A request that names a sort the schema doesn't list gets a `400`.
#[must_use]
pub struct Sort<M> {
    pub(crate) name: String,
    /// The column a [`Sort::column`] orders by, so cursor pagination knows whether the order
    /// already holds the key.
    pub(crate) column: Option<String>,
    apply: Apply<M>,
}

impl<M> Clone for Sort<M> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            column: self.column.clone(),
            apply: Arc::clone(&self.apply),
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
            apply: Arc::new(apply),
        }
    }

    /// The public name, as the `sort` parameter spells it.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn apply(&self, query: Builder<M>, descending: bool) -> Builder<M> {
        (self.apply)(query, descending)
    }
}
