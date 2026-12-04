//! Relationships between resource types, and the includes that follow them.

use crate::document::{Included, identifier};
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::IncludeTree;
use crate::schema::{Context, Resource, schema};
use laravel::db::{Builder, IntoExpr, Values};
use laravel::model::{
    Column, ComparableTo, IntoEager, IntoKeys, ManyToMany, Model, ModelList, Relation,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::{fmt, future::Future, pin::Pin, sync::Arc};

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Reads a loaded to-one relation: `None` when it isn't loaded, `Some(None)` when it's empty.
pub type LoadedOne<M, R> = for<'a> fn(&'a M) -> Option<Option<&'a R>>;

/// Reads a loaded to-many relation: `None` when it isn't loaded.
pub type LoadedMany<M, R> = for<'a> fn(&'a M) -> Option<&'a [R]>;

/// A relationship of a resource type, by its public name.
///
/// Build one with [`to_one!`](crate::to_one) or [`to_many!`](crate::to_many), which read the
/// model's relation field for you, or with [`Relationship::to_one`] and
/// [`Relationship::to_many`].
#[must_use]
pub struct Relationship<M> {
    pub(crate) name: String,
    pub(crate) includable: bool,
    pub(crate) inner: Arc<dyn AnyRelationship<M>>,
}

impl<M> Clone for Relationship<M> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            includable: self.includable,
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<M> fmt::Debug for Relationship<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Relationship")
            .field("name", &self.name)
            .field("type", &self.inner.related_type())
            .field("many", &self.inner.is_many())
            .field("includable", &self.includable)
            .finish()
    }
}

impl<M: Resource> Relationship<M> {
    /// A to-one relationship through a `#[belongs_to]`, `#[has_one]` or similar relation, such
    /// as `Relationship::to_one("author", Post::user, |post| post.user.try_loaded().map(Some))`.
    pub fn to_one<F, R>(name: impl Into<String>, relation: F, loaded: LoadedOne<M, R>) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
    {
        Self::new(name, relation, Loaded::One(loaded), None)
    }

    /// A writable to-one relationship through a `#[belongs_to]` relation, whose foreign key is
    /// the column `foreign_key` of this model, such as
    /// `Relationship::belongs_to("author", Post::user, |post| post.user.try_loaded().map(Some), Post::user_id)`.
    ///
    /// `PATCH /type/{id}/relationships/{name}` sets the column to the related id, or to `NULL`
    /// for `null` when the column is an `Option`. The linkage is written from the column when
    /// the relation isn't loaded. [`to_one!`](crate::to_one) with `foreign_key = ..` builds it.
    pub fn belongs_to<F, R, T>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedOne<M, R>,
        foreign_key: Column<M, T>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
        T: Serialize + DeserializeOwned + IntoExpr + Send + Sync + 'static,
    {
        Self::new(
            name,
            relation,
            Loaded::One(loaded),
            Some(Box::new(BelongsToWriter { foreign_key })),
        )
    }

    /// A to-many relationship through a `#[has_many]`, `#[belongs_to_many]` or similar
    /// relation, such as `Relationship::to_many("comments", Post::comments, |post| post.comments.try_loaded())`.
    pub fn to_many<F, R>(name: impl Into<String>, relation: F, loaded: LoadedMany<M, R>) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
    {
        Self::new(name, relation, Loaded::Many(loaded), None)
    }

    /// A writable to-many relationship through a `#[has_many]` relation, whose foreign key is
    /// the column `foreign_key` of the related model, such as
    /// `Relationship::has_many("comments", Post::comments, |post| post.comments.try_loaded(), Comment::post_id)`.
    ///
    /// Replacing or attaching sets the column of the related rows to this resource's id;
    /// replacing or detaching sets the column of the rows it removes to `NULL`, which needs an
    /// `Option` column (otherwise removing answers `403`). [`to_many!`](crate::to_many) with
    /// `foreign_key = ..` builds it.
    pub fn has_many<F, R, T>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedMany<M, R>,
        foreign_key: Column<R, T>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
        T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
    {
        Self::new(
            name,
            relation,
            Loaded::Many(loaded),
            Some(Box::new(HasManyWriter { foreign_key })),
        )
    }

