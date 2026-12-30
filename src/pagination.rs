use std::fmt;
use std::sync::Arc;

use laravel::stream::{self, BoxStream, StreamExt, TryStreamExt};

use crate::{Error, Query, Request, Response, Result, SendRequest};

/// After this many pages in a row with the same body, the paginator stops.
const INFINITE_LOOP_PAGES: u32 = 5;

/// How an API answers a paginated request: which items a page holds, and whether another page follows.
///
/// ```
/// use saloon::{Pagination, Response, Result};
///
/// struct SpotifyPagination;
///
/// impl Pagination for SpotifyPagination {
///     type Item = serde_json::Value;
///
///     fn is_last_page(&self, response: &Response) -> Result<bool> {
///         Ok(response.json_key::<String>("next_page_url")?.is_none())
///     }
///
///     fn get_page_items(&self, response: &Response) -> Result<Vec<Self::Item>> {
///         Ok(response.json_key("items")?.unwrap_or_default())
///     }
/// }
/// ```
pub trait Pagination: Send + Sync + 'static {
    /// An item of a page.
    type Item: Send + 'static;

    /// Whether no page follows this one.
    ///
    /// # Errors
    ///
    /// An error stops the paginator, and the caller receives it.
    fn is_last_page(&self, response: &Response) -> Result<bool>;

    /// The items of a page.
    ///
    /// # Errors
    ///
    /// An error stops the paginator, and the caller receives it.
    fn get_page_items(&self, response: &Response) -> Result<Vec<Self::Item>>;

    /// The number of the last page, which [`Paginator::pool`] needs.
    ///
    /// # Errors
    ///
    /// Fails unless you implement it.
    fn get_total_pages(&self, response: &Response) -> Result<u32> {
        let _ = response;
        Err(Error::Pagination(
            "implement `get_total_pages` to use a pool with this paginator".to_owned(),
        ))
    }
}

/// How an API with [cursor pagination](Paginator::cursor) says where the next page starts.
pub trait CursorPagination: Pagination {
    /// The cursor of the page after this one.
    ///
    /// # Errors
    ///
    /// An error stops the paginator, and the caller receives it.
    fn get_next_cursor(&self, response: &Response) -> Result<String>;
}

/// The page that a paginator is about to request.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Page<'a> {
    /// The page's number, counted from 1.
    pub number: u32,
    /// How many items to ask for, from [`Paginator::per_page_limit`].
    pub per_page_limit: Option<u32>,
    /// The response of the page before it, or `None` for the first request.
    pub previous_response: Option<&'a Response>,
}

