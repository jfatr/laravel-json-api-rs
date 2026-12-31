//! Polymorphic to-one relationships: a `#[morph_to]` relation, whose related resource has the type
//! that each row's type column names.

use crate::document::{Included, identifier};
use crate::encoder;
use crate::error::JsonApiError;
use crate::query::{IncludeTree, QueryParameters};
use crate::relationship::{
    AnyRelationship, BoxFuture, Linked, LoadedOne, Mode, Relationship, UnloadOne, column_value,
    hidden_refs, identity, include_models, input_id, missing_links, probe_scope_on,
};
use crate::schema::{
    AnySchema, Context, Resource, column_of, connection_of, key_of, parse, schema,
    validate_include_of_any,
};
use laravel::db::{Builder, Expr, IntoExpr};
use laravel::http::Request;
use laravel::model::{Column, IntoEager, Model, ModelList, Morph, MorphRelation, UpdateBuilder};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::{fmt, sync::Arc};

/// Reads the model that one variant of a `#[morph]` enum holds: `None` for another variant.
pub type MorphVariant<E, N> = for<'a> fn(&'a E) -> Option<&'a N>;

/// The resource types a polymorphic relationship accepts, one for each variant of its `#[morph]`
/// enum `E`, as `MorphTo::make('commentable')->types('posts', 'videos')` lists them in
/// laravel-json-api.
///
/// A variant's resource type is its model's [`Resource::TYPE`], and the name the relation's type
/// column stores for it is the model's morph name (`#[model(morph = "..")]`).
/// [`morph_to!`](crate::morph_to) builds it.
#[must_use]
pub struct MorphTypes<E> {
    variants: Vec<Arc<dyn AnyVariant<E>>>,
}

impl<E> fmt::Debug for MorphTypes<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.variants.iter().map(|v| (v.morph(), v.kind())))
            .finish()
    }
}

impl<E: Morph> Default for MorphTypes<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Morph> MorphTypes<E> {
    /// No type yet: add one for each variant with [`variant`](Self::variant).
    pub fn new() -> Self {
        Self {
            variants: Vec::new(),
        }
    }

    /// Accept the resources of `N`, which `read` reads from its variant. List every variant of the
    /// enum: a row that refers to one that isn't listed fails the response.
    #[must_use = "MorphTypes is a builder: use the returned types"]
    pub fn variant<N>(mut self, read: MorphVariant<E, N>) -> Self
    where
        N: Resource + Model<Key = E::Key>,
    {
        self.variants.push(Arc::new(read));
        self
    }
}

/// A related row by the connection it's read on (`None`: the default one) and its key.
type Keyed<K> = (Option<String>, K);

/// One variant of a `#[morph]` enum with its model erased.
trait AnyVariant<E>: Send + Sync {
    /// The resource type.
    fn kind(&self) -> &'static str;

    /// The morph name, which the relation's type column stores.
    fn morph(&self) -> &'static str;

    fn schema(&self) -> Arc<dyn AnySchema>;

    /// The connection the relation of a parent on `parent` queries this variant's model on.
    fn connection(&self, parent: Option<&str>) -> Option<String>;

    /// The related row that `value` holds, or `None` when it holds another variant.
    fn held(&self, value: &E) -> Option<Keyed<E::Key>>
    where
        E: Morph;

    /// Run the type's scope for the request on the connection of a parent on `parent`, as
    /// [`probe_scope_on`] does.
    fn probe(&self, request: &Request, parent: Option<&str>) -> laravel::Result<()>;

    /// The rows among `keys` that the type's scope hides, as [`hidden_refs`] finds them.
    fn hidden<'a>(
        &'a self,
        keys: &'a [Keyed<E::Key>],
        request: &'a Request,
    ) -> BoxFuture<'a, laravel::Result<HashSet<Keyed<String>>>>
    where
        E: Morph;

    /// [`missing_links`] for the resources of this type.
    fn missing<'a>(
        &'a self,
        linked: Vec<Linked>,
        scope: Option<&'a Request>,
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, laravel::Result<Vec<Linked>>>;

    /// Add the models of this variant among `related` to `included`, with the paths of `tree`
    /// that this type accepts.
    fn include<'a>(
        &'a self,
        related: Vec<&'a E>,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>>;

    /// The model that `value` holds as primary data, with its `included` member.
    fn compound<'a>(
        &'a self,
        value: &'a E,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
    ) -> BoxFuture<'a, laravel::Result<(Vec<Value>, Vec<Value>)>>;
}

