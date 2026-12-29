use std::time::Duration;

use crate::{Config, Error, PendingRequest, PipeOrder, Result};

/// Behavior that connectors and requests share, which they return from `plugins`.
///
/// Saloon PHP finds plugins by a class's traits. Here a plugin is a value, so it may hold its own settings.
///
/// ```
/// use saloon::{PendingRequest, Plugin, Result};
///
/// struct WithTenant(&'static str);
///
/// impl Plugin for WithTenant {
///     fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
///         pending.headers.add("x-tenant", self.0);
///         Ok(())
///     }
/// }
/// ```
pub trait Plugin {
    /// Change the request before the connector's and request's own headers, query, and other defaults are added, so
    /// those defaults win.
    ///
    /// # Errors
    ///
    /// An error stops the request, and the caller receives it.
    fn boot(&self, pending: &mut PendingRequest) -> Result<()>;
}

/// Ask for JSON, with an `Accept: application/json` header.
#[derive(Debug, Clone, Copy)]
pub struct AcceptsJson;

impl Plugin for AcceptsJson {
    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        pending.headers.add("accept", "application/json");
        Ok(())
    }
}

/// Return an error for every response that [failed](crate::Response::failed), without calling
/// [`throw`](crate::Response::throw).
#[derive(Debug, Clone, Copy)]
pub struct AlwaysThrowOnErrors;

impl Plugin for AlwaysThrowOnErrors {
    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        // It has no name, because Saloon lets both the connector and the request use the plugin...
        pending
            .middleware
            .on_response(crate::Response::throw)
            .order(PipeOrder::Last);
        Ok(())
    }
}

/// Wait at most this long for each response.
#[derive(Debug, Clone, Copy)]
pub struct HasTimeout(pub Duration);

impl Plugin for HasTimeout {
    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        pending.config.merge(Config::new().timeout(self.0));
        Ok(())
    }
}

/// Fail with [`Error::MissingAuthenticator`] when neither the request nor its connector has an authenticator.
#[derive(Debug, Clone, Copy)]
pub struct RequiresAuth;

impl Plugin for RequiresAuth {
    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        match pending.authenticator() {
            Some(_) => Ok(()),
            None => Err(Error::MissingAuthenticator(pending.request().class_name())),
        }
    }
}
