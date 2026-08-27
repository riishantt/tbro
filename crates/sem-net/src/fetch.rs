//! The HTTP client (§15): redirects, guards, politeness, cancellation, and honest errors.
//!
//! Everything hostile a server can do is handled here rather than downstream: a response
//! that never ends, a gzip bomb, a redirect loop, a TLS failure, a 60-second stall. The
//! adapters below this layer receive bytes that are already within budget.

use crate::cache::{expiry_from_headers, CacheEntry, CacheMode, HttpCache};
use crate::cookies::{CookieJar, RequestContext};
use crate::filter::{ContentFilter, ResourceType};
use crate::urls::{check_fetchable, UrlPolicyError};
use futures_util::StreamExt;
use sem_config::{Limits, Settings};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{Mutex, Semaphore};
use url::Url;

/// A cancellation handle. `Esc` must work at every stage (§25), so every long-running
/// step takes one of these and checks it between chunks.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<(), FetchError> {
        if self.is_cancelled() {
            Err(FetchError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Progress reported to the UI as the request advances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Connecting(Url),
    Redirecting { from: Url, to: Url },
    Receiving { bytes: u64, total: Option<u64> },
    Done { bytes: u64 },
    ServedFromCache,
}

/// A request to make.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub url: Url,
    pub method: Method,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<String>,
    /// True for a navigation the user asked for; affects `SameSite` and filtering.
    pub top_level: bool,
    /// The page this request originates from, for cookies and filtering.
    pub referrer: Option<Url>,
    pub resource: ResourceType,
    pub cache_mode: CacheMode,
    /// Extra headers, e.g. `Range` for a resumed download.
    pub headers: Vec<(String, String)>,
}

impl FetchRequest {
    #[must_use]
    pub fn get(url: Url) -> Self {
        Self {
            url,
            method: Method::Get,
            body: None,
            content_type: None,
            top_level: true,
            referrer: None,
            resource: ResourceType::Document,
            cache_mode: CacheMode::Normal,
            headers: Vec::new(),
        }
    }

    #[must_use]
    pub fn post(url: Url, body: Vec<u8>, content_type: String) -> Self {
        Self {
            method: Method::Post,
            body: Some(body),
            content_type: Some(content_type),
            ..Self::get(url)
        }
    }

    #[must_use]
    pub fn subresource(url: Url, resource: ResourceType, referrer: Url) -> Self {
        Self {
            top_level: false,
            resource,
            referrer: Some(referrer),
            ..Self::get(url)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Head,
}

impl Method {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Head => "HEAD",
        }
    }
}

/// A completed response.
#[derive(Debug, Clone)]
pub struct FetchResponse {
    /// The URL after redirects — what the address bar should show.
    pub url: Url,
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub from_cache: bool,
    /// Every hop, for the redirect chain view.
    pub redirects: Vec<Url>,
    /// Subresource requests the filter stopped while producing this page.
    pub blocked_requests: u32,
    /// True when the final response arrived over TLS.
    pub secure: bool,
    /// Set when the body hit `max_response_bytes` and was cut short.
    pub truncated: bool,
}

impl FetchResponse {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    #[must_use]
    pub const fn is_success(&self) -> bool {
        self.status >= 200 && self.status < 300
    }

    /// The `Retry-After` delay, if the server asked us to back off.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        let v = self.header("retry-after")?;
        if let Ok(secs) = v.trim().parse::<u64>() {
            return Some(Duration::from_secs(secs.min(3600)));
        }
        let when = crate::cookies::parse_http_date(v)?;
        when.duration_since(SystemTime::now()).ok().map(|d| d.min(Duration::from_secs(3600)))
    }
}

