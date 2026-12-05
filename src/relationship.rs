//! Relationships between resource types, and the includes that follow them.

use crate::document::{Included, identifier};
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::IncludeTree;
use crate::schema::{
    Context, Resource, column_of, connection_of, key_of, query_on, related_connection, schema,
};
use laravel::db::{Builder, IntoExpr, Values};
use laravel::http::Request;
use laravel::model::{
    Column, ComparableTo, IntoEager, IntoKeys, ManyToMany, Model, ModelList, Relation,
    UpdateBuilder,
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

    /// A writable to-one relationship through a `#[belongs_to]` relation that refers to the
    /// related model's key, whose foreign key is the column `foreign_key` of this model, such as
    /// `Relationship::belongs_to("author", Post::user, |post| post.user.try_loaded().map(Some), Post::user_id)`.
    ///
    /// `PATCH /type/{id}/relationships/{name}` sets the column to the related id, or to `NULL`
    /// for `null` when the column is an `Option`, through the model's update: on the connection
    /// the model was read from, with `updated_at` and the model's update hooks and events. The
    /// linkage is read from the column when the relation isn't loaded, so the relation must
    /// refer to the related key: for a `#[belongs_to(owner_key = ..)]` relation use
    /// [`belongs_to_owner_key`](Self::belongs_to_owner_key). [`to_one!`](crate::to_one) with
    /// `foreign_key = ..` builds it.
    pub fn belongs_to<F, R, T>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedOne<M, R>,
        foreign_key: Column<M, T>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
        T: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
    {
        Self::new(
            name,
            relation,
            Loaded::One(loaded),
            Some(Box::new(BelongsToWriter {
                foreign_key,
                owner_key: R::META.key,
                owner_is_key: true,
            })),
        )
    }

    /// A writable to-one relationship through a `#[belongs_to(owner_key = ..)]` relation, whose
    /// foreign key `foreign_key` of this model holds the column `owner_key` of the related
    /// model, such as
    /// `Relationship::belongs_to_owner_key("author", Post::user, |post| post.user.try_loaded().map(Some), Post::user_code, User::code)`.
    ///
    /// Writes like [`belongs_to`](Self::belongs_to), with the related row's `owner_key` value.
    /// The linkage is written only when the relation is loaded, since the column doesn't hold
    /// the related id. [`to_one!`](crate::to_one) with `foreign_key = .., owner_key = ..` builds
    /// it.
    pub fn belongs_to_owner_key<F, R, T, U>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedOne<M, R>,
        foreign_key: Column<M, T>,
        owner_key: Column<R, U>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
        T: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
        U: Serialize + Send + Sync + 'static,
    {
        Self::new(
            name,
            relation,
            Loaded::One(loaded),
            Some(Box::new(BelongsToWriter {
                foreign_key,
                owner_key,
                owner_is_key: false,
            })),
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
    /// The rows the relationship holds are the relation's own query (its foreign key and
    /// `filter`, on the connection the model was read from) as the related type's
    /// [`Resource::scope`] sees it; replacing one that holds rows the scope hides answers
    /// `403`, since it can't be complete. Replacing or attaching sets the column of the related rows
    /// to this resource's key, so the relation must refer to the parent's key: for a
    /// `#[has_many(local_key = ..)]` relation use [`has_many_local_key`](Self::has_many_local_key);
    /// replacing or detaching sets the column of the rows it removes to `NULL`, which needs an
    /// `Option` column (otherwise removing answers `403`). These are mass updates: they run no
    /// model hooks or events. [`to_many!`](crate::to_many) with `foreign_key = ..` builds it.
    pub fn has_many<F, R, T>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedMany<M, R>,
        foreign_key: Column<R, T>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M> + Fn(&M) -> Builder<R>,
        R: Resource,
        T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
    {
        Self::new(
            name,
            relation,
            Loaded::Many(loaded),
            Some(Box::new(HasManyWriter {
                relation,
                foreign_key,
                local_key: M::META.key,
            })),
        )
    }

    /// A writable to-many relationship through a `#[has_many(local_key = ..)]` relation, whose
    /// foreign key `foreign_key` of the related model holds the column `local_key` of this
    /// model, such as
    /// `Relationship::has_many_local_key("comments", Post::comments, |post| post.comments.try_loaded(), Comment::post_code, Post::code)`.
    ///
    /// Writes like [`has_many`](Self::has_many), setting the column of the related rows to this
    /// resource's `local_key` value; replacing or attaching answers `403` while that value is
    /// `NULL`, since no row can refer to it. [`to_many!`](crate::to_many) with
    /// `foreign_key = .., local_key = ..` builds it.
    pub fn has_many_local_key<F, R, T, L>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedMany<M, R>,
        foreign_key: Column<R, T>,
        local_key: Column<M, L>,
    ) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M> + Fn(&M) -> Builder<R>,
        R: Resource,
        T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
        L: Serialize + Send + Sync + 'static,
    {
        Self::new(
            name,
            relation,
            Loaded::Many(loaded),
            Some(Box::new(HasManyWriter {
                relation,
                foreign_key,
                local_key,
            })),
        )
    }

    /// A writable to-many relationship through a `#[belongs_to_many]` relation, whose writes go
    /// to the join table through the relation's `attach` and `detach`, such as
    /// `Relationship::belongs_to_many("tags", Post::tags, |post| post.tags.try_loaded())`.
    ///
    /// Replacing a relationship that holds resources the related type's [`Resource::scope`]
    /// hides answers `403`, since it can't be complete. The join rows are written without model
    /// hooks or events. [`belongs_to_many!`](crate::belongs_to_many) builds it.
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

    /// The resource linkage of a model that holds the relation `name`, without the related
    /// resources the request's scope hides: `null` for a to-one relation whose resource the scope
    /// hid as it loaded, `None` when it isn't loaded.
    fn linkage(&self, model: &M, name: &str, context: &Context) -> Option<Value>;

    /// Load the relation `name` into every model under the related type's scope for the
    /// request. A to-many relation loads only what the scope keeps, with one query. A to-one
    /// relation, which can't be loaded scoped when it can't be empty, loads and then checks its
    /// resources against the scope with one more query, unless the scope adds no clause; a
    /// model whose resource the scope hides is left without the relation, and `context` records
    /// it so its linkage reads `null`.
    fn load<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// Check the related resources some model already holds, loaded by the application rather
    /// than by an include, and those a `belongs_to` linkage reads from an unloaded model's
    /// foreign key, against the related type's scope, and record in `context` those it hides, so
    /// linkage leaves them out. One query per connection, none when there is nothing to check or
    /// the scope adds no clause.
    fn check_loaded<'a>(
        &'a self,
        models: &'a [M],
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// Add the related resources of `parents`, which hold the relation, to `included`, and
    /// follow the include paths below them.
    fn include<'a>(
        &'a self,
        parents: &'a [M],
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// The `data` and `included` members of the related resources of one model, which holds the
    /// relation, for the related resource route.
    fn related<'a>(
        &'a self,
        parent: &'a M,
        tree: &'a IncludeTree,
        request: &'a Request,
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
    /// related model, or whose row doesn't exist or, with a `scope` request, is outside the
    /// related type's [`Resource::scope`]. The rows are looked up on the connection the
    /// relation of `parent` queries (for a create, the one a new `M`'s relation would). One
    /// query per thousand ids.
    fn missing<'a>(
        &'a self,
        ids: Vec<String>,
        scope: Option<&'a Request>,
        parent: Option<&'a M>,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>>;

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

    /// Write the relationship of `parent` to the related resources named by `ids`, which exist
    /// (and, to attach or replace, the request can see). `Ok(Err(detail))` refuses the write,
    /// before or after it changes rows: the caller runs it in a transaction and rolls it back.
    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        ids: Vec<String>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>>;

    /// The connections a write of `parent`'s relationship runs on, without repeats: the one
    /// `parent` was read from and the one its relation queries (`None` for the default one).
    fn connections(&self, parent: &M) -> Vec<Option<String>>;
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

impl<F, M, R: Resource> Definition<F, M, R> {
    /// The related models a parent holds, or `None` when the relation isn't loaded.
    fn loaded_of<'a>(&self, parent: &'a M) -> Option<Vec<&'a R>> {
        match &self.loaded {
            Loaded::One(read) => read(parent).map(|related| related.into_iter().collect()),
            Loaded::Many(read) => read(parent).map(|related| related.iter().collect()),
        }
    }

    /// The identity of the resource that `parent`'s foreign key names, as the writer reads it
    /// when the relation isn't loaded: its key, on the connection the relation queries.
    fn written_identity(&self, parent: &M) -> Option<(Option<String>, R::Key)>
    where
        M: Model,
    {
        let linkage = self.writer.as_ref()?.linkage(parent)?;
        let key = crate::schema::parse_key::<R>(linkage.get("id")?.as_str()?)?;
        let connection = related_connection::<M, R>(Some(parent)).map(str::to_owned);
        Some((connection, key))
    }

    /// The related models a parent holds, without those the request's scope hides, or `None`
    /// when the relation isn't loaded.
    fn related_of<'a>(&self, parent: &'a M, context: &Context) -> Option<Vec<&'a R>> {
        self.loaded_of(parent).map(|related| {
            related
                .into_iter()
                .filter(|model| !context.is_hidden(R::TYPE, &identity(*model)))
                .collect()
        })
    }
}

