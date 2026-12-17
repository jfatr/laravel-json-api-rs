//! The JSON:API query parameters: `include`, `fields[type]`, `sort`, `filter[..]` and `page[..]`,
//! and the implementation-specific `withCount`.

use crate::error::JsonApiError;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The most bracket segments one parameter name may have, such as `filter[a][b]`.
const MAX_DEPTH: usize = 8;
/// The highest list index a parameter may name, such as `filter[ids][9999]`.
const MAX_INDEX: usize = 1_000;

/// One `sort` field: its name and direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortField {
    /// The public field name, without the `-` prefix.
    pub name: String,
    /// Whether the request asked for descending order with a `-` prefix.
    pub descending: bool,
}

/// The include paths of a request as a tree: `include=author,comments.author` has the children
/// `author` and `comments`, and `comments` has the child `author`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncludeTree {
    children: BTreeMap<String, IncludeTree>,
}

impl IncludeTree {
    /// Build the tree of dotted paths, such as `comments.author`.
    pub fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut tree = Self::default();
        for path in paths {
            let mut node = &mut tree;
            for segment in path.split('.') {
                node = node.children.entry(segment.to_owned()).or_default();
            }
        }
        tree
    }

    /// The relationships this level includes, with the paths below each.
    pub fn children(&self) -> impl Iterator<Item = (&str, &Self)> {
        self.children
            .iter()
            .map(|(name, tree)| (name.as_str(), tree))
    }

    /// The paths below `name`, when this level includes it.
    pub fn child(&self, name: &str) -> Option<&Self> {
        self.children.get(name)
    }

    /// One tree for each path of this tree that no longer path extends, so each path can be checked
    /// alone: a path through a polymorphic relationship needs only one of its types to accept it.
    pub(crate) fn branches(&self) -> Vec<Self> {
        let mut branches = Vec::new();
        for (name, children) in &self.children {
            let below = if children.is_empty() {
                vec![Self::default()]
            } else {
                children.branches()
            };
            branches.extend(below.into_iter().map(|tree| Self {
                children: BTreeMap::from([(name.clone(), tree)]),
            }));
        }
        branches
    }

    /// The tree of the children that `keep` returns a tree for.
    pub(crate) fn filter_map(&self, keep: impl Fn(&str, &Self) -> Option<Self>) -> Self {
        Self {
            children: self
                .children
                .iter()
                .filter_map(|(name, tree)| Some((name.clone(), keep(name, tree)?)))
                .collect(),
        }
    }

    /// Whether the tree includes nothing.
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }
}

/// The JSON:API query parameters of one request.
///
/// The struct is non-exhaustive, so later parameters can be added without breaking callers:
/// build one with [`QueryParameters::from_query`], or from `QueryParameters::default()` by
/// assigning its fields.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct QueryParameters {
    /// The dotted include paths, in request order.
    pub include: Vec<String>,
    /// The sparse fieldsets, by resource type.
    pub fields: HashMap<String, HashSet<String>>,
    /// The sort fields, in precedence order.
    pub sort: Vec<SortField>,
    /// The `filter` member: one value per filter name. Values are strings, lists or objects.
    pub filter: Map<String, Value>,
    /// The `page` member, such as `number` and `size`.
    pub page: Map<String, Value>,
    /// The relationships whose related resources to count, from the implementation-specific
    /// `withCount` parameter, such as `withCount=comments,tags`, in request order.
    pub with_count: Vec<String>,
}