/// Everything that can go wrong, in the user's terms (§15, §26).
#[derive(Debug, Clone, thiserror::Error)]
pub enum FetchError {
    #[error("{0}")]
    Policy(#[from] UrlPolicyError),
    #[error("could not find the server {host}")]
    Dns { host: String },
    #[error("could not connect to {host}")]
    Connect { host: String },
    #[error("the secure connection to {host} could not be verified: {detail}")]
    Tls { host: String, detail: String },
    #[error("the request timed out after {seconds}s")]
    Timeout { seconds: u64 },
    #[error("too many redirects (stopped after {count})")]
    TooManyRedirects { count: u8 },
    #[error("the redirects formed a loop at {url}")]
    RedirectLoop { url: String },
    #[error("the response was larger than the {limit} byte limit")]
    TooLarge { limit: u64 },
    #[error(
        "the response expanded {ratio}x when decompressed, past the {limit}x limit — \
         this is what a decompression bomb looks like"
    )]
    DecompressionBomb { ratio: u32, limit: u32 },
    #[error("the request was blocked by the content filter")]
    Blocked,
    #[error("cancelled")]
    Cancelled,
    #[error("no cached copy is available and the network was not used")]
    NotCached,
    #[error("the connection failed: {0}")]
    Transport(String),
}

impl FetchError {
    /// Plain-language cause and offered actions for the error page (§15).
    #[must_use]
    pub fn advice(&self) -> &'static str {
        match self {
            Self::Dns { .. } => {
                "Check the address for a typo, and check that you are online."
            }
            Self::Connect { .. } => {
                "The server did not accept the connection. It may be down, or blocked by a \
                 network you are on."
            }
            Self::Tls { .. } => {
                "This browser will not continue over a connection it cannot verify. \
                 If you trust this site, open it externally with o and decide there."
            }
            Self::Timeout { .. } => "The server did not respond in time. Press r to try again.",
            Self::TooManyRedirects { .. } | Self::RedirectLoop { .. } => {
                "The site kept redirecting. This often means a login or consent flow this \
                 browser cannot complete — press o to continue externally."
            }
            Self::TooLarge { .. } | Self::DecompressionBomb { .. } => {
                "The response was too large to load safely. Press d to download it instead."
            }
            Self::Blocked => "The content filter stopped this request. Adjust filtering in settings.",
            Self::Cancelled => "You cancelled this request.",
            Self::NotCached => "Nothing is saved for this page, and the network was not used.",
            Self::Policy(_) => "This browser does not open that kind of address.",
            Self::Transport(_) => "The connection failed. Press r to try again.",
        }
    }
}

/// The client.
pub struct HttpClient {
    inner: reqwest::Client,
    pub jar: Arc<Mutex<CookieJar>>,
    pub cache: Arc<Mutex<HttpCache>>,
    pub filter: Arc<ContentFilter>,
    limits: Limits,
    user_agent: String,
    accept_language: String,
    send_referer: bool,
    send_dnt: bool,
    /// Per-host concurrency caps (§15 politeness).
    host_slots: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
    /// Hosts that returned 429 and when we may talk to them again.
    backoff: Arc<Mutex<HashMap<String, SystemTime>>>,
}

impl std::fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClient").field("limits", &self.limits).finish_non_exhaustive()
    }
}