type ApplyPagination<P> = Arc<dyn Fn(&P, Page<'_>, &mut Query) -> Result<()> + Send + Sync>;

/// Requests the pages of a paginated endpoint one after another, or several at a time with [`pool`](Self::pool).
///
/// Give your connector or SDK a method that returns one:
///
/// ```no_run
/// # use saloon::{Connector, Method, Pagination, Request, Response, Result, SendsRequests as _};
/// # #[derive(Clone)] struct Spotify;
/// # impl Connector for Spotify { fn resolve_base_url(&self) -> String { String::new() } }
/// # struct SpotifyPagination;
/// # impl Pagination for SpotifyPagination {
/// #     type Item = serde_json::Value;
/// #     fn is_last_page(&self, _: &Response) -> Result<bool> { Ok(true) }
/// #     fn get_page_items(&self, _: &Response) -> Result<Vec<Self::Item>> { Ok(vec![]) }
/// # }
/// # struct GetTracks;
/// # impl Request for GetTracks {
/// #     fn method(&self) -> Method { Method::GET }
/// #     fn resolve_endpoint(&self) -> String { String::new() }
/// # }
/// use laravel::stream::TryStreamExt as _;
/// use saloon::Paginator;
///
/// impl Spotify {
///     fn paginate(&self, request: impl Request) -> Paginator<SpotifyPagination> {
///         Paginator::paged(self.send(request), SpotifyPagination)
///     }
/// }
///
/// # async fn example() -> Result<()> {
/// let mut tracks = Spotify.paginate(GetTracks).per_page_limit(50).items();
/// while let Some(track) = tracks.try_next().await? {
///     println!("{track}");
/// }
/// # Ok(()) }
/// ```
///
/// A failed page is an error, which ends the pages.
#[must_use = "a paginator sends nothing until its pages or items are read"]
pub struct Paginator<P> {
    send: SendRequest<Arc<dyn Request>>,
    pagination: Arc<P>,
    apply_pagination: ApplyPagination<P>,
    per_page_limit: Option<u32>,
    max_pages: Option<u32>,
    detect_infinite_loop: bool,
    page: u32,
    previous_response: Option<Response>,
    repeated_pages: u32,
}

impl<P: Pagination> Paginator<P> {
    /// Ask for each page by its number, in the `page` and `per_page` parameters.
    pub fn paged<R>(send: SendRequest<R>, pagination: P) -> Self {
        Self::custom(send, pagination, |_, page, query| {
            query.add("page", page.number);
            if let Some(limit) = page.per_page_limit {
                query.add("per_page", limit);
            }
            Ok(())
        })
    }

    /// Ask for each page by the number of items before it, in the `limit` and `offset` parameters. It needs a
    /// [`per_page_limit`](Self::per_page_limit).
    pub fn offset<R>(send: SendRequest<R>, pagination: P) -> Self {
        Self::custom(send, pagination, |_, page, query| {
            let limit = page
                .per_page_limit
                .ok_or_else(|| Error::Pagination("offset pagination needs a `per_page_limit`".to_owned()))?;
            query.add("limit", limit);
            query.add("offset", u64::from(page.number - 1) * u64::from(limit));
            Ok(())
        })
    }

    /// Ask for each page after the first by the cursor in the page before it, in the `cursor` and `per_page`
    /// parameters.
    pub fn cursor<R>(send: SendRequest<R>, pagination: P) -> Self
    where
        P: CursorPagination,
    {
        Self::custom(send, pagination, |pagination: &P, page, query| {
            if let Some(response) = page.previous_response {
                query.add("cursor", pagination.get_next_cursor(response)?);
            }
            if let Some(limit) = page.per_page_limit {
                query.add("per_page", limit);
            }
            Ok(())
        })
    }

    /// Ask for each page with your own query parameters.
    ///
    /// ```no_run
    /// # use saloon::{Pagination, Paginator, SendRequest};
    /// # fn example<P: Pagination>(send: SendRequest<()>, pagination: P) -> Paginator<P> {
    /// Paginator::custom(send, pagination, |_, page, query| {
    ///     query.add("page[number]", page.number);
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn custom<R>(
        send: SendRequest<R>,
        pagination: P,
        apply_pagination: impl Fn(&P, Page<'_>, &mut Query) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            send: send.erase(),
            pagination: Arc::new(pagination),
            apply_pagination: Arc::new(apply_pagination),
            per_page_limit: None,
            max_pages: None,
            detect_infinite_loop: true,
            page: 1,
            previous_response: None,
            repeated_pages: 0,
        }
    }

    /// Ask for this many items on each page.
    pub fn per_page_limit(mut self, limit: u32) -> Self {
        self.per_page_limit = Some(limit);
        self
    }

    /// Stop after the page with this number.
    pub fn max_pages(mut self, max_pages: u32) -> Self {
        self.max_pages = Some(max_pages);
        self
    }

    /// Start with the page with this number instead of the first.
    ///
    /// # Panics
    ///
    /// Panics when `page` is zero, because pages are counted from 1.
    #[track_caller]
    pub fn start_page(mut self, page: u32) -> Self {
        assert!(page > 0, "pages are counted from 1");
        self.page = page;
        self
    }

    /// Whether to fail when five pages in a row have the same body, which usually means that the API ignores the
    /// page parameters. It's on by default.
    pub fn detect_infinite_loop(mut self, enabled: bool) -> Self {
        self.detect_infinite_loop = enabled;
        self
    }

    fn send_page(&self, number: u32) -> Result<SendRequest<Arc<dyn Request>>> {
        let page = Page {
            number,
            per_page_limit: self.per_page_limit,
            previous_response: self.previous_response.as_ref(),
        };
        let mut send = self.send.clone();
        (self.apply_pagination)(&self.pagination, page, &mut send.properties_mut().query)?;

        Ok(send)
    }

    /// Request the next page, or return `None` after the last one. After an error, it requests the same page again.
    ///
    /// # Errors
    ///
    /// Fails when the request or its response does, or when the pages [repeat](Self::detect_infinite_loop).
    pub async fn next_page(&mut self) -> Result<Option<Response>> {
        if self.max_pages.is_some_and(|max_pages| self.page > max_pages) {
            return Ok(None);
        }
        if let Some(previous) = &self.previous_response
            && self.pagination.is_last_page(previous)?
        {
            return Ok(None);
        }

        let response = self.send_page(self.page)?.execute_and_throw().await?;
        self.guard_against_infinite_loop(&response)?;
        self.previous_response = Some(response.clone());
        self.page += 1;

        Ok(Some(response))
    }

    fn guard_against_infinite_loop(&mut self, response: &Response) -> Result<()> {
        let repeats = self
            .previous_response
            .as_ref()
            .is_some_and(|previous| previous.bytes() == response.bytes());
        self.repeated_pages = if repeats { self.repeated_pages + 1 } else { 1 };

        if self.detect_infinite_loop && self.repeated_pages >= INFINITE_LOOP_PAGES {
            return Err(Error::Pagination(format!(
                "potential infinite loop: the last {INFINITE_LOOP_PAGES} pages had exactly the same body. Turn this \
                 check off with `detect_infinite_loop(false)`"
            )));
        }

        Ok(())
    }

    /// The response of each page, requested as the stream is read.
    pub fn pages(mut self) -> BoxStream<'static, Result<Response>> {
        Box::pin(stream::try_stream! {
            while let Some(response) = self.next_page().await? {
                yield response;
            }
        })
    }

    /// The items of every page. The stream requests a page once it has given every item of the page before it.
    pub fn items(self) -> BoxStream<'static, Result<P::Item>> {
        let pagination = Arc::clone(&self.pagination);
        let mut pages = self.pages();

        Box::pin(stream::try_stream! {
            while let Some(response) = pages.try_next().await? {
                for item in pagination.get_page_items(&response)? {
                    yield item;
                }
            }
        })
    }

    /// Request every page, and collect their items.
    ///
    /// # Errors
    ///
    /// Fails when a page does.
    pub async fn collect(self) -> Result<Vec<P::Item>> {
        self.items().try_collect().await
    }

    /// Request the first page, and then the others with at most `concurrency` requests at the same time. Returns the
    /// responses in the pages' order.
    ///
    /// It needs [`get_total_pages`](Pagination::get_total_pages), and doesn't work with cursors, because each cursor
    /// is only known once the page before it arrives.
    ///
    /// # Errors
    ///
    /// Fails when a page does, or when the number of pages isn't known.
    ///
    /// # Panics
    ///
    /// Panics when `concurrency` is zero.
    pub async fn pool(mut self, concurrency: usize) -> Result<Vec<Response>> {
        assert!(concurrency > 0, "a pool must send at least one request at a time");

        let Some(first) = self.next_page().await? else {
            return Ok(Vec::new());
        };
        let total_pages = self.pagination.get_total_pages(&first)?;
        let last_page = self
            .max_pages
            .map_or(total_pages, |max_pages| max_pages.min(total_pages));
        let sends = (self.page..=last_page)
            .map(|page| self.send_page(page))
            .collect::<Result<Vec<_>>>()?;

        let mut responses = vec![first];
        let mut rest = stream::iter(sends)
            .map(SendRequest::execute_and_throw)
            .buffered(concurrency);
        while let Some(response) = rest.try_next().await? {
            responses.push(response);
        }

        Ok(responses)
    }
}

impl<P> fmt::Debug for Paginator<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Paginator")
            .field("send", &self.send)
            .field("page", &self.page)
            .field("per_page_limit", &self.per_page_limit)
            .field("max_pages", &self.max_pages)
            .finish_non_exhaustive()
    }
}
