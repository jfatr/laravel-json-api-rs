//! Relationships between resource types, and the includes that follow them.

use crate::document::{Included, identifier};
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::IncludeTree;
use crate::schema::{
    Context, Resource, column_of, connection_of, key_of, query_on, related_connection, schema,
};
use laravel::db::{Builder, Expr, IntoExpr, Values};
use laravel::http::Request;
use laravel::model::{
    Column, ComparableTo, Eager, IntoEager, IntoKeys, ManyToMany, Model, ModelList, Relation,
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

/// Unloads a to-one relation from a model, such as `|post| post.user = Default::default()`:
/// every relation field of `#[model]` is unloaded by default.
pub type UnloadOne<M> = fn(&mut M);

/// Reads the number of related resources that a count query loaded into a model, such as
/// `|post| post.comments.count()`.
pub type CountOf<M> = fn(&M) -> u64;

/// A related resource that a request names or a row refers to: its type and id.
pub(crate) type Linked = (&'static str, String);

/// The meta member that holds a relationship's count, as in laravel-json-api.
const COUNT_KEY: &str = "count";

/// A relationship of a resource type, by its public name.
///
/// Build one with [`to_one!`](crate::to_one) or [`to_many!`](crate::to_many), which read the
/// model's relation field for you, or with [`Relationship::to_one`] and
/// [`Relationship::to_many`].
#[must_use]
pub struct Relationship<M> {
    pub(crate) name: String,
    pub(crate) includable: bool,
    pub(crate) unload: Option<UnloadOne<M>>,
    pub(crate) inner: Arc<dyn AnyRelationship<M>>,
    count: Option<CountOf<M>>,
    countable: bool,
    count_in_relationship: Option<bool>,
    count_as: Option<String>,
}

impl<M> Clone for Relationship<M> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            includable: self.includable,
            unload: self.unload,
            inner: Arc::clone(&self.inner),
            count: self.count,
            countable: self.countable,
            count_in_relationship: self.count_in_relationship,
            count_as: self.count_as.clone(),
        }
    }
}

impl<M> fmt::Debug for Relationship<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Relationship")
            .field("name", &self.name)
            .field("types", &self.inner.related_types())
            .field("many", &self.inner.is_many())
            .field("includable", &self.includable)
            .field("countable", &self.countable)
            .field("count_in_relationship", &self.count_in_relationship)
            .field("count_as", &self.count_as)
            .finish_non_exhaustive()
    }
}

impl<M> Relationship<M> {
    /// Load this relationship alone into `models` under the related type's scope, as
    /// [`AnyRelationship::load`] does, and unload at once a to-one resource the scope hides: no
    /// other relationship of the response reads the relation.
    pub(crate) async fn load_alone(
        &self,
        models: &mut [M],
        request: &Request,
        context: &Context<'_>,
    ) -> laravel::Result<()> {
        let hidden = self
            .inner
            .load(models, &self.name, self.unload.is_some(), request, context)
            .await?;
        if let Some(unload) = self.unload {
            for index in hidden {
                unload(&mut models[index]);
            }
        }
        Ok(())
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
        Self::from_inner(
            name,
            Arc::new(Definition {
                relation,
                loaded,
                writer,
            }),
        )
    }

    /// An includable relationship that can't be counted.
    pub(crate) fn from_inner(name: impl Into<String>, inner: Arc<dyn AnyRelationship<M>>) -> Self {
        Self {
            name: name.into(),
            includable: true,
            unload: None,
            inner,
            count: None,
            countable: false,
            count_in_relationship: None,
            count_as: None,
        }
    }

