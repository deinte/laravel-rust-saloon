//! The application, connector, and request that the tests share.

use laravel::Application;
use saloon::{Connector, Method, Request};

pub fn create() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}

/// A connector without any defaults.
#[derive(Clone)]
pub struct Api;

impl Connector for Api {
    fn resolve_base_url(&self) -> String {
        "https://api.test/v1".to_owned()
    }
}

/// A `GET` request without any defaults.
#[derive(Debug, PartialEq, Eq)]
pub struct Get(pub &'static str);

impl Request for Get {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        self.0.to_owned()
    }
}
