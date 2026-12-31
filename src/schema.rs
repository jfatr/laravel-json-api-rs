//! Schemas: how a model is exposed as a JSON:API resource type.

use crate::document::{ResourceObject, object};
use crate::error::JsonApiError;
use crate::filter::Filter;
use crate::pagination::Pagination;
use crate::query::{IncludeTree, QueryParameters, SortField};
use crate::relationship::Relationship;
use crate::sort::Sort;
use laravel::db::Builder;
use laravel::http::Request;
use laravel::model::Model;
use laravel::str::Str;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

/// A model exposed as a JSON:API resource type.
///
/// Implement it on a `#[model]` struct: name the type, describe its fields in [`schema`], and
/// optionally authorize actions and scope its queries.
///
/// ```ignore
/// impl Resource for Post {
///     const TYPE: &'static str = "posts";
///
///     fn schema() -> Schema<Self> {
///         Schema::new()
///             .hidden(["user_id"])
///             .relationship(to_one!("author", Post::user))
///             .relationship(to_many!("comments", Post::comments))
///             .filter(Filter::where_("title", Post::title))
///             .sortable(["title", "createdAt"])
///             .paginate(PagePagination::new(15))
///     }
/// }
/// ```
///
/// [`schema`]: Resource::schema
pub trait Resource: Model + Serialize {
    /// The resource type, such as `posts`.
    const TYPE: &'static str;

    /// The resource's fields, filters, sorts and pagination. The library builds it once per
    /// process and caches it.
    fn schema() -> Schema<Self>;

    /// Whether the request may perform `action`. A `false` is a `403`; an error keeps its status.
    ///
    /// Every action is allowed by default.
    fn authorize(
        action: Action<'_, Self>,
        request: &Request,
    ) -> impl Future<Output = laravel::Result<bool>> + Send {
        let _ = (action, request);
        async { Ok(true) }
    }

    /// Constrain every query that finds resources of this type for the request: the index, the
    /// resource that `show`, `update`, `destroy` and the relationship routes address, and the
    /// related resources of this type that an include path, a related route or a relationship
    /// route loads, as laravel-json-api's `relatableQuery` does. Use it to scope reads to a
    /// tenant. Leaves the query unchanged by default.
    ///
    /// A to-many relationship loads only the related resources the scope keeps. A to-one
    /// relationship loads its resource and then checks it against the scope, on the connection
    /// the resource was read from, with one more query unless the scope adds no clause, so a
    /// `BelongsTo<User>` that can't be empty still loads; a model whose resource the scope hides
    /// is left without the relation, so a computed attribute can't read it, its linkage reads
    /// `null` and the resource is left out of `included`. A to-one relation the application loads
    /// itself, such as through `.with(..)` here, is checked the same way and, when the scope hides
    /// its resource, unloaded from the model, which keeps every other relation it holds, even when
    /// a sparse fieldset leaves the relationship out: this takes [`Relationship::unloads`](crate::Relationship::unloads), which
    /// [`to_one!`](crate::to_one) sets. A to-one relationship built without it, and a to-many
    /// relation the application loads itself, keep what was loaded in the model, so a computed
    /// attribute that reads them sees it; their linkage and `included` still leave out what the
    /// scope hides. So is the linkage a `belongs_to` with a declared foreign key reads from a model
    /// that doesn't hold the relation: `null` when the scope hides the resource it names. An error
    /// the scope returns for the request refuses a relationship whether or not it links a
    /// resource, so the status never tells.
    ///
    /// A create or an update writes the resource and builds its response in one transaction on
    /// the resource's connection, so a scope that fails an include rolls the write back; the
    /// connections a custom write callback uses are declared with
    /// [`ResourceRoutes::stores_on`](crate::ResourceRoutes::stores_on) and
    /// [`ResourceRoutes::writes_on`](crate::ResourceRoutes::writes_on). A scope that reads the
    /// request body sees it in two shapes on a create or an update: the related ids of the
    /// document are checked against the related types' scopes before the body is flattened for
    /// validation, so it reads the document as sent, and the response's includes and linkage load
    /// after, so it reads the flattened attributes and relationship ids that validation reads.
    ///
    /// With [`CursorPagination`](crate::CursorPagination), the orders a scope adds lead the
    /// ordering the cursors page through, ahead of the index's sorts, and this library can't see
    /// them (laravel-rust doesn't publish a query's orders). They must then be the same for every
    /// request to the index, since a cursor carries no record of them, and must order neither by
    /// the resource key (unless the pagination uses `.without_key_sort()`) nor by a column a sort
    /// of the schema orders by, since the framework refuses a column ordered twice. A scope that
    /// needs no order can leave ordering to the sorts.
    ///
    /// # Errors
    ///
    /// An error becomes the response, with its status.
    fn scope(request: &Request, query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        let _ = request;
        Ok(query)
    }
}

