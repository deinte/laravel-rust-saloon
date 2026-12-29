use std::sync::Arc;

use bytes::Bytes;
use laravel::http::{HeaderMap, StatusCode};
use serde_json::Value;

use super::{FakedBy, Fixture};
use crate::{FatalRequestError, PendingRequest, Response, Result};

/// A fake response for a [`MockClient`](crate::MockClient), or for
/// [`PendingRequest::set_fake_response`].
///
/// ```
/// use saloon::MockResponse;
/// use serde_json::json;
///
/// let created = MockResponse::make(json!({ "id": 1 }), 201).with_header("x-request-id", "abc");
/// let missing = MockResponse::make("Not here", 404);
/// ```
#[derive(Debug, Clone)]
#[must_use = "a mock response does nothing unless it's given to a mock client"]
pub struct MockResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    fatal: Option<String>,
}

impl MockResponse {
    /// A response with this body and status. A JSON value also sets the `Content-Type` header.
    ///
    /// # Panics
    ///
    /// Panics when `status` isn't a status code.
    #[track_caller]
    pub fn make(body: impl Into<MockBody>, status: u16) -> Self {
        let MockBody { contents, is_json } = body.into();
        let status = StatusCode::from_u16(status).expect("a mock response needs a valid status code");
        let response = Self::from_parts(status, HeaderMap::new(), contents);

        if is_json {
            response.with_header("content-type", "application/json")
        } else {
            response
        }
    }

    pub(super) fn from_parts(status: StatusCode, headers: HeaderMap, body: Bytes) -> Self {
        Self {
            status,
            headers,
            body,
            fatal: None,
        }
    }

    /// Add a header, replacing any with the same name.
    ///
    /// # Panics
    ///
    /// Panics when the name or value isn't a valid header.
    #[track_caller]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        let name = name
            .parse::<laravel::http::client::reqwest::header::HeaderName>()
            .expect("a mock response needs valid header names");
        let value = value.parse().expect("a mock response needs valid header values");
        self.headers.insert(name, value);
        self
    }

    /// No response at all: the request fails with an [`Error::Fatal`](crate::Error::Fatal) that has this message.
    pub fn fatal(message: impl Into<String>) -> Self {
        Self {
            fatal: Some(message.into()),
            ..Self::from_parts(StatusCode::OK, HeaderMap::new(), Bytes::new())
        }
    }

    /// A response that is recorded in a file. See [`Fixture`].
    pub fn fixture(name: impl Into<String>) -> Fixture {
        Fixture::new(name)
    }

    pub(crate) fn into_response(self, pending: Arc<PendingRequest>, faked_by: FakedBy) -> Result<Response> {
        if let Some(message) = self.fatal {
            return Err(FatalRequestError::new(message, pending).into());
        }

        Ok(Response::new(
            self.status,
            self.headers,
            self.body,
            pending,
            Some(faked_by),
        ))
    }
}

/// The body of a [`MockResponse`]: text, bytes, or a JSON value.
#[derive(Debug, Clone)]
pub struct MockBody {
    contents: Bytes,
    is_json: bool,
}

impl From<Value> for MockBody {
    fn from(value: Value) -> Self {
        Self {
            contents: value.to_string().into(),
            is_json: true,
        }
    }
}

impl From<&'static str> for MockBody {
    fn from(contents: &'static str) -> Self {
        Bytes::from(contents).into()
    }
}

impl From<String> for MockBody {
    fn from(contents: String) -> Self {
        Bytes::from(contents).into()
    }
}

impl From<Vec<u8>> for MockBody {
    fn from(contents: Vec<u8>) -> Self {
        Bytes::from(contents).into()
    }
}

impl From<Bytes> for MockBody {
    fn from(contents: Bytes) -> Self {
        Self {
            contents,
            is_json: false,
        }
    }
}