impl<E, N> AnyVariant<E> for MorphVariant<E, N>
where
    E: Morph,
    N: Resource + Model<Key = E::Key>,
{
    fn kind(&self) -> &'static str {
        N::TYPE
    }

    fn morph(&self) -> &'static str {
        N::META.morph
    }

    fn schema(&self) -> Arc<dyn AnySchema> {
        schema::<N>()
    }

    fn connection(&self, parent: Option<&str>) -> Option<String> {
        N::META.connection.or(parent).map(str::to_owned)
    }

    fn held(&self, value: &E) -> Option<Keyed<E::Key>> {
        let model = self(value)?;
        Some((
            connection_of(model).map(str::to_owned),
            key_of(model).clone(),
        ))
    }

    fn probe(&self, request: &Request, parent: Option<&str>) -> laravel::Result<()> {
        probe_scope_on::<N>(request, N::META.connection.or(parent))
    }

    fn hidden<'a>(
        &'a self,
        keys: &'a [Keyed<E::Key>],
        request: &'a Request,
    ) -> BoxFuture<'a, laravel::Result<HashSet<Keyed<String>>>> {
        Box::pin(hidden_refs::<N>(
            keys.iter()
                .map(|(connection, key)| (connection.as_deref(), key)),
            request,
        ))
    }

    fn missing<'a>(
        &'a self,
        linked: Vec<Linked>,
        scope: Option<&'a Request>,
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, laravel::Result<Vec<Linked>>> {
        Box::pin(missing_links::<N>(linked, scope, parent))
    }

    fn include<'a>(
        &'a self,
        related: Vec<&'a E>,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
        included: &'a mut Included,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let mut seen = HashSet::new();
            let models: Vec<N> = related
                .into_iter()
                .filter_map(self)
                .filter(|model| seen.insert(key_of(*model).clone()))
                .cloned()
                .collect();
            let tree = schema::<N>().applicable(tree);
            include_models(models, &tree, request, context, included).await
        })
    }

    fn compound<'a>(
        &'a self,
        value: &'a E,
        tree: &'a IncludeTree,
        request: &'a Request,
        context: &'a Context<'_>,
    ) -> BoxFuture<'a, laravel::Result<(Vec<Value>, Vec<Value>)>> {
        Box::pin(async move {
            let models: Vec<N> = self(value).cloned().into_iter().collect();
            let tree = schema::<N>().applicable(tree);
            encoder::compound(models, &tree, request, context, &[]).await
        })
    }
}

impl<M: Resource> Relationship<M> {
    /// A writable polymorphic to-one relationship through a `#[morph_to]` relation: each
    /// resource's related resource has the type that its row's type column names, like
    /// laravel-json-api's `MorphTo`. [`morph_to!`](crate::morph_to) builds it.
    ///
    /// `type_column` and `id_column` are the relation's columns, `types` the resource type of each
    /// variant of its `#[morph]` enum, `loaded` reads the relation field and `unload` unloads it
    /// ([`unloads`](Self::unloads)). The linkage is read from the columns when the relation isn't
    /// loaded, so it is always written.
    ///
    /// A relation that can't be empty (`MorphTo<E>`) fails to load a row that refers to a resource
    /// that no longer exists, which no foreign key prevents: declare it `MorphTo<Option<E>>` when
    /// that can happen.
    ///
    /// Each related resource is read under its own type's [`Resource::scope`], and an error that the
    /// scope of any of the types returns for the request refuses the relationship, so the status
    /// never tells which type a row refers to.
    pub fn morph_to<F, E, T, U>(
        name: impl Into<String>,
        relation: F,
        loaded: LoadedOne<M, E>,
        unload: UnloadOne<M>,
        type_column: Column<M, T>,
        id_column: Column<M, U>,
        types: MorphTypes<E>,
    ) -> Self
    where
        F: MorphRelation<M> + IntoEager<M>,
        E: Morph,
        T: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
        U: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
    {
        Self::from_inner(
            name,
            Arc::new(MorphToOne {
                relation,
                loaded,
                type_column,
                id_column,
                variants: types.variants,
            }),
        )
        .unloads(unload)
    }
}

/// A `#[morph_to]` relation.
struct MorphToOne<F, M, E, T, U> {
    relation: F,
    loaded: LoadedOne<M, E>,
    type_column: Column<M, T>,
    id_column: Column<M, U>,
    variants: Vec<Arc<dyn AnyVariant<E>>>,
}

