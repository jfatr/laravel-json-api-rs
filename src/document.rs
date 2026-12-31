//! Resource objects, relationship objects and the top-level documents that carry them.

use laravel::http::{IntoResponse, Response, StatusCode, header};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// The JSON:API media type, which every response uses as its content type.
pub const MEDIA_TYPE: &str = "application/vnd.api+json";

/// The version of the specification the documents declare in their `jsonapi` member.
pub const JSON_API_VERSION: &str = "1.0";

/// A [resource object](https://jsonapi.org/format/#document-resource-objects).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResourceObject {
    /// The resource's type, such as `posts`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The resource's id, always a string.
    pub id: String,
    /// The resource's attributes.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub attributes: Map<String, Value>,
    /// The resource's relationships, by name.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub relationships: Map<String, Value>,
    /// The resource's links, such as `self`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Map<String, Value>>,
    /// Non-standard meta-information about the resource.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl ResourceObject {
    /// The resource identifier object of this resource: its type and id.
    pub fn identifier(&self) -> Value {
        identifier(&self.kind, &self.id)
    }

    /// This object as JSON, member for member what its `Serialize` writes, without copying the
    /// members.
    pub(crate) fn into_value(self) -> Value {
        let mut members = Map::with_capacity(
            2 + usize::from(!self.attributes.is_empty())
                + usize::from(!self.relationships.is_empty())
                + usize::from(self.links.is_some())
                + usize::from(self.meta.is_some()),
        );
        members.insert("type".to_owned(), Value::String(self.kind));
        members.insert("id".to_owned(), Value::String(self.id));
        if !self.attributes.is_empty() {
            members.insert("attributes".to_owned(), Value::Object(self.attributes));
        }
        if !self.relationships.is_empty() {
            members.insert(
                "relationships".to_owned(),
                Value::Object(self.relationships),
            );
        }
        if let Some(links) = self.links {
            members.insert("links".to_owned(), Value::Object(links));
        }
        if let Some(meta) = self.meta {
            members.insert("meta".to_owned(), Value::Object(meta));
        }
        Value::Object(members)
    }

    /// Adds the relationship data of `other`, the same resource reached at another position,
    /// that this object doesn't hold yet.
    pub(crate) fn merge(&mut self, other: Self) {
        for (name, relationship) in other.relationships {
            match self.relationships.get_mut(&name) {
                None => {
                    self.relationships.insert(name, relationship);
                }
                Some(Value::Object(existing)) if !existing.contains_key("data") => {
                    if let Some(data) = relationship.get("data") {
                        existing.insert("data".to_owned(), data.clone());
                    }
                }
                Some(_) => {}
            }
        }
    }
}

/// A resource identifier object, `{"type": .., "id": ..}`.
pub fn identifier(kind: &str, id: &str) -> Value {
    Value::Object(object([
        ("type", Value::String(kind.to_owned())),
        ("id", Value::String(id.to_owned())),
    ]))
}

/// An object with `members`, allocated for them alone: a document holds one or more of these
/// small objects per resource, and one that grows as `json!` fills it reserves room for four.
pub(crate) fn object<const N: usize>(members: [(&str, Value); N]) -> Map<String, Value> {
    let mut object = Map::with_capacity(N);
    for (name, value) in members {
        object.insert(name.to_owned(), value);
    }
    object
}

/// The resources of a compound document's `included` member: each resource once, in the order
/// the include paths first reached them.
#[derive(Debug, Default)]
pub struct Included {
    resources: Vec<ResourceObject>,
    /// The position in `resources` of each one, by type and then id.
    positions: HashMap<String, HashMap<String, usize>>,
}

impl Included {
    /// Adds a resource, or merges its relationship data into the copy already included.
    pub fn add(&mut self, resource: ResourceObject) {
        if let Some(position) = self.position(&resource) {
            self.resources[position].merge(resource);
            return;
        }
        let position = self.resources.len();
        match self.positions.get_mut(&resource.kind) {
            Some(positions) => {
                positions.insert(resource.id.clone(), position);
            }
            None => {
                let positions = HashMap::from([(resource.id.clone(), position)]);
                self.positions.insert(resource.kind.clone(), positions);
            }
        }
        self.resources.push(resource);
    }

    /// Where the included copy of `resource` is, if it has one.
    fn position(&self, resource: &ResourceObject) -> Option<usize> {
        self.positions
            .get(&resource.kind)?
            .get(&resource.id)
            .copied()
    }

