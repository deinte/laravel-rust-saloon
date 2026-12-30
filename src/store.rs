use std::fmt;
use std::marker::PhantomData;

/// How a store compares its keys.
pub trait StoreKey: private::Sealed {
    /// The form in which the store keeps and looks up a key.
    fn normalize(key: String) -> String;
}

/// Marks [`Headers`], whose names ignore case.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeaderName;

/// Marks [`Query`] and [`UrlParameters`], whose names are case-sensitive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParameterName;

impl StoreKey for HeaderName {
    fn normalize(key: String) -> String {
        key.to_ascii_lowercase()
    }
}

impl StoreKey for ParameterName {
    fn normalize(key: String) -> String {
        key
    }
}

mod private {
    pub trait Sealed {}
    impl Sealed for super::HeaderName {}
    impl Sealed for super::ParameterName {}
}

/// Request headers. Names ignore case.
pub type Headers = ArrayStore<HeaderName>;

/// Query parameters, or the fields of a form body.
pub type Query = ArrayStore<ParameterName>;

/// Values for the `{name}` placeholders of a URL.
pub type UrlParameters = ArrayStore<ParameterName>;

/// An ordered list of text values by name, which connectors, requests, and middleware add to.
///
/// ```
/// use saloon::{Headers, Query};
///
/// let mut query = Query::from([("sort", "name")]);
/// query.add("page", 2);
/// assert_eq!(query.get("page"), Some("2"));
///
/// let headers = Headers::from([("X-Tenant", "acme")]);
/// assert_eq!(headers.get("x-tenant"), Some("acme"));
/// ```
///
/// The `Debug` output lists names only, because values may hold secrets.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ArrayStore<K> {
    entries: Vec<(String, String)>,
    key: PhantomData<K>,
}

impl<K: StoreKey> ArrayStore<K> {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            key: PhantomData,
        }
    }

    /// Set a value, replacing every value with the same name.
    #[expect(clippy::needless_pass_by_value, reason = "callers pass literals and owned values")]
    pub fn add(&mut self, name: impl Into<String>, value: impl ToString) -> &mut Self {
        let name = K::normalize(name.into());
        self.entries.retain(|(existing, _)| *existing != name);
        self.entries.push((name, value.to_string()));
        self
    }

    /// The first value with this name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        let name = K::normalize(name.to_owned());

        self.iter()
            .find(|(existing, _)| *existing == name)
            .map(|(_, value)| value)
    }

    /// Remove every value with this name.
    pub fn remove(&mut self, name: &str) -> &mut Self {
        let name = K::normalize(name.to_owned());
        self.entries.retain(|(existing, _)| *existing != name);
        self
    }

    /// Add every value of another store, replacing the values with the same names.
    pub fn merge(&mut self, other: impl Into<Self>) -> &mut Self {
        let other = other.into();
        self.entries
            .retain(|(existing, _)| !other.entries.iter().any(|(name, _)| name == existing));
        self.entries.extend(other.entries);
        self
    }

    /// Whether the store holds no values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every name and value, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

impl Query {
    /// Add a value and keep the others with the same name, as in `ids[]=1&ids[]=2`.
    #[expect(clippy::needless_pass_by_value, reason = "callers pass literals and owned values")]
    pub fn append(&mut self, name: impl Into<String>, value: impl ToString) -> &mut Self {
        self.entries.push((name.into(), value.to_string()));
        self
    }
}

impl<K: StoreKey, N: Into<String>, V: ToString> FromIterator<(N, V)> for ArrayStore<K> {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(entries: I) -> Self {
        let mut store = Self::new();
        for (name, value) in entries {
            store.add(name, value);
        }
        store
    }
}

impl<K: StoreKey, N: Into<String>, V: ToString, const LENGTH: usize> From<[(N, V); LENGTH]> for ArrayStore<K> {
    fn from(entries: [(N, V); LENGTH]) -> Self {
        entries.into_iter().collect()
    }
}

impl<K> fmt::Debug for ArrayStore<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|(name, _)| name))
            .finish()
    }
}