impl<F, M, E, T, U> MorphToOne<F, M, E, T, U>
where
    M: Resource,
    E: Morph,
    T: Serialize,
    U: Serialize,
{
    fn of_kind(&self, kind: &str) -> Option<&dyn AnyVariant<E>> {
        self.variants
            .iter()
            .find(|variant| variant.kind() == kind)
            .map(AsRef::as_ref)
    }

    fn of_morph(&self, morph: &str) -> Option<&dyn AnyVariant<E>> {
        self.variants
            .iter()
            .find(|variant| variant.morph() == morph)
            .map(AsRef::as_ref)
    }

    /// The morph name in the type column of `model`.
    fn morph_name(&self, model: &M) -> Option<String> {
        match serde_json::to_value(column_of(model, self.type_column)) {
            Ok(Value::String(name)) => Some(name),
            _ => None,
        }
    }

    /// The row that the columns of `model` name, or `None` when they are `NULL`.
    fn target(&self, model: &M) -> Option<(&dyn AnyVariant<E>, Keyed<E::Key>)> {
        let variant = self.of_morph(&self.morph_name(model)?)?;
        let id = serde_json::to_value(column_of(model, self.id_column)).ok()?;
        let key = serde_json::from_value(id).ok()?;
        Some((variant, (variant.connection(connection_of(model)), key)))
    }

    /// Prepare to show the relationship of `models`: fail for a row that refers to a variant the
    /// relationship doesn't list, as the PHP package does, and run every type's scope once,
    /// whatever the rows refer to.
    fn prepare(&self, models: &[M], request: &Request) -> laravel::Result<()> {
        let Some(first) = models.first() else {
            return Ok(());
        };
        for name in models.iter().filter_map(|model| self.morph_name(model)) {
            if self.of_morph(&name).is_none() {
                return Err(laravel::Error::msg(format!(
                    "a polymorphic relationship of {} lists no resource type for `{name}`: add its \
                     variant to the relationship's types",
                    M::TYPE
                )));
            }
        }
        self.probe(request, connection_of(first))
    }

    fn probe(&self, request: &Request, parent: Option<&str>) -> laravel::Result<()> {
        self.variants
            .iter()
            .try_for_each(|variant| variant.probe(request, parent))
    }

    /// The models whose loaded resource the request's scope hides, recorded so their linkage reads
    /// `null`, for the caller to unload: one query per related type at most.
    async fn hide_loaded(
        &self,
        models: &[M],
        name: &str,
        request: &Request,
        context: &Context<'_>,
    ) -> laravel::Result<Vec<usize>> {
        let mut holding = Vec::new();
        for variant in &self.variants {
            let (indices, keys): (Vec<_>, Vec<_>) = models
                .iter()
                .enumerate()
                .filter_map(|(index, model)| {
                    let value = (self.loaded)(model).flatten()?;
                    Some((index, variant.held(value)?))
                })
                .unzip();
            if keys.is_empty() {
                continue;
            }
            let hidden = variant.hidden(&keys, request).await?;
            if hidden.is_empty() {
                continue;
            }
            for (index, (connection, key)) in indices.into_iter().zip(keys) {
                if hidden.contains(&(connection, key.to_string())) {
                    context.withhold(M::TYPE, identity(&models[index]), name);
                    holding.push(index);
                }
            }
            context.hide(variant.kind(), hidden);
        }
        Ok(holding)
    }

    /// The related model that `parent` holds, with its variant, unless the request's scope hides
    /// it.
    fn visible<'a>(
        &self,
        parent: &'a M,
        context: &Context<'_>,
    ) -> Option<(&dyn AnyVariant<E>, &'a E, String)> {
        let value = (self.loaded)(parent).flatten()?;
        self.variants.iter().find_map(|variant| {
            let (connection, key) = variant.held(value)?;
            let row = (connection, key.to_string());
            (!context.is_hidden(variant.kind(), &row)).then_some((variant.as_ref(), value, row.1))
        })
    }

    fn schemas(&self) -> Vec<Arc<dyn AnySchema>> {
        self.variants
            .iter()
            .map(|variant| variant.schema())
            .collect()
    }
}

/// The error of a count of a to-one relationship, which is never countable.
fn uncountable() -> laravel::Error {
    laravel::Error::msg("a polymorphic to-one relationship can't be counted")
}

