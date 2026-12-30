use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use laravel::http::client::reqwest::header::{HeaderName, HeaderValue};
use laravel::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::MockResponse;
use crate::{Error, Response, Result};

type Through = Arc<dyn Fn(Value) -> Value + Send + Sync>;
type BeforeSave = Arc<dyn Fn(&mut RecordedResponse) + Send + Sync>;

/// A response that is recorded in a file: the first request is sent for real and its response saved, and later
/// requests get the saved response.
///
/// Fixtures are JSON files in `tests/Fixtures/Saloon`, in the same format as Saloon PHP's. Redact secrets before
/// they're saved, because you commit the files:
///
/// ```
/// use saloon::{Fixture, MockClient};
///
/// let mock_client = MockClient::new().with(
///     Fixture::new("github/user")
///         .sensitive_header("set-cookie", "REDACTED")
///         .sensitive_json_parameter("email", "taylor@example.com"),
/// );
/// ```
#[derive(Clone)]
#[must_use = "a fixture does nothing unless it's given to a mock client"]
pub struct Fixture {
    name: String,
    directory: Option<PathBuf>,
    sensitive_headers: Vec<(String, String)>,
    sensitive_json_parameters: Vec<(String, Value)>,
    before_save: Option<BeforeSave>,
    merge: Vec<(String, Value)>,
    through: Option<Through>,
}

impl Fixture {
    /// The fixture in the file with this name, without its `.json` extension. The name may have directories.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            directory: None,
            sensitive_headers: Vec::new(),
            sensitive_json_parameters: Vec::new(),
            before_save: None,
            merge: Vec::new(),
            through: None,
        }
    }

    /// Keep the file in this directory instead of the mock client's
    /// [`fixture_path`](crate::MockClient::fixture_path).
    pub fn directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// Save this value for a response header instead of its real one.
    pub fn sensitive_header(mut self, name: impl Into<String>, replacement: impl Into<String>) -> Self {
        self.sensitive_headers.push((name.into(), replacement.into()));
        self
    }

    /// Save this value for a key of the JSON body, at any depth, instead of its real one.
    pub fn sensitive_json_parameter(mut self, name: impl Into<String>, replacement: impl Into<Value>) -> Self {
        self.sensitive_json_parameters.push((name.into(), replacement.into()));
        self
    }

    /// Change the response before it's saved, such as to redact a secret in a text body.
    pub fn before_save(mut self, callback: impl Fn(&mut RecordedResponse) + Send + Sync + 'static) -> Self {
        self.before_save = Some(Arc::new(callback));
        self
    }

    /// Set a value of the saved JSON body by its path, such as `data.0.name`, without changing the file.
    pub fn merge(mut self, path: impl Into<String>, value: impl Into<Value>) -> Self {
        self.merge.push((path.into(), value.into()));
        self
    }

    /// Change the saved JSON body with a callback, without changing the file. It runs after [`merge`](Self::merge).
    pub fn through(mut self, callback: impl Fn(Value) -> Value + Send + Sync + 'static) -> Self {
        self.through = Some(Arc::new(callback));
        self
    }

    pub(super) fn in_directory(mut self, directory: &Path) -> Self {
        self.directory.get_or_insert_with(|| directory.to_owned());
        self
    }

    fn path(&self) -> PathBuf {
        self.directory
            .as_deref()
            .unwrap_or(Path::new(""))
            .join(format!("{}.json", self.name))
    }

    pub(super) fn error(&self, reason: impl fmt::Display) -> Error {
        Error::Fixture {
            name: self.name.clone(),
            reason: reason.to_string(),
        }
    }

    /// The saved response, or `None` when the file doesn't exist.
    pub(super) async fn mock_response(&self) -> Result<Option<MockResponse>> {
        let contents = match tokio::fs::read(self.path()).await {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(self.error(error)),
        };
        let mut recorded: RecordedResponse = serde_json::from_slice(&contents).map_err(|error| self.error(error))?;

        if !self.merge.is_empty() || self.through.is_some() {
            let mut body = serde_json::from_slice(&recorded.data).map_err(|error| self.error(error))?;
            for (path, value) in &self.merge {
                set(&mut body, path, value.clone());
            }
            if let Some(through) = &self.through {
                body = through(body);
            }
            recorded.data = body.to_string().into();
        }

        recorded.to_mock_response().map(Some)
    }

    pub(super) async fn store(&self, response: &Response) -> Result<()> {
        let mut recorded = RecordedResponse::from_response(response);
        for (name, replacement) in &self.sensitive_headers {
            for (header, value) in &mut recorded.headers {
                if header.eq_ignore_ascii_case(name) {
                    value.clone_from(replacement);
                }
            }
        }
        if !self.sensitive_json_parameters.is_empty()
            && let Ok(mut body) = serde_json::from_slice(&recorded.data)
        {
            redact(&mut body, &self.sensitive_json_parameters);
            recorded.data = body.to_string().into();
        }
        if let Some(before_save) = &self.before_save {
            before_save(&mut recorded);
        }

        let path = self.path();
        let contents = serde_json::to_string_pretty(&recorded)?;
        if let Some(directory) = path.parent() {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|error| self.error(error))?;
        }

        tokio::fs::write(path, contents)
            .await
            .map_err(|error| self.error(error))
    }
}