/// The action an authorization check is about, with the resource it addresses.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum Action<'a, M> {
    /// `GET /type`.
    Index,
    /// `GET /type/{id}`.
    Show(&'a M),
    /// `POST /type`.
    Store,
    /// `PATCH /type/{id}`.
    Update(&'a M),
    /// `DELETE /type/{id}`.
    Destroy(&'a M),
    /// `GET /type/{id}/{relationship}`, with the relationship's name.
    ShowRelated(&'a M, &'a str),
    /// `GET /type/{id}/relationships/{relationship}`, with the relationship's name.
    ShowRelationship(&'a M, &'a str),
    /// `PATCH /type/{id}/relationships/{relationship}`, which replaces the related resources,
    /// with the relationship's name.
    UpdateRelationship(&'a M, &'a str),
    /// `POST /type/{id}/relationships/{relationship}`, which adds related resources to a to-many
    /// relationship, with the relationship's name.
    AttachRelationship(&'a M, &'a str),
    /// `DELETE /type/{id}/relationships/{relationship}`, which removes related resources from a
    /// to-many relationship, with the relationship's name.
    DetachRelationship(&'a M, &'a str),
}

/// How column names become attribute names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Naming {
    /// `created_at` becomes `createdAt`, as laravel-json-api does. The default.
    #[default]
    CamelCase,
    /// Attribute names are the struct's field names.
    AsIs,
}

impl Naming {
    pub(crate) fn apply(self, field: &str) -> String {
        match self {
            Self::CamelCase => field.camel(),
            Self::AsIs => field.to_owned(),
        }
    }

    /// The input field that holds a document member, for validation.
    pub(crate) fn input(self, member: &str) -> String {
        match self {
            Self::CamelCase => member.snake(),
            Self::AsIs => member.to_owned(),
        }
    }
}

type Computed<M> = Arc<dyn Fn(&M) -> Value + Send + Sync>;
type MetaFn<M> = Arc<dyn Fn(&M, &Request) -> Map<String, Value> + Send + Sync>;

/// The fields, filters, sorts and pagination of a resource type.
#[must_use]
pub struct Schema<M> {
    pub(crate) naming: Naming,
    hidden: HashSet<String>,
    computed: Vec<(String, Computed<M>)>,
    meta: Option<MetaFn<M>>,
    pub(crate) relationships: Vec<Relationship<M>>,
    pub(crate) filters: Vec<Filter<M>>,
    pub(crate) sorts: Vec<Sort<M>>,
    pub(crate) default_sort: Vec<SortField>,
    pub(crate) pagination: Option<Pagination>,
    pub(crate) max_depth: usize,
    rename_all: Option<RenameAll>,
    layouts: [OnceLock<Layout>; LAYOUTS],
}

/// How many key sets a schema remembers the [`Layout`] of. A model has one, and one more for each
/// combination of its `skip_serializing_if` fields that its rows leave out; past this many, the
/// mapping of the others is worked out for each row.
const LAYOUTS: usize = 8;

/// The attributes that the columns of a model serialized with one set of keys become. The rename
/// rule and the errors of an ambiguous or unknown key depend on that set alone, so a model with
/// the same keys has the same layout.
struct Layout {
    /// The serialized keys, in order.
    keys: Vec<String>,
    /// The serialized key and the attribute name of each column that isn't hidden, in column
    /// order.
    attributes: Vec<(String, String)>,
}

impl Layout {
    fn matches(&self, serialized: &Map<String, Value>) -> bool {
        self.keys.len() == serialized.len() && self.keys.iter().eq(serialized.keys())
    }
}

impl<M> fmt::Debug for Schema<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Schema")
            .field("naming", &self.naming)
            .field("hidden", &self.hidden)
            .field("relationships", &self.relationships)
            .field("filters", &self.filters)
            .field("sorts", &self.sorts)
            .field("pagination", &self.pagination)
            .field("max_depth", &self.max_depth)
            .finish_non_exhaustive()
    }
}

impl<M: Resource> Default for Schema<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: Resource> Schema<M> {
    /// A schema whose attributes are every serialized column except the key, named in camel
    /// case, with no relationships, filters or pagination, and with `id` sortable.
    pub fn new() -> Self {
        Self {
            naming: Naming::default(),
            hidden: HashSet::new(),
            computed: Vec::new(),
            meta: None,
            relationships: Vec::new(),
            filters: Vec::new(),
            sorts: vec![Sort::column("id", M::META.key.name())],
            default_sort: Vec::new(),
            pagination: None,
            max_depth: 1,
            rename_all: None,
            layouts: Default::default(),
        }
    }