impl<F, M, E, T, U> AnyRelationship<M> for MorphToOne<F, M, E, T, U>
where
    F: MorphRelation<M> + IntoEager<M>,
    M: Resource,
    E: Morph,
    T: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
    U: Serialize + DeserializeOwned + IntoExpr + Clone + Send + Sync + 'static,
{
    fn related_types(&self) -> Vec<&'static str> {
        self.variants.iter().map(|variant| variant.kind()).collect()
    }

    fn is_many(&self) -> bool {
        false
    }

    fn is_loaded(&self, model: &M) -> bool {
        (self.loaded)(model).is_some()
    }

    fn linkage(&self, model: &M, name: &str, context: &Context<'_>) -> Option<Value> {
        if self.is_loaded(model) {
            return Some(
                self.visible(model, context)
                    .map_or(Value::Null, |(variant, _, id)| {
                        identifier(variant.kind(), &id)
                    }),
            );
        }
        if context.is_withheld(M::TYPE, &identity(model), name) {
            return Some(Value::Null);
        }
        let Some((variant, (connection, key))) = self.target(model) else {
            return Some(Value::Null);
        };
        let row = (connection, key.to_string());
        Some(if context.is_hidden(variant.kind(), &row) {
            Value::Null
        } else {
            identifier(variant.kind(), &row.1)
        })
    }

    // `Relationship::morph_to` always sets how to unload the relation, so `unloads` is always true.
    fn load<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        _unloads: bool,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>> {
        Box::pin(async move {
            if models.is_empty() {
                return Ok(Vec::new());
            }
            self.prepare(models, request)?;
            // Loaded unscoped and then checked, as every to-one relationship is.
            models.load(self.relation).await?;
            self.hide_loaded(models, name, request, context).await
        })
    }

    fn check_loaded<'a>(
        &'a self,
        models: &'a mut [M],
        name: &'a str,
        _unloads: bool,
        request: &'a Request,
        context: &'a Context,
    ) -> BoxFuture<'a, laravel::Result<Vec<usize>>> {
        Box::pin(async move {
            self.prepare(models, request)?;
            let holding = self.hide_loaded(models, name, request, context).await?;
            // The resources that the columns of the other models name.
            let mut written: BTreeMap<&str, Vec<Keyed<E::Key>>> = BTreeMap::new();
            for model in models.iter().filter(|model| !self.is_loaded(model)) {
                if let Some((variant, row)) = self.target(model) {
                    written.entry(variant.kind()).or_default().push(row);
                }
            }
            for variant in &self.variants {
                if let Some(rows) = written.remove(variant.kind()) {
                    context.hide(variant.kind(), variant.hidden(&rows, request).await?);
                }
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
            if !models.iter().any(|model| self.is_loaded(model)) {
                return Ok(Vec::new());
            }
            self.prepare(models, request)?;
            self.hide_loaded(models, name, request, context).await
        })
    }

    fn load_count<'a>(
        &'a self,
        _models: &'a mut [M],
        _request: &'a Request,
    ) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async { Err(uncountable()) })
    }

    fn count_expr(&self, _request: &Request, _index: &Builder<M>) -> laravel::Result<Expr> {
        Err(uncountable())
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
            let mut related: BTreeMap<&str, Vec<&E>> = BTreeMap::new();
            for parent in parents {
                if let Some((variant, value, _)) = self.visible(parent, context) {
                    related.entry(variant.kind()).or_default().push(value);
                }
            }
            for variant in &self.variants {
                if let Some(related) = related.remove(variant.kind()) {
                    variant
                        .include(related, tree, request, context, included)
                        .await?;
                }
            }
            Ok(())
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
            let Some((variant, value, _)) = self.visible(parent, context) else {
                return Ok((Value::Null, Vec::new()));
            };
            let (data, included) = variant.compound(value, tree, request, context).await?;
            Ok((data.into_iter().next().unwrap_or(Value::Null), included))
        })
    }

    fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError> {
        validate_include_of_any(&self.schemas(), tree, |schema, tree| {
            schema.validate_include(tree, depth, prefix)
        })
    }

    fn applicable(&self, tree: &IncludeTree) -> IncludeTree {
        // Each variant takes its own part of the tree as it includes its resources.
        tree.clone()
    }

    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>) {
        for variant in &self.variants {
            if !types.contains_key(variant.kind()) {
                variant.schema().describe(types);
            }
        }
    }

    fn missing<'a>(
        &'a self,
        linked: Vec<Linked>,
        scope: Option<&'a Request>,
        parent_connection: Option<&'a str>,
    ) -> BoxFuture<'a, laravel::Result<Vec<Linked>>> {
        Box::pin(async move {
            // A write that empties the relationship runs every type's scope, whose error refuses it
            // whatever the relationship holds.
            if let Some(request) = scope
                && linked.is_empty()
            {
                self.probe(request, parent_connection)?;
            }
            let mut missing = Vec::new();
            for variant in &self.variants {
                let of_kind: Vec<Linked> = linked
                    .iter()
                    .filter(|(kind, _)| *kind == variant.kind())
                    .cloned()
                    .collect();
                if !of_kind.is_empty() {
                    missing.extend(variant.missing(of_kind, scope, parent_connection).await?);
                }
            }
            Ok(missing)
        })
    }

    fn input_fields(&self, field: &str) -> Vec<String> {
        vec![
            field.to_owned(),
            format!("{field}_type"),
            format!("{field}_id"),
        ]
    }

    /// The relation's two columns as the framework names them, which fill the model as they are.
    fn inputs(&self, field: &str, data: &Value) -> Vec<(String, Value)> {
        let variant = data
            .get("type")
            .and_then(Value::as_str)
            .and_then(|kind| self.of_kind(kind));
        let (morph, id) = match variant {
            Some(variant) => (variant.morph().into(), input_id::<E::Key>(data)),
            None => (Value::Null, Value::Null),
        };
        vec![
            (format!("{field}_type"), morph),
            (format!("{field}_id"), id),
        ]
    }

    fn related_context<'r>(
        &self,
        request: &'r Request,
        parameters: &QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Context<'r>, IncludeTree), JsonApiError> {
        Context::for_any(request, parameters, base_url, &self.schemas())
    }

    fn writable(&self) -> bool {
        true
    }

    fn write<'a>(
        &'a self,
        parent: &'a mut M,
        _request: &'a Request,
        mode: Mode,
        linked: Vec<Linked>,
    ) -> BoxFuture<'a, laravel::Result<Result<(), String>>> {
        Box::pin(async move {
            if mode != Mode::Replace {
                return Ok(Err("A to-one relationship can only be replaced.".to_owned()));
            }
            let (morph, id) = match linked.first() {
                Some((kind, id)) => {
                    let (Some(variant), Some(key)) = (self.of_kind(kind), parse::<E::Key>(id))
                    else {
                        return Err(laravel::Error::msg("a checked related row disappeared"));
                    };
                    (
                        column_value(Some(&variant.morph()))?,
                        column_value(Some(&key))?,
                    )
                }
                None => (column_value::<(), T>(None)?, column_value::<(), U>(None)?),
            };
            let (Some(morph), Some(id)) = (morph, id) else {
                return Ok(Err("The relationship cannot be cleared.".to_owned()));
            };
            UpdateBuilder::new(parent)
                .set(self.type_column, morph)
                .set(self.id_column, id)
                .await?;
            Ok(Ok(()))
        })
    }

    /// Only the parent's columns are written, whatever connection the related row is on.
    fn connections(&self, parent: &M) -> Vec<Option<String>> {
        vec![connection_of(parent).map(str::to_owned)]
    }

    fn stored_links(&self, parent: M) -> BoxFuture<'_, laravel::Result<HashSet<Linked>>> {
        let stored = self
            .target(&parent)
            .map(|(variant, (_, key))| (variant.kind(), key.to_string()));
        Box::pin(async move { Ok(stored.into_iter().collect()) })
    }
}

