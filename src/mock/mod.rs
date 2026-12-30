mod client;
mod fixture;
mod response;

pub use self::client::{ExpectedRequest, Mock, MockClient};
pub use self::fixture::{Fixture, RecordedResponse};
pub use self::response::{MockBody, MockResponse};

/// What answered a request instead of the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FakedBy {
    Cache,
    Mock,
}