    /// Change how column names become attribute names.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn naming(mut self, naming: Naming) -> Self {
        self.naming = naming;
        self
    }

    /// Leave columns out of the attributes, by field or attribute name, such as foreign keys
    /// that a relationship already exposes.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn hidden<S: Into<String>>(mut self, fields: impl IntoIterator<Item = S>) -> Self {
        self.hidden.extend(fields.into_iter().map(Into::into));
        self
    }

    /// Add an attribute that the callback computes from the model.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn attribute(
        mut self,
        name: impl Into<String>,
        value: impl Fn(&M) -> Value + Send + Sync + 'static,
    ) -> Self {
        self.computed.push((name.into(), Arc::new(value)));
        self
    }

    /// Add meta-information to every resource object of this type, the `meta` member that
    /// `JsonApiResource::meta($request)` returns in laravel-json-api. The callback receives the
    /// model and the request; an empty map leaves the member out.
    ///
    /// ```ignore
    /// Schema::new().meta(|post: &Post, _request| {
    ///     Map::from_iter([("readingTime".to_owned(), json!(post.body.len() / 1000))])
    /// })
    /// ```
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn meta(
        mut self,
        meta: impl Fn(&M, &Request) -> Map<String, Value> + Send + Sync + 'static,
    ) -> Self {
        self.meta = Some(Arc::new(meta));
        self
    }

    /// Add a relationship, usually with [`to_one!`](crate::to_one) or [`to_many!`](crate::to_many).
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn relationship(mut self, relationship: Relationship<M>) -> Self {
        self.relationships.push(relationship);
        self
    }

    /// Allow a filter.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn filter(mut self, filter: Filter<M>) -> Self {
        self.filters.push(filter);
        self
    }

    /// Allow sorting by attributes, by attribute name, such as `createdAt`. Each sorts by the
    /// column whose attribute has that name, or by the snake case of the name.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn sortable<S: AsRef<str>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        for name in names {
            let name = name.as_ref();
            let column = M::META
                .columns
                .iter()
                .find(|field| self.naming.apply(field.field) == name)
                .map_or_else(|| name.snake(), |field| field.name.to_owned());
            self.sorts.retain(|sort| sort.name != name);
            self.sorts.push(Sort::column(name, column));
        }
        self
    }

    /// Allow a sort with its own ordering.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn sort(mut self, sort: Sort<M>) -> Self {
        self.sorts.retain(|existing| existing.name != sort.name);
        self.sorts.push(sort);
        self
    }

    /// The sort to use when the request sends none, such as `-createdAt`.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn default_sort(mut self, sort: &str) -> Self {
        self.default_sort = crate::query::split_list(sort)
            .into_iter()
            .map(|field| match field.strip_prefix('-') {
                Some(name) => SortField {
                    name: name.to_owned(),
                    descending: true,
                },
                None => SortField {
                    name: field,
                    descending: false,
                },
            })
            .collect();
        self
    }

    /// Paginate the index, by page ([`PagePagination`](crate::PagePagination)) or by cursor
    /// ([`CursorPagination`](crate::CursorPagination)).
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn paginate(mut self, pagination: impl Into<Pagination>) -> Self {
        self.pagination = Some(pagination.into());
        self
    }

    /// Declare the `#[serde(rename_all = "…")]` rule the model's struct uses, such as
    /// `RenameAll::CamelCase`, or `RenameAll::None` when it has none. The schema then maps
    /// each column to its serialized key with that rule alone. Without a declaration the rule
    /// is inferred from the serialized model, and a model whose keys could belong to more than
    /// one column (a `#[serde(skip)]` field next to another that a rule maps to its name) fails
    /// with an error asking for this declaration.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn serde_rename_all(mut self, rule: RenameAll) -> Self {
        self.rename_all = Some(rule);
        self
    }

    /// How many relationships deep an include path may go, such as 2 for `comments.author`.
    /// Defaults to 1, as in laravel-json-api.
    #[must_use = "Schema is a builder: use the returned schema"]
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    pub(crate) fn relationship_named(&self, name: &str) -> Option<&Relationship<M>> {
        self.relationships
            .iter()
            .find(|relationship| relationship.name == name)
    }

    fn is_hidden(&self, field: &str, attribute: &str) -> bool {
        self.hidden.contains(field) || self.hidden.contains(attribute)
    }

    /// The attribute names, for validating sparse fieldsets.
    fn attribute_names(&self) -> impl Iterator<Item = String> + '_ {
        let key = M::META.key.name();
        M::META
            .columns
            .iter()
            .filter(move |field| field.name != key)
            .map(|field| (field.field, self.naming.apply(field.field)))
            .filter(|(field, attribute)| !self.is_hidden(field, attribute))
            .map(|(_, attribute)| attribute)
            .chain(self.computed.iter().map(|(name, _)| name.clone()))
    }

    /// Record the fields of this type and of every type its relationships reach.
    pub(crate) fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>) {
        let fields = self
            .attribute_names()
            .chain(
                self.relationships
                    .iter()
                    .map(|relationship| relationship.name.clone()),
            )
            .collect();
        types.insert(M::TYPE, fields);
        for relationship in &self.relationships {
            relationship.inner.describe(types);
        }
    }

    /// Check the include paths against the relationships, `depth` levels deep at most.
    pub(crate) fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError> {
        for (name, children) in tree.children() {
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}.{name}")
            };
            let relationship = self
                .relationship_named(name)
                .filter(|relationship| relationship.includable && depth > 0)
                .ok_or_else(|| {
                    JsonApiError::bad_parameter(
                        "include",
                        format!("Include path {path} is not allowed."),
                    )
                })?;
            relationship
                .inner
                .validate_include(children, depth - 1, &path)?;
        }
        Ok(())
    }

    /// The part of `tree` that this type accepts: below a polymorphic relationship, a path is
    /// valid when one of its types accepts it, and the others leave it out.
    pub(crate) fn applicable(&self, tree: &IncludeTree) -> IncludeTree {
        tree.filter_map(|name, children| {
            self.relationship_named(name)
                .filter(|relationship| relationship.includable)
                .map(|relationship| relationship.inner.applicable(children))
        })
    }

    /// The attributes of `model` that the sparse fieldset of this type asks for.
    pub(crate) fn attributes(
        &self,
        model: &M,
        context: &Context<'_>,
    ) -> Result<Map<String, Value>, laravel::Error> {
        let serialized = serialized_columns(model)?;
        // Layouts fill the slots in order, so the first empty one ends the search.
        for slot in &self.layouts {
            match slot.get() {
                Some(layout) if layout.matches(&serialized) => {
                    return Ok(self.laid_out(layout, serialized, model, context));
                }
                Some(_) => {}
                None => {
                    let layout = self.layout(&serialized)?;
                    let layout = slot.get_or_init(|| layout);
                    // Another thread may have filled the slot with other keys.
                    if layout.matches(&serialized) {
                        return Ok(self.laid_out(layout, serialized, model, context));
                    }
                }
            }
        }
        let layout = self.layout(&serialized)?;
        Ok(self.laid_out(&layout, serialized, model, context))
    }

    /// The attributes of `model`, whose columns are `serialized`, which `layout` matches.
    fn laid_out(
        &self,
        layout: &Layout,
        mut serialized: Map<String, Value>,
        model: &M,
        context: &Context<'_>,
    ) -> Map<String, Value> {
        let fields = layout.attributes.len() + self.computed.len();
        let mut attributes = Map::with_capacity(match context.fields.get(M::TYPE) {
            Some(wanted) => fields.min(wanted.len()),
            None => fields,
        });
        for (key, name) in &layout.attributes {
            if context.wants(M::TYPE, name)
                && let Some((key, value)) = serialized.remove_entry(key)
            {
                // Most names are their key: keep its allocation.
                let name = if key == *name { key } else { name.clone() };
                attributes.insert(name, value);
            }
        }
        for (name, value) in &self.computed {
            if context.wants(M::TYPE, name) {
                attributes.insert(name.clone(), value(model));
            }
        }
        attributes
    }

    /// The layout of a model that serializes as `serialized`, or the error that its keys can't be
    /// told apart or belong to no column.
    fn layout(&self, serialized: &Map<String, Value>) -> Result<Layout, laravel::Error> {
        // A declared rule maps the columns on its own; without one it is inferred, and only
        // an unambiguous mapping is used.
        let rule = match self.rename_all {
            Some(rule) => {
                unique_claimants::<M>(&rule.claims::<M>(serialized))?;
                rule
            }
            None => RenameAll::of::<M>(serialized)?,
        };
        let key = M::META.key.name();
        let mut left: Map<String, Value> = serialized
            .keys()
            .map(|key| (key.clone(), Value::Null))
            .collect();
        let mut attributes = Vec::with_capacity(serialized.len());
        for field in M::META.columns {
            // A column whose key serialization left out is `#[serde(skip)]`: not an attribute.
            let Some((serialized, _)) = left.remove_entry(&rule.apply(field.field)) else {
                continue;
            };
            let name = self.naming.apply(field.field);
            if field.name != key && !self.is_hidden(field.field, &name) {
                attributes.push((serialized, name));
            }
        }
        if let Some(left) = left.keys().next() {
            return Err(laravel::Error::msg(format!(
                "{} serializes the key `{left}`, which belongs to no column: check that \
                 `Schema::serde_rename_all` matches the model's `#[serde(rename_all)]`; a \
                 field-level `#[serde(rename)]` isn't supported, expose the value with \
                 `Schema::attribute`",
                M::META.name
            )));
        }
        Ok(Layout {
            keys: serialized.keys().cloned().collect(),
            attributes,
        })
    }

    /// The resource object of `model`, with the linkage of the relationships it has loaded.
    pub(crate) fn resource_object(
        &self,
        model: &M,
        context: &Context<'_>,
    ) -> Result<ResourceObject, laravel::Error> {
        let id = key_of(model).to_string();
        let self_url = context
            .base_url
            .as_ref()
            .map(|base| format!("{base}/{}/{id}", M::TYPE));
        let wanted = self
            .relationships
            .iter()
            .filter(|relationship| context.wants(M::TYPE, &relationship.name));
        let mut relationships = Map::with_capacity(wanted.clone().count());
        for relationship in wanted {
            let links = self_url.as_ref().map(|url| {
                let name = relationship.name.as_str();
                Value::Object(object([
                    (
                        "self",
                        Value::String([url, "/relationships/", name].concat()),
                    ),
                    ("related", Value::String([url, "/", name].concat())),
                ]))
            });
            let data = relationship
                .inner
                .linkage(model, &relationship.name, context);
            let mut member =
                Map::with_capacity(usize::from(links.is_some()) + usize::from(data.is_some()));
            if let Some(links) = links {
                member.insert("links".to_owned(), links);
            }
            if let Some(data) = data {
                member.insert("data".to_owned(), data);
            }
            if !member.is_empty() {
                relationships.insert(relationship.name.clone(), Value::Object(member));
            }
        }
        Ok(ResourceObject {
            kind: M::TYPE.to_owned(),
            id,
            attributes: self.attributes(model, context)?,
            relationships,
            links: self_url.map(|url| object([("self", Value::String(url))])),
            meta: self
                .meta
                .as_ref()
                .map(|meta| meta(model, context.request))
                .filter(|meta| !meta.is_empty()),
        })
    }

    /// Write each relationship's count, in `counts` by name, to its relationship object's
    /// `meta`, unless the sparse fieldset leaves the relationship out.
    pub(crate) fn add_counts(
        &self,
        object: &mut ResourceObject,
        counts: &[(&Relationship<M>, u64)],
        context: &Context<'_>,
    ) {
        for (relationship, count) in counts {
            if !context.wants(M::TYPE, &relationship.name) {
                continue;
            }
            let member = object
                .relationships
                .entry(relationship.name.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(member) = member {
                member.insert("meta".to_owned(), relationship.count_meta(*count));
            }
        }
    }
}