/// The most keys one scope check binds, as the framework's eager loads do, so no query exceeds
/// a database's limit on bound parameters.
const CHUNK: usize = 1000;

/// A loaded model's connection and id: an id names one row only on one connection.
pub(crate) fn identity<R: Resource>(model: &R) -> (Option<String>, String) {
    (
        connection_of(model).map(str::to_owned),
        key_of(model).to_string(),
    )
}

/// The query of the resources of `R` that the request's scope keeps, on `connection` (`None`: the
/// one `R` names, else the default one), and whether the scope added a clause that can leave a
/// row out. The caller picks the connection: where a row was read from, or where a relation will
/// load. This and [`found_ids`] are the one place that checks resources against the scope by key.
fn scoped_query<R: Resource>(
    request: &Request,
    connection: Option<&str>,
) -> laravel::Result<(Builder<R>, bool)> {
    let base = query_on::<R>(connection);
    // `Builder`'s `Debug` prints the connection and the select (columns, clauses and bindings),
    // not the relations it loads: the same output means the scope can leave no row out.
    let unscoped = format!("{base:?}");
    let scoped = R::scope(request, base)?;
    let narrows = format!("{scoped:?}") != unscoped;
    Ok((scoped, narrows))
}

/// The ids among `keys` that `query` finds, CHUNK keys per query.
async fn found_ids<R: Resource>(
    query: &Builder<R>,
    keys: &[R::Key],
) -> laravel::Result<HashSet<String>> {
    let mut found = HashSet::new();
    for chunk in keys.chunks(CHUNK) {
        let models = query
            .clone()
            .filter(R::META.key.is_in(chunk.to_vec()))
            .get()
            .await?;
        found.extend(models.iter().map(|model| key_of(model).to_string()));
    }
    Ok(found)
}