    /// A writable to-many relationship through a `#[belongs_to_many]` relation, whose writes go
    /// to the join table through the relation's `sync`, `attach` and `detach`, such as
    /// `Relationship::belongs_to_many("tags", Post::tags, |post| post.tags.try_loaded())`.
    /// [`belongs_to_many!`](crate::belongs_to_many) builds it.
    pub fn belongs_to_many<F, R, W>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedMany<M, R>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M> + Fn(&M) -> W,
        R: Resource,
        W: SyncRelation<R>,
    {
        Self::new(
            name,
            relation,
            Loaded::Many(loaded),
            Some(Box::new(ManyToManyWriter { relation })),
        )
    }

    fn new<F, R>(
        name: impl Into<String>,
        relation: F,
        loaded: Loaded<M, R>,
        writer: Option<Box<dyn Writer<M, R>>>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
    {
        Self {
            name: name.into(),
            includable: true,
            inner: Arc::new(Definition {
                relation,
                loaded,
                writer,
            }),
        }
    }

    /// Reject include paths through this relationship.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn not_includable(mut self) -> Self {
        self.includable = false;
        self
    }

    /// The public name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The resource type of the related resources.
    pub fn related_type(&self) -> &'static str {
        self.inner.related_type()
    }
}

/// A relationship with its related type erased, so a schema can hold relationships to
/// different types.
pub(crate) trait AnyRelationship<M>: Send + Sync {
    fn related_type(&self) -> &'static str;

    fn is_many(&self) -> bool;

    /// The resource linkage of a model that holds the relation, or `None` when it isn't loaded.
    fn linkage(&self, model: &M) -> Option<Value>;

    /// Load the relation into every model, with one query.
    fn load<'a>(&'a self, models: &'a mut [M]) -> BoxFuture<'a, laravel::Result<()>>;

    /// Add the related resources of `parents`, which hold the relation, to `included`, and
    /// follow the include paths below them.
    fn include<'a>(
        &'a self,
        parents: &'a [M],
        tree: &'a IncludeTree,
        context: &'a Context,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// The `data` and `included` members of the related resources of one model, which holds the
    /// relation, for the related resource route.
    fn related<'a>(
        &'a self,
        parent: &'a M,
        tree: &'a IncludeTree,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<(Value, Vec<Value>)>>;

    fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError>;

    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>);

    /// The ids among `ids` that name no related resource: an id that isn't a valid key of the
    /// related model, or whose row doesn't exist. One query.
    fn missing<'a>(&'a self, ids: Vec<String>) -> BoxFuture<'a, laravel::Result<Vec<String>>>;

    /// The input value of a related id from a request document: the related model's key, so
    /// `"1"` reads as `1` for an integer key, or the id as sent when it isn't a valid key.
    fn input_id(&self, id: &Value) -> Value;

    /// Validate the request against the related type, for the related resource route.
    fn related_context(
        &self,
        parameters: &crate::query::QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Context, IncludeTree), JsonApiError>;

    /// Whether the relationship declares how to write it.
    fn writable(&self) -> bool;

    /// Write the relationship of `parent` to the related resources named by `ids`, which exist.
    /// `Ok(Err(detail))` refuses the write before it changes anything.
    fn write<'a>(
        &'a self,
        parent: &'a M,
        mode: Mode,
        ids: Vec<String>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>>;
}

/// How a relationship route writes the related resources it receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `PATCH`: the relationship becomes exactly the given resources.
    Replace,
    /// `POST`: add the given resources to a to-many relationship.
    Attach,
    /// `DELETE`: remove the given resources from a to-many relationship.
    Detach,
}

enum Loaded<M, R> {
    One(LoadedOne<M, R>),
    Many(LoadedMany<M, R>),
}

struct Definition<F, M, R> {
    relation: F,
    loaded: Loaded<M, R>,
    writer: Option<Box<dyn Writer<M, R>>>,
}

impl<F, M, R> Definition<F, M, R> {
    /// The related models a parent holds, or `None` when the relation isn't loaded.
    fn related_of<'a>(&self, parent: &'a M) -> Option<Vec<&'a R>> {
        match &self.loaded {
            Loaded::One(read) => read(parent).map(|related| related.into_iter().collect()),
            Loaded::Many(read) => read(parent).map(|related| related.iter().collect()),
        }
    }
}