/// A [`Schema`] with its model erased: what checking a request's parameters needs of the types its
/// primary data may have.
pub(crate) trait AnySchema: Send + Sync {
    /// How many relationships deep an include path that starts at this type may go.
    fn max_depth(&self) -> usize;

    /// [`Schema::validate_include`].
    fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError>;

    /// [`Schema::describe`].
    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>);

    /// Whether `withCount` may name the relationship `name`.
    fn counts(&self, name: &str) -> bool;
}

impl<M: Resource> AnySchema for Schema<M> {
    fn max_depth(&self) -> usize {
        self.max_depth
    }

    fn validate_include(
        &self,
        tree: &IncludeTree,
        depth: usize,
        prefix: &str,
    ) -> Result<(), JsonApiError> {
        Self::validate_include(self, tree, depth, prefix)
    }

    fn describe(&self, types: &mut BTreeMap<&'static str, BTreeSet<String>>) {
        Self::describe(self, types);
    }

    fn counts(&self, name: &str) -> bool {
        self.relationship_named(name)
            .is_some_and(Relationship::is_countable)
    }
}

/// Check each include path of `tree` with `check` against every one of `schemas`: one that accepts
/// the path is enough, and a path none accepts fails with the first one's error.
pub(crate) fn validate_include_of_any(
    schemas: &[Arc<dyn AnySchema>],
    tree: &IncludeTree,
    check: impl Fn(&dyn AnySchema, &IncludeTree) -> Result<(), JsonApiError>,
) -> Result<(), JsonApiError> {
    for branch in tree.branches() {
        let mut failure = None;
        for schema in schemas {
            match check(schema.as_ref(), &branch) {
                Ok(()) => {
                    failure = None;
                    break;
                }
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
    }
    Ok(())
}

/// What every resource object of one response depends on: the request, its links, sparse
/// fieldsets, the related resources that their type's scope hides, and the relationships of the
/// primary data to count.
#[derive(Debug, Clone)]
pub(crate) struct Context<'r> {
    /// The request the response answers, which per-resource meta reads.
    pub(crate) request: &'r Request,
    /// The server's URL, such as `http://localhost/api/v1`, or `None` when links are off.
    pub(crate) base_url: Option<String>,
    pub(crate) fields: HashMap<String, HashSet<String>>,
    visibility: Arc<Mutex<Visibility>>,
    /// The countable relationships of the primary data that `withCount` names.
    pub(crate) counts: Vec<String>,
}

/// What `Resource::scope` hid among the related resources of one response.
#[derive(Debug, Default)]
struct Visibility {
    /// The related resources the scope hides, by type and identity (connection and id). A scope
    /// depends on the request and the type alone, so a resource hidden through one relationship
    /// is hidden through every other.
    hidden: HashMap<&'static str, HashSet<Identity>>,
    /// The models, by type, relationship name and identity, left without a to-one relation
    /// whose resource the scope hid as it loaded: their linkage reads `null`.
    withheld: HashMap<&'static str, HashMap<String, HashSet<Identity>>>,
}

/// A model's connection (`None`: the default one) and id.
type Identity = (Option<String>, String);

impl<'r> Context<'r> {
    fn visibility(&self) -> std::sync::MutexGuard<'_, Visibility> {
        self.visibility
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Record related resources of `kind` that the request's scope hides.
    pub(crate) fn hide(&self, kind: &'static str, identities: impl IntoIterator<Item = Identity>) {
        self.visibility()
            .hidden
            .entry(kind)
            .or_default()
            .extend(identities);
    }

    /// Whether the request's scope hides the resource of `kind` with `identity`.
    pub(crate) fn is_hidden(&self, kind: &'static str, identity: &Identity) -> bool {
        self.visibility()
            .hidden
            .get(kind)
            .is_some_and(|hidden| hidden.contains(identity))
    }

    /// Record that the model of `kind` with `identity` was left without its to-one relation
    /// `name`, whose resource the request's scope hides.
    pub(crate) fn withhold(&self, kind: &'static str, identity: Identity, name: &str) {
        self.visibility()
            .withheld
            .entry(kind)
            .or_default()
            .entry(name.to_owned())
            .or_default()
            .insert(identity);
    }

    /// Whether the model of `kind` with `identity` was left without its to-one relation `name`.
    pub(crate) fn is_withheld(&self, kind: &'static str, identity: &Identity, name: &str) -> bool {
        self.visibility()
            .withheld
            .get(kind)
            .and_then(|names| names.get(name))
            .is_some_and(|withheld| withheld.contains(identity))
    }

    pub(crate) fn wants(&self, kind: &str, field: &str) -> bool {
        self.fields
            .get(kind)
            .is_none_or(|fields| fields.contains(field))
    }

    /// Validate the request's include paths and sparse fieldsets against the schema of `M`, the
    /// type of the primary data, and build the context of the response.
    pub(crate) fn for_request<M: Resource>(
        request: &'r Request,
        parameters: &QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Self, IncludeTree), JsonApiError> {
        let schema: Arc<dyn AnySchema> = schema::<M>();
        Self::for_any(request, parameters, base_url, &[schema])
    }

    /// [`for_request`](Self::for_request) when the primary data is a resource of any of
    /// `schemas`, as the related resource of a polymorphic relationship is: a parameter is valid
    /// when one of them accepts it, as the PHP package reads each type's own part of it.
    pub(crate) fn for_any(
        request: &'r Request,
        parameters: &QueryParameters,
        base_url: Option<String>,
        schemas: &[Arc<dyn AnySchema>],
    ) -> Result<(Self, IncludeTree), JsonApiError> {
        let tree = parameters.include_tree();
        validate_include_of_any(schemas, &tree, |schema, tree| {
            schema.validate_include(tree, schema.max_depth(), "")
        })?;
        if !parameters.fields.is_empty() {
            let mut types = BTreeMap::new();
            for schema in schemas {
                schema.describe(&mut types);
            }
            for (kind, fields) in &parameters.fields {
                let parameter = format!("fields[{kind}]");
                let known = types.get(kind.as_str()).ok_or_else(|| {
                    JsonApiError::bad_parameter(
                        &parameter,
                        format!("Resource type {kind} is not recognised."),
                    )
                })?;
                if let Some(unknown) = fields.iter().find(|field| !known.contains(*field)) {
                    return Err(JsonApiError::bad_parameter(
                        &parameter,
                        format!("Sparse field set {kind}.{unknown} is not allowed."),
                    ));
                }
            }
        }
        let mut uncountable: Vec<&str> = parameters
            .with_count
            .iter()
            .filter(|name| !schemas.iter().any(|schema| schema.counts(name)))
            .map(String::as_str)
            .collect();
        if !uncountable.is_empty() {
            // As laravel-json-api's `AllowedCountableFields` rule words it.
            uncountable.sort_unstable();
            let detail = match uncountable.as_slice() {
                [name] => format!("Field {name} is not countable."),
                names => format!("Fields {} are not countable.", names.join(", ")),
            };
            return Err(JsonApiError::bad_parameter(
                crate::query::WITH_COUNT,
                detail,
            ));
        }
        Ok((
            Self {
                request,
                base_url,
                fields: parameters.fields.clone(),
                visibility: Arc::default(),
                counts: parameters.with_count.clone(),
            },
            tree,
        ))
    }
}

/// The model's columns as its `Serialize` writes them, without the entries of loaded relations
/// and aggregates.
///
/// `Model::__without_relations` is the framework's hidden hook for code that only knows
/// `M: Model`: `#[model]` generates `without_relations` as an inherent method, so it is the
/// only generic way to drop those entries (AGENTS.md, rule 8).
fn serialized_columns<M: Resource>(model: &M) -> Result<Map<String, Value>, laravel::Error> {
    match serde_json::to_value(model.__without_relations()) {
        Ok(Value::Object(columns)) => Ok(columns),
        Ok(_) => Err(laravel::Error::msg(format!(
            "{} doesn't serialize as an object",
            M::META.name
        ))),
        Err(error) => Err(laravel::Error::new(500, error)),
    }
}

/// The serde `#[serde(rename_all = "…")]` rule a model's struct uses, which
/// [`Schema::serde_rename_all`] declares so the schema maps each column to its serialized key
/// without inferring it.
///
/// Variants follow serde's rules; `None` also stands for serde's `lowercase` and `snake_case`,
/// which keep `snake_case` field names as they are, and `Uppercase` for `SCREAMING_SNAKE_CASE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RenameAll {
    /// No `rename_all`, `lowercase` or `snake_case`: keys are the field names.
    None,
    /// `UPPERCASE` or `SCREAMING_SNAKE_CASE`.
    Uppercase,
    /// `PascalCase`.
    PascalCase,
    /// `camelCase`.
    CamelCase,
    /// `kebab-case`.
    KebabCase,
    /// `SCREAMING-KEBAB-CASE`.
    ScreamingKebabCase,
}

