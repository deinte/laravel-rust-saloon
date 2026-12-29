use std::fmt;
use std::path::PathBuf;

use bytes::Bytes;
use laravel::http::client::{Attachment, PendingRequest as HttpRequest};
use serde::Serialize;
use serde_json::Value;

use crate::{Error, Query, Result};

/// A request body, which a connector or request returns from `default_body`.
///
/// | Saloon trait | Constructor |
/// | --- | --- |
/// | `HasJsonBody` | [`Body::json`] |
/// | `HasFormBody` | [`Body::form`] |
/// | `HasMultipartBody` | [`Body::multipart`] |
/// | `HasXmlBody` | [`Body::xml`] |
/// | `HasStringBody` | [`Body::string`] |
/// | `HasStreamBody` | [`Body::stream`] |
///
/// ```
/// use saloon::Body;
/// use serde_json::json;
///
/// let body = Body::json(json!({ "name": "Sam" }));
/// assert_eq!(body.as_json().unwrap()["name"], "Sam");
/// ```
#[derive(Clone)]
pub struct Body(Kind);

#[derive(Clone)]
enum Kind {
    Json(Value),
    Form(Query),
    Multipart(Vec<MultipartValue>),
    Raw {
        contents: Bytes,
        content_type: &'static str,
    },
    File {
        path: PathBuf,
        content_type: String,
    },
    Invalid(String),
}

impl Body {
    /// A JSON body. A value that can't be serialized fails the request with [`Error::Body`].
    pub fn json(value: impl Serialize) -> Self {
        Self(match serde_json::to_value(value) {
            Ok(value) => Kind::Json(value),
            Err(error) => Kind::Invalid(format!("the JSON body can't be serialized: {error}")),
        })
    }

    /// A URL-encoded form body.
    pub fn form(fields: impl Into<Query>) -> Self {
        Self(Kind::Form(fields.into()))
    }

    /// A multipart form body, for uploading files.
    pub fn multipart(values: impl IntoIterator<Item = MultipartValue>) -> Self {
        Self(Kind::Multipart(values.into_iter().collect()))
    }

    /// An XML body, sent as `application/xml`.
    pub fn xml(contents: impl Into<Bytes>) -> Self {
        Self(Kind::Raw {
            contents: contents.into(),
            content_type: "application/xml",
        })
    }

    /// A raw body, sent as `text/plain` unless the request has its own `Content-Type` header.
    pub fn string(contents: impl Into<Bytes>) -> Self {
        Self(Kind::Raw {
            contents: contents.into(),
            content_type: "text/plain; charset=utf-8",
        })
    }

    /// A file that is streamed from disk as it's sent. A relative path resolves against the application's base path.
    pub fn stream(path: impl Into<PathBuf>, content_type: impl Into<String>) -> Self {
        Self(Kind::File {
            path: path.into(),
            content_type: content_type.into(),
        })
    }

    /// The value of a JSON body.
    #[must_use]
    pub fn as_json(&self) -> Option<&Value> {
        match &self.0 {
            Kind::Json(value) => Some(value),
            _ => None,
        }
    }

    /// The value of a JSON body, for middleware that changes it.
    pub fn as_json_mut(&mut self) -> Option<&mut Value> {
        match &mut self.0 {
            Kind::Json(value) => Some(value),
            _ => None,
        }
    }

    /// The fields of a form body.
    #[must_use]
    pub fn as_form(&self) -> Option<&Query> {
        match &self.0 {
            Kind::Form(fields) => Some(fields),
            _ => None,
        }
    }

    /// The fields of a form body, for middleware that changes them.
    pub fn as_form_mut(&mut self) -> Option<&mut Query> {
        match &mut self.0 {
            Kind::Form(fields) => Some(fields),
            _ => None,
        }
    }

    /// The values of a multipart body.
    #[must_use]
    pub fn as_multipart(&self) -> Option<&[MultipartValue]> {
        match &self.0 {
            Kind::Multipart(values) => Some(values),
            _ => None,
        }
    }

    /// The bytes that will be sent, such as for signing the request. Multipart and streamed bodies have none, because
    /// they're read while they're sent.
    #[must_use]
    pub fn bytes(&self) -> Option<Bytes> {
        match &self.0 {
            Kind::Json(value) => Some(value.to_string().into()),
            Kind::Form(fields) => Some(encode(fields).into()),
            Kind::Raw { contents, .. } => Some(contents.clone()),
            Kind::Multipart(_) | Kind::File { .. } | Kind::Invalid(_) => None,
        }
    }