impl<F, M, R> AnyRelationship<M> for Definition<F, M, R>
where
    F: Relation<M, Related = R> + IntoEager<M>,
    M: Resource,
    R: Resource,
{
    fn related_type(&self) -> &'static str {
        R::TYPE
    }

    fn is_many(&self) -> bool {
        matches!(self.loaded, Loaded::Many(_))
    }

    fn linkage(&self, model: &M) -> Option<Value> {
        let identify = |related: &R| identifier(R::TYPE, &R::META.key.get(related).to_string());
        match &self.loaded {
            Loaded::One(read) => read(model).map(|related| related.map_or(Value::Null, identify)),
            Loaded::Many(read) => {
                read(model).map(|related| Value::Array(related.iter().map(identify).collect()))
            }
        }
        .or_else(|| self.writer.as_ref()?.linkage(model))
    }

    fn load<'a>(&'a self, models: &'a mut [M]) -> BoxFuture<'a, laravel::Result<()>> {
        if models.is_empty() {
            return Box::pin(async { Ok(()) });
        }
        models.load(self.relation)
    }

    fn include<'a>(
        &'a self,
        parents: &'a [M],
        tree: &'a IncludeTree,
        context: &'a Context,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let mut seen = HashSet::new();
            let mut related: Vec<R> = Vec::new();
            for parent in parents {
                for model in self.related_of(parent).into_iter().flatten() {
                    if seen.insert(R::META.key.get(model).clone()) {
                        related.push(model.clone());
                    }
                }
            }
            encoder::load(&mut related, tree).await?;
            let schema = schema::<R>();
            for model in &related {
                included.add(schema.resource_object(model, context)?);
            }
            encoder::include(&related, tree, context, included).await
        })
    }

    fn related<'a>(
        &'a self,
        parent: &'a M,
        tree: &'a IncludeTree,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<(Value, Vec<Value>)>> {
        Box::pin(async move {
            let related: Vec<R> = self
                .related_of(parent)
                .unwrap_or_default()
                .into_iter()
                .cloned()
                .collect();
            let (data, included) = encoder::compound(related, tree, context).await?;
            let data = if self.is_many() {
                Value::Array(data)
            } else {
                data.into_iter().next().unwrap_or(Value::Null)
            };
            Ok((data, included))
        })
    }

    fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError> {
        schema::<R>().validate_include(tree, depth, prefix)
    }

    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>) {
        if !types.contains_key(R::TYPE) {
            schema::<R>().describe(types);
        }
    }

    fn related_context(
        &self,
        parameters: &crate::query::QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Context, IncludeTree), JsonApiError> {
        Context::for_request::<R>(parameters, base_url)
    }

    fn missing<'a>(&'a self, ids: Vec<String>) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            let keys: Vec<R::Key> = ids
                .iter()
                .filter_map(|id| crate::schema::parse_key::<R>(id))
                .collect();
            let found: HashSet<String> = if keys.is_empty() {
                HashSet::new()
            } else {
                crate::schema::base_query::<R>()
                    .filter(R::META.key.is_in(keys))
                    .get()
                    .await?
                    .iter()
                    .map(|model| R::META.key.get(model).to_string())
                    .collect()
            };
            Ok(ids
                .into_iter()
                .filter(|id| {
                    crate::schema::parse_key::<R>(id)
                        .is_none_or(|key| !found.contains(&key.to_string()))
                })
                .collect())
        })
    }

    fn input_id(&self, id: &Value) -> Value {
        id.as_str()
            .and_then(crate::schema::parse_key::<R>)
            .and_then(|key| serde_json::to_value(key).ok())
            .unwrap_or_else(|| id.clone())
    }

    fn writable(&self) -> bool {
        self.writer.is_some()
    }

    fn write<'a>(
        &'a self,
        parent: &'a M,
        mode: Mode,
        ids: Vec<String>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        let Some(writer) = &self.writer else {
            return Box::pin(async { Ok(Err("The relationship cannot be modified.".to_owned())) });
        };
        let mut seen = HashSet::new();
        let keys: Vec<R::Key> = ids
            .iter()
            .filter_map(|id| crate::schema::parse_key::<R>(id))
            .filter(|key| seen.insert(key.clone()))
            .collect();
        writer.write(parent, mode, keys)
    }
}

