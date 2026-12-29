//! Requests over a real connection, for what a fake can't show.

use std::time::Duration;

use laravel::Application;
use saloon::{Body, Connector, Error, Method, MultipartValue, Request, Result, SendsRequests as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::support::{Get, create};

#[derive(Clone)]
struct Local(String);

impl Connector for Local {
    fn resolve_base_url(&self) -> String {
        self.0.clone()
    }
}

/// Answer one request, and return it as it arrived.
async fn serve(response: &'static str) -> (Local, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connector = Local(format!("http://{}", listener.local_addr().unwrap()));
    let received = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        loop {
            let text = String::from_utf8_lossy(&received);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok())
                    .unwrap_or(0);
                if body.len() >= length {
                    break;
                }
            }
            assert_ne!(
                stream.read_buf(&mut received).await.unwrap(),
                0,
                "the request is incomplete"
            );
        }
        stream.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(received).unwrap()
    });

    (connector, received)
}

struct Upload;

impl Request for Upload {
    fn method(&self) -> Method {
        Method::POST
    }

    fn resolve_endpoint(&self) -> String {
        "/upload".to_owned()
    }

    fn default_body(&self) -> Option<Body> {
        Some(Body::multipart([
            MultipartValue::new("caption", "At Laracon"),
            MultipartValue::new("a\"b\r\nc", 2),
        ]))
    }
}

#[laravel::test(app = create)]
async fn a_multipart_form_without_files_is_still_multipart(_app: Application) -> Result<()> {
    let (connector, received) = serve("HTTP/1.1 201 Created\r\nx-id: 7\r\ncontent-length: 2\r\n\r\nok").await;

    let response = connector.send(Upload).await?;
    assert_eq!((response.status().as_u16(), response.header("x-id")), (201, Some("7")));
    assert_eq!(response.body(), "ok");
    assert!(!response.is_faked());

    let received = received.await.unwrap();
    let (head, body) = received.split_once("\r\n\r\n").unwrap();
    let boundary = head
        .lines()
        .find_map(|line| line.strip_prefix("content-type: multipart/form-data; boundary="))
        .unwrap();
    assert_eq!(
        body,
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"caption\"\r\n\r\nAt Laracon\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"a%22b%0D%0Ac\"\r\n\r\n2\r\n--{boundary}--\r\n"
        )
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn unreachable_hosts_and_timeouts_are_fatal(_app: Application) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connector = Local(format!("http://{}", listener.local_addr().unwrap()));

    let timed_out = connector
        .send(Get("/slow"))
        .with_timeout(Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(&timed_out, Error::Fatal(_)) && timed_out.to_string().contains("timed out"));

    drop(listener);
    let refused = connector.send(Get("/")).await.unwrap_err();
    let Error::Fatal(refused) = refused else {
        panic!("expected a fatal error, not {refused:?}")
    };
    assert!(refused.pending_request().url.ends_with('/'));
}

#[laravel::test(app = create)]
async fn requests_that_cannot_be_built_are_not_tried_again(_app: Application) {
    let never = |_: &Error, _: &mut saloon::RequestProperties| panic!("an invalid request can't be retried");

    let header = Local("http://127.0.0.1".to_owned())
        .send(Get("/"))
        .with_header("not a header", "x")
        .tries(3)
        .handle_retry(never)
        .await;
    assert!(matches!(header, Err(Error::Invalid(_))));

    let url = Local("not a url".to_owned())
        .send(Get("/"))
        .tries(3)
        .handle_retry(never)
        .await;
    assert!(matches!(url, Err(Error::Url(_))));
}