/// The identities of the loaded models among `related` that `R::scope` hides for the request,
/// checked on the connection each was read from, even when the application loaded it from
/// another connection than the one `R` names.
async fn hidden_ids<R: Resource>(
    related: &[&R],
    request: &Request,
) -> laravel::Result<HashSet<(Option<String>, String)>> {
    let keys = related.iter().map(|model| {
        let connection = connection_of(*model).map(str::to_owned);
        (connection, key_of(*model).clone())
    });
    hidden_keys::<R>(keys, request).await
}

/// The identities among `keys`, related rows by connection and key, that `R::scope` hides for
/// the request: one query per connection, none where the scope adds no clause.
async fn hidden_keys<R: Resource>(
    keys: impl IntoIterator<Item = (Option<String>, R::Key)>,
    request: &Request,
) -> laravel::Result<HashSet<(Option<String>, String)>> {
    let mut groups: BTreeMap<Option<String>, BTreeMap<String, R::Key>> = BTreeMap::new();
    for (connection, key) in keys {
        groups
            .entry(connection)
            .or_default()
            .entry(key.to_string())
            .or_insert(key);
    }
    let mut hidden = HashSet::new();
    for (connection, keys) in groups {
        let (query, narrows) = scoped_query::<R>(request, connection.as_deref())?;
        if !narrows {
            continue;
        }
        let values: Vec<R::Key> = keys.values().cloned().collect();
        let found = found_ids(&query, &values).await?;
        hidden.extend(
            keys.into_keys()
                .filter(|id| !found.contains(id))
                .map(|id| (connection.clone(), id)),
        );
    }
    Ok(hidden)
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

    fn linkage(&self, model: &M, name: &str, context: &Context) -> Option<Value> {
        let identify = |related: &R| identifier(R::TYPE, &key_of(related).to_string());
        let Some(related) = self.related_of(model, context) else {
            if context.is_withheld(M::TYPE, &identity(model), name) {
                return Some(Value::Null);
            }
            // Read from the foreign key: `null` when the scope hides the resource it names.
            let linkage = self.writer.as_ref()?.linkage(model)?;
            let hidden = self
                .written_identity(model)
                .is_some_and(|(connection, key)| {
                    context.is_hidden(R::TYPE, &(connection, key.to_string()))
                });
            return Some(if hidden { Value::Null } else { linkage });
        };
        Some(if self.is_many() {
            Value::Array(related.into_iter().map(identify).collect())
        } else {
            related.into_iter().next().map_or(Value::Null, identify)
        })
    }

    fn load<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            if models.is_empty() {
                return Ok(());
            }
            match &self.loaded {
                Loaded::Many(_) => {
                    // The clauses run as `query` builds the load, so a failing scope is known
                    // before any row is read.
                    let mut failure = None;
                    let scoped =
                        self.relation
                            .query(|query| match R::scope(request, query.clone()) {
                                Ok(scoped) => scoped,
                                Err(error) => {
                                    failure = Some(error);
                                    query
                                }
                            });
                    if let Some(error) = failure {
                        return Err(error);
                    }
                    models.load(scoped).await
                }
                Loaded::One(read) => {
                    if !scoped_query::<R>(request, None)?.1 {
                        return models.load(self.relation).await;
                    }
                    // Loaded unscoped, since a relation that can't be empty fails a load that
                    // finds no row; a model whose resource the scope hides gets its copy from
                    // before the load back, so nothing that reads the model sees that resource.
                    let before = models.to_vec();
                    models.load(self.relation).await?;
                    let related: Vec<&R> = models
                        .iter()
                        .filter_map(|model| read(model).flatten())
                        .collect();
                    let hidden = hidden_ids::<R>(&related, request).await?;
                    if hidden.is_empty() {
                        return Ok(());
                    }
                    for (model, original) in models.iter_mut().zip(before) {
                        if read(model)
                            .flatten()
                            .is_some_and(|related| hidden.contains(&identity(related)))
                        {
                            *model = original;
                            context.withhold(M::TYPE, identity(model), name);
                        }
                    }
                    // A copy from before the load may hold the resource the application loaded.
                    context.hide(R::TYPE, hidden);
                    Ok(())
                }
            }
        })
    }

    fn check_loaded<'a>(
        &'a self,
        models: &'a [M],
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let related: Vec<&R> = models
                .iter()
                .filter_map(|model| self.loaded_of(model))
                .flatten()
                .collect();
            if !related.is_empty() {
                context.hide(R::TYPE, hidden_ids::<R>(&related, request).await?);
            }
            // The resources a `belongs_to` linkage reads from the foreign key of a model that
            // doesn't hold the relation.
            let written: Vec<_> = models
                .iter()
                .filter(|model| self.loaded_of(model).is_none())
                .filter_map(|model| self.written_identity(model))
                .collect();
            if !written.is_empty() {
                context.hide(R::TYPE, hidden_keys::<R>(written, request).await?);
            }
            Ok(())
        })
    }

    fn include<'a>(
        &'a self,
        parents: &'a [M],
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let mut seen = HashSet::new();
            let mut related: Vec<R> = Vec::new();
            for parent in parents {
                for model in self.related_of(parent, context).into_iter().flatten() {
                    if seen.insert(key_of(model).clone()) {
                        related.push(model.clone());
                    }
                }
            }
            encoder::load(&mut related, tree, request, context).await?;
            let schema = schema::<R>();
            for model in &related {
                included.add(schema.resource_object(model, context)?);
            }
            encoder::include(&related, tree, request, context, included).await
        })
    }

    fn related<'a>(
        &'a self,
        parent: &'a M,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<(Value, Vec<Value>)>> {
        Box::pin(async move {
            let related: Vec<R> = self
                .related_of(parent, context)
                .unwrap_or_default()
                .into_iter()
                .cloned()
                .collect();
            let (data, included) = encoder::compound(related, tree, request, context).await?;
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

    fn missing<'a>(
        &'a self,
        ids: Vec<String>,
        scope: Option<&'a Request>,
        parent: Option<&'a M>,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            let keys: Vec<R::Key> = ids
                .iter()
                .filter_map(|id| crate::schema::parse_key::<R>(id))
                .collect();
            let found: HashSet<String> = if keys.is_empty() {
                HashSet::new()
            } else {
                // Existence is checked even when the scope adds no clause, where the relation will
                // load: `R`'s own connection, else the parent's (the framework's rule for a related
                // query).
                let connection = related_connection::<M, R>(parent);
                let query = match scope {
                    Some(request) => scoped_query::<R>(request, connection)?.0,
                    None => query_on::<R>(connection),
                };
                found_ids(&query, &keys).await?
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
        parent: &'a mut M,
        request: &'a Request,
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
        writer.write(parent, request, mode, keys)
    }

    fn connections(&self, parent: &M) -> Vec<Option<String>> {
        let parent_connection = connection_of(parent).map(str::to_owned);
        let related = related_connection::<M, R>(Some(parent)).map(str::to_owned);
        let mut connections = vec![parent_connection];
        if !connections.contains(&related) {
            connections.push(related);
        }
        connections
    }
}

/// Writes one relationship: the join rows of a `#[belongs_to_many]` relation, or a foreign key
/// column of the parent or of the related rows.
trait Writer<M: Model, R: Model>: Send + Sync {
    /// Write `keys`, distinct keys of existing related rows (that the request can see, to attach
    /// or replace). `Ok(Err(detail))` refuses, before or after writing; the caller rolls back.
    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>>;

    /// The linkage the writer can tell without loading the relation.
    fn linkage(&self, model: &M) -> Option<Value> {
        let _ = model;
        None
    }
}

/// Convert a value into a column's type through their JSON form, so an `i64` key fills an
/// `i64` or `Option<i64>` column. `None` for `NULL` when the column isn't an `Option`.
fn column_value<K: Serialize, T: DeserializeOwned>(
    value: Option<&K>,
) -> laravel::Result<Option<T>> {
    let json = match value {
        Some(value) => serde_json::to_value(value).map_err(laravel::Error::from)?,
        None => Value::Null,
    };
    match serde_json::from_value(json) {
        Ok(value) => Ok(Some(value)),
        Err(_) if value.is_none() => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A `#[belongs_to]` relation, written through the parent's foreign key column, which holds
/// the related row's `owner_key`.
struct BelongsToWriter<M, R, T, U> {
    foreign_key: Column<M, T>,
    owner_key: Column<R, U>,
    /// Whether `owner_key` is the related key, so the column holds the related id.
    owner_is_key: bool,
}

impl<M, R, T, U> BelongsToWriter<M, R, T, U>
where
    R: Resource,
    T: DeserializeOwned,
    U: Serialize,
{
    /// The foreign key's value for the related row `key`, which exists and the request can
    /// see: the key itself, or the row's owner key.
    async fn value(&self, parent: &M, key: &R::Key, request: &Request) -> laravel::Result<Option<T>>
    where
        M: Model,
    {
        if self.owner_is_key {
            return column_value(Some(key));
        }
        let query = query_on::<R>(related_connection::<M, R>(Some(parent)));
        let related = R::scope(request, query)?
            .filter(R::META.key.eq(key.clone()))
            .first()
            .await?
            .ok_or_else(|| laravel::Error::msg("a checked related row disappeared"))?;
        column_value(Some(column_of(&related, self.owner_key)))
    }
}

impl<M, R, T, U> Writer<M, R> for BelongsToWriter<M, R, T, U>
where
    M: Resource,
    R: Resource,
    T: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
    U: Serialize + Send + Sync + 'static,
{
    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        Box::pin(async move {
            if mode != Mode::Replace {
                return Ok(Err("A to-one relationship can only be replaced.".to_owned()));
            }
            let value = match keys.first() {
                Some(key) => self.value(parent, key, request).await?,
                None => column_value::<(), T>(None)?,
            };
            let Some(value) = value else {
                return Ok(Err("The relationship cannot be cleared.".to_owned()));
            };
            UpdateBuilder::new(parent)
                .set(self.foreign_key, value)
                .await?;
            Ok(Ok(()))
        })
    }

    fn linkage(&self, model: &M) -> Option<Value> {
        if !self.owner_is_key {
            return None;
        }
        Some(
            match serde_json::to_value(column_of(model, self.foreign_key)).unwrap_or(Value::Null) {
                Value::Null => Value::Null,
                Value::String(id) => identifier(R::TYPE, &id),
                id => identifier(R::TYPE, &id.to_string()),
            },
        )
    }
}

/// A `#[has_many]` relation, written through the related rows' foreign key column, which holds
/// the parent's `local_key`.
struct HasManyWriter<F, M, R, T, L> {
    relation: F,
    foreign_key: Column<R, T>,
    local_key: Column<M, L>,
}

impl<F, M, R: Resource, T, L> HasManyWriter<F, M, R, T, L>
where
    T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
{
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

impl<M, R, F, T, L> Writer<M, R> for HasManyWriter<F, M, R, T, L>
where
    M: Resource,
    R: Resource,
    F: Fn(&M) -> Builder<R> + Send + Sync,
    T: DeserializeOwned + IntoExpr + ComparableTo<T> + Send + Sync + 'static,
    L: Serialize + Send + Sync + 'static,
{
    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        Box::pin(async move {
            // The value the related rows' foreign key holds, checked before any write: a `NULL`
            // local key matches no row, so writing it would only take rows from their owner.
            let local = serde_json::to_value(column_of(&*parent, self.local_key))
                .map_err(laravel::Error::from)?;
            if mode != Mode::Detach && !keys.is_empty() && local.is_null() {
                return Ok(Err(
                    "The relationship cannot be modified: the resource has no value for the relation's local key."
                        .to_owned(),
                ));
            }
            if let Some(refusal) = refuse_hidden(mode, request, (self.relation)(parent)).await? {
                return Ok(Err(refusal.to_owned()));
            }
            // Every write goes through the relation's own rows (foreign key, filter, connection)
            // or the checked keys on the relation's connection, never through the related scope.
            let owned = (self.relation)(parent);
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
                let owner: T = serde_json::from_value(local).map_err(laravel::Error::from)?;
                query_on::<R>(related_connection::<M, R>(Some(&*parent)))
                    .filter(R::META.key.is_in(keys.clone()))
                    .update_values(Values::new().set(self.foreign_key.name(), owner))
                    .await?;
            }
            written(mode, &keys, (self.relation)(&stored(parent).await?)).await
        })
    }
}

/// The writes of a `#[belongs_to_many]` relation that a relationship route needs: what the
/// relation's generated method returns, such as `post.tags()`.
#[doc(hidden)]
pub trait SyncRelation<R: Model>: Send + 'static {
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

/// Why a replace of a to-many relationship that holds resources the request can't see is
/// refused: JSON:API 1.0 §Updating To-Many Relationships allows only a complete replacement.
const INCOMPLETE_REPLACE: &str =
    "The relationship holds resources this request can't see, so it can't be completely replaced.";

/// Why a replace must be refused before it starts, if it must: a relationship that holds
/// resources the related scope hides can't be completely replaced (JSON:API 1.0 §Updating
/// To-Many Relationships allows a `403` for a replace the server doesn't allow, such as one of
/// resources the client hasn't seen). Attaching and removing don't depend on the scope: a removal
/// unlinks every requested resource that is linked, as the PHP package's detach does. `linked`
/// is the relation's query of the linked rows.
async fn refuse_hidden<R: Resource>(
    mode: Mode,
    request: &Request,
    linked: Builder<R>,
) -> laravel::Result<Option<&'static str>> {
    if mode != Mode::Replace {
        return Ok(None);
    }
    let visible = R::scope(request, linked.clone())?;
    Ok(hides_links(linked, visible)
        .await?
        .then_some(INCOMPLETE_REPLACE))
}