/// Writes one relationship: the join rows of a `#[belongs_to_many]` relation, or a foreign key
/// column of the parent or of the related rows.
trait Writer<M: Model, R: Model>: Send + Sync {
    /// Write `keys`, distinct keys of existing related rows. `Ok(Err(detail))` refuses before
    /// any write.
    fn write<'a>(
        &'a self,
        parent: &'a M,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>>;

    /// The linkage the writer can tell without loading the relation.
    fn linkage(&self, model: &M) -> Option<Value> {
        let _ = model;
        None
    }
}

/// Convert a key into a foreign key column's type through their JSON form, so an `i64` key
/// fills an `i64` or `Option<i64>` column. `None` for `NULL` when the column isn't an `Option`.
fn column_value<K: Serialize, T: DeserializeOwned>(key: Option<&K>) -> laravel::Result<Option<T>> {
    let value = match key {
        Some(key) => serde_json::to_value(key).map_err(laravel::Error::from)?,
        None => Value::Null,
    };
    match serde_json::from_value(value) {
        Ok(value) => Ok(Some(value)),
        Err(_) if key.is_none() => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A `#[belongs_to]` relation, written through the parent's foreign key column.
struct BelongsToWriter<M, T> {
    foreign_key: Column<M, T>,
}

impl<M, R, T> Writer<M, R> for BelongsToWriter<M, T>
where
    M: Resource,
    R: Resource,
    T: Serialize + DeserializeOwned + IntoExpr + Send + Sync + 'static,
{
    fn write<'a>(
        &'a self,
        parent: &'a M,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        Box::pin(async move {
            if mode != Mode::Replace {
                return Ok(Err("A to-one relationship can only be replaced.".to_owned()));
            }
            let Some(value) = column_value::<R::Key, T>(keys.first())? else {
                return Ok(Err("The relationship cannot be cleared.".to_owned()));
            };
            crate::schema::base_query::<M>()
                .filter(M::META.key.eq(M::META.key.get(parent).clone()))
                .update_values(Values::new().set(self.foreign_key.name(), value))
                .await?;
            Ok(Ok(()))
        })
    }

    fn linkage(&self, model: &M) -> Option<Value> {
        Some(match foreign_key_of(model, self.foreign_key) {
            Value::Null => Value::Null,
            Value::String(id) => identifier(R::TYPE, &id),
            id => identifier(R::TYPE, &id.to_string()),
        })
    }
}

/// The JSON form of a model's foreign key column. `Column::get` is hidden in laravel-rust 0.2,
/// but it is the only way to read a column of a model generically: no public API exposes a
/// relation's foreign key or a column's value (AGENTS.md, rule 8).
fn foreign_key_of<M, T: Serialize>(model: &M, column: Column<M, T>) -> Value {
    serde_json::to_value(column.get(model)).unwrap_or(Value::Null)
}

/// A `#[has_many]` relation, written through the related rows' foreign key column.
struct HasManyWriter<R, T> {
    foreign_key: Column<R, T>,
}

impl<R: Model, T> HasManyWriter<R, T>
where
    T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
{
    /// The related rows that belong to `parent`.
    fn owned<M: Model>(&self, parent: &M) -> laravel::Result<Builder<R>> {
        let owner: Option<T> = column_value(Some(M::META.key.get(parent)))?;
        let owner = owner.ok_or_else(|| laravel::Error::msg("a key never converts to NULL"))?;
        Ok(crate::schema::base_query::<R>().filter(self.foreign_key.eq(owner)))
    }

    /// Set the foreign key of the rows of `query` to `NULL`, or refuse when the column can't be
    /// `NULL` and the query matches a row.
    async fn release(&self, query: Builder<R>) -> laravel::Result<Result<(), String>> {
        match column_value::<(), T>(None)? {
            Some(null) => {
                query
                    .update_values(Values::new().set(self.foreign_key.name(), null))
                    .await?;
                Ok(Ok(()))
            }
            None if query.first().await?.is_some() => Ok(Err(
                "The related resources can't be removed from the relationship: they can't exist without it."
                    .to_owned(),
            )),
            None => Ok(Ok(())),
        }
    }
}