/// A polymorphic to-one [`Relationship`] through a model's `#[morph_to]` relation, whose related
/// resource has a different type from row to row ([`Relationship::morph_to`]).
///
/// ```ignore
/// #[morph]
/// pub enum Commentable {
///     Post(Post),
///     Video(Video),
/// }
///
/// morph_to!(
///     "commentable",
///     Comment::commentable,
///     type_column = Comment::commentable_type,
///     id_column = Comment::commentable_id,
///     Commentable { Post, Video }
/// )
/// ```
///
/// The enum is the relation's morph map: each variant's resource type is its model's
/// [`Resource::TYPE`](crate::Resource::TYPE), and its name in the type column the model's morph
/// name. List every variant (leaving one out doesn't compile). The model and the enum must each be
/// named by a single identifier, so import them first.
#[macro_export]
macro_rules! morph_to {
    (
        $name:expr,
        $model:ident :: $field:ident,
        type_column = $type_owner:ident :: $type_column:ident,
        id_column = $id_owner:ident :: $id_column:ident,
        $morph:ident { $($variant:ident),+ $(,)? } $(,)?
    ) => {{
        // Fails to compile when the list leaves a variant out.
        let _ = |value: &$morph| match value {
            $($morph::$variant(_) => (),)+
        };
        $crate::Relationship::morph_to(
            $name,
            $model::$field,
            |model: &$model| $crate::__one(model.$field.try_loaded()),
            |model: &mut $model| model.$field = ::core::default::Default::default(),
            $type_owner::$type_column,
            $id_owner::$id_column,
            $crate::MorphTypes::new()$(.variant(|value: &$morph| match value {
                $morph::$variant(model) => ::core::option::Option::Some(model),
                #[allow(unreachable_patterns)]
                _ => ::core::option::Option::None,
            }))+,
        )
    }};
}