/// `parent` as this transaction stores it, read back by key on the connection it was read from:
/// a write can change its columns in the database (a trigger, a cascade), so what the write
/// checks and what the route answers come from the stored row, not the copy in memory.
pub(crate) async fn stored<M: Model>(parent: &M) -> laravel::Result<M> {
    query_on::<M>(connection_of(parent))
        .filter(M::META.key.eq(key_of(parent).clone()))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("the written resource disappeared"))
}

/// Check, after writing `keys`, that the relationship holds what the write asked for: `linked`,
/// the relation's query of the linked rows, holds every attached or replacing key and none of
/// the removed ones. A row that a write can't bring into the relation (one the relation's
/// `filter` leaves out) refuses the write, which the route then rolls back.
async fn written<R: Resource>(
    mode: Mode,
    keys: &[R::Key],
    linked: Builder<R>,
) -> laravel::Result<Result<(), String>> {
    if keys.is_empty() {
        return Ok(Ok(()));
    }
    let holds = mode != Mode::Detach;
    let held = keys_in(linked.filter(R::META.key.is_in(keys.to_vec()))).await?;
    let wrong = keys
        .iter()
        .find(|key| held.contains(&key.to_string()) != holds);
    Ok(match wrong {
        None => Ok(()),
        Some(key) if holds => Err(format!(
            "The relationship can't hold the {} resource {key}.",
            R::TYPE
        )),
        Some(key) => Err(format!(
            "The {} resource {key} can't be removed from the relationship.",
            R::TYPE
        )),
    })
}