impl fmt::Debug for Fixture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fixture")
            .field("name", &self.name)
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

/// Replace the value of each sensitive key, at any depth.
fn redact(value: &mut Value, sensitive: &[(String, Value)]) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                match sensitive.iter().find(|(name, _)| name == key) {
                    Some((_, replacement)) => *value = replacement.clone(),
                    None => redact(value, sensitive),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| redact(item, sensitive)),
        _ => {}
    }
}

/// Set a value by its path, creating the objects on the way.
fn set(target: &mut Value, path: &str, value: Value) {
    let (segment, rest) = match path.split_once('.') {
        Some((segment, rest)) => (segment, Some(rest)),
        None => (path, None),
    };
    let child = match (target, segment.parse::<usize>()) {
        (Value::Array(items), Ok(index)) => {
            if index >= items.len() {
                items.resize(index + 1, Value::Null);
            }
            &mut items[index]
        }
        (target, _) => {
            if !target.is_object() {
                *target = Value::Object(Map::new());
            }
            &mut target[segment]
        }
    };

    match rest {
        Some(rest) => set(child, rest, value),
        None => *child = value,
    }
}

/// A response as a [`Fixture`] file or the response cache holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "RecordedFile", into = "RecordedFile")]
#[non_exhaustive]
pub struct RecordedResponse {
    /// The status code.
    pub status_code: u16,
    /// The headers. A header with several values appears once for each.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub data: Bytes,
}

impl RecordedResponse {
    pub(crate) fn from_response(response: &Response) -> Self {
        Self {
            status_code: response.status().as_u16(),
            headers: response
                .headers()
                .iter()
                .map(|(name, value)| {
                    let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                    (name.as_str().to_owned(), value)
                })
                .collect(),
            data: response.bytes().clone(),
        }
    }

    pub(crate) fn to_mock_response(&self) -> Result<MockResponse> {
        let status = StatusCode::from_u16(self.status_code).map_err(Error::other)?;
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            let name = HeaderName::try_from(name).map_err(Error::other)?;
            let value = HeaderValue::try_from(value).map_err(Error::other)?;
            headers.append(name, value);
        }

        Ok(MockResponse::from_parts(status, headers, self.data.clone()))
    }
}

/// The JSON of a [`RecordedResponse`], as Saloon PHP writes it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordedFile {
    status_code: u16,
    /// Each header's value, or a list for several. PHP writes an empty list when there are no headers.
    headers: Value,
    data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding: Option<String>,
}

impl From<RecordedResponse> for RecordedFile {
    fn from(recorded: RecordedResponse) -> Self {
        let mut headers = Map::new();
        for (name, value) in recorded.headers {
            match headers.get_mut(&name) {
                Some(Value::Array(values)) => values.push(value.into()),
                Some(first) => *first = Value::Array(vec![first.take(), value.into()]),
                None => {
                    headers.insert(name, value.into());
                }
            }
        }
        let (data, encoding) = match str::from_utf8(&recorded.data) {
            Ok(text) => (text.to_owned(), None),
            Err(_) => (STANDARD.encode(&recorded.data), Some("base64".to_owned())),
        };

        Self {
            status_code: recorded.status_code,
            headers: headers.into(),
            data: data.into(),
            encoding,
        }
    }
}

impl TryFrom<RecordedFile> for RecordedResponse {
    type Error = String;

    fn try_from(file: RecordedFile) -> Result<Self, String> {
        let mut headers = Vec::new();
        if let Value::Object(fields) = file.headers {
            for (name, value) in fields {
                let values = match value {
                    Value::Array(values) => values,
                    value => vec![value],
                };
                headers.extend(values.into_iter().map(|value| (name.clone(), text(value))));
            }
        }
        let data = text(file.data);
        let data = match file.encoding.as_deref() {
            None => data.into(),
            Some("base64") => STANDARD
                .decode(data)
                .map_err(|error| format!("its data isn't valid base64: {error}"))?
                .into(),
            Some(encoding) => return Err(format!("its encoding `{encoding}` isn't supported")),
        };

        Ok(Self {
            status_code: file.status_code,
            headers,
            data,
        })
    }
}

fn text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        Value::Null => String::new(),
        value => value.to_string(),
    }
}
