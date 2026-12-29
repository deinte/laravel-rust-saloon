use std::any::Any;
use std::borrow::Cow;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use laravel::http::{HeaderMap, StatusCode};
use serde::Deserialize as _;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::mock::FakedBy;
use crate::{Connector, CreatesDtoFromResponse, Error, PendingRequest, Request, RequestError, Result};

/// A response, with its body already read.
///
/// A failed response isn't an error until you call [`throw`](Self::throw), use the
/// [`AlwaysThrowOnErrors`](crate::AlwaysThrowOnErrors) plugin, or try the request more than once.
#[derive(Clone)]
pub struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    pending_request: Arc<PendingRequest>,
    faked_by: Option<FakedBy>,
}

impl Response {
    pub(crate) fn new(
        status: StatusCode,
        headers: HeaderMap,
        body: Bytes,
        pending_request: Arc<PendingRequest>,
        faked_by: Option<FakedBy>,
    ) -> Self {
        Self {
            status,
            headers,
            body,
            pending_request,
            faked_by,
        }
    }

    /// The request as it was sent.
    #[must_use]
    pub fn pending_request(&self) -> &PendingRequest {
        &self.pending_request
    }

    pub(crate) fn shared_pending_request(&self) -> Arc<PendingRequest> {
        Arc::clone(&self.pending_request)
    }

    /// The connector that sent the request.
    #[must_use]
    pub fn connector(&self) -> &dyn Connector {
        self.pending_request.connector()
    }

    /// The request, if it's of type `R`.
    #[must_use]
    pub fn request<R: Request>(&self) -> Option<&R> {
        let request: &dyn Any = self.pending_request.request();

        request.downcast_ref()
    }

    /// The status, which compares with numbers, as in `response.status() == 404`.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The headers.
    #[must_use]
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// A header's value, if the response has the header and its value is text.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The body as text, replacing any invalid UTF-8.
    #[must_use]
    pub fn body(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    /// The raw body.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.body
    }

    /// Decode the JSON body.
    ///
    /// # Errors
    ///
    /// Fails when the body isn't JSON of this type.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_slice(&self.body)?)
    }

    /// Decode a part of the JSON body by its path, such as `data.0.name`, or return `None` when it's missing or null.
    ///
    /// # Errors
    ///
    /// Fails when the body isn't JSON, or when the part isn't of this type.
    pub fn json_key<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let body: Value = self.json()?;
        let value = key.split('.').try_fold(&body, |value, segment| match value {
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?),
            value => value.get(segment),
        });

        Ok(match value {
            Some(value) => Option::deserialize(value)?,
            None => None,
        })
    }

    /// Whether the `Content-Type` header says the body is JSON.
    #[must_use]
    pub fn is_json(&self) -> bool {
        self.has_content_type("json")
    }

    /// Whether the `Content-Type` header says the body is XML.
    #[must_use]
    pub fn is_xml(&self) -> bool {
        self.has_content_type("xml")
    }

    fn has_content_type(&self, name: &str) -> bool {
        self.header("content-type")
            .is_some_and(|content_type| content_type.to_ascii_lowercase().contains(name))
    }

    /// The body as a `data:` URL.
    #[must_use]
    pub fn data_url(&self) -> String {
        let content_type = self.header("content-type").unwrap_or_default();

        format!("data:{content_type};base64,{}", STANDARD.encode(&self.body))
    }

    /// Write the body to a file.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be written.
    pub async fn save_body_to_file(&self, path: impl AsRef<Path> + Send) -> Result<()> {
        tokio::fs::write(path, &self.body).await.map_err(Error::other)
    }

    /// The data object of a request of type `R`, whatever the status.
    ///
    /// # Errors
    ///
    /// Fails when the response came from another type of request, or when the request can't create the data object.
    pub fn dto<R: CreatesDtoFromResponse>(&self) -> Result<R::Dto> {
        let request: &R = self.request().ok_or_else(|| {
            Error::other(format!(
                "the response is for a `{}` request, not a `{}` request",
                self.pending_request.request().class_name(),
                std::any::type_name::<R>(),
            ))
        })?;

        request.create_dto_from_response(self)
    }

    /// The data object of a request of type `R`, or an error when the response failed.
    ///
    /// # Errors
    ///
    /// Fails as [`dto`](Self::dto) does, and when the response failed.
    pub fn dto_or_fail<R: CreatesDtoFromResponse>(&self) -> Result<R::Dto> {
        if self.failed() {
            return Err(self.create_exception());
        }

        self.dto::<R>()
    }

    /// Whether the status is `2xx`.
    #[must_use]
    pub fn successful(&self) -> bool {
        self.status.is_success()
    }

    /// Whether the status is `200`.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.status == StatusCode::OK
    }

    /// Whether the status is `3xx`.
    #[must_use]
    pub fn redirect(&self) -> bool {
        self.status.is_redirection()
    }

    /// Whether the status is `4xx`.
    #[must_use]
    pub fn client_error(&self) -> bool {
        self.status.is_client_error()
    }

    /// Whether the status is `5xx`.
    #[must_use]
    pub fn server_error(&self) -> bool {
        self.status.is_server_error()
    }

    /// Whether the request or connector says the response failed, or else whether the status is `4xx` or `5xx`.
    #[must_use]
    pub fn failed(&self) -> bool {
        let request = self.pending_request.request().has_request_failed(self);
        let connector = self.connector().has_request_failed(self);

        match (request, connector) {
            (None, None) => self.client_error() || self.server_error(),
            (request, connector) => request == Some(true) || connector == Some(true),
        }
    }

    /// Call `callback` when the response failed.
    pub fn on_error(&self, callback: impl FnOnce(&Self)) -> &Self {
        if self.failed() {
            callback(self);
        }
        self
    }

    /// The error for this response, if it should have one.
    #[must_use]
    pub fn to_exception(&self) -> Option<Error> {
        let throws = self.pending_request.request().should_throw_request_exception(self)
            || self.connector().should_throw_request_exception(self);

        throws.then(|| self.create_exception())
    }

    fn create_exception(&self) -> Error {
        let source = self
            .pending_request
            .request()
            .get_request_exception(self)
            .or_else(|| self.connector().get_request_exception(self));

        RequestError::new(self.clone(), source).into()
    }

    /// Return the response, or an [`Error::Request`] when it failed.
    ///
    /// # Errors
    ///
    /// Fails when the response failed, unless the request and connector both say it shouldn't.
    pub fn throw(self) -> Result<Self> {
        match self.to_exception() {
            Some(error) => Err(error),
            None => Ok(self),
        }
    }

    /// Whether the response came from the cache.
    #[must_use]
    pub fn is_cached(&self) -> bool {
        self.faked_by == Some(FakedBy::Cache)
    }

    /// Whether the response came from a [`MockClient`](crate::MockClient) or from middleware.
    #[must_use]
    pub fn is_mocked(&self) -> bool {
        self.faked_by == Some(FakedBy::Mock)
    }

    /// Whether the response came from anywhere but the network.
    #[must_use]
    pub fn is_faked(&self) -> bool {
        self.faked_by.is_some()
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("body_length", &self.body.len())
            .field("pending_request", &self.pending_request)
            .field("faked_by", &self.faked_by)
            .finish_non_exhaustive()
    }
}
