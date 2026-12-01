//! Relationships between resource types, and the includes that follow them.

use crate::document::{Included, identifier};
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::IncludeTree;
use crate::schema::{Context, Resource, schema};
use laravel::model::{IntoEager, ModelList, Relation};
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
        Self::new(name, relation, Loaded::One(loaded))
    }

    /// A to-many relationship through a `#[has_many]`, `#[belongs_to_many]` or similar
    /// relation, such as `Relationship::to_many("comments", Post::comments, |post| post.comments.try_loaded())`.
    pub fn to_many<F, R>(name: impl Into<String>, relation: F, loaded: LoadedMany<M, R>) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
    {
        Self::new(name, relation, Loaded::Many(loaded))
    }

    fn new<F, R>(name: impl Into<String>, relation: F, loaded: Loaded<M, R>) -> Self
    where
        F: Relation<M, Related = R> + IntoEager<M>,
        R: Resource,
    {
        Self {
            name: name.into(),
            includable: true,
            inner: Arc::new(Definition { relation, loaded }),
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
}

enum Loaded<M, R> {
    One(LoadedOne<M, R>),
    Many(LoadedMany<M, R>),
}

struct Definition<F, M, R> {
    relation: F,
    loaded: Loaded<M, R>,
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
#[macro_export]
macro_rules! to_one {
    ($name:expr, $model:ident :: $field:ident) => {
        $crate::Relationship::to_one($name, $model::$field, |model: &$model| {
            $crate::__one(model.$field.try_loaded())
        })
    };
}

/// A to-many [`Relationship`] through a model's relation field, such as `#[has_many]` or
/// `#[belongs_to_many]`.
///
/// `to_many!("comments", Post::comments)` exposes the `comments` relation of `Post`. The model
/// must be named by a single identifier, so import it first.
#[macro_export]
macro_rules! to_many {
    ($name:expr, $model:ident :: $field:ident) => {
        $crate::Relationship::to_many($name, $model::$field, |model: &$model| {
            model.$field.try_loaded()
        })
    };
}