    /// Combine a connector's body with a request's: objects, lists, forms, and multipart values merge, and the
    /// request's body replaces any other.
    pub(crate) fn merge(self, request: Self) -> Result<Self> {
        Ok(Self(match (self.0, request.0) {
            (Kind::Json(Value::Object(mut base)), Kind::Json(Value::Object(fields))) => {
                base.extend(fields);
                Kind::Json(Value::Object(base))
            }
            (Kind::Json(Value::Array(mut base)), Kind::Json(Value::Array(items))) => {
                base.extend(items);
                Kind::Json(Value::Array(base))
            }
            (Kind::Form(mut base), Kind::Form(fields)) => {
                base.merge(fields);
                Kind::Form(base)
            }
            (Kind::Multipart(mut base), Kind::Multipart(values)) => {
                base.extend(values);
                Kind::Multipart(base)
            }
            (Kind::Invalid(message), _) | (_, Kind::Invalid(message)) => Kind::Invalid(message),
            (base, body) if std::mem::discriminant(&base) == std::mem::discriminant(&body) => body,
            _ => {
                return Err(Error::Body(
                    "the connector's and the request's body must be of the same type".to_owned(),
                ));
            }
        }))
    }

    /// The `Content-Type` header that describes the body. A multipart body's is only known when it's sent, because it
    /// names the boundary.
    pub(crate) fn content_type(&self) -> Option<&str> {
        match &self.0 {
            Kind::Json(_) => Some("application/json"),
            Kind::Form(_) => Some("application/x-www-form-urlencoded"),
            Kind::Raw { content_type, .. } => Some(content_type),
            Kind::File { content_type, .. } => Some(content_type),
            Kind::Multipart(_) | Kind::Invalid(_) => None,
        }
    }

    pub(crate) fn apply(&self, http: HttpRequest) -> Result<HttpRequest> {
        let content_type = self.content_type().unwrap_or_default();

        Ok(match &self.0 {
            Kind::Multipart(values) => multipart(http, values),
            Kind::File { path, .. } => http.body_file(path, content_type),
            Kind::Invalid(message) => return Err(Error::Body(message.clone())),
            Kind::Json(_) | Kind::Form(_) | Kind::Raw { .. } => {
                http.body(self.bytes().unwrap_or_default(), content_type)
            }
        })
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.0 {
            Kind::Json(_) => "Json",
            Kind::Form(_) => "Form",
            Kind::Multipart(_) => "Multipart",
            Kind::Raw { .. } => "Raw",
            Kind::File { .. } => "File",
            Kind::Invalid(_) => "Invalid",
        };

        write!(f, "Body::{kind}")
    }
}

/// A field or file of a [multipart body](Body::multipart).
///
/// ```
/// use saloon::{Attachment, Body, MultipartValue};
///
/// let body = Body::multipart([
///     MultipartValue::new("caption", "At Laracon"),
///     MultipartValue::file("photo", Attachment::from_data("...", "photo.png")),
/// ]);
/// ```
#[derive(Debug, Clone)]
pub struct MultipartValue {
    name: String,
    contents: MultipartContents,
}

#[derive(Debug, Clone)]
enum MultipartContents {
    Text(String),
    File(Attachment),
}

impl MultipartValue {
    /// A text field.
    #[expect(clippy::needless_pass_by_value, reason = "callers pass literals and owned values")]
    pub fn new(name: impl Into<String>, value: impl ToString) -> Self {
        Self {
            name: name.into(),
            contents: MultipartContents::Text(value.to_string()),
        }
    }

    /// A file.
    pub fn file(name: impl Into<String>, attachment: impl Into<Attachment>) -> Self {
        Self {
            name: name.into(),
            contents: MultipartContents::File(attachment.into()),
        }
    }

    /// The field's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

fn encode(fields: &Query) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter())
        .finish()
}

fn multipart(mut http: HttpRequest, values: &[MultipartValue]) -> HttpRequest {
    let mut fields = Vec::new();
    let mut has_files = false;
    for MultipartValue { name, contents } in values {
        match contents {
            MultipartContents::Text(value) => fields.push((name.as_str(), value.as_str())),
            MultipartContents::File(attachment) => {
                http = http.attach(name, attachment.clone());
                has_files = true;
            }
        }
    }
    if has_files {
        return http.form(fields);
    }

    // Laravel's client URL-encodes a form without files, so a form of only text fields is encoded here...
    let boundary = laravel::str::random(40);
    let parts: Vec<String> = fields
        .into_iter()
        .map(|(name, value)| {
            let name = name.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
        })
        .collect();

    http.body(
        format!("{}--{boundary}--\r\n", parts.concat()),
        format!("multipart/form-data; boundary={boundary}"),
    )
}
