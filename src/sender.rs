//! Sends pending requests with Laravel's HTTP client.

use std::sync::Arc;

use laravel::http::client;

use crate::mock::FakedBy;
use crate::{Error, FatalRequestError, PendingRequest, Response, Result};

pub(crate) async fn send(mut pending: PendingRequest) -> Result<Response> {
    if let Some((fake, faked_by)) = pending.fake_response.take() {
        let pending = Arc::new(pending);
        let response = fake.into_response(Arc::clone(&pending), faked_by)?;
        if let (FakedBy::Mock, Some(mock_client)) = (faked_by, &pending.mock_client) {
            mock_client.record(response.clone());
        }

        return Ok(response);
    }

    let http = to_http_request(&pending)?;
    let pending = Arc::new(pending);
    match http.await {
        Ok(response) => Ok(Response::new(
            response.status(),
            response.headers().clone(),
            response.bytes().clone(),
            pending,
            None,
        )),
        Err(client::Error::Connection(error)) => Err(FatalRequestError::new(error, pending).into()),
        Err(error) => Err(Error::Invalid(error)),
    }
}

fn to_http_request(pending: &PendingRequest) -> Result<client::PendingRequest> {
    let (method, uri) = (pending.method.clone(), pending.uri()?);
    let mut http = match pending.connector().sender() {
        Some(client) => client.request(method, uri),
        None => client::request(method, uri),
    };
    if let Some(body) = &pending.body {
        http = body.apply(http)?;
    }

    // The headers come after the body, so the request's own content type replaces the body's...
    Ok(pending.config.apply(http.headers(pending.headers.iter())))
}