    /// Whether no resource is included.
    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }

    /// Moves the resources that are also primary data out of `included`, merging the
    /// relationship data they gathered into the primary copies, as the specification forbids
    /// a resource from appearing twice in one document.
    pub(crate) fn finish(self, primary: &mut [ResourceObject]) -> Vec<ResourceObject> {
        // The position in `primary` of each included resource that is there too.
        let repeated: HashMap<usize, usize> = primary
            .iter()
            .enumerate()
            .filter_map(|(position, resource)| Some((self.position(resource)?, position)))
            .collect();
        if repeated.is_empty() {
            return self.resources;
        }
        let mut included = Vec::with_capacity(self.resources.len() - repeated.len());
        for (position, resource) in self.resources.into_iter().enumerate() {
            match repeated.get(&position) {
                Some(&position) => primary[position].merge(resource),
                None => included.push(resource),
            }
        }
        included
    }
}

/// A successful JSON:API response: a status, a top-level document and its headers.
#[derive(Debug, Clone)]
pub struct JsonApiResponse {
    status: StatusCode,
    document: Option<Value>,
    location: Option<String>,
}

impl JsonApiResponse {
    /// A `200 OK` with the given top-level document. The `jsonapi` member is added when missing.
    pub fn ok(document: Value) -> Self {
        Self::with_status(StatusCode::OK, document)
    }

    /// A response with the given status and top-level document.
    pub fn with_status(status: StatusCode, mut document: Value) -> Self {
        if let Value::Object(members) = &mut document {
            members
                .entry("jsonapi")
                .or_insert_with(|| json!({ "version": JSON_API_VERSION }));
        }
        Self {
            status,
            document: Some(document),
            location: None,
        }
    }

    /// A `204 No Content`, with no document.
    pub const fn no_content() -> Self {
        Self {
            status: StatusCode::NO_CONTENT,
            document: None,
            location: None,
        }
    }

    /// A `200 OK` whose document has only top-level `meta`, like `MetaResponse::make($meta)` in
    /// laravel-json-api.
    pub fn meta(meta: Map<String, Value>) -> Self {
        Self::ok(json!({ "meta": meta }))
    }

    /// Adds members to the document's top-level `meta`, replacing those of the same name, like
    /// `withMeta($meta)` in laravel-json-api. Does nothing on a response without a document.
    #[must_use]
    pub fn with_meta(self, meta: Map<String, Value>) -> Self {
        self.merge("meta", meta)
    }

    /// Adds members to the document's top-level `links`, replacing those of the same name, like
    /// `withLinks($links)` in laravel-json-api. Does nothing on a response without a document.
    /// A custom action of a server with [`links(false)`](crate::Server::links) answers without
    /// them.
    #[must_use]
    pub fn with_links(self, links: Map<String, Value>) -> Self {
        self.merge("links", links)
    }

    /// The response without its document's top-level `links`, for a server whose links are off.
    pub(crate) fn without_links(mut self) -> Self {
        if let Some(Value::Object(document)) = &mut self.document {
            document.remove("links");
        }
        self
    }

    fn merge(mut self, member: &str, values: Map<String, Value>) -> Self {
        if values.is_empty() {
            return self;
        }
        if let Some(Value::Object(document)) = &mut self.document {
            let target = document
                .entry(member)
                .or_insert_with(|| Value::Object(Map::new()));
            match target {
                Value::Object(existing) => existing.extend(values),
                other => *other = Value::Object(values),
            }
        }
        self
    }

    /// Sets the `Location` header, as a `201 Created` does.
    #[must_use]
    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// The response's status.
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// The top-level document, unless the response has no body.
    pub const fn document(&self) -> Option<&Value> {
        self.document.as_ref()
    }
}

impl IntoResponse for JsonApiResponse {
    fn into_response(self) -> Response {
        let Some(document) = self.document else {
            return self.status.into_response();
        };
        let mut response = (self.status, document.to_string()).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static(MEDIA_TYPE),
        );
        if let Some(location) = self.location
            && let Ok(value) = header::HeaderValue::from_str(&location)
        {
            headers.insert(header::LOCATION, value);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => unreachable!("the tests pass objects"),
        }
    }

    #[test]
    fn into_value_writes_what_serialize_does() {
        let bare = ResourceObject {
            kind: "posts".to_owned(),
            id: "1".to_owned(),
            attributes: Map::new(),
            relationships: Map::new(),
            links: None,
            meta: None,
        };
        let full = ResourceObject {
            attributes: map(json!({ "zeta": 1.5, "alpha": null })),
            relationships: map(json!({ "author": { "data": null } })),
            links: Some(map(json!({ "self": "/posts/1" }))),
            meta: Some(map(json!({ "state": "live" }))),
            ..bare.clone()
        };
        // An empty map that is present is written, unlike empty attributes.
        let empty = ResourceObject {
            links: Some(Map::new()),
            meta: Some(Map::new()),
            ..bare.clone()
        };
        for resource in [bare, full, empty] {
            let serialized = serde_json::to_string(&resource).unwrap();
            assert_eq!(resource.into_value().to_string(), serialized);
        }
    }
}