impl QueryParameters {
    /// Read the parameters of a URL query string, such as
    /// `include=author&fields[posts]=title&sort=-createdAt&filter[status]=open&page[size]=10`.
    ///
    /// A leading `?` is optional. Implementation-specific parameters, whose name is a legal
    /// member name with a character outside a-z (such as `fooBar` or `0`), are ignored, except
    /// `withCount`, a comma-separated list of relationships to count.
    ///
    /// # Errors
    ///
    /// Returns a `400` whose error names the parameter when a family has the wrong shape, such
    /// as `include[]=x`, `fields=title`, `filter=x` or `withCount[]=x`, or when a bracketed name
    /// is malformed. It
    /// also returns a `400` for an empty name and for any other parameter: an unknown name made
    /// only of a-z, which JSON:API 1.0 reserves (such as `limit`), or a name that isn't a legal
    /// member name (such as `_x`).
    pub fn from_query(query: &str) -> Result<Self, JsonApiError> {
        let mut tree = parse_brackets(query.trim_start_matches('?'))?;
        let mut parameters = Self::default();

        if let Some(value) = tree.get("include") {
            let text = value.as_str().ok_or_else(|| {
                JsonApiError::bad_parameter("include", "The include parameter must be a string.")
            })?;
            let mut seen = relationship_index(text);
            for path in list_items(text) {
                if path.split('.').any(str::is_empty) {
                    return Err(JsonApiError::bad_parameter(
                        "include",
                        format!("Include path {path} is not valid."),
                    ));
                }
                push_unique(&mut parameters.include, &mut seen, path);
            }
        }

        if let Some(value) = tree.get("fields") {
            let Value::Object(types) = value else {
                return Err(JsonApiError::bad_parameter(
                    "fields",
                    "The fields parameter must name resource types, such as fields[posts]=title.",
                ));
            };
            for (kind, fields) in types {
                let text = fields.as_str().ok_or_else(|| {
                    JsonApiError::bad_parameter(
                        format!("fields[{kind}]"),
                        "A fieldset must be a string.",
                    )
                })?;
                parameters
                    .fields
                    .insert(kind.clone(), list_items(text).map(str::to_owned).collect());
            }
        }

        if let Some(value) = tree.get("sort") {
            let text = value.as_str().ok_or_else(|| {
                JsonApiError::bad_parameter("sort", "The sort parameter must be a string.")
            })?;
            for field in list_items(text) {
                let (name, descending) = match field.strip_prefix('-') {
                    Some(name) => (name, true),
                    None => (field, false),
                };
                if name.is_empty() {
                    return Err(JsonApiError::bad_parameter(
                        "sort",
                        "Sort fields must not be empty.",
                    ));
                }
                parameters.sort.push(SortField {
                    name: name.to_owned(),
                    descending,
                });
            }
        }

        if let Some(value) = tree.get(WITH_COUNT) {
            let text = value.as_str().ok_or_else(|| {
                JsonApiError::bad_parameter(WITH_COUNT, "The withCount parameter must be a string.")
            })?;
            // Every entry counts, an empty one included, so `comments,` names an empty
            // relationship that validation rejects, as laravel-json-api's
            // `AllowedCountableFields` does; only a wholly empty value counts nothing.
            if !text.trim().is_empty() {
                let mut seen = relationship_index(text);
                for name in text.split(',').map(str::trim) {
                    push_unique(&mut parameters.with_count, &mut seen, name);
                }
            }
        }

        for (family, target) in [
            ("filter", &mut parameters.filter),
            ("page", &mut parameters.page),
        ] {
            match tree.remove(family) {
                None => {}
                Some(Value::Object(members)) => *target = members,
                Some(_) => {
                    return Err(JsonApiError::bad_parameter(
                        family,
                        format!(
                            "The {family} parameter must be an object, such as {family}[name]=value."
                        ),
                    ));
                }
            }
        }

        Ok(parameters)
    }

    /// The include paths as a tree.
    pub fn include_tree(&self) -> IncludeTree {
        IncludeTree::from_paths(self.include.iter().map(String::as_str))
    }
}

// For up to eight entries a short scan avoids allocating a hash table.
fn relationship_index(text: &str) -> Option<HashSet<&str>> {
    text.match_indices(',').nth(7).map(|_| HashSet::new())
}

fn push_unique<'a>(items: &mut Vec<String>, seen: &mut Option<HashSet<&'a str>>, item: &'a str) {
    let fresh = match seen {
        Some(index) => index.insert(item),
        None => !items.iter().any(|known| known == item),
    };
    if fresh {
        items.push(item.to_owned());
    }
}

/// Split a comma-separated list, trimming each item and dropping empty ones.
fn list_items(text: &str) -> impl Iterator<Item = &str> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

pub(crate) fn split_list(text: &str) -> Vec<String> {
    list_items(text).map(str::to_owned).collect()
}

/// The query parameter families JSON:API 1.0 defines.
const FAMILIES: [&str; 5] = ["include", "fields", "sort", "filter", "page"];

/// The implementation-specific parameter that names the relationships to count, as
/// laravel-json-api names it.
pub(crate) const WITH_COUNT: &str = "withCount";

/// Whether `name` is a legal member name (JSON:API 1.0, Member Names): not empty; letters,
/// digits and characters from U+0080 on, with `-`, `_` and space allowed only in the middle.
fn is_member_name(name: &str) -> bool {
    let allowed = |character: char| character.is_ascii_alphanumeric() || character >= '\u{80}';
    let inner = |character: char| allowed(character) || matches!(character, '-' | '_' | ' ');
    let (Some(first), Some(last)) = (name.chars().next(), name.chars().last()) else {
        return false;
    };
    allowed(first) && allowed(last) && name.chars().all(inner)
}

