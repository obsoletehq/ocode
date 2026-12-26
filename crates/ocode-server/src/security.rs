//! Loopback hardening: Host and Origin allowlists, the one-time token, the session cookie and
//! the response headers.

use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ocode_core::{OcodeError, Result};

use crate::error::ApiError;
use crate::util::lock;

pub(crate) struct Security {
    port: u16,
    cookie_name: String,
    /// Consumed by the first successful exchange.
    token: Mutex<Option<blake3::Hash>>,
    secret: String,
    secret_hash: blake3::Hash,
}

impl Security {
    /// Returns the guard and the one-time token to put in the URL fragment.
    pub fn new(port: u16) -> Result<(Self, String)> {
        let token = random_hex(32)?;
        let secret = random_hex(32)?;
        let guard = Self {
            port,
            cookie_name: format!("ocode_session_{port}"),
            token: Mutex::new(Some(blake3::hash(token.as_bytes()))),
            secret_hash: blake3::hash(secret.as_bytes()),
            secret,
        };
        Ok((guard, token))
    }

    /// Trades the one-time token for the cookie value.
    pub fn exchange(&self, token: &str) -> Option<String> {
        let mut expected = lock(&self.token);
        // `blake3::Hash` equality is constant time.
        if expected.is_some_and(|hash| hash == blake3::hash(token.as_bytes())) {
            *expected = None;
            Some(format!(
                "{}={}; HttpOnly; SameSite=Strict; Path=/",
                self.cookie_name, self.secret
            ))
        } else {
            None
        }
    }

    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .any(|(name, value)| {
                name == self.cookie_name && blake3::hash(value.as_bytes()) == self.secret_hash
            })
    }

    fn allows_authority(&self, authority: &str) -> bool {
        ["127.0.0.1", "localhost"]
            .iter()
            .any(|host| authority.eq_ignore_ascii_case(&format!("{host}:{}", self.port)))
    }

    fn check(&self, request: &Request) -> std::result::Result<(), ApiError> {
        let headers = request.headers();
        let forbidden =
            |code, message: &str| ApiError::new(StatusCode::FORBIDDEN, code, message.to_owned());
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        if !host.is_some_and(|host| self.allows_authority(host)) {
            return Err(forbidden("forbidden_host", "unexpected Host header"));
        }
        let upgrade = headers.contains_key(header::UPGRADE);
        match headers.get(header::ORIGIN) {
            Some(origin) => {
                let allowed = origin
                    .to_str()
                    .ok()
                    .and_then(|origin| origin.strip_prefix("http://"))
                    .is_some_and(|authority| self.allows_authority(authority));
                if !allowed {
                    return Err(forbidden("forbidden_origin", "unexpected Origin header"));
                }
            }
            // Browsers always send Origin on WebSocket upgrades.
            None if upgrade => {
                return Err(forbidden("forbidden_origin", "Origin header is required"));
            }
            None => {}
        }
        let path = request.uri().path();
        let public = path == "/api/auth" && request.method() == Method::POST;
        if (path == "/api" || path.starts_with("/api/"))
            && !public
            && !self.is_authenticated(headers)
        {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "open the URL printed by `ocode ui` to sign in",
            ));
        }
        Ok(())
    }

    fn content_security_policy(&self) -> String {
        format!(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data: blob:; font-src 'self' data:; \
             connect-src 'self' ws://127.0.0.1:{port} ws://localhost:{port}; object-src 'none'; \
             base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
            port = self.port
        )
    }
}

pub(crate) async fn guard(
    State(security): State<Arc<Security>>,
    request: Request,
    next: Next,
) -> Response {
    let api = request.uri().path().starts_with("/api");
    let mut response = match security.check(&request) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    };
    let headers = response.headers_mut();
    if let Ok(policy) = HeaderValue::from_str(&security.content_security_policy()) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    let fixed: [(HeaderName, &str); 4] = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ];
    for (name, value) in fixed {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if api {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// `bytes` bytes from the operating system, hex encoded.
pub(crate) fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|error| OcodeError::Internal(format!("no system randomness: {error}")))?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_works_once_and_the_cookie_it_yields_authenticates() {
        let (security, token) = Security::new(4000).unwrap();
        assert!(security.exchange("wrong").is_none());
        let cookie = security.exchange(&token).unwrap();
        assert!(cookie.contains("HttpOnly; SameSite=Strict"), "{cookie}");
        assert!(security.exchange(&token).is_none());

        let mut headers = HeaderMap::new();
        assert!(!security.is_authenticated(&headers));
        let pair = cookie.split(';').next().unwrap();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("a=1; {pair}")).unwrap(),
        );
        assert!(security.is_authenticated(&headers));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("ocode_session_4000=00"),
        );
        assert!(!security.is_authenticated(&headers));
    }

    #[test]
    fn only_loopback_names_with_the_server_port_are_accepted() {
        let (security, _) = Security::new(4000).unwrap();
        assert!(security.allows_authority("127.0.0.1:4000"));
        assert!(security.allows_authority("localhost:4000"));
        assert!(!security.allows_authority("localhost:4001"));
        assert!(!security.allows_authority("127.0.0.1"));
        assert!(!security.allows_authority("evil.example:4000"));
    }
}
