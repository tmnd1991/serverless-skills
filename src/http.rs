//! HTTP helpers shared by the route modules.

use axum::http::{HeaderMap, HeaderValue, header};

/// The public base URL of this server, as the client sees it.
pub(crate) fn base_url(headers: &HeaderMap) -> String {
    let value = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    let proto = value("x-forwarded-proto").unwrap_or("http");
    let host = value(header::HOST.as_str()).unwrap_or("localhost");
    format!("{proto}://{host}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_uses_forwarded_proto_and_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("example.test"));
        assert_eq!(base_url(&headers), "http://example.test");
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(base_url(&headers), "https://example.test");
    }
}