/// Whether the relation's query `all` returns rows that `visible`, the same query through the
/// related scope, leaves out.
async fn hides_links<R: Model>(all: Builder<R>, visible: Builder<R>) -> laravel::Result<bool> {
    Ok(keys_in(all).await?.len() > keys_in(visible).await?.len())
}

/// The keys of the models `query` returns, as text.
async fn keys_in<R: Model>(query: Builder<R>) -> laravel::Result<HashSet<String>> {
    Ok(query
        .get()
        .await?
        .iter()
        .map(|model| key_of(model).to_string())
        .collect())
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
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        keys: Vec<R::Key>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        let relation = (self.relation)(parent);
        Box::pin(async move {
            if let Some(refusal) = refuse_hidden(mode, request, relation.linked()).await? {
                return Ok(Err(refusal.to_owned()));
            }
            if mode == Mode::Detach {
                if !keys.is_empty() {
                    relation.detach_keys(keys.clone()).await?;
                }
                return written(
                    mode,
                    &keys,
                    (self.relation)(&stored(parent).await?).linked(),
                )
                .await;
            }
            if mode == Mode::Replace {
                // Every linked resource is visible here, or the replace was refused above.
                let linked = keys_in(relation.linked()).await?;
                let wanted: HashSet<String> = keys.iter().map(ToString::to_string).collect();
                let removed: Vec<R::Key> = linked
                    .iter()
                    .filter(|key| !wanted.contains(*key))
                    .filter_map(|key| crate::schema::parse_key::<R>(key))
                    .collect();
                if !removed.is_empty() {
                    relation.detach_keys(removed).await?;
                }
            }
            if keys.is_empty() {
                return Ok(Ok(()));
            }
            // A resource already in the relationship is not added again (JSON:API 1.0).
            let linked = keys_in(relation.linked().filter(R::META.key.is_in(keys.clone()))).await?;
            let new: Vec<R::Key> = keys
                .iter()
                .filter(|key| !linked.contains(&key.to_string()))
                .cloned()
                .collect();
            if !new.is_empty() {
                relation.attach_keys(new).await?;
            }
            written(
                mode,
                &keys,
                (self.relation)(&stored(parent).await?).linked(),
            )
            .await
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
/// loading the relation ([`Relationship::belongs_to`]). Add `owner_key = User::code` for a
/// `#[belongs_to(owner_key = ..)]` relation ([`Relationship::belongs_to_owner_key`]).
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
    (
        $name:expr,
        $model:ident :: $field:ident,
        foreign_key = $owner:ident :: $column:ident,
        owner_key = $related:ident :: $key:ident
    ) => {
        $crate::Relationship::belongs_to_owner_key(
            $name,
            $model::$field,
            |model: &$model| $crate::__one(model.$field.try_loaded()),
            $owner::$column,
            $related::$key,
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
/// ([`Relationship::has_many`]). Add `local_key = Post::code` for a
/// `#[has_many(local_key = ..)]` relation ([`Relationship::has_many_local_key`]). For a
/// `#[belongs_to_many]` relation use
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
    (
        $name:expr,
        $model:ident :: $field:ident,
        foreign_key = $related:ident :: $column:ident,
        local_key = $owner:ident :: $key:ident
    ) => {
        $crate::Relationship::has_many_local_key(
            $name,
            $model::$field,
            |model: &$model| model.$field.try_loaded(),
            $related::$column,
            $owner::$key,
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