impl<M, R, T> Writer<M, R> for HasManyWriter<R, T>
where
    M: Resource,
    R: Resource,
    T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
{
    fn write<'a>(
        &'a self,
        parent: &'a M,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        Box::pin(async move {
            let owned = self.owned(parent)?;
            if mode != Mode::Attach {
                let removed = match (mode, keys.is_empty()) {
                    (Mode::Replace, true) => owned,
                    (Mode::Replace, false) => owned.filter(R::META.key.is_not_in(keys.clone())),
                    (_, true) => return Ok(Ok(())),
                    (_, false) => owned.filter(R::META.key.is_in(keys.clone())),
                };
                if let Err(refusal) = self.release(removed).await? {
                    return Ok(Err(refusal));
                }
            }
            if mode != Mode::Detach && !keys.is_empty() {
                let owner: Option<T> = column_value(Some(M::META.key.get(parent)))?;
                let owner =
                    owner.ok_or_else(|| laravel::Error::msg("a key never converts to NULL"))?;
                crate::schema::base_query::<R>()
                    .filter(R::META.key.is_in(keys))
                    .update_values(Values::new().set(self.foreign_key.name(), owner))
                    .await?;
            }
            Ok(Ok(()))
        })
    }
}

/// The writes of a `#[belongs_to_many]` relation that a relationship route needs: what the
/// relation's generated method returns, such as `post.tags()`.
#[doc(hidden)]
pub trait SyncRelation<R: Model>: Send + 'static {
    /// Link exactly `keys`.
    fn sync_keys(&self, keys: Vec<R::Key>) -> BoxFuture<'static, laravel::Result<()>>;

    /// Link `keys`, none of which is linked yet.
    fn attach_keys(&self, keys: Vec<R::Key>) -> BoxFuture<'static, laravel::Result<()>>;

    /// Unlink `keys`.
    fn detach_keys(&self, keys: Vec<R::Key>) -> BoxFuture<'static, laravel::Result<()>>;

    /// The query of the linked models.
    fn linked(&self) -> Builder<R>;
}

// `JoinItem` is hidden in laravel-rust 0.2, but it bounds every write of a `ManyToMany`, and no
// public trait names a relation's join row generically (AGENTS.md, rule 8). It is named here
// only.
impl<P: Model, R: Model, J: laravel::model::JoinItem<R>> SyncRelation<R> for ManyToMany<P, R, J>
where
    R::Key: IntoKeys<R, J::Values>,
{
    fn sync_keys(&self, keys: Vec<R::Key>) -> BoxFuture<'static, laravel::Result<()>> {
        let sync = self.sync(keys);
        Box::pin(async move { sync.await.map(drop) })
    }

    fn attach_keys(&self, keys: Vec<R::Key>) -> BoxFuture<'static, laravel::Result<()>> {
        Box::pin(self.attach(keys))
    }

    fn detach_keys(&self, keys: Vec<R::Key>) -> BoxFuture<'static, laravel::Result<()>> {
        let detach = self.detach(keys);
        Box::pin(async move { detach.await.map(drop) })
    }

    fn linked(&self) -> Builder<R> {
        self.clone().query()
    }
}

/// A `#[belongs_to_many]` relation, written through its join table.
struct ManyToManyWriter<F> {
    relation: F,
}

