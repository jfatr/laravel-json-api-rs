//! Reading the `Accept` and `Content-Type` headers: one parser for every decision the crate
//! takes on them (the `406`/`415` of the routes and the error provider's rule).

use crate::document::MEDIA_TYPE;
use laravel::http::{HeaderMap, header};

/// One media range of an `Accept` header.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AcceptRange<'a> {
    /// The media type, such as `application/vnd.api+json`, without parameters.
    pub(crate) media_type: &'a str,
    /// Whether the range carries a media type parameter. The weight (`q`) and the accept
    /// extensions after it are not media type parameters (RFC 9110 §12.5.1).
    pub(crate) has_parameters: bool,
    /// The `q` weight, from 0 to 1; 1 when absent or unreadable (RFC 9110 §12.4.2).
    pub(crate) weight: f32,
}

impl AcceptRange<'_> {
    /// Whether the media type is a JSON one (`/json` or `+json`), compared without case as
    /// Laravel's `wantsJson` does: media types are case-insensitive (RFC 9110 §8.3.1).
    pub(crate) fn is_json(&self) -> bool {
        let media_type = self.media_type.to_ascii_lowercase();
        media_type.contains("/json") || media_type.contains("+json")
    }
}

/// Every media range of the request's `Accept` headers, in order.
pub(crate) fn accept_ranges(headers: &HeaderMap) -> Vec<AcceptRange<'_>> {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| split_outside_quotes(value, ','))
        .map(|range| {
            let mut parts = split_outside_quotes(range, ';').into_iter();
            let media_type = parts.next().unwrap_or_default();
            let mut has_parameters = false;
            let mut weight = 1.0;
            for parameter in parts {
                let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
                if name.trim().eq_ignore_ascii_case("q") {
                    weight = value
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|weight| (0.0..=1.0).contains(weight))
                        .unwrap_or(1.0);
                    break;
                }
                has_parameters = true;
            }
            AcceptRange {
                media_type,
                has_parameters,
                weight,
            }
        })
        .collect()
}

/// The range the client prefers: the highest weight above 0, the first of equal weights, as
/// Symfony's `AcceptHeader` orders them for the PHP fork's `getAcceptableContentTypes`.
pub(crate) fn preferred_range(headers: &HeaderMap) -> Option<AcceptRange<'_>> {
    accept_ranges(headers)
        .into_iter()
        .filter(|range| range.weight > 0.0)
        .fold(None, |best: Option<AcceptRange<'_>>, range| match &best {
            Some(best) if best.weight >= range.weight => Some(best.clone()),
            _ => Some(range),
        })
}

/// Whether a media type is the JSON:API one.
pub(crate) fn is_json_api(media_type: &str) -> bool {
    media_type.eq_ignore_ascii_case(MEDIA_TYPE)
}

/// The media type of a `Content-Type` value and whether it carries parameters.
pub(crate) fn content_type(value: &str) -> (&str, bool) {
    let mut parts = split_outside_quotes(value, ';').into_iter();
    let media_type = parts.next().unwrap_or_default();
    (media_type, parts.next().is_some())
}

/// Split a header value on `separator` where it is not inside a double-quoted string (RFC 9110
/// `quoted-string`, with backslash escapes), trimming each part and dropping empty ones.
pub(crate) fn split_outside_quotes(value: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (index, character) in value.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ if character == separator && !quoted => {
                parts.push(value[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(value[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::http::HeaderValue;

    fn accept(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn splits_outside_quoted_strings() {
        assert_eq!(
            split_outside_quotes(r#"a; ext="x, b, y", c"#, ','),
            [r#"a; ext="x, b, y""#, "c"]
        );
        assert_eq!(
            split_outside_quotes(r#"a; p="\", b", c"#, ','),
            [r#"a; p="\", b""#, "c"]
        );
        assert_eq!(split_outside_quotes(" , a ,", ','), ["a"]);
    }

    #[test]
    fn the_weight_and_accept_extensions_are_not_media_type_parameters() {
        let headers = accept("application/vnd.api+json;q=0.8;ext=x, text/html;level=1");
        let ranges = accept_ranges(&headers);
        assert_eq!(ranges[0].media_type, "application/vnd.api+json");
        assert!(!ranges[0].has_parameters);
        assert!((ranges[0].weight - 0.8).abs() < f32::EPSILON);
        assert!(ranges[1].has_parameters);
    }

    #[test]
    fn json_media_types_are_recognised_without_case() {
        for value in [
            "application/json",
            "Application/JSON",
            "application/VND.API+JSON",
            "text/x+json",
        ] {
            assert!(accept_ranges(&accept(value))[0].is_json(), "{value}");
        }
        assert!(!accept_ranges(&accept("text/html"))[0].is_json());
    }

    #[test]
    fn the_preferred_range_has_the_highest_weight_and_comes_first() {
        let headers =
            accept(r#"application/vnd.api+json;q=0.9, text/html; note="x, text/plain, y";q=0.2"#);
        assert_eq!(
            preferred_range(&headers).unwrap().media_type,
            "application/vnd.api+json"
        );
        let headers = accept("text/html, application/vnd.api+json");
        assert_eq!(preferred_range(&headers).unwrap().media_type, "text/html");
        let headers = accept("application/vnd.api+json;q=0, text/html;q=0.1");
        assert_eq!(preferred_range(&headers).unwrap().media_type, "text/html");
        assert!(preferred_range(&HeaderMap::new()).is_none());
    }
}