impl RenameAll {
    const ALL: [Self; 6] = [
        Self::None,
        Self::Uppercase,
        Self::PascalCase,
        Self::CamelCase,
        Self::KebabCase,
        Self::ScreamingKebabCase,
    ];

    /// The model's one rule, inferred from the serialized object and used only when the mapping
    /// it gives is unambiguous.
    ///
    /// A rule's score is the number of distinct present keys some field's key under it names.
    /// The best rules are those with the top score. Each present key must have exactly one
    /// claimant field under every best rule, and all best rules must agree on that claimant;
    /// otherwise the columns can't be told apart (a `#[serde(skip)]` field and another that a
    /// rule maps to its name), and serving the model fails rather than giving one field's value
    /// to another. Keys that aren't serialized are never compared. `lowercase` and `snake_case`
    /// keep a field name as it is, and `SCREAMING_SNAKE_CASE` gives the same key as `UPPERCASE`,
    /// so they are `None` and `Upper`.
    fn of<M: Model>(serialized: &Map<String, Value>) -> Result<Self, laravel::Error> {
        // The columns of one embedded field share their field name: one claimant.
        let claims = |rule: Self| {
            let mut claims: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
            for field in M::META.columns {
                let key = rule.apply(field.field);
                if serialized.contains_key(&key) {
                    claims.entry(key).or_default().insert(field.field);
                }
            }
            claims
        };
        let scored: Vec<_> = Self::ALL
            .into_iter()
            .map(|rule| (rule, claims(rule)))
            .collect();
        let top = scored
            .iter()
            .map(|(_, claims)| claims.len())
            .max()
            .unwrap_or(0);
        let best: Vec<_> = scored
            .into_iter()
            .filter(|(_, claims)| claims.len() == top)
            .collect();
        for (_, claims) in &best {
            unique_claimants::<M>(claims)?;
        }
        let (rule, first) = &best[0];
        for (_, claims) in &best[1..] {
            if let Some((key, fields)) = claims
                .iter()
                .find(|(key, fields)| first.get(*key) != Some(*fields))
            {
                let mut claimants: Vec<&str> = fields.iter().copied().collect();
                claimants.extend(first.get(key).into_iter().flatten().copied());
                return Err(ambiguous::<M>(key, &claimants));
            }
        }
        Ok(*rule)
    }

