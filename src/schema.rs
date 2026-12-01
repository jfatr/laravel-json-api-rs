//! Schemas: how a model is exposed as a JSON:API resource type.

use crate::document::ResourceObject;
use crate::error::JsonApiError;
use crate::filter::Filter;
use crate::pagination::PagePagination;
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
use std::sync::{Arc, OnceLock, RwLock};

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
    /// resource that `show`, `update`, `destroy` and the relationship routes address. Use it to
    /// scope reads to a tenant. Leaves the query unchanged by default.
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

/// The fields, filters, sorts and pagination of a resource type.
#[must_use]
pub struct Schema<M> {
    pub(crate) naming: Naming,
    hidden: HashSet<String>,
    computed: Vec<(String, Computed<M>)>,
    pub(crate) relationships: Vec<Relationship<M>>,
    pub(crate) filters: Vec<Filter<M>>,
    pub(crate) sorts: Vec<Sort<M>>,
    pub(crate) default_sort: Vec<SortField>,
    pub(crate) pagination: Option<PagePagination>,
    pub(crate) max_depth: usize,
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
            relationships: Vec::new(),
            filters: Vec::new(),
            sorts: vec![Sort::column("id", M::META.key.name())],
            default_sort: Vec::new(),
            pagination: None,
            max_depth: 1,
        }
    }

    /// Change how column names become attribute names.
    pub fn naming(mut self, naming: Naming) -> Self {
        self.naming = naming;
        self
    }

    /// Leave columns out of the attributes, by field or attribute name, such as foreign keys
    /// that a relationship already exposes.
    pub fn hidden<S: Into<String>>(mut self, fields: impl IntoIterator<Item = S>) -> Self {
        self.hidden.extend(fields.into_iter().map(Into::into));
        self
    }

    /// Add an attribute that the callback computes from the model.
    pub fn attribute(
        mut self,
        name: impl Into<String>,
        value: impl Fn(&M) -> Value + Send + Sync + 'static,
    ) -> Self {
        self.computed.push((name.into(), Arc::new(value)));
        self
    }

    /// Add a relationship, usually with [`to_one!`](crate::to_one) or [`to_many!`](crate::to_many).
    pub fn relationship(mut self, relationship: Relationship<M>) -> Self {
        self.relationships.push(relationship);
        self
    }

    /// Allow a filter.
    pub fn filter(mut self, filter: Filter<M>) -> Self {
        self.filters.push(filter);
        self
    }

    /// Allow sorting by attributes, by attribute name, such as `createdAt`. Each sorts by the
    /// column whose attribute has that name, or by the snake case of the name.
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
    pub fn sort(mut self, sort: Sort<M>) -> Self {
        self.sorts.retain(|existing| existing.name != sort.name);
        self.sorts.push(sort);
        self
    }

    /// The sort to use when the request sends none, such as `-createdAt`.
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

    /// Paginate the index.
    pub fn paginate(mut self, pagination: PagePagination) -> Self {
        self.pagination = Some(pagination);
        self
    }

    /// How many relationships deep an include path may go, such as 2 for `comments.author`.
    /// Defaults to 1, as in laravel-json-api.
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

    /// The attributes of `model` that the sparse fieldset of this type asks for.
    pub(crate) fn attributes(
        &self,
        model: &M,
        context: &Context,
    ) -> Result<Map<String, Value>, laravel::Error> {
        let Value::Object(mut serialized) =
            serde_json::to_value(model).map_err(|error| laravel::Error::new(500, error))?
        else {
            return Err(laravel::Error::msg(format!(
                "{} doesn't serialize as an object",
                M::META.name
            )));
        };
        let key = M::META.key.name();
        let mut attributes = Map::new();
        for field in M::META.columns {
            let name = self.naming.apply(field.field);
            if field.name == key
                || self.is_hidden(field.field, &name)
                || !context.wants(M::TYPE, &name)
            {
                continue;
            }
            if let Some(value) = serialized.remove(field.field) {
                attributes.insert(name, value);
            }
        }
        for (name, value) in &self.computed {
            if context.wants(M::TYPE, name) {
                attributes.insert(name.clone(), value(model));
            }
        }
        Ok(attributes)
    }

    /// The resource object of `model`, with the linkage of the relationships it has loaded.
    pub(crate) fn resource_object(
        &self,
        model: &M,
        context: &Context,
    ) -> Result<ResourceObject, laravel::Error> {
        let id = M::META.key.get(model).to_string();
        let self_url = context
            .base_url
            .as_ref()
            .map(|base| format!("{base}/{}/{id}", M::TYPE));
        let mut relationships = Map::new();
        for relationship in &self.relationships {
            if !context.wants(M::TYPE, &relationship.name) {
                continue;
            }
            let mut member = Map::new();
            if let Some(url) = &self_url {
                member.insert(
                    "links".to_owned(),
                    serde_json::json!({
                        "self": format!("{url}/relationships/{}", relationship.name),
                        "related": format!("{url}/{}", relationship.name),
                    }),
                );
            }
            if let Some(data) = relationship.inner.linkage(model) {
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
            links: self_url.map(|url| {
                let mut links = Map::new();
                links.insert("self".to_owned(), Value::String(url));
                links
            }),
            meta: None,
        })
    }
}

/// What every resource object of one response depends on: its links and sparse fieldsets.
#[derive(Debug, Clone, Default)]
pub(crate) struct Context {
    /// The server's URL, such as `http://localhost/api/v1`, or `None` when links are off.
    pub(crate) base_url: Option<String>,
    pub(crate) fields: HashMap<String, HashSet<String>>,
}

impl Context {
    pub(crate) fn wants(&self, kind: &str, field: &str) -> bool {
        self.fields
            .get(kind)
            .is_none_or(|fields| fields.contains(field))
    }

    /// Validate the request's include paths and sparse fieldsets against the schema of `M`, the
    /// type of the primary data, and build the context of the response.
    pub(crate) fn for_request<M: Resource>(
        parameters: &QueryParameters,
        base_url: Option<String>,
    ) -> Result<(Self, IncludeTree), JsonApiError> {
        let schema = schema::<M>();
        let tree = parameters.include_tree();
        schema.validate_include(&tree, schema.max_depth, "")?;
        if !parameters.fields.is_empty() {
            let mut types = BTreeMap::new();
            schema.describe(&mut types);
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
        Ok((
            Self {
                base_url,
                fields: parameters.fields.clone(),
            },
            tree,
        ))
    }
}

type Schemas = RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>;

/// The cached schema of `M`, built on first use.
pub(crate) fn schema<M: Resource>() -> Arc<Schema<M>> {
    static SCHEMAS: OnceLock<Schemas> = OnceLock::new();
    let schemas = SCHEMAS.get_or_init(Default::default);
    let cached = schemas
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&TypeId::of::<M>())
        .cloned();
    let any = cached.unwrap_or_else(|| {
        // Built outside the lock: a schema may look up the schemas of related types.
        let built: Arc<dyn Any + Send + Sync> = Arc::new(M::schema());
        Arc::clone(
            schemas
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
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

fn parse<T: DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_value(Value::String(text.to_owned()))
        .ok()
        .or_else(|| serde_json::from_str(text).ok())
}