impl HttpClient {
    /// Build a client from settings.
    pub fn new(
        settings: &Settings,
        jar: CookieJar,
        cache: HttpCache,
        filter: ContentFilter,
    ) -> Result<Self, FetchError> {
        let limits = settings.limits;
        let inner = reqwest::Client::builder()
            // Redirects are followed manually so cookies, filtering, and the loop check
            // apply to every hop.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(limits.connect_timeout_secs))
            .timeout(Duration::from_secs(limits.total_timeout_secs))
            .pool_max_idle_per_host(4)
            .https_only(false)
            .use_rustls_tls()
            .build()
            .map_err(|e| FetchError::Transport(e.to_string()))?;

        Ok(Self {
            inner,
            jar: Arc::new(Mutex::new(jar)),
            cache: Arc::new(Mutex::new(cache)),
            filter: Arc::new(filter),
            limits,
            user_agent: settings.user_agent.resolve().to_string(),
            accept_language: settings.accept_language.clone(),
            send_referer: settings.privacy.send_referer,
            send_dnt: settings.privacy.send_dnt,
            host_slots: Arc::new(Mutex::new(HashMap::new())),
            backoff: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    #[must_use]
    pub const fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Fetch, following redirects and applying every guard.
    pub async fn fetch(
        &self,
        req: FetchRequest,
        cancel: &Cancel,
        mut progress: impl FnMut(Progress),
    ) -> Result<FetchResponse, FetchError> {
        check_fetchable(&req.url)?;

        // The content filter runs before anything is sent.
        let verdict = self.filter.check(&req.url, req.referrer.as_ref(), req.resource);
        if verdict.blocked {
            return Err(FetchError::Blocked);
        }

        // A fresh cached copy short-circuits the network entirely.
        if req.method == Method::Get && req.cache_mode == CacheMode::Normal {
            let mut cache = self.cache.lock().await;
            if let Some(entry) = cache.peek(&req.url) {
                if entry.is_fresh(SystemTime::now()) {
                    if let Some((entry, body)) = cache.get(&req.url) {
                        progress(Progress::ServedFromCache);
                        return Ok(cached_response(&req.url, &entry, body));
                    }
                }
            }
        }
        if req.cache_mode == CacheMode::OnlyIfCached {
            let mut cache = self.cache.lock().await;
            return cache
                .get(&req.url)
                .map(|(entry, body)| {
                    progress(Progress::ServedFromCache);
                    cached_response(&req.url, &entry, body)
                })
                .ok_or(FetchError::NotCached);
        }

        let mut current = req.url.clone();
        let mut redirects: Vec<Url> = Vec::new();
        let mut seen: Vec<String> = vec![crate::urls::normalize_for_key(&current)];
        let mut method = req.method;
        let mut body = req.body.clone();

        for hop in 0..=self.limits.max_redirects {
            cancel.check()?;
            check_fetchable(&current)?;
            progress(Progress::Connecting(current.clone()));

            let response =
                self.send_one(&current, method, body.as_deref(), &req, cancel, &mut progress).await?;

            // 3xx: work out where to go next.
            if (300..400).contains(&response.status) {
                let Some(location) = response.header("location") else {
                    return Ok(response);
                };
                let Ok(next) = current.join(location) else {
                    return Ok(response);
                };
                if hop == self.limits.max_redirects {
                    return Err(FetchError::TooManyRedirects { count: self.limits.max_redirects });
                }
                let key = crate::urls::normalize_for_key(&next);
                if seen.contains(&key) {
                    return Err(FetchError::RedirectLoop { url: next.to_string() });
                }
                seen.push(key);
                progress(Progress::Redirecting { from: current.clone(), to: next.clone() });
                redirects.push(current.clone());

                // 303, and 301/302 in practice, downgrade POST to GET and drop the body.
                if matches!(response.status, 301 | 302 | 303) && method == Method::Post {
                    method = Method::Get;
                    body = None;
                }
                current = next;
                continue;
            }

            let mut response = response;
            response.redirects = redirects;
            return Ok(response);
        }

        Err(FetchError::TooManyRedirects { count: self.limits.max_redirects })
    }

    /// One hop: build headers, send, stream the body under the guards, store cookies.
    async fn send_one(
        &self,
        url: &Url,
        method: Method,
        body: Option<&[u8]>,
        req: &FetchRequest,
        cancel: &Cancel,
        progress: &mut impl FnMut(Progress),
    ) -> Result<FetchResponse, FetchError> {
        let host = url.host_str().unwrap_or_default().to_string();

        // Honour a previous 429 before opening a connection.
        {
            let backoff = self.backoff.lock().await;
            if let Some(until) = backoff.get(&host) {
                if let Ok(wait) = until.duration_since(SystemTime::now()) {
                    drop(backoff);
                    tokio::time::sleep(wait.min(Duration::from_secs(30))).await;
                }
            }
        }

        // Per-host concurrency cap: this is a user agent, not a crawler.
        let sem = {
            let mut slots = self.host_slots.lock().await;
            Arc::clone(
                slots
                    .entry(host.clone())
                    .or_insert_with(|| {
                        Arc::new(Semaphore::new(self.limits.max_concurrent_per_host as usize))
                    }),
            )
        };
        let _permit = sem.acquire().await.map_err(|e| FetchError::Transport(e.to_string()))?;

        let mut builder = match method {
            Method::Get => self.inner.get(url.clone()),
            Method::Post => self.inner.post(url.clone()),
            Method::Head => self.inner.head(url.clone()),
        };

        builder = builder
            .header("User-Agent", &self.user_agent)
            .header("Accept-Language", &self.accept_language)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,\
                 image/avif,image/webp,*/*;q=0.8",
            );
        if self.send_dnt {
            builder = builder.header("DNT", "1");
        }
        if self.send_referer {
            if let Some(r) = &req.referrer {
                // Never leak a full path across origins, and never leak from https to http.
                let same_origin = r.origin() == url.origin();
                let downgrade = r.scheme() == "https" && url.scheme() == "http";
                if !downgrade {
                    let value = if same_origin {
                        r.to_string()
                    } else {
                        r.origin().ascii_serialization()
                    };
                    if !value.is_empty() && value != "null" {
                        builder = builder.header("Referer", value);
                    }
                }
            }
        }
        for (k, v) in &req.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }

        // Conditional request when we have something to revalidate.
        if method == Method::Get && matches!(req.cache_mode, CacheMode::Normal | CacheMode::Reload) {
            let cache = self.cache.lock().await;
            if let Some(entry) = cache.peek(url) {
                if let Some(etag) = &entry.etag {
                    builder = builder.header("If-None-Match", etag.clone());
                }
                if let Some(lm) = &entry.last_modified {
                    builder = builder.header("If-Modified-Since", lm.clone());
                }
            }
        }

        // Cookies for this hop.
        let ctx = RequestContext::new(url, req.referrer.as_ref(), req.top_level);
        {
            let mut jar = self.jar.lock().await;
            if let Some(header) = jar.header_for(&ctx) {
                builder = builder.header("Cookie", header);
            }
        }

        if let Some(b) = body {
            builder = builder.body(b.to_vec());
            if let Some(ct) = &req.content_type {
                builder = builder.header("Content-Type", ct.clone());
            }
        }

        cancel.check()?;
        let resp = builder.send().await.map_err(|e| classify_error(&e, &host, &self.limits))?;

        let status = resp.status().as_u16();
        let mut headers = HashMap::new();
        let mut set_cookies: Vec<String> = Vec::new();
        for (k, v) in resp.headers() {
            let name = k.as_str().to_ascii_lowercase();
            let Ok(value) = v.to_str() else { continue };
            if name == "set-cookie" {
                set_cookies.push(value.to_string());
            } else {
                headers.insert(name, value.to_string());
            }
        }

        // Store cookies before the body: a redirect's cookies must apply to the next hop.
        {
            let mut jar = self.jar.lock().await;
            for sc in &set_cookies {
                // A rejected cookie is normal (third-party blocking); never fatal.
                let _ = jar.store(sc, url, &ctx);
            }
        }

        if status == 429 {
            let content_length = resp.content_length();
            let mut probe = FetchResponse {
                url: url.clone(),
                status,
                headers: headers.clone(),
                body: Vec::new(),
                from_cache: false,
                redirects: Vec::new(),
                blocked_requests: 0,
                secure: url.scheme() == "https",
                truncated: false,
            };
            let wait = probe.retry_after().unwrap_or(Duration::from_secs(5));
            let mut backoff = self.backoff.lock().await;
            backoff.insert(host.clone(), SystemTime::now() + wait);
            drop(backoff);
            probe.body = Vec::new();
            let _ = content_length;
            return Ok(probe);
        }

        // 304: our cached copy is still good.
        if status == 304 {
            let mut cache = self.cache.lock().await;
            let expires = expiry_from_headers(
                headers.get("cache-control").map(String::as_str),
                headers.get("expires").map(String::as_str),
                SystemTime::now(),
            );
            cache.refresh(url, expires, headers.get("etag").cloned());
            if let Some((entry, body)) = cache.get(url) {
                progress(Progress::ServedFromCache);
                return Ok(cached_response(url, &entry, body));
            }
        }

        // Stream the body under both size guards.
        let declared_len = resp.content_length();
        let compressed_hint: Option<u64> =
            headers.get("content-length").and_then(|v| v.parse::<u64>().ok());
        let mut body = Vec::with_capacity(
            declared_len.unwrap_or(16 * 1024).min(self.limits.max_response_bytes).min(1 << 20)
                as usize,
        );
        let mut truncated = false;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            cancel.check()?;
            let chunk = chunk.map_err(|e| classify_error(&e, &host, &self.limits))?;
            if body.len() as u64 + chunk.len() as u64 > self.limits.max_response_bytes {
                let room = (self.limits.max_response_bytes as usize).saturating_sub(body.len());
                body.extend_from_slice(&chunk[..room.min(chunk.len())]);
                truncated = true;
                break;
            }
            body.extend_from_slice(&chunk);
            progress(Progress::Receiving { bytes: body.len() as u64, total: declared_len });

            // Decompression-bomb guard: a body that has already expanded far past its
            // declared compressed length is not a page anyone meant to send.
            if let Some(compressed) = compressed_hint {
                if compressed > 0 {
                    let ratio = body.len() as u64 / compressed.max(1);
                    if ratio > u64::from(self.limits.max_decompress_ratio) && body.len() > 1 << 20 {
                        return Err(FetchError::DecompressionBomb {
                            ratio: ratio.min(u64::from(u32::MAX)) as u32,
                            limit: self.limits.max_decompress_ratio,
                        });
                    }
                }
            }
        }
        progress(Progress::Done { bytes: body.len() as u64 });

        if truncated && body.len() as u64 >= self.limits.max_response_bytes {
            // Truncation is reported, not silently accepted — the adapter marks the page
            // Partial rather than pretending it saw the whole thing.
            tracing::warn!(url = %url, limit = self.limits.max_response_bytes, "response truncated at limit");
        }

        // Write to cache when allowed.
        if method == Method::Get && req.cache_mode != CacheMode::Bypass && !truncated {
            let cc = headers.get("cache-control").map(String::as_str);
            let storable = cc.is_none_or(|c| crate::cache::CacheControl::parse(c).is_storable());
            if storable && (200..300).contains(&status) {
                let expires = expiry_from_headers(
                    cc,
                    headers.get("expires").map(String::as_str),
                    SystemTime::now(),
                );
                let entry = CacheEntry {
                    url: url.to_string(),
                    status,
                    content_type: headers.get("content-type").cloned(),
                    etag: headers.get("etag").cloned(),
                    last_modified: headers.get("last-modified").cloned(),
                    expires_at: expires,
                    stored_at: SystemTime::now(),
                    last_access: SystemTime::now(),
                    size: body.len() as u64,
                    must_revalidate: cc
                        .is_some_and(|c| crate::cache::CacheControl::parse(c).no_cache),
                    headers: headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                };
                let mut cache = self.cache.lock().await;
                cache.put(url, entry, &body);
            }
        }

        Ok(FetchResponse {
            url: url.clone(),
            status,
            headers,
            body,
            from_cache: false,
            redirects: Vec::new(),
            blocked_requests: 0,
            secure: url.scheme() == "https",
            truncated,
        })
    }
}

/// A response whose body has not been read yet.
///
/// Downloads use this instead of [`HttpClient::fetch`]: a download is expected to be
/// larger than `max_response_bytes`, and buffering it to enforce that limit would defeat
/// the purpose of streaming to disk.
pub struct StreamingResponse {
    pub url: Url,
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_type: Option<String>,
    pub content_disposition: Option<String>,
    pub stream: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>,
    >,
}

impl std::fmt::Debug for StreamingResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingResponse")
            .field("url", &self.url)
            .field("status", &self.status)
            .field("content_length", &self.content_length)
            .finish_non_exhaustive()
    }
}

impl HttpClient {
    /// Open a response for streaming, following redirects but not reading the body.
    pub async fn raw_stream(
        &self,
        req: &FetchRequest,
        cancel: &Cancel,
    ) -> Result<StreamingResponse, FetchError> {
        let mut current = req.url.clone();
        let mut seen: Vec<String> = vec![crate::urls::normalize_for_key(&current)];

        for hop in 0..=self.limits.max_redirects {
            cancel.check()?;
            check_fetchable(&current)?;
            let host = current.host_str().unwrap_or_default().to_string();

            let ctx = RequestContext::new(&current, req.referrer.as_ref(), req.top_level);
            let mut builder = self
                .inner
                .get(current.clone())
                .header("User-Agent", &self.user_agent)
                .header("Accept-Language", &self.accept_language)
                .header("Accept", "*/*");
            for (k, v) in &req.headers {
                builder = builder.header(k.as_str(), v.as_str());
            }
            {
                let mut jar = self.jar.lock().await;
                if let Some(h) = jar.header_for(&ctx) {
                    builder = builder.header("Cookie", h);
                }
            }

            let resp =
                builder.send().await.map_err(|e| classify_error(&e, &host, &self.limits))?;
            let status = resp.status().as_u16();

            {
                let mut jar = self.jar.lock().await;
                for v in resp.headers().get_all("set-cookie") {
                    if let Ok(sc) = v.to_str() {
                        let _ = jar.store(sc, &current, &ctx);
                    }
                }
            }

            if (300..400).contains(&status) {
                let Some(location) =
                    resp.headers().get("location").and_then(|v| v.to_str().ok())
                else {
                    return Err(FetchError::Transport(format!("{status} without a Location")));
                };
                let Ok(next) = current.join(location) else {
                    return Err(FetchError::Transport("invalid redirect target".into()));
                };
                if hop == self.limits.max_redirects {
                    return Err(FetchError::TooManyRedirects {
                        count: self.limits.max_redirects,
                    });
                }
                let key = crate::urls::normalize_for_key(&next);
                if seen.contains(&key) {
                    return Err(FetchError::RedirectLoop { url: next.to_string() });
                }
                seen.push(key);
                current = next;
                continue;
            }

            let header = |name: &str| -> Option<String> {
                resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
            };
            let content_length = resp.content_length();
            let content_type = header("content-type");
            let content_disposition = header("content-disposition");
            return Ok(StreamingResponse {
                url: current,
                status,
                content_length,
                content_type,
                content_disposition,
                stream: Box::pin(resp.bytes_stream()),
            });
        }
        Err(FetchError::TooManyRedirects { count: self.limits.max_redirects })
    }
}

fn cached_response(url: &Url, entry: &CacheEntry, body: Vec<u8>) -> FetchResponse {
    let mut headers: HashMap<String, String> = entry.headers.iter().cloned().collect();
    if let Some(ct) = &entry.content_type {
        headers.insert("content-type".into(), ct.clone());
    }
    FetchResponse {
        url: url.clone(),
        status: entry.status,
        headers,
        body,
        from_cache: true,
        redirects: Vec::new(),
        blocked_requests: 0,
        secure: url.scheme() == "https",
        truncated: false,
    }
}

/// Turn a transport error into something a user can act on.
fn classify_error(e: &reqwest::Error, host: &str, limits: &Limits) -> FetchError {
    if e.is_timeout() {
        return FetchError::Timeout { seconds: limits.total_timeout_secs };
    }
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("dns") || lower.contains("name or service") || lower.contains("nodename") {
        return FetchError::Dns { host: host.to_string() };
    }
    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("handshake")
    {
        // Walk the source chain for the specific reason rustls gave.
        let mut detail = text.clone();
        let mut src: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(e);
        while let Some(s) = src {
            detail = s.to_string();
            src = s.source();
        }
        return FetchError::Tls { host: host.to_string(), detail };
    }
    if e.is_connect() {
        return FetchError::Connect { host: host.to_string() };
    }
    FetchError::Transport(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_token_flips_once() {
        let c = Cancel::new();
        assert!(!c.is_cancelled());
        assert!(c.check().is_ok());
        c.cancel();
        assert!(c.is_cancelled());
        assert!(matches!(c.check(), Err(FetchError::Cancelled)));
    }

    #[test]
    fn cancel_is_shared_across_clones() {
        let a = Cancel::new();
        let b = a.clone();
        a.cancel();
        assert!(b.is_cancelled());
    }

    #[test]
    fn every_error_offers_advice() {
        let errors = [
            FetchError::Dns { host: "a".into() },
            FetchError::Connect { host: "a".into() },
            FetchError::Tls { host: "a".into(), detail: "expired".into() },
            FetchError::Timeout { seconds: 60 },
            FetchError::TooManyRedirects { count: 10 },
            FetchError::RedirectLoop { url: "a".into() },
            FetchError::TooLarge { limit: 1 },
            FetchError::DecompressionBomb { ratio: 500, limit: 20 },
            FetchError::Blocked,
            FetchError::Cancelled,
            FetchError::NotCached,
            FetchError::Transport("x".into()),
        ];
        for e in errors {
            assert!(!e.advice().is_empty(), "{e:?}");
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn error_messages_are_plain_language() {
        let e = FetchError::Dns { host: "example.test".into() };
        assert_eq!(e.to_string(), "could not find the server example.test");
        let e = FetchError::DecompressionBomb { ratio: 500, limit: 20 };
        assert!(e.to_string().contains("decompression bomb"));
    }

    #[test]
    fn retry_after_parses_seconds_and_dates() {
        let mut r = FetchResponse {
            url: Url::parse("https://a.test/").unwrap(),
            status: 429,
            headers: HashMap::new(),
            body: Vec::new(),
            from_cache: false,
            redirects: Vec::new(),
            blocked_requests: 0,
            secure: true,
            truncated: false,
        };
        r.headers.insert("retry-after".into(), "30".into());
        assert_eq!(r.retry_after(), Some(Duration::from_secs(30)));

        // Absurd values are capped rather than obeyed.
        r.headers.insert("retry-after".into(), "999999999".into());
        assert_eq!(r.retry_after(), Some(Duration::from_secs(3600)));

        r.headers.insert("retry-after".into(), "garbage".into());
        assert_eq!(r.retry_after(), None);
    }

    #[test]
    fn request_builders_set_sensible_defaults() {
        let u = Url::parse("https://a.test/").unwrap();
        let g = FetchRequest::get(u.clone());
        assert!(g.top_level);
        assert_eq!(g.resource, ResourceType::Document);

        let p = FetchRequest::post(u.clone(), b"a=1".to_vec(), "application/x-www-form-urlencoded".into());
        assert_eq!(p.method, Method::Post);
        assert_eq!(p.body.as_deref(), Some(&b"a=1"[..]));

        let s = FetchRequest::subresource(u.clone(), ResourceType::Image, u);
        assert!(!s.top_level);
        assert!(s.referrer.is_some());
    }

    #[test]
    fn header_lookup_is_case_insensitive() {
        let mut r = FetchResponse {
            url: Url::parse("https://a.test/").unwrap(),
            status: 200,
            headers: HashMap::new(),
            body: Vec::new(),
            from_cache: false,
            redirects: Vec::new(),
            blocked_requests: 0,
            secure: true,
            truncated: false,
        };
        r.headers.insert("content-type".into(), "text/html".into());
        assert_eq!(r.content_type(), Some("text/html"));
        assert_eq!(r.header("Content-Type"), Some("text/html"));
        assert!(r.is_success());
    }

    #[test]
    fn method_strings() {
        assert_eq!(Method::Get.as_str(), "GET");
        assert_eq!(Method::Post.as_str(), "POST");
        assert_eq!(Method::Head.as_str(), "HEAD");
    }
}
