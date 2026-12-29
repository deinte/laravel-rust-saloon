use laravel::stream::TryStreamExt as _;
use saloon::{
    CursorPagination, Error, MockClient, MockResponse, Pagination, Paginator, PendingRequest, Response, Result,
    SendRequest, SendsRequests as _,
};
use serde_json::json;

use crate::support::{Api, Get};

struct Numbers;

impl Pagination for Numbers {
    type Item = u32;

    fn is_last_page(&self, response: &Response) -> Result<bool> {
        Ok(response.json_key::<u32>("next")?.is_none())
    }

    fn get_page_items(&self, response: &Response) -> Result<Vec<u32>> {
        Ok(response.json_key("items")?.unwrap_or_default())
    }

    fn get_total_pages(&self, response: &Response) -> Result<u32> {
        Ok(response.json_key("pages")?.unwrap_or_default())
    }
}

impl CursorPagination for Numbers {
    fn get_next_cursor(&self, response: &Response) -> Result<String> {
        Ok(response.json_key::<u32>("next")?.unwrap_or_default().to_string())
    }
}

/// Finds the index of a page's first number, with a function that reads a query parameter.
type Start = fn(&dyn Fn(&str) -> Option<usize>) -> usize;

/// An API with the numbers 1 to 5, two on each page.
fn numbers(start: Start) -> MockClient {
    MockClient::new().with_connector::<Api>(move |pending: &PendingRequest| {
        let start = start(&|name| pending.query.get(name)?.parse().ok());
        let all = [1, 2, 3, 4, 5];
        let end = (start + 2).min(all.len());
        MockResponse::make(
            json!({ "items": all[start..end], "next": (end < all.len()).then_some(end), "pages": 3 }),
            200,
        )
    })
}

fn paged() -> MockClient {
    numbers(|query| (query("page").unwrap() - 1) * 2)
}

fn send(mock_client: &MockClient) -> SendRequest<Get> {
    Api.send(Get("/numbers")).with_mock_client(mock_client)
}

fn queries(mock_client: &MockClient) -> Vec<String> {
    mock_client
        .recorded_responses()
        .iter()
        .map(|response| {
            let uri = response.pending_request().uri().unwrap();
            uri.query().unwrap_or_default().to_owned()
        })
        .collect()
}

#[laravel::test]
async fn paged_pagination_counts_pages() -> Result<()> {
    let mock_client = paged();

    let items = Paginator::paged(send(&mock_client), Numbers)
        .per_page_limit(2)
        .collect()
        .await?;

    assert_eq!(items, [1, 2, 3, 4, 5]);
    assert_eq!(
        queries(&mock_client),
        ["page=1&per_page=2", "page=2&per_page=2", "page=3&per_page=2"]
    );
    Ok(())
}

#[laravel::test]
async fn offset_pagination_skips_earlier_items() -> Result<()> {
    let mock_client = numbers(|query| query("offset").unwrap());

    let items = Paginator::offset(send(&mock_client), Numbers)
        .per_page_limit(2)
        .collect()
        .await?;

    assert_eq!(items, [1, 2, 3, 4, 5]);
    assert_eq!(
        queries(&mock_client),
        ["limit=2&offset=0", "limit=2&offset=2", "limit=2&offset=4"]
    );

    let error = Paginator::offset(send(&mock_client), Numbers)
        .collect()
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Pagination(message) if message.contains("per_page_limit")));
    Ok(())
}

#[laravel::test]
async fn cursor_pagination_follows_the_previous_response() -> Result<()> {
    let mock_client = numbers(|query| query("cursor").unwrap_or_default());

    let items = Paginator::cursor(send(&mock_client), Numbers).collect().await?;

    assert_eq!(items, [1, 2, 3, 4, 5]);
    assert_eq!(queries(&mock_client), ["", "cursor=2", "cursor=4"]);
    Ok(())
}

#[laravel::test]
async fn custom_pagination_names_its_own_parameters() -> Result<()> {
    let mock_client = numbers(|query| (query("page[number]").unwrap() - 1) * 2);

    let paginator = Paginator::custom(send(&mock_client), Numbers, |_, page, query| {
        query.add("page[number]", page.number);
        Ok(())
    });

    assert_eq!(paginator.collect().await?, [1, 2, 3, 4, 5]);
    Ok(())
}

#[laravel::test]
async fn pages_are_requested_only_when_they_are_read() -> Result<()> {
    let mock_client = paged();
    let mut items = Paginator::paged(send(&mock_client), Numbers).items();

    assert_eq!(items.try_next().await?, Some(1));
    assert_eq!(items.try_next().await?, Some(2));
    mock_client.assert_sent_count(1);
    assert_eq!(items.try_next().await?, Some(3));
    mock_client.assert_sent_count(2);
    Ok(())
}

#[laravel::test]
async fn the_first_and_last_page_can_be_chosen() -> Result<()> {
    let mock_client = paged();
    let paginator = || Paginator::paged(send(&mock_client), Numbers);

    assert_eq!(paginator().start_page(2).collect().await?, [3, 4, 5]);
    assert_eq!(paginator().max_pages(2).collect().await?, [1, 2, 3, 4]);
    assert_eq!(paginator().start_page(2).max_pages(2).collect().await?, [3, 4]);
    assert_eq!(paginator().max_pages(0).pages().try_collect::<Vec<_>>().await?.len(), 0);
    Ok(())
}

#[laravel::test]
async fn a_failed_page_ends_the_pages_and_can_be_requested_again() -> Result<()> {
    let page = |next: Option<u32>| MockResponse::make(json!({ "items": [1], "next": next }), 200);
    let mock_client = MockClient::new()
        .with(page(Some(2)))
        .with(MockResponse::make("", 500))
        .with(page(None));
    let mut paginator = Paginator::paged(send(&mock_client), Numbers);

    assert!(paginator.next_page().await?.is_some());
    assert_eq!(paginator.next_page().await.unwrap_err().status().unwrap(), 500);
    assert!(paginator.next_page().await?.is_some());
    assert!(paginator.next_page().await?.is_none());
    assert_eq!(queries(&mock_client), ["page=1", "page=2", "page=2"]);
    Ok(())
}

#[laravel::test]
async fn five_pages_with_the_same_body_are_an_infinite_loop() -> Result<()> {
    let mock_client =
        MockClient::new().with_connector::<Api>(MockResponse::make(json!({ "items": [1], "next": 1 }), 200));
    let paginator = || Paginator::paged(send(&mock_client), Numbers);

    let error = paginator().collect().await.unwrap_err();
    assert!(matches!(error, Error::Pagination(message) if message.contains("infinite loop")));
    mock_client.assert_sent_count(5);

    let items = paginator().detect_infinite_loop(false).max_pages(8).collect().await?;
    assert_eq!(items.len(), 8);
    Ok(())
}

#[laravel::test]
async fn a_pool_requests_the_other_pages_at_the_same_time() -> Result<()> {
    let mock_client = paged();
    let paginator = || Paginator::paged(send(&mock_client), Numbers);

    let first_items = |responses: Vec<Response>| {
        responses
            .iter()
            .map(|response| response.json_key::<u32>("items.0"))
            .collect::<Result<Vec<_>>>()
    };
    assert_eq!(first_items(paginator().pool(2).await?)?, [Some(1), Some(3), Some(5)]);
    mock_client.assert_sent_count(3);
    assert_eq!(
        first_items(paginator().max_pages(2).pool(2).await?)?,
        [Some(1), Some(3)]
    );
    assert_eq!(
        first_items(paginator().start_page(2).pool(2).await?)?,
        [Some(3), Some(5)]
    );
    Ok(())
}