/// Whether `name` is an implementation-specific query parameter, which this crate ignores:
/// a legal member name with at least one character outside a-z. Names made only of a-z are
/// reserved for the specification, so an unknown one is a `400`, as is a name that isn't a
/// legal member name.
fn is_implementation_specific(name: &str) -> bool {
    is_member_name(name)
        && name
            .chars()
            .any(|character| !character.is_ascii_lowercase())
}

/// Parse `a[b][c]=v` pairs into nested objects; `a[]=v` appends to a list.
fn parse_brackets(query: &str) -> Result<Map<String, Value>, JsonApiError> {
    // The root stays an object: only the segments below a parameter's name can be list
    // indexes, so `?0=x` is a parameter named `0`, not a list.
    let mut root = Map::new();
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        let (head, mut rest) = match key.find('[') {
            Some(index) => (&key[..index], &key[index..]),
            None => (key.as_ref(), ""),
        };
        if head.is_empty() {
            return Err(JsonApiError::bad_parameter(
                key.as_ref(),
                "The parameter name is empty.",
            ));
        }
        let family = FAMILIES.contains(&head) || head == WITH_COUNT;
        let mut path = vec![];
        while !rest.is_empty() {
            let malformed =
                || JsonApiError::bad_parameter(key.as_ref(), "The parameter name is malformed.");
            let inner = rest.strip_prefix('[').ok_or_else(malformed)?;
            let end = inner.find(']').ok_or_else(malformed)?;
            path.push(&inner[..end]);
            rest = &inner[end + 1..];
            if family && path.len() >= MAX_DEPTH {
                return Err(JsonApiError::bad_parameter(
                    key.as_ref(),
                    "The parameter is nested too deeply.",
                ));
            }
        }
        if !family {
            // An implementation-specific parameter, whole name included, is ignored: from_query
            // never reads it, so neither the depth nor the index limit applies to it. An empty
            // segment (`[]`) appends to a list.
            let legal = is_implementation_specific(head)
                && path
                    .iter()
                    .all(|segment| segment.is_empty() || is_member_name(segment));
            if legal {
                continue;
            }
            // The parameter as sent: a rejected bracket segment must not point at a valid
            // parameter of the same base name.
            return Err(JsonApiError::bad_parameter(
                key.as_ref(),
                format!("Query parameter {key} is not allowed."),
            ));
        }
        let member = root.entry(head).or_insert(Value::Null);
        insert(member, &path, Value::String(value.into_owned()))
            .map_err(|detail| JsonApiError::bad_parameter(key.as_ref(), detail))?;
    }
    Ok(root)
}