impl<M, R, F, W> Writer<M, R> for ManyToManyWriter<F>
where
    M: Resource,
    R: Resource,
    F: Fn(&M) -> W + Send + Sync,
    W: SyncRelation<R>,
{
    fn write<'a>(
        &'a self,
        parent: &'a M,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        let relation = (self.relation)(parent);
        Box::pin(async move {
            match mode {
                Mode::Replace => relation.sync_keys(keys).await?,
                Mode::Detach if keys.is_empty() => {}
                Mode::Detach => relation.detach_keys(keys).await?,
                Mode::Attach if keys.is_empty() => {}
                Mode::Attach => {
                    // A resource already in the relationship is not added again (JSON:API 1.0).
                    let linked: HashSet<String> = relation
                        .linked()
                        .filter(R::META.key.is_in(keys.clone()))
                        .get()
                        .await?
                        .iter()
                        .map(|model| R::META.key.get(model).to_string())
                        .collect();
                    let new: Vec<R::Key> = keys
                        .into_iter()
                        .filter(|key| !linked.contains(&key.to_string()))
                        .collect();
                    if !new.is_empty() {
                        relation.attach_keys(new).await?;
                    }
                }
            }
            Ok(Ok(()))
        })
    }
}

/// Converts what a to-one relation field holds into the related model, so `BelongsTo<User>` and
/// `BelongsTo<Option<User>>` both read as an optional user.
#[doc(hidden)]
pub trait OneValue<R> {
    fn one(&self) -> Option<&R>;
}

impl<R: laravel::model::Model> OneValue<R> for R {
    fn one(&self) -> Option<&R> {
        Some(self)
    }
}

impl<R: laravel::model::Model> OneValue<R> for Option<R> {
    fn one(&self) -> Option<&R> {
        self.as_ref()
    }
}

#[doc(hidden)]
pub fn __one<R, T: OneValue<R>>(loaded: Option<&T>) -> Option<Option<&R>> {
    loaded.map(OneValue::one)
}

/// A to-one [`Relationship`] through a model's relation field, such as `#[belongs_to]` or
/// `#[has_one]`, with or without `Option`.
///
/// `to_one!("author", Post::user)` exposes the `user` relation of `Post` as `author`. The model
/// must be named by a single identifier, so import it first.
///
/// `to_one!("author", Post::user, foreign_key = Post::user_id)` declares the foreign key of a
/// `#[belongs_to]` relation, which makes the relationship writable and its linkage known without
/// loading the relation ([`Relationship::belongs_to`]).
#[macro_export]
macro_rules! to_one {
    ($name:expr, $model:ident :: $field:ident) => {
        $crate::Relationship::to_one($name, $model::$field, |model: &$model| {
            $crate::__one(model.$field.try_loaded())
        })
    };
    ($name:expr, $model:ident :: $field:ident, foreign_key = $owner:ident :: $column:ident) => {
        $crate::Relationship::belongs_to(
            $name,
            $model::$field,
            |model: &$model| $crate::__one(model.$field.try_loaded()),
            $owner::$column,
        )
    };
}

/// A to-many [`Relationship`] through a model's relation field, such as `#[has_many]` or
/// `#[belongs_to_many]`.
///
/// `to_many!("comments", Post::comments)` exposes the `comments` relation of `Post`. The model
/// must be named by a single identifier, so import it first.
///
/// `to_many!("comments", Post::comments, foreign_key = Comment::post_id)` declares the foreign
/// key of a `#[has_many]` relation on the related model, which makes the relationship writable
/// ([`Relationship::has_many`]). For a `#[belongs_to_many]` relation use
/// [`belongs_to_many!`](crate::belongs_to_many).
#[macro_export]
macro_rules! to_many {
    ($name:expr, $model:ident :: $field:ident) => {
        $crate::Relationship::to_many($name, $model::$field, |model: &$model| {
            model.$field.try_loaded()
        })
    };
    ($name:expr, $model:ident :: $field:ident, foreign_key = $related:ident :: $column:ident) => {
        $crate::Relationship::has_many(
            $name,
            $model::$field,
            |model: &$model| model.$field.try_loaded(),
            $related::$column,
        )
    };
}

/// A writable to-many [`Relationship`] through a model's `#[belongs_to_many]` relation, whose
/// writes go to the join table ([`Relationship::belongs_to_many`]).
///
/// `belongs_to_many!("tags", Post::tags)` exposes the `tags` relation of `Post`. The model must
/// be named by a single identifier, so import it first.
#[macro_export]
macro_rules! belongs_to_many {
    ($name:expr, $model:ident :: $field:ident) => {
        $crate::Relationship::belongs_to_many($name, $model::$field, |model: &$model| {
            model.$field.try_loaded()
        })
    };
}