    /// Reject include paths through this relationship.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn not_includable(mut self) -> Self {
        self.includable = false;
        self
    }

    /// Unload a to-one relation with `unload`, so a model whose related resource the related
    /// type's [`Resource::scope`] hides doesn't hold it, whether an include or the application
    /// loaded it: a computed attribute that reads the relation then finds it unloaded, and every
    /// other relation of the model stays as it was. [`to_one!`](crate::to_one) sets it. Without
    /// it, the model keeps a resource the application loaded, which the document still leaves
    /// out. A to-many relationship ignores it.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn unloads(mut self, unload: UnloadOne<M>) -> Self {
        self.unload = Some(unload);
        self
    }

    /// Read the relation's count from the model, such as `|post| post.comments.count()`.
    /// [`to_many!`](crate::to_many) sets it for you; a relationship needs it to be
    /// [`countable`](Self::countable).
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn count_with(mut self, count: CountOf<M>) -> Self {
        self.count = Some(count);
        self
    }

    /// Allow the `withCount` query parameter to name this to-many relationship, which writes
    /// the number of related resources to the relationship's `meta.count`, and add that count
    /// to the top-level `meta` of its related resource and relationship routes. Relationships
    /// can't be counted by default, as in laravel-json-api.
    ///
    /// It applies only to a to-many relationship that reads its count: one built with
    /// [`to_many!`](crate::to_many), or given [`count_with`](Self::count_with). A to-one
    /// relationship stays uncountable, as laravel-json-api offers counting on to-many
    /// relationships only. The count follows the relation as its linkage and includes load it.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn countable(mut self) -> Self {
        self.countable = true;
        self
    }

    /// Reject `withCount` for this relationship: the default.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn cannot_count(mut self) -> Self {
        self.countable = false;
        self
    }

    /// Always add the count to the top-level `meta` of the related resource and relationship
    /// routes of a countable relationship: the default.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn always_count_in_relationship(mut self) -> Self {
        self.count_in_relationship = Some(true);
        self
    }

    /// Leave the count out of the related resource and relationship routes, which then run no
    /// count query. `withCount` still counts the relationship.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn dont_count_in_relationship(mut self) -> Self {
        self.count_in_relationship = Some(false);
        self
    }

    /// Name the `meta` member that holds this relationship's count, instead of `count`.
    #[must_use = "Relationship is a builder: use the returned relationship"]
    pub fn count_as(mut self, name: impl Into<String>) -> Self {
        self.count_as = Some(name.into());
        self
    }

    /// The public name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The resource type of the related resources: the first of [`related_types`](Self::related_types)
    /// for a polymorphic relationship.
    pub fn related_type(&self) -> &'static str {
        self.related_types().first().copied().unwrap_or_default()
    }

    /// Every resource type the related resources may have: one, or the listed ones for a
    /// polymorphic relationship, as `inverseTypes()` returns in laravel-json-api.
    pub fn related_types(&self) -> Vec<&'static str> {
        self.inner.related_types()
    }

    /// Whether `withCount` may name this relationship: it is [`countable`](Self::countable),
    /// to-many and reads its count.
    pub fn is_countable(&self) -> bool {
        self.countable && self.inner.is_many() && self.count.is_some()
    }

    /// Whether the related resource and relationship routes add the count to their `meta`.
    pub fn is_countable_in_relationship(&self) -> bool {
        self.is_countable() && self.count_in_relationship.unwrap_or(true)
    }

    /// The reader of a countable relationship's count.
    pub(crate) fn counter(&self) -> laravel::Result<CountOf<M>> {
        self.count.ok_or_else(|| {
            laravel::Error::msg(format!(
                "the {} relationship of {} is countable but can't read its count: build it with \
                 `to_many!` or give it `count_with`",
                self.name,
                M::TYPE
            ))
        })
    }

    /// The `meta` member of a count, such as `{"count": 3}`.
    pub(crate) fn count_meta(&self, count: u64) -> Value {
        let key = self.count_as.as_deref().unwrap_or(COUNT_KEY);
        serde_json::json!({ key: count })
    }

    /// Count the related resources of `models` through the relation under the related type's
    /// [`Resource::scope`] for the request, as its linkage and includes load them, and return
    /// each model's count in order.
    pub(crate) async fn counts(
        &self,
        models: &mut [M],
        request: &Request,
    ) -> laravel::Result<Vec<u64>> {
        let read = self.counter()?;
        self.inner.load_count(models, request).await?;
        Ok(models.iter().map(read).collect())
    }
}

/// A relationship with its related type erased, so a schema can hold relationships to
/// different types.
pub(crate) trait AnyRelationship<M>: Send + Sync {
    /// The types the related resources may have: one, unless the relationship is polymorphic.
    fn related_types(&self) -> Vec<&'static str>;

    fn is_many(&self) -> bool;

    /// Whether `model` holds the relation loaded, even empty.
    fn is_loaded(&self, model: &M) -> bool;

    /// The resource linkage of a model that holds the relation `name`, without the related
    /// resources the request's scope hides: `null` for a to-one relation whose resource the scope
    /// hid as it loaded, `None` when it isn't loaded.
    fn linkage(&self, model: &M, name: &str, context: &Context<'_>) -> Option<Value>;

    /// Load the relation `name` into every model under the related type's scope for the
    /// request. A to-many relation loads only what the scope keeps, with one query. A to-one
    /// relation, which can't be loaded scoped when it can't be empty, loads and then checks its
    /// resources against the scope with one more query, unless the scope adds no clause; a
    /// model whose resource the scope hides is left without the relation, and `context`
    /// records it so its linkage reads `null`. With `unloads`, the models to unload the relation
    /// from are returned, for the caller to unload once every relationship is checked; without
    /// it, such a model gets its copy from before the load back and none is returned.
    fn load<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        unloads: bool,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>>;

    /// Check the related resources some model already holds, loaded by the application rather
    /// than by an include, and those a `belongs_to` linkage reads from an unloaded model's
    /// foreign key, against the related type's scope, and record in `context` those it hides, so
    /// linkage leaves them out; with `unloads`, the models holding a to-one resource the scope
    /// hides are returned, for the caller to unload. One query per connection, none when there is
    /// nothing to check or the scope adds no clause.
    fn check_loaded<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        unloads: bool,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>>;

    /// The models that hold loaded a to-one resource the related type's scope hides, for a
    /// relationship the response neither includes nor shows, for the caller to unload: a computed
    /// attribute is rendered whatever the fieldset says, so it must not read it. The scope runs
    /// first whenever a model holds the relation loaded, even empty, so an error it returns
    /// doesn't tell whether a resource is linked. A to-many relation is left as it is.
    fn hidden_loaded<'a>(
        &'a self,
        models: &'a [M],
        name: &'a str,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>>;

    /// Count the related rows of every model that the related type's scope keeps for the
    /// request, with one query.
    fn load_count<'a>(
        &'a self,
        models: &'a mut [M],
        request: &'a Request,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// The number of related rows of the row of `index` that the related type's scope keeps for
    /// the request, as a subquery of `index`.
    fn count_expr(&self, request: &Request, index: &Builder<M>) -> laravel::Result<Expr>;

    /// Add the related resources of `parents`, which hold the relation, to `included`, and
    /// follow the include paths below them.
    fn include<'a>(
        &'a self,
        parents: &'a [M],
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// The `data` and `included` members of the related resources of one model, which holds the
    /// relation, for the related resource route.
    fn related<'a>(
        &'a self,
        parent: &'a M,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
    ) -> BoxFuture<'a, laravel::Result<(Value, Vec<Value>)>>;

    fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError>;

    /// The part of `tree`, the include paths below this relationship, that its related type
    /// accepts ([`Schema::applicable`](crate::Schema)).
    fn applicable(&self, tree: &IncludeTree) -> IncludeTree;

    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>);

    /// The resources among `linked`, each of a related type, that name no related resource: an id
    /// that isn't a valid key of the related model, or whose row doesn't exist or, with a `scope` request, is outside the
    /// related type's [`Resource::scope`]. The rows are looked up on the connection the
    /// relation of a parent on `parent_connection` queries (for a create, the connection the
    /// resource will be created on). One query per thousand ids. With a `scope` request, an error the scope returns for the request
    /// is returned even when `linked` is empty.
    fn missing<'a>(
        &'a self,
        linked: Vec<Linked>,
        scope: Option<&'a Request>,
        parent_connection: Option<&'a str>,
    ) -> BoxFuture<'a, laravel::Result<Vec<Linked>>>;

    /// The names of the validation input's fields that belong to this relationship, whose name
    /// reads as `field`: no attribute of the document may set them.
    fn input_fields(&self, field: &str) -> Vec<String> {
        vec![field.to_owned()]
    }

    /// The validation input's fields that hold the resource linkage `data` of a request document,
    /// which was checked. An id is the related model's key, so `"1"` reads as `1` for an integer
    /// key, or the id as sent when it isn't a valid key.
    fn inputs(&self, field: &str, data: &Value) -> Vec<(String, Value)>;

    /// Validate the request against the related type, for the related resource route.
    fn related_context<'r>(
        &self,
        request: &'r laravel::http::Request,
        parameters: &crate::query::QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Context<'r>, IncludeTree), JsonApiError>;

    /// Whether the relationship declares how to write it.
    fn writable(&self) -> bool;

    /// Write the relationship of `parent` to the related resources `linked`, which exist
    /// (and, to attach or replace, the request can see). `Ok(Err(detail))` refuses the write,
    /// before or after it changes rows: the caller runs it in a transaction and rolls it back.
    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        linked: Vec<Linked>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>>;

    /// The connections a write of `parent`'s relationship runs on, without repeats: the one
    /// `parent` was read from and the one its relation queries (`None` for the default one).
    fn connections(&self, parent: &M) -> Vec<Option<String>>;

    /// Every resource the relationship of `parent` holds, whatever the request's scope shows:
    /// what a write stored, to tell whether it stored what it was asked for.
    fn stored_links(&self, parent: M) -> BoxFuture<'_, laravel::Result<HashSet<Linked>>>;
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
    fn loaded_of<'a>(&self, parent: &'a M) -> Option<&'a [R]> {
        match &self.loaded {
            Loaded::One(read) => {
                read(parent).map(|related| related.map_or(&[][..], std::slice::from_ref))
            }
            Loaded::Many(read) => read(parent),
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
    fn related_of<'a>(
        &self,
        parent: &'a M,
        context: &'a Context<'_>,
    ) -> Option<impl Iterator<Item = &'a R>> {
        self.loaded_of(parent).map(|related| {
            related
                .iter()
                .filter(move |model| !context.is_hidden(R::TYPE, &identity(*model)))
        })
    }
}

impl<F, M, R> Definition<F, M, R>
where
    F: Relation<M, Related = R> + IntoEager<M>,
    M: Resource,
    R: Resource,
{
    /// The models whose loaded to-one resource the request's scope hides, recorded so their
    /// linkage reads `null`. The caller unloads the relation from them once every relationship
    /// is checked: another relationship over the same relation reads it until then.
    async fn hidden_models(
        &self,
        models: &[M],
        name: &str,
        request: &Request,
        context: &Context<'_>,
    ) -> laravel::Result<Vec<usize>> {
        let related: Vec<&R> = models
            .iter()
            .filter_map(|model| self.loaded_of(model))
            .flatten()
            .collect();
        if related.is_empty() {
            return Ok(Vec::new());
        }
        let hidden = hidden_ids::<R>(&related, request).await?;
        if hidden.is_empty() {
            return Ok(Vec::new());
        }
        let mut holding = Vec::new();
        for (index, model) in models.iter().enumerate() {
            let holds_hidden = self
                .loaded_of(model)
                .into_iter()
                .flatten()
                .any(|related| hidden.contains(&identity(related)));
            if holds_hidden {
                context.withhold(M::TYPE, identity(model), name);
                holding.push(index);
            }
        }
        context.hide(R::TYPE, hidden);
        Ok(holding)
    }
}