fn insert(target: &mut Value, path: &[&str], value: Value) -> Result<(), &'static str> {
    let Some((segment, rest)) = path.split_first() else {
        *target = value;
        return Ok(());
    };
    if segment.is_empty() || segment.bytes().all(|byte| byte.is_ascii_digit()) {
        if !target.is_array() {
            *target = Value::Array(vec![]);
        }
        let Value::Array(items) = target else {
            unreachable!("the target was just made an array")
        };
        let index = if segment.is_empty() {
            items.len()
        } else {
            segment
                .parse()
                .map_err(|_| "The list index is not valid.")?
        };
        if index > MAX_INDEX {
            return Err("The list index is too large.");
        }
        if items.len() <= index {
            items.resize(index + 1, Value::Null);
        }
        return insert(&mut items[index], rest, value);
    }
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(members) = target else {
        unreachable!("the target was just made an object")
    };
    insert(members.entry(*segment).or_insert(Value::Null), rest, value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_every_family() {
        let parameters = QueryParameters::from_query(
            "?include=author,comments.author&fields[posts]=title,%20body&sort=-createdAt,title\
             &filter[status]=open&filter[author][id]=1&filter[tags][]=a&filter[tags][]=b&page[size]=10",
        )
        .unwrap();
        assert_eq!(parameters.include, ["author", "comments.author"]);
        assert_eq!(
            parameters.fields["posts"],
            HashSet::from(["title".into(), "body".into()])
        );
        assert_eq!(
            parameters.sort,
            [
                SortField {
                    name: "createdAt".into(),
                    descending: true
                },
                SortField {
                    name: "title".into(),
                    descending: false
                },
            ]
        );
        assert_eq!(
            Value::Object(parameters.filter.clone()),
            json!({ "status": "open", "author": { "id": "1" }, "tags": ["a", "b"] })
        );
        assert_eq!(parameters.page["size"], "10");
        let tree = parameters.include_tree();
        assert!(tree.child("comments").unwrap().child("author").is_some());
    }

    #[test]
    fn top_level_names_are_object_keys() {
        // `0` is a valid implementation-specific parameter name (JSON:API 1.0: member-name
        // characters with at least one outside a-z), so it is read and ignored.
        let parameters = QueryParameters::from_query("0=x&1[2]=y&include=author").unwrap();
        assert_eq!(parameters.include, ["author"]);
        for query in ["=x", "[]=x", "[a]=x"] {
            let error = QueryParameters::from_query(query).unwrap_err();
            assert_eq!(error.status().as_u16(), 400, "{query}");
        }
    }

    #[test]
    fn unknown_reserved_names_are_rejected_and_implementation_specific_ones_ignored() {
        for query in [
            "limit=1",
            "foo[a]=1",
            "_x=1",
            "-foo=1",
            "foo!=1",
            "fooBar[=x",
            "fooBar[_]=x",
            "fooBar[a[b]=x",
        ] {
            let error = QueryParameters::from_query(query).unwrap_err();
            assert_eq!(error.status().as_u16(), 400, "{query}");
        }
        for query in [
            "0=x",
            "fooBar=1",
            "foo-bar=1",
            "foo_bar=1",
            "fooBar[1001]=x",
            "fooBar[a][b][c][d][e][f][g][h][i]=x",
            "fooBar[]=x",
        ] {
            assert!(QueryParameters::from_query(query).is_ok(), "{query}");
        }
        for query in ["include[]=x", "filter[a=1"] {
            assert_eq!(
                QueryParameters::from_query(query)
                    .unwrap_err()
                    .status()
                    .as_u16(),
                400,
                "{query}"
            );
        }
    }

    #[test]
    fn a_rejected_parameter_is_reported_as_sent() {
        for (query, parameter) in [("fooBar=1&fooBar[_]=x", "fooBar[_]"), ("limit=1", "limit")] {
            let error = QueryParameters::from_query(query).unwrap_err();
            let source = error.errors()[0].source.as_ref().unwrap();
            assert_eq!(source.parameter.as_deref(), Some(parameter), "{query}");
        }
    }

    #[test]
    fn lists_keep_first_occurrences_and_distinct_empty_item_rules() {
        let parameters = QueryParameters::from_query(
            "include=b.c,,a,%20b.c,b&withCount=b,,a,%20b,,&sort=-b,a,-b&filter[x][y]=z&page[size]=2",
        ).unwrap();
        assert_eq!(parameters.include, ["b.c", "a", "b"]);
        assert_eq!(parameters.with_count, ["b", "", "a"]);
        assert_eq!(parameters.sort.len(), 3);
        assert_eq!(parameters.sort[0], parameters.sort[2]);
        assert_eq!(parameters.filter["x"]["y"], "z");
        assert_eq!(parameters.page["size"], "2");
        assert!(QueryParameters::from_query("include=b,b,a..c").is_err());
    }

    #[test]
    fn long_lists_preserve_order_across_repetitions() {
        let list = "i,b,c,d,e,f,g,h,a,i,b,a";
        let parameters =
            QueryParameters::from_query(&format!("include={list}&withCount={list}")).unwrap();
        assert_eq!(
            parameters.include,
            ["i", "b", "c", "d", "e", "f", "g", "h", "a"]
        );
        assert_eq!(parameters.with_count, parameters.include);
    }

    #[test]
    fn reads_with_count() {
        let parameters =
            QueryParameters::from_query("withCount=comments,%20tags,comments").unwrap();
        assert_eq!(parameters.with_count, ["comments", "tags"]);
        let parameters = QueryParameters::from_query("withCount=comments,").unwrap();
        assert_eq!(parameters.with_count, ["comments", ""]);
        let parameters = QueryParameters::from_query("withCount=").unwrap();
        assert!(parameters.with_count.is_empty());
        for query in ["withCount[]=comments", "withCount[a]=comments"] {
            let error = QueryParameters::from_query(query).unwrap_err();
            let source = error.errors()[0].source.as_ref().unwrap();
            assert_eq!(source.parameter.as_deref(), Some("withCount"), "{query}");
        }
    }

    #[test]
    fn rejects_malformed_families() {
        for query in [
            "fields=title",
            "filter=x",
            "include[]=x",
            "sort=-",
            "include=a..b",
            "filter[a=1",
        ] {
            let error = QueryParameters::from_query(query).unwrap_err();
            assert_eq!(error.status().as_u16(), 400, "{query}");
        }
    }
}
