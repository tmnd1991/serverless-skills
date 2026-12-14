//! The public base URL of this server, built from request headers that a
//! client or a proxy controls. Everything that builds a URL takes a [`BaseUrl`],
//! so no unchecked header value reaches a response.

use std::{fmt, net::Ipv6Addr, sync::Arc};

use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::AllowedHosts;

/// `<scheme>://<host>` as the client sees this server. It needs no escaping in
/// a URL, a quoted header value or a double-quoted shell string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BaseUrl(String);

impl fmt::Display for BaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl BaseUrl {
    /// The error is the status rmcp uses for the same `Host`: `400` when a header
    /// is malformed, `403` when the host is not allowed.
    fn from_headers(headers: &HeaderMap, allowed: &AllowedHosts) -> Result<Self, StatusCode> {
        let scheme = match headers.get("x-forwarded-proto").map(|v| v.as_bytes()) {
            None | Some(b"http") => "http",
            Some(b"https") => "https",
            Some(_) => return Err(StatusCode::BAD_REQUEST),
        };
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        let authority = Authority::parse(host).ok_or(StatusCode::BAD_REQUEST)?;
        if !authority.is_allowed(allowed) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Self(format!("{scheme}://{host}")))
    }
}

/// A host without IPv6 brackets, and its port.
struct Authority<'a> {
    host: &'a str,
    port: Option<u16>,
}

impl<'a> Authority<'a> {
    /// Stricter than RFC 3986, which allows `$`, `(`, `)` and `;` in a host.
    fn parse(value: &'a str) -> Option<Self> {
        let (host, port) = if let Some(rest) = value.strip_prefix('[') {
            let (ip, port) = rest.split_once(']')?;
            ip.parse::<Ipv6Addr>().ok()?;
            (ip, port)
        } else {
            let (name, port) = value.split_at(value.find(':').unwrap_or(value.len()));
            let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
            if name.is_empty() || !name.bytes().all(plain) {
                return None;
            }
            (name, port)
        };
        let port = match port {
            "" => None,
            port => {
                let digits = port.strip_prefix(':')?;
                // `u16::from_str` also accepts a leading `+`.
                if !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                Some(digits.parse().ok()?)
            }
        };
        Some(Self { host, port })
    }

    /// The same rules as rmcp, which checks `/mcp` again.
    fn is_allowed(&self, allowed: &AllowedHosts) -> bool {
        match allowed {
            AllowedHosts::Any => true,
            AllowedHosts::Loopback => ["localhost", "127.0.0.1", "::1"]
                .iter()
                .any(|entry| self.matches(entry)),
            AllowedHosts::List(entries) => entries.iter().any(|entry| self.matches(entry)),
        }
    }

    /// An entry without a port matches every port.
    fn matches(&self, entry: &str) -> bool {
        // An IPv6 entry may lack its brackets.
        let entry = Authority::parse(entry).unwrap_or(Authority {
            host: entry,
            port: None,
        });
        entry.host.eq_ignore_ascii_case(self.host)
            && (entry.port.is_none() || entry.port == self.port)
    }
}

/// Middleware: store the request's [`BaseUrl`] in its extensions, or refuse the
/// request.
pub(crate) async fn require_base_url(
    State(allowed): State<Arc<AllowedHosts>>,
    mut req: Request,
    next: Next,
) -> Response {
    match BaseUrl::from_headers(req.headers(), &allowed) {
        Ok(base) => {
            req.extensions_mut().insert(base);
            next.run(req).await
        }
        Err(status) => {
            tracing::warn!(
                status = status.as_u16(),
                host = ?req.headers().get(header::HOST),
                proto = ?req.headers().get("x-forwarded-proto"),
                "request refused: bad Host or X-Forwarded-Proto"
            );
            status.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn base(
        host: Option<&[u8]>,
        proto: Option<&str>,
        allowed: &AllowedHosts,
    ) -> Result<String, StatusCode> {
        let mut headers = HeaderMap::new();
        if let Some(host) = host {
            headers.insert(header::HOST, HeaderValue::from_bytes(host).unwrap());
        }
        if let Some(proto) = proto {
            headers.insert("x-forwarded-proto", HeaderValue::from_str(proto).unwrap());
        }
        BaseUrl::from_headers(&headers, allowed).map(|base| base.to_string())
    }

    #[test]
    fn plain_hosts_are_accepted() {
        for host in ["example.test", "my_host:8080", "127.0.0.1:80", "[::1]:8080"] {
            assert_eq!(
                base(Some(host.as_bytes()), None, &AllowedHosts::Any),
                Ok(format!("http://{host}"))
            );
        }
    }

    #[test]
    fn other_hosts_are_malformed() {
        assert_eq!(
            base(None, None, &AllowedHosts::Any),
            Err(StatusCode::BAD_REQUEST)
        );
        for host in [
            "", "a b", "a\"b", "a`id`", "a$(id)", "a$HOME", "a;b", "a/b", "user@a", "a:",
            "a:99999", "a:+80", "a:1:2", "[::1", "[x]", "[::1]80", "é",
        ] {
            assert_eq!(
                base(Some(host.as_bytes()), None, &AllowedHosts::Any),
                Err(StatusCode::BAD_REQUEST),
                "{host:?}"
            );
        }
    }

    #[test]
    fn scheme_is_http_or_https() {
        let with = |proto| base(Some(b"a.test"), proto, &AllowedHosts::Any);
        assert_eq!(with(None), Ok("http://a.test".into()));
        assert_eq!(with(Some("http")), Ok("http://a.test".into()));
        assert_eq!(with(Some("https")), Ok("https://a.test".into()));
        for proto in ["", "ftp", "https,http", "x\"y"] {
            assert_eq!(with(Some(proto)), Err(StatusCode::BAD_REQUEST), "{proto:?}");
        }
    }

    #[test]
    fn allowlist_matches_host_and_optional_port() {
        let list = AllowedHosts::parse(Some("a.example, b.example:443, ::1"));
        let cases = [
            (&list, "a.example", true),
            (&list, "A.EXAMPLE", true),
            (&list, "a.example:8080", true),
            (&list, "b.example:443", true),
            (&list, "[::1]:8080", true),
            (&list, "b.example", false),
            (&list, "b.example:80", false),
            (&list, "c.example", false),
            (&list, "x.a.example", false),
            (&AllowedHosts::Loopback, "localhost:8080", true),
            (&AllowedHosts::Loopback, "127.0.0.1", true),
            (&AllowedHosts::Loopback, "[::1]:8080", true),
            (&AllowedHosts::Loopback, "example.test", false),
        ];
        for (allowed, host, ok) in cases {
            let expected = if ok {
                Ok(format!("http://{host}"))
            } else {
                Err(StatusCode::FORBIDDEN)
            };
            assert_eq!(base(Some(host.as_bytes()), None, allowed), expected);
        }
    }
}