/// The most keys one scope check binds, as the framework's eager loads do, so no query exceeds
/// a database's limit on bound parameters.
const CHUNK: usize = 1000;

impl<F, M, R> Definition<F, M, R>
where
    F: Relation<M, Related = R> + IntoEager<M>,
    M: Resource,
    R: Resource,
{
    /// The relation's eager load under the related type's scope for the request, as a to-many
    /// relationship's linkage, includes and counts read it.
    fn scoped(&self, request: &Request) -> laravel::Result<Eager<M, R>> {
        // The clauses run as `query` builds the load.
        let mut failure = None;
        let scoped = self
            .relation
            .query(|query| match R::scope(request, query.clone()) {
                Ok(scoped) => scoped,
                Err(error) => {
                    failure = Some(error);
                    query
                }
            });
        failure.map_or(Ok(scoped), Err)
    }

    /// Read `read` into `models`. The framework reads a list's relation on each model's own
    /// connection, so a list from several connections, such as a custom action's answer, gets
    /// every model's related rows from its database.
    async fn read(&self, models: &mut [M], request: &Request, read: Read) -> laravel::Result<()> {
        match read {
            Read::Scoped => models.load(self.scoped(request)?).await,
            Read::Unscoped => models.load(self.relation).await,
            Read::Count => models.load_count(self.scoped(request)?).await,
        }
    }
}

/// What [`Definition::read`] reads into the models.
#[derive(Debug, Clone, Copy)]
enum Read {
    /// The relation under the related type's scope.
    Scoped,
    /// The relation alone.
    Unscoped,
    /// The count of the relation under the related type's scope.
    Count,
}

/// A loaded model's connection and id: an id names one row only on one connection.
pub(crate) fn identity<R: Resource>(model: &R) -> (Option<String>, String) {
    (
        connection_of(model).map(str::to_owned),
        key_of(model).to_string(),
    )
}

/// What the request's scope shows of a query of related rows on one connection.
enum Scoped<R> {
    /// The rows the scope keeps, on that connection, and whether the scope added a clause that
    /// can leave a row out.
    Rows {
        query: Box<Builder<R>>,
        narrows: bool,
    },
    /// The scope moved the query to another connection, so it shows no row on this one.
    Nowhere,
}

/// The name of the connection a query of `R` on `connection` runs on: `connection`, else the one
/// `R` names, else the default one.
fn connection_name<R: Model>(connection: Option<&str>) -> String {
    connection.or(R::META.connection).map_or_else(
        || laravel::db::manager().default_connection_name(),
        str::to_owned,
    )
}

/// The name of the connection `query` runs on: the registered connection it names, else the
/// default one. `Builder` doesn't say where it runs (its `on` field is hidden and its type isn't
/// exported), so this compares its `Debug` print, which starts with that field, with the print
/// of the query moved to each registered connection, as [`scope_on`] compares prints. It is
/// called for count sorts only.
fn connection_of_query<M>(query: &Builder<M>) -> String {
    let printed = format!("{query:?}");
    let manager = laravel::db::manager();
    manager
        .connection_names()
        .into_iter()
        .find(|name| format!("{:?}", query.clone().connection(name.as_str())) == printed)
        .unwrap_or_else(|| manager.default_connection_name())
}

/// Whether `query` already holds the value that `set` (`Builder::limit` or `Builder::offset`)
/// writes. No public API reads either, so this compares `Debug` prints, as [`scope_on`] does:
/// setting 7 and then 8 changes the print only in that value, which locates it as `Some(7)`,
/// and the query holds none when its own print has `None` there. A print of another shape
/// counts as set, so a change of the framework's print fails count sorts instead of counting
/// past a limit.
fn sets<M>(query: &Builder<M>, set: fn(Builder<M>, u64) -> Builder<M>) -> bool {
    let seven = format!("{:?}", set(query.clone(), 7));
    let eight = format!("{:?}", set(query.clone(), 8));
    let Some(at) = seven
        .bytes()
        .zip(eight.bytes())
        .position(|(seven, eight)| seven != eight)
    else {
        return true;
    };
    let Some(before) = at.checked_sub("Some(".len()) else {
        return true;
    };
    if seven.get(before..at) != Some("Some(") || seven.get(at..at + 2) != Some("7)") {
        return true;
    }
    format!("{query:?}") != format!("{}None{}", &seven[..before], &seven[at + 2..])
}