    /// For each serialized key, the fields whose key under this rule it is. Keys that aren't
    /// serialized are left out; the columns of one embedded field share their field name and
    /// count as one claimant.
    fn claims<M: Model>(
        self,
        serialized: &Map<String, Value>,
    ) -> BTreeMap<String, BTreeSet<&'static str>> {
        let mut claims: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
        for field in M::META.columns {
            let key = self.apply(field.field);
            if serialized.contains_key(&key) {
                claims.entry(key).or_default().insert(field.field);
            }
        }
        claims
    }

    /// The key serde gives `field` under this rule: `serde_derive`'s
    /// `RenameRule::apply_to_field` (internals/case.rs), rule for rule.
    fn apply(self, field: &str) -> String {
        match self {
            Self::None => field.to_owned(),
            Self::Uppercase => field.to_ascii_uppercase(),
            Self::PascalCase => {
                let mut pascal = String::with_capacity(field.len());
                let mut capitalize = true;
                for character in field.chars() {
                    if character == '_' {
                        capitalize = true;
                    } else if capitalize {
                        pascal.push(character.to_ascii_uppercase());
                        capitalize = false;
                    } else {
                        pascal.push(character);
                    }
                }
                pascal
            }
            Self::CamelCase => {
                let pascal = Self::PascalCase.apply(field);
                let mut characters = pascal.chars();
                characters
                    .next()
                    .map(|first| first.to_ascii_lowercase().to_string() + characters.as_str())
                    .unwrap_or_default()
            }
            Self::KebabCase => field.replace('_', "-"),
            Self::ScreamingKebabCase => field.to_ascii_uppercase().replace('_', "-"),
        }
    }
}

