//! Filters: what each `filter[name]` query parameter does to the index query.

use crate::error::JsonApiError;
use crate::query::split_list;
use crate::schema::parse_key;
use laravel::db::{Builder, Condition};
use laravel::model::{Column, ComparableList, ComparableTo, IntoHas, Model};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{fmt, sync::Arc};

type Apply<M> = Arc<dyn Fn(Builder<M>, &Value) -> Result<Builder<M>, JsonApiError> + Send + Sync>;

/// A filter a resource allows, by its public name, such as `filter[status]=open`.
///
/// A request that names a filter the schema doesn't list gets a `400`. Values arrive as text:
/// typed filters parse them into the column's type, and a value that doesn't parse is a `400`
/// that names the parameter.
#[must_use]
pub struct Filter<M> {
    pub(crate) name: String,
    apply: Apply<M>,
}

impl<M> Clone for Filter<M> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            apply: Arc::clone(&self.apply),
        }
    }
}

impl<M> fmt::Debug for Filter<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Filter")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl<M: Model> Filter<M> {
    /// Filter with a callback that receives the query and the raw value: a string, a list for
    /// `filter[name][]=..`, or an object for `filter[name][key]=..`.
    pub fn custom(
        name: impl Into<String>,
        apply: impl Fn(Builder<M>, &Value) -> Result<Builder<M>, JsonApiError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            apply: Arc::new(apply),
        }
    }

    /// Match one value exactly: `filter[status]=open` becomes `status = 'open'`.
    pub fn where_<T>(name: impl Into<String>, column: Column<M, T>) -> Self
    where
        T: DeserializeOwned + ComparableTo<T> + Send + Sync + 'static,
    {
        let name = name.into();
        let parameter = format!("filter[{name}]");
        Self::custom(name, move |query, value| {
            let text = single(value, &parameter)?;
            let value: T = parse_value(text, &parameter)?;
            Ok(query.filter(column.eq(value)))
        })
    }

    /// Match any of a comma-separated list: `filter[status]=open,closed` becomes
    /// `status in ('open', 'closed')`. A list parameter, `filter[status][]=open`, works too.
    pub fn where_in<T>(name: impl Into<String>, column: Column<M, T>) -> Self
    where
        T: DeserializeOwned + Send + Sync + 'static,
        Vec<T>: ComparableList<T>,
    {
        let name = name.into();
        let parameter = format!("filter[{name}]");
        Self::custom(name, move |query, value| {
            let values = list(value, &parameter)?
                .iter()
                .map(|text| parse_value::<T>(text, &parameter))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(query.filter(column.is_in(values)))
        })
    }

    /// Exclude a comma-separated list: `filter[status]=closed` becomes `status not in ('closed')`.
    pub fn where_not_in<T>(name: impl Into<String>, column: Column<M, T>) -> Self
    where
        T: DeserializeOwned + Send + Sync + 'static,
        Vec<T>: ComparableList<T>,
    {
        let name = name.into();
        let parameter = format!("filter[{name}]");
        Self::custom(name, move |query, value| {
            let values = list(value, &parameter)?
                .iter()
                .map(|text| parse_value::<T>(text, &parameter))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(query.filter(column.is_not_in(values)))
        })
    }

    /// Keep the resources whose id is in a comma-separated list, as `filter[id]=1,2,3`.
    pub fn where_id_in() -> Self
    where
        Vec<M::Key>: ComparableList<M::Key>,
    {
        Self::keys("id", false)
    }

    /// Drop the resources whose id is in a comma-separated list, such as `filter[exceptId]=1,2`.
    pub fn where_id_not_in(name: impl Into<String>) -> Self
    where
        Vec<M::Key>: ComparableList<M::Key>,
    {
        Self::keys(name, true)
    }

    fn keys(name: impl Into<String>, exclude: bool) -> Self
    where
        Vec<M::Key>: ComparableList<M::Key>,
    {
        let name = name.into();
        let parameter = format!("filter[{name}]");
        Self::custom(name, move |query, value| {
            let keys = list(value, &parameter)?
                .iter()
                .map(|id| parse_key::<M>(id).ok_or_else(|| invalid(&parameter, id)))
                .collect::<Result<Vec<_>, _>>()?;
            let key = M::META.key;
            Ok(query.filter(if exclude {
                key.is_not_in(keys)
            } else {
                key.is_in(keys)
            }))
        })
    }

    /// Match a text with a condition the callback builds, such as a search over several columns:
    ///
    /// ```ignore
    /// Filter::search("search", |text| Issue::title.contains(text) | Issue::number.contains(text))
    /// ```
    ///
    /// An empty value leaves the query unchanged.
    pub fn search(
        name: impl Into<String>,
        condition: impl Fn(&str) -> Condition + Send + Sync + 'static,
    ) -> Self {
        let name = name.into();
        let parameter = format!("filter[{name}]");
        Self::custom(name, move |query, value| {
            let text = single(value, &parameter)?.trim();
            Ok(if text.is_empty() {
                query
            } else {
                query.filter(condition(text))
            })
        })
    }

    /// Keep the resources with a related resource whose id is in a list, such as
    /// `filter[author]=1,2` or `filter[author][id]=1,2`.
    pub fn where_has<F, R>(name: impl Into<String>, relation: F) -> Self
    where
        F: IntoHas<M, Related = R> + Copy + Send + Sync + 'static,
        R: Model,
        Vec<R::Key>: ComparableList<R::Key>,
    {
        let name = name.into();
        let parameter = format!("filter[{name}]");
        Self::custom(name, move |query, value| {
            let value = match value {
                Value::Object(members) => members.get("id").ok_or_else(|| {
                    JsonApiError::bad_parameter(
                        parameter.clone(),
                        "The filter expects ids, such as [id]=1,2.",
                    )
                })?,
                value => value,
            };
            let keys = list(value, &parameter)?
                .iter()
                .map(|id| parse_key::<R>(id).ok_or_else(|| invalid(&parameter, id)))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(query.has_where(relation, R::META.key.is_in(keys)))
        })
    }

    /// The public name, as the `filter[..]` parameter spells it.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn apply(
        &self,
        query: Builder<M>,
        value: &Value,
    ) -> Result<Builder<M>, JsonApiError> {
        (self.apply)(query, value)
    }
}

fn invalid(parameter: &str, value: &str) -> JsonApiError {
    JsonApiError::bad_parameter(
        parameter,
        format!("The value {value} is not valid for this filter."),
    )
}

fn single<'a>(value: &'a Value, parameter: &str) -> Result<&'a str, JsonApiError> {
    value
        .as_str()
        .ok_or_else(|| JsonApiError::bad_parameter(parameter, "The filter expects a single value."))
}

fn list(value: &Value, parameter: &str) -> Result<Vec<String>, JsonApiError> {
    match value {
        Value::String(text) => Ok(split_list(text)),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                JsonApiError::bad_parameter(parameter, "The filter expects a list of values.")
            }),
        _ => Err(JsonApiError::bad_parameter(
            parameter,
            "The filter expects a list of values.",
        )),
    }
}

/// Parse a query string value into a column's type: first as a JSON string, so `String` and
/// `Uuid` columns keep the text, then as a JSON literal, so `42` and `true` read as numbers and
/// booleans.
pub(crate) fn parse_value<T: DeserializeOwned>(
    text: &str,
    parameter: &str,
) -> Result<T, JsonApiError> {
    serde_json::from_value(Value::String(text.to_owned()))
        .or_else(|_| serde_json::from_str(text))
        .map_err(|_| invalid(parameter, text))
}