/// `query`, rows of `R` on the connection named `connection`, through the request's scope. This is
/// the one place that applies `R::scope` to check related rows: a scope may move its query to
/// another connection, and the rows it then returns are not rows of `connection`.
fn scope_on<R: Resource>(
    request: &Request,
    query: Builder<R>,
    connection: &str,
) -> laravel::Result<Scoped<R>> {
    let base = query.connection(connection);
    // `Builder`'s `Debug` prints the connection and the select (columns, clauses and bindings),
    // not the relations it loads: the same output means the scope can leave no row out.
    let unscoped = format!("{base:?}");
    let scoped = R::scope(request, base)?;
    let printed = format!("{scoped:?}");
    if format!("{:?}", scoped.clone().connection(connection)) != printed {
        return Ok(Scoped::Nowhere);
    }
    Ok(Scoped::Rows {
        narrows: printed != unscoped,
        query: Box::new(scoped),
    })
}

/// The resources of `R` that the request's scope shows on `connection` (`None`: the one `R`
/// names, else the default one). The caller picks the connection: where a row was read from, or
/// where a relation will load. This and [`found_ids`] check resources against the scope by key.
fn scoped_query<R: Resource>(
    request: &Request,
    connection: Option<&str>,
) -> laravel::Result<Scoped<R>> {
    scope_on(
        request,
        query_on::<R>(None),
        &connection_name::<R>(connection),
    )
}

/// Run the related type's scope for the request once, whatever the relationship holds: its
/// answer to the request (an error, such as an `abort(403)`) applies to an empty relationship as
/// to a filled one, so the status of a response never tells whether a resource is linked. It
/// builds the query and runs none.
fn probe_scope<M: Model, R: Resource>(
    request: &Request,
    parent: Option<&M>,
) -> laravel::Result<()> {
    probe_scope_on::<R>(request, related_connection::<M, R>(parent))
}

/// [`probe_scope`] on the connection the relation queries.
pub(crate) fn probe_scope_on<R: Resource>(
    request: &Request,
    connection: Option<&str>,
) -> laravel::Result<()> {
    // Only the scope's error matters here. There are no rows to compare or filter yet.
    let connection = connection_name::<R>(connection);
    R::scope(request, query_on::<R>(None).connection(connection.as_str())).map(drop)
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
    let keys = related
        .iter()
        .map(|&model| (connection_of(model), key_of(model)));
    hidden_refs::<R>(keys, request).await
}

/// Check owned keys from foreign columns.
pub(crate) async fn hidden_keys<R: Resource>(
    keys: impl IntoIterator<Item = (Option<String>, R::Key)>,
    request: &Request,
) -> laravel::Result<HashSet<(Option<String>, String)>> {
    let keys: Vec<_> = keys.into_iter().collect();
    hidden_refs::<R>(
        keys.iter()
            .map(|(connection, key)| (connection.as_deref(), key)),
        request,
    )
    .await
}

/// Group by connection before running the scope. Only a scope that can hide rows needs
/// string ids. Keep the same sorted, distinct ids for each query chunk.
pub(crate) async fn hidden_refs<'a, R: Resource>(
    keys: impl IntoIterator<Item = (Option<&'a str>, &'a R::Key)>,
    request: &Request,
) -> laravel::Result<HashSet<(Option<String>, String)>> {
    let mut groups = BTreeMap::new();
    for (connection, key) in keys {
        groups.entry(connection).or_insert_with(Vec::new).push(key);
    }
    let mut hidden = HashSet::new();
    for (connection, keys) in groups {
        let query = match scoped_query::<R>(request, connection)? {
            Scoped::Rows { narrows: false, .. } => continue,
            Scoped::Rows { query, .. } => Some(query),
            Scoped::Nowhere => None,
        };
        let mut distinct = BTreeMap::new();
        for key in keys {
            distinct.entry(key.to_string()).or_insert(key);
        }
        let found = if let Some(query) = query {
            let values: Vec<_> = distinct.values().copied().cloned().collect();
            found_ids(&query, &values).await?
        } else {
            HashSet::new()
        };
        hidden.extend(
            distinct
                .into_keys()
                .filter(|id| !found.contains(id))
                .map(|id| (connection.map(str::to_owned), id)),
        );
    }
    Ok(hidden)
}

/// The resources of `R` among `linked` that [`AnyRelationship::missing`] reports.
pub(crate) async fn missing_links<R: Resource>(
    linked: Vec<Linked>,
    scope: Option<&Request>,
    parent_connection: Option<&str>,
) -> laravel::Result<Vec<Linked>> {
    let keys: Vec<R::Key> = linked
        .iter()
        .filter_map(|(_, id)| crate::schema::parse_key::<R>(id))
        .collect();
    // Existence is checked even when the scope adds no clause, where the relation will load: `R`'s
    // own connection, else the parent's (the framework's rule for a related query, as
    // `related_connection`).
    let connection = R::META.connection.or(parent_connection);
    let found: HashSet<String> = match scope {
        // The scope runs even with no id, as `probe_scope` does: its answer to the request (an
        // error) refuses a write that empties the relationship too.
        Some(request) => match scoped_query::<R>(request, connection)? {
            Scoped::Rows { query, .. } if !keys.is_empty() => found_ids(&query, &keys).await?,
            _ => HashSet::new(),
        },
        None if keys.is_empty() => HashSet::new(),
        None => found_ids(&query_on::<R>(connection), &keys).await?,
    };
    Ok(linked
        .into_iter()
        .filter(|(_, id)| {
            crate::schema::parse_key::<R>(id).is_none_or(|key| !found.contains(&key.to_string()))
        })
        .collect())
}