/// Fail when a serialized key can belong to two fields: never give one field's value to another.
fn unique_claimants<M: Model>(
    claims: &BTreeMap<String, BTreeSet<&'static str>>,
) -> Result<(), laravel::Error> {
    match claims.iter().find(|(_, fields)| fields.len() > 1) {
        Some((key, fields)) => Err(ambiguous::<M>(
            key,
            &fields.iter().copied().collect::<Vec<_>>(),
        )),
        None => Ok(()),
    }
}

fn ambiguous<M: Model>(key: &str, fields: &[&str]) -> laravel::Error {
    laravel::Error::msg(format!(
        "{}: the serialized key `{key}` can belong to the fields `{}`, so the columns can't be \
         told apart; declare the model's `#[serde(rename_all)]` with `Schema::serde_rename_all`, \
         or rename the fields",
        M::META.name,
        fields.join("`, `")
    ))
}

type Schemas = RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>;

/// The cached schema of `M`, built on first use.
pub(crate) fn schema<M: Resource>() -> Arc<Schema<M>> {
    static SCHEMAS: OnceLock<Schemas> = OnceLock::new();
    let schemas = SCHEMAS.get_or_init(Default::default);
    let cached = schemas
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&TypeId::of::<M>())
        .cloned();
    let any = cached.unwrap_or_else(|| {
        // Built outside the lock: a schema may look up the schemas of related types.
        let built: Arc<dyn Any + Send + Sync> = Arc::new(M::schema());
        Arc::clone(
            schemas
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(TypeId::of::<M>())
                .or_insert(built),
        )
    });
    any.downcast::<Schema<M>>()
        .unwrap_or_else(|_| unreachable!("schemas are stored by their model's type id"))
}