/// The id of the resource identifier object `identifier` for the validation input: a key of type
/// `K`, or the id as sent when it isn't a valid key.
pub(crate) fn input_id<K: Serialize + DeserializeOwned>(identifier: &Value) -> Value {
    let id = identifier.get("id").unwrap_or(&Value::Null);
    id.as_str()
        .and_then(crate::schema::parse::<K>)
        .and_then(|key| serde_json::to_value(key).ok())
        .unwrap_or_else(|| id.clone())
}

/// Add `related`, distinct resources, to `included`, and follow the include paths below them.
pub(crate) async fn include_models<R: Resource>(
    mut related: Vec<R>,
    tree: &IncludeTree,
    request: &Request,
    context: &Context<'_>,
    included: &mut Included,
) -> laravel::Result<()> {
    encoder::load(&mut related, tree, request, context).await?;
    let schema = schema::<R>();
    for model in &related {
        included.add(schema.resource_object(model, context)?);
    }
    encoder::include(&related, tree, request, context, included).await
}

impl<F, M, R> AnyRelationship<M> for Definition<F, M, R>
where
    F: Relation<M, Related = R> + IntoEager<M>,
    M: Resource,
    R: Resource,
{
    fn related_types(&self) -> Vec<&'static str> {
        vec![R::TYPE]
    }

    fn is_many(&self) -> bool {
        matches!(self.loaded, Loaded::Many(_))
    }

    fn is_loaded(&self, model: &M) -> bool {
        self.loaded_of(model).is_some()
    }

    fn linkage(&self, model: &M, name: &str, context: &Context<'_>) -> Option<Value> {
        let identify = |related: &R| identifier(R::TYPE, &key_of(related).to_string());
        let Some(mut related) = self.related_of(model, context) else {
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
            // Filtering loses the exact length. Use the loaded count to avoid growing a
            // separate linkage array for every parent.
            let mut data = Vec::with_capacity(related.size_hint().1.unwrap_or_default());
            data.extend(related.map(identify));
            Value::Array(data)
        } else {
            related.next().map_or(Value::Null, identify)
        })
    }

    fn load<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        unloads: bool,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>> {
        Box::pin(async move {
            if models.is_empty() {
                return Ok(Vec::new());
            }
            match &self.loaded {
                Loaded::Many(_) => {
                    // The scope runs as each batch's load is built, before its rows are read.
                    self.read(models, request, Read::Scoped).await?;
                    Ok(Vec::new())
                }
                Loaded::One(read) => {
                    probe_scope::<M, R>(request, models.first())?;
                    // Loaded unscoped, since a relation that can't be empty fails a load that
                    // finds no row, and then checked on the connection each row was read from;
                    // a model whose resource the scope hides is left without the relation, so
                    // nothing that reads the model sees that resource.
                    if unloads {
                        self.read(models, request, Read::Unscoped).await?;
                        return self.hidden_models(models, name, request, context).await;
                    }
                    // Without a way to unload the relation, the model gets its copy from before
                    // the load back.
                    let before = models.to_vec();
                    self.read(models, request, Read::Unscoped).await?;
                    let related: Vec<&R> = models
                        .iter()
                        .filter_map(|model| read(model).flatten())
                        .collect();
                    let hidden = hidden_ids::<R>(&related, request).await?;
                    if hidden.is_empty() {
                        return Ok(Vec::new());
                    }
                    let mut restored = Vec::new();
                    for (index, (model, original)) in models.iter_mut().zip(before).enumerate() {
                        if read(model)
                            .flatten()
                            .is_some_and(|related| hidden.contains(&identity(related)))
                        {
                            *model = original;
                            context.withhold(M::TYPE, identity(model), name);
                            restored.push(index);
                        }
                    }
                    // A copy from before the load may hold a resource the application loaded,
                    // which the scope checks as well.
                    let held: Vec<&R> = restored
                        .iter()
                        .filter_map(|&index| read(&models[index]).flatten())
                        .collect();
                    let mut hidden = hidden;
                    if !held.is_empty() {
                        hidden.extend(hidden_ids::<R>(&held, request).await?);
                    }
                    context.hide(R::TYPE, hidden);
                    Ok(Vec::new())
                }
            }
        })
    }

    fn check_loaded<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        unloads: bool,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>> {
        Box::pin(async move {
            // Only a relationship that shows linkage data could reveal by its status whether
            // a resource is linked; one that shows only links isn't checked.
            let shows_data = models.iter().any(|model| {
                self.loaded_of(model).is_some()
                    || self
                        .writer
                        .as_ref()
                        .is_some_and(|writer| writer.linkage(model).is_some())
            });
            if shows_data {
                probe_scope::<M, R>(request, models.first())?;
            }
            let mut holding = Vec::new();
            match &self.loaded {
                Loaded::One(_) if unloads => {
                    holding = self.hidden_models(models, name, request, context).await?;
                }
                _ => {
                    let related: Vec<&R> = models
                        .iter()
                        .filter_map(|model| self.loaded_of(model))
                        .flatten()
                        .collect();
                    if !related.is_empty() {
                        context.hide(R::TYPE, hidden_ids::<R>(&related, request).await?);
                    }
                }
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
            Ok(holding)
        })
    }

    fn hidden_loaded<'a>(
        &'a self,
        models: &'a [M],
        name: &'a str,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>> {
        Box::pin(async move {
            if !matches!(self.loaded, Loaded::One(_))
                || !models.iter().any(|model| self.loaded_of(model).is_some())
            {
                return Ok(Vec::new());
            }
            probe_scope::<M, R>(request, models.first())?;
            self.hidden_models(models, name, request, context).await
        })
    }

    fn load_count<'a>(
        &'a self,
        models: &'a mut [M],
        request: &'a Request,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            if models.is_empty() {
                return Ok(());
            }
            // The scope constrains the count as it constrains the load (`load`), so the count
            // matches the linkage and includes of the relation.
            self.read(models, request, Read::Count).await
        })
    }

    fn count_expr(&self, request: &Request, index: &Builder<M>) -> laravel::Result<Expr> {
        // The count is a subquery of the index, so it reads the connection the index runs on,
        // wherever the parent type's scope and the sorts put it. The relation's rows of a model
        // read there are where the framework moves the relation's query: the related type's
        // connection, else that one. So the related rows must live there, and the related scope
        // must keep them there.
        let connection = connection_of_query(index);
        let unsupported = |why: &str| {
            laravel::Error::msg(format!(
                "{} can't be sorted by a count of {}: {why}, and the count is a subquery of the \
                 index, which reads the connection {connection}",
                M::TYPE,
                R::TYPE,
            ))
        };
        let elsewhere = || {
            unsupported(&format!(
                "{} names another connection or its scope moves its query",
                R::TYPE
            ))
        };
        if R::META
            .connection
            .is_some_and(|related| related != connection)
        {
            return Err(elsewhere());
        }
        match scope_on::<R>(request, query_on::<R>(None), &connection)? {
            Scoped::Nowhere => Err(elsewhere()),
            // A scope that leaves the query as it is keeps every related row.
            Scoped::Rows { narrows: false, .. } => Ok(self.relation.count().into_expr()),
            Scoped::Rows { query, .. } => {
                // The scope keeps its rows through a separate list of keys, so its own clauses
                // (a join of the parent's table) can't capture the correlation with the index's
                // row. A limit or an offset would cut that list for every parent at once, where
                // the framework's `load_count` drops them, so the sort refuses them.
                if sets(&query, Builder::limit) || sets(&query, Builder::offset) {
                    return Err(unsupported(&format!(
                        "the scope of {} limits or offsets its query",
                        R::TYPE
                    )));
                }
                // A relation of a type to itself names the outer table with an alias inside its
                // count, and the framework renames that table's columns in the list of keys too,
                // while the list still reads the table: the scope's columns would then name the
                // counted row instead of the listed one.
                if M::META.table == R::META.table {
                    return Err(unsupported(&format!(
                        "the relation relates {} to its own table and the scope of {} narrows \
                         it",
                        M::TYPE,
                        R::TYPE
                    )));
                }
                Ok(self
                    .relation
                    .count_where(
                        R::META
                            .key
                            .into_expr()
                            .is_in(query.unordered().select_column(R::META.key)),
                    )
                    .into_expr())
            }
        }
    }

    fn include<'a>(
        &'a self,
        parents: &'a [M],
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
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
            include_models(related, tree, request, context, included).await
        })
    }

    fn related<'a>(
        &'a self,
        parent: &'a M,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
    ) -> BoxFuture<'a, laravel::Result<(Value, Vec<Value>)>> {
        Box::pin(async move {
            let related: Vec<R> = self
                .related_of(parent, context)
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            let (data, included) = encoder::compound(related, tree, request, context, &[]).await?;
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

    fn applicable(&self, tree: &IncludeTree) -> IncludeTree {
        schema::<R>().applicable(tree)
    }

    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>) {
        if !types.contains_key(R::TYPE) {
            schema::<R>().describe(types);
        }
    }

    fn related_context<'r>(
        &self,
        request: &'r laravel::http::Request,
        parameters: &crate::query::QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Context<'r>, IncludeTree), JsonApiError> {
        Context::for_request::<R>(request, parameters, base_url)
    }

    fn missing<'a>(
        &'a self,
        linked: Vec<Linked>,
        scope: Option<&'a Request>,
        parent_connection: Option<&'a str>,
    ) -> BoxFuture<'a, laravel::Result<Vec<Linked>>> {
        Box::pin(missing_links::<R>(linked, scope, parent_connection))
    }

    fn inputs(&self, field: &str, data: &Value) -> Vec<(String, Value)> {
        let id = |identifier: &Value| input_id::<R::Key>(identifier);
        let value = match data {
            Value::Array(items) => Value::Array(items.iter().map(id).collect()),
            Value::Null => Value::Null,
            item => id(item),
        };
        vec![(field.to_owned(), value)]
    }

    fn writable(&self) -> bool {
        self.writer.is_some()
    }

    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        request: &'a Request,
        mode: Mode,
        linked: Vec<Linked>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        let Some(writer) = &self.writer else {
            return Box::pin(async { Ok(Err("The relationship cannot be modified.".to_owned())) });
        };
        let mut seen = HashSet::new();
        let keys: Vec<R::Key> = linked
            .iter()
            .filter_map(|(_, id)| crate::schema::parse_key::<R>(id))
            .filter(|key| seen.insert(key.clone()))
            .collect();
        writer.write(parent, request, mode, keys)
    }

    fn stored_links(&self, parent: M) -> BoxFuture<'_, laravel::Result<HashSet<Linked>>> {
        Box::pin(async move {
            let mut models = [parent];
            models.as_mut_slice().load(self.relation).await?;
            Ok(self
                .loaded_of(&models[0])
                .into_iter()
                .flatten()
                .map(|related| (R::TYPE, key_of(related).to_string()))
                .collect())
        })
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
pub(crate) fn column_value<K: Serialize, T: DeserializeOwned>(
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
        let connection = connection_name::<R>(related_connection::<M, R>(Some(parent)));
        let Scoped::Rows { query, .. } = scope_on(request, query_on::<R>(None), &connection)?
        else {
            return Err(laravel::Error::msg("a checked related row disappeared"));
        };
        let related = (*query)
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
            let connection = connection_name::<R>(related_connection::<M, R>(Some(&*parent)));
            if let Some(refusal) =
                refuse_hidden(mode, request, (self.relation)(parent), &connection).await?
            {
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

// `JoinItem` is hidden in laravel-rust 0.5, but it bounds every write of a `ManyToMany`, and no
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
/// is the relation's query of the linked rows, which run on the connection named `connection`.
async fn refuse_hidden<R: Resource>(
    mode: Mode,
    request: &Request,
    linked: Builder<R>,
    connection: &str,
) -> laravel::Result<Option<&'static str>> {
    if mode != Mode::Replace {
        return Ok(None);
    }
    let refused = match scope_on(request, linked.clone(), connection)? {
        Scoped::Rows { narrows: false, .. } => false,
        Scoped::Rows { query, .. } => hides_links(linked, *query).await?,
        // The scope shows nothing on the relation's connection: any linked row is hidden.
        Scoped::Nowhere => !keys_in(linked).await?.is_empty(),
    };
    Ok(refused.then_some(INCOMPLETE_REPLACE))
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
        let connection = connection_name::<R>(related_connection::<M, R>(Some(&*parent)));
        Box::pin(async move {
            if let Some(refusal) =
                refuse_hidden(mode, request, relation.linked(), &connection).await?
            {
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

/// Converts what a to-one relation field holds into the related model, or the `#[morph]` enum of a
/// `#[morph_to]` field, so `BelongsTo<User>` and `BelongsTo<Option<User>>` both read as an optional
/// user.
#[doc(hidden)]
pub trait OneValue<R> {
    fn one(&self) -> Option<&R>;
}

impl<R> OneValue<R> for R {
    fn one(&self) -> Option<&R> {
        Some(self)
    }
}

impl<R> OneValue<R> for Option<R> {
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
        .unloads(|model: &mut $model| model.$field = ::core::default::Default::default())
    };
    ($name:expr, $model:ident :: $field:ident, foreign_key = $owner:ident :: $column:ident) => {
        $crate::Relationship::belongs_to(
            $name,
            $model::$field,
            |model: &$model| $crate::__one(model.$field.try_loaded()),
            $owner::$column,
        )
        .unloads(|model: &mut $model| model.$field = ::core::default::Default::default())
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
        .unloads(|model: &mut $model| model.$field = ::core::default::Default::default())
    };
}

/// A to-many [`Relationship`] through a model's relation field, such as `#[has_many]` or
/// `#[belongs_to_many]`.
///
/// `to_many!("comments", Post::comments)` exposes the `comments` relation of `Post`. The model
/// must be named by a single identifier, so import it first. The relationship reads its count
/// from the field, so it can be made [`countable`](Relationship::countable).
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
        .count_with(|model: &$model| model.$field.count())
    };
    ($name:expr, $model:ident :: $field:ident, foreign_key = $related:ident :: $column:ident) => {
        $crate::Relationship::has_many(
            $name,
            $model::$field,
            |model: &$model| model.$field.try_loaded(),
            $related::$column,
        )
        .count_with(|model: &$model| model.$field.count())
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
        .count_with(|model: &$model| model.$field.count())
    };
}

/// A writable to-many [`Relationship`] through a model's `#[belongs_to_many]` relation, whose
/// writes go to the join table ([`Relationship::belongs_to_many`]).
///
/// `belongs_to_many!("tags", Post::tags)` exposes the `tags` relation of `Post`. The model must
/// be named by a single identifier, so import it first. The relationship reads its count from the
/// field, so it can be made [`countable`](Relationship::countable).
#[macro_export]
macro_rules! belongs_to_many {
    ($name:expr, $model:ident :: $field:ident) => {
        $crate::Relationship::belongs_to_many($name, $model::$field, |model: &$model| {
            model.$field.try_loaded()
        })
        .count_with(|model: &$model| model.$field.count())
    };
}