/// Parse a resource id from a URL or a document into the model's key type: as a JSON string
/// first, so string and UUID keys keep the text, then as a JSON literal, so `42` is a number.
pub(crate) fn parse_key<M: Model>(id: &str) -> Option<M::Key> {
    parse::<M::Key>(id)
}

/// [`parse_key`] for a key type that several models share.
pub(crate) fn parse<T: DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_value(Value::String(text.to_owned()))
        .ok()
        .or_else(|| serde_json::from_str(text).ok())
}

/// The value of `column` in `model`. `Column::get` is hidden in laravel-rust 0.5, but no public
/// API reads a model's column generically, which the resource id, the related ids and a
/// declared foreign key need (AGENTS.md, rule 8). Every column read of the crate goes through
/// this helper.
pub(crate) fn column_of<M, T>(model: &M, column: laravel::model::Column<M, T>) -> &T {
    column.get(model)
}

/// The key of `model`, through [`column_of`].
pub(crate) fn key_of<M: Model>(model: &M) -> &M::Key {
    column_of(model, M::META.key)
}

/// The connection `model` was read from, or the one its model declares when it doesn't know it
/// (a model a cache deserialized), as the framework's own `__is` reads it; `None` for the default
/// connection. `Model::__connection` is hidden in laravel-rust 0.5, but no public API tells which
/// connection a found model came from, which a relationship write needs to check and write on
/// the database the model and its relations live in (AGENTS.md, rule 8). It is called here only.
pub(crate) fn connection_of<M: Model>(model: &M) -> Option<&str> {
    model.__connection().name().or(M::META.connection)
}

/// The connection the queries of `R` related to `parent` run on: the one `R` declares, else the
/// one `parent` was read from, as the framework moves a relation's query. Without a parent (a
/// resource about to be created), the one a new `M` is written to.
pub(crate) fn related_connection<M: Model, R: Model>(parent: Option<&M>) -> Option<&str> {
    R::META
        .connection
        .or_else(|| parent.map_or(M::META.connection, connection_of))
}

/// [`base_query`] on the connection `name`, or on the model's own when `None`.
pub(crate) fn query_on<M: Model>(name: Option<&str>) -> Builder<M> {
    match name {
        Some(name) => base_query::<M>().connection(name),
        None => base_query::<M>(),
    }
}

/// The query that every lookup of `M` starts from: what `M::query()` returns. `#[model]`
/// generates `query` as an inherent function, so generic code reaches it through the
/// framework's hidden `__query`, the function that `query` itself calls (AGENTS.md, rule 8).
pub(crate) fn base_query<M: Model>() -> Builder<M> {
    laravel::model::__query::<M>()
}
