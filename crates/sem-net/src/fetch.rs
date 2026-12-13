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
use std::fmt::Write as _;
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
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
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
        when.duration_since(SystemTime::now())
            .ok()
            .map(|d| d.min(Duration::from_secs(3600)))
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
    #[error("there is no file at {path}")]
    FileNotFound { path: String },
    #[error("{path} could not be read: {detail}")]
    FileUnreadable { path: String, detail: String },
    #[error("a page on the web may not open local files")]
    LocalFileFromWeb,
}

impl FetchError {
    /// Plain-language cause and offered actions for the error page (§15).
    #[must_use]
    pub fn advice(&self) -> &'static str {
        match self {
            Self::FileNotFound { .. } => {
                "Check the path. A relative path is resolved from the directory the browser \
                 was started in."
            }
            Self::FileUnreadable { .. } => {
                "The file is there but could not be read. Check its permissions."
            }
            Self::LocalFileFromWeb => {
                "Only something you type yourself can open a local file. A page cannot ask \
                 for one, because that is how a remote page would read your disk."
            }
            Self::Dns { .. } => "Check the address for a typo, and check that you are online.",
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
            Self::Blocked => {
                "The content filter stopped this request. Adjust filtering in settings."
            }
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
        f.debug_struct("HttpClient")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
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

        // A local file is not a request at all: no redirects, no cookies, no cache, no
        // filter list. Handling it here is what keeps all of that machinery from applying
        // to something that never leaves the machine.
        if req.url.scheme() == "file" {
            return self.read_file(&req, &mut progress);
        }

        // The content filter runs before anything is sent.
        let verdict = self
            .filter
            .check(&req.url, req.referrer.as_ref(), req.resource);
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

            let response = self
                .send_one(
                    &current,
                    method,
                    body.as_deref(),
                    &req,
                    cancel,
                    &mut progress,
                )
                .await?;

            // 3xx: work out where to go next.
            if (300..400).contains(&response.status) {
                let Some(location) = response.header("location") else {
                    return Ok(response);
                };
                let Ok(next) = current.join(location) else {
                    return Ok(response);
                };
                if hop == self.limits.max_redirects {
                    return Err(FetchError::TooManyRedirects {
                        count: self.limits.max_redirects,
                    });
                }
                let key = crate::urls::normalize_for_key(&next);
                if seen.contains(&key) {
                    return Err(FetchError::RedirectLoop {
                        url: next.to_string(),
                    });
                }
                seen.push(key);
                progress(Progress::Redirecting {
                    from: current.clone(),
                    to: next.clone(),
                });
                redirects.push(current.clone());

                // 303, and 301/302 in practice, downgrade POST to GET and drop the body.
                if matches!(response.status, 301..=303) && method == Method::Post {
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

        Err(FetchError::TooManyRedirects {
            count: self.limits.max_redirects,
        })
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
            Arc::clone(slots.entry(host.clone()).or_insert_with(|| {
                Arc::new(Semaphore::new(self.limits.max_concurrent_per_host as usize))
            }))
        };
        let _permit = sem
            .acquire()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;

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
        if method == Method::Get && matches!(req.cache_mode, CacheMode::Normal | CacheMode::Reload)
        {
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
        let resp = builder
            .send()
            .await
            .map_err(|e| classify_error(&e, &host, &self.limits))?;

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
        let compressed_hint: Option<u64> = headers
            .get("content-length")
            .and_then(|v| v.parse::<u64>().ok());
        let mut body = Vec::with_capacity(
            declared_len
                .unwrap_or(16 * 1024)
                .min(self.limits.max_response_bytes)
                .min(1 << 20) as usize,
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
            progress(Progress::Receiving {
                bytes: body.len() as u64,
                total: declared_len,
            });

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
        progress(Progress::Done {
            bytes: body.len() as u64,
        });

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
                    headers: headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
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
    /// Read a `file:` URL from disk.
    ///
    /// Synchronous on purpose: the read is bounded by `max_response_bytes` and blocks on
    /// nothing but the disk, so `spawn_blocking` would buy a task switch and no latency.
    fn read_file(
        &self,
        req: &FetchRequest,
        progress: &mut impl FnMut(Progress),
    ) -> Result<FetchResponse, FetchError> {
        // §23: only something the user typed may open a local file. Were a subresource
        // allowed to, an `<img src="file:///etc/passwd">` on a web page would become a
        // read of the user's disk whose success or failure the page can observe.
        if !req.top_level {
            return Err(FetchError::LocalFileFromWeb);
        }
        if let Some(referrer) = &req.referrer {
            if matches!(referrer.scheme(), "http" | "https") {
                return Err(FetchError::LocalFileFromWeb);
            }
        }

        let path = req
            .url
            .to_file_path()
            .map_err(|()| FetchError::FileNotFound {
                path: req.url.to_string(),
            })?;
        progress(Progress::Connecting(req.url.clone()));

        let meta = std::fs::metadata(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FetchError::FileNotFound {
                    path: path.display().to_string(),
                }
            } else {
                FetchError::FileUnreadable {
                    path: path.display().to_string(),
                    detail: e.to_string(),
                }
            }
        })?;

        // A directory is a legitimate thing to point at, and an empty page would be a lie
        // about what is there. Listing it is the honest answer (§7).
        if meta.is_dir() {
            // The listing's own URL must end in a slash, or every relative link in it
            // resolves against the *parent*: from `/docs/pdf`, `a.pdf` would become
            // `/docs/a.pdf`. A web server answers this with a redirect; here the response
            // simply reports the corrected URL, which is what `url` is for.
            let url = directory_url(&req.url);
            let body = directory_listing(&path, &url);
            return Ok(local_response(&url, body, "text/html; charset=utf-8"));
        }

        if meta.len() > self.limits.max_response_bytes {
            return Err(FetchError::TooLarge {
                limit: self.limits.max_response_bytes,
            });
        }

        let body = std::fs::read(&path).map_err(|e| FetchError::FileUnreadable {
            path: path.display().to_string(),
            detail: e.to_string(),
        })?;
        progress(Progress::Done {
            bytes: body.len() as u64,
        });

        // The extension is all the type information a filesystem offers, and `crate::mime`
        // sniffs the bytes afterwards regardless — which is what catches a `.txt` that is
        // really a PDF.
        Ok(local_response(&req.url, body, mime_for_path(&path)))
    }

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

            let resp = builder
                .send()
                .await
                .map_err(|e| classify_error(&e, &host, &self.limits))?;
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
                let Some(location) = resp.headers().get("location").and_then(|v| v.to_str().ok())
                else {
                    return Err(FetchError::Transport(format!(
                        "{status} without a Location"
                    )));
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
                    return Err(FetchError::RedirectLoop {
                        url: next.to_string(),
                    });
                }
                seen.push(key);
                current = next;
                continue;
            }

            let header = |name: &str| -> Option<String> {
                resp.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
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
        Err(FetchError::TooManyRedirects {
            count: self.limits.max_redirects,
        })
    }
}

/// A response that never touched the network.
fn local_response(url: &Url, body: Vec<u8>, content_type: &str) -> FetchResponse {
    let mut headers = HashMap::new();
    headers.insert("content-type".into(), content_type.to_string());
    headers.insert("content-length".into(), body.len().to_string());
    FetchResponse {
        url: url.clone(),
        status: 200,
        headers,
        body,
        from_cache: false,
        redirects: Vec::new(),
        blocked_requests: 0,
        // Not transport security: there was no transport. Reporting `true` would put a
        // lock in the title bar for a file that anyone with the disk can rewrite.
        secure: false,
        truncated: false,
    }
}

/// A file's likely content type, from its extension alone.
///
/// Only the types the browser has an adapter for are named. Everything else stays
/// `application/octet-stream` so `crate::mime` sniffs the bytes instead of trusting a
/// name that anyone can choose.
fn mime_for_path(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" | "xhtml" => "text/html; charset=utf-8",
        "pdf" => "application/pdf",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "txt" | "text" | "log" => "text/plain; charset=utf-8",
        "xml" | "rss" | "atom" => "application/xml; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The same URL with a trailing slash, so relative links resolve inside the directory.
fn directory_url(url: &Url) -> Url {
    if url.path().ends_with('/') {
        return url.clone();
    }
    let mut with_slash = url.clone();
    with_slash.set_path(&format!("{}/", url.path()));
    with_slash
}

/// Render a directory as a page of links.
///
/// Filenames are HTML-escaped rather than sanitized: a name can contain anything at all,
/// including markup, and it reaches the HTML parser from here. The sanitizer runs later,
/// on the parsed text; escaping is what stops a filename from becoming an element.
fn directory_listing(dir: &std::path::Path, url: &Url) -> Vec<u8> {
    let mut entries: Vec<(bool, String)> = std::fs::read_dir(dir)
        .map(|read| {
            read.flatten()
                .map(|e| {
                    let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                    (is_dir, e.file_name().to_string_lossy().into_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    // Directories first, then names, so the shape of the tree is visible at a glance.
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let shown_dir = escape_html(&dir.display().to_string());
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{shown_dir}</title>\
         </head><body><h1>{shown_dir}</h1><ul>"
    );
    if url.path() != "/" {
        html.push_str("<li><a href=\"..\">../ (parent directory)</a></li>");
    }
    for (is_dir, name) in entries {
        let href = escape_html(&percent_encode_segment(&name));
        let shown = escape_html(&name);
        let slash = if is_dir { "/" } else { "" };
        let _ = write!(
            html,
            "<li><a href=\"{href}{slash}\">{shown}{slash}</a></li>"
        );
    }
    html.push_str("</ul></body></html>");
    html.into_bytes()
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Percent-encode one path segment, so a filename containing `?` or `#` still resolves.
fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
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
        return FetchError::Timeout {
            seconds: limits.total_timeout_secs,
        };
    }
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("dns") || lower.contains("name or service") || lower.contains("nodename") {
        return FetchError::Dns {
            host: host.to_string(),
        };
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
        return FetchError::Tls {
            host: host.to_string(),
            detail,
        };
    }
    if e.is_connect() {
        return FetchError::Connect {
            host: host.to_string(),
        };
    }
    FetchError::Transport(text)
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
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
            FetchError::Tls {
                host: "a".into(),
                detail: "expired".into(),
            },
            FetchError::Timeout { seconds: 60 },
            FetchError::TooManyRedirects { count: 10 },
            FetchError::RedirectLoop { url: "a".into() },
            FetchError::TooLarge { limit: 1 },
            FetchError::DecompressionBomb {
                ratio: 500,
                limit: 20,
            },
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
        let e = FetchError::Dns {
            host: "example.test".into(),
        };
        assert_eq!(e.to_string(), "could not find the server example.test");
        let e = FetchError::DecompressionBomb {
            ratio: 500,
            limit: 20,
        };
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

        let p = FetchRequest::post(
            u.clone(),
            b"a=1".to_vec(),
            "application/x-www-form-urlencoded".into(),
        );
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

    // --- file: ------------------------------------------------------------

    fn local_client() -> HttpClient {
        let settings = Settings::default();
        HttpClient::new(
            &settings,
            CookieJar::new(settings.cookies),
            HttpCache::disabled(),
            ContentFilter::disabled(),
        )
        .expect("a client with no cache and no filter needs nothing from the disk")
    }

    fn file_request(path: &std::path::Path) -> FetchRequest {
        FetchRequest::get(Url::from_file_path(path).expect("an absolute path"))
    }

    #[tokio::test]
    async fn a_local_file_is_read_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("page.html");
        std::fs::write(&page, b"<h1>local</h1>").unwrap();

        let client = local_client();
        let response = client
            .fetch(file_request(&page), &Cancel::new(), |_| {})
            .await
            .expect("the file is there");

        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"<h1>local</h1>");
        assert_eq!(response.content_type(), Some("text/html; charset=utf-8"));
        assert!(
            !response.secure,
            "a file has no transport, so it has no transport security"
        );
    }

    #[tokio::test]
    async fn a_missing_file_says_so_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let client = local_client();
        let missing = dir.path().join("nowhere.html");

        let err = client
            .fetch(file_request(&missing), &Cancel::new(), |_| {})
            .await
            .expect_err("there is no such file");
        assert!(
            matches!(&err, FetchError::FileNotFound { path } if path.contains("nowhere.html")),
            "got {err:?}"
        );
        assert!(!err.advice().is_empty());
    }

    #[tokio::test]
    async fn a_web_page_cannot_read_a_local_file() {
        // The attack: a remote page embeds `file:///etc/passwd` as an image, and learns
        // from whether it loaded — and from its size — what is on the user's disk.
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, b"private").unwrap();
        let client = local_client();

        let mut subresource = file_request(&secret);
        subresource.top_level = false;
        subresource.resource = ResourceType::Image;
        assert!(matches!(
            client
                .fetch(subresource, &Cancel::new(), |_| {})
                .await
                .expect_err("a subresource may not read a file"),
            FetchError::LocalFileFromWeb
        ));

        // And not by navigation from a web page either, which would leak it into a link.
        let mut from_web = file_request(&secret);
        from_web.referrer = Url::parse("https://evil.test/page").ok();
        assert!(matches!(
            client
                .fetch(from_web, &Cancel::new(), |_| {})
                .await
                .expect_err("a web page may not navigate to a file"),
            FetchError::LocalFileFromWeb
        ));

        // A local page linking to another local file is fine: neither came from the web.
        let mut from_file = file_request(&secret);
        from_file.referrer = Url::from_file_path(dir.path().join("index.html")).ok();
        assert!(client
            .fetch(from_file, &Cancel::new(), |_| {})
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn a_file_past_the_size_limit_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.bin");
        std::fs::write(&big, vec![b'x'; 4096]).unwrap();

        let mut settings = Settings::default();
        settings.limits.max_response_bytes = 1024;
        let client = HttpClient::new(
            &settings,
            CookieJar::new(settings.cookies),
            HttpCache::disabled(),
            ContentFilter::disabled(),
        )
        .unwrap();

        assert!(matches!(
            client
                .fetch(file_request(&big), &Cancel::new(), |_| {})
                .await
                .expect_err("past the limit"),
            FetchError::TooLarge { limit: 1024 }
        ));
    }

    #[tokio::test]
    async fn a_directory_is_listed_rather_than_shown_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.html"), b"b").unwrap();
        std::fs::create_dir(dir.path().join("a-dir")).unwrap();
        let client = local_client();

        let response = client
            .fetch(file_request(dir.path()), &Cancel::new(), |_| {})
            .await
            .expect("a directory is a thing to look at");
        let body = String::from_utf8(response.body).unwrap();

        assert!(body.contains("a-dir/"), "{body}");
        assert!(body.contains("b.html"), "{body}");
        // Directories sort first, so the shape of the tree is visible at a glance.
        assert!(body.find("a-dir").unwrap() < body.find("b.html").unwrap());

        // The reported URL ends in a slash. Without it every relative link in the listing
        // resolves against the parent directory, and each entry points at a sibling of the
        // directory rather than at its contents.
        assert!(response.url.path().ends_with('/'), "{}", response.url);
        // Compared without `canonicalize`, because the request URL was built from the
        // path as given: on macOS a temp dir is `/var/…` before canonicalization and
        // `/private/var/…` after, and that difference is not what this test is about.
        assert_eq!(
            response.url.join("b.html").unwrap().to_file_path().unwrap(),
            dir.path().join("b.html"),
            "a relative link must resolve inside the directory"
        );
    }

    #[test]
    fn a_directory_url_gains_exactly_one_trailing_slash() {
        let bare = Url::parse("file:///docs/pdf").unwrap();
        assert_eq!(directory_url(&bare).path(), "/docs/pdf/");
        let slashed = Url::parse("file:///docs/pdf/").unwrap();
        assert_eq!(directory_url(&slashed).path(), "/docs/pdf/");
    }

    #[test]
    fn a_filename_cannot_smuggle_markup_into_the_listing() {
        // A filename may contain anything, and it reaches the HTML parser from here.
        let url = Url::parse("file:///tmp/x").unwrap();
        let listing = String::from_utf8(directory_listing(
            std::path::Path::new("/tmp/does-not-exist-for-this-test"),
            &url,
        ))
        .unwrap();
        assert!(listing.contains("<ul>"), "still a page: {listing}");

        assert_eq!(
            escape_html("<script>x</script>"),
            "&lt;script&gt;x&lt;/script&gt;"
        );
        assert_eq!(escape_html("a\"b'c&d"), "a&quot;b&#39;c&amp;d");
        assert_eq!(percent_encode_segment("a b#c?d"), "a%20b%23c%3Fd");
        assert_eq!(
            percent_encode_segment("plain-name_1.txt"),
            "plain-name_1.txt"
        );
    }

    #[test]
    fn extensions_map_to_the_adapters_that_exist() {
        use std::path::Path;
        assert_eq!(
            mime_for_path(Path::new("a.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            mime_for_path(Path::new("a.HTM")),
            "text/html; charset=utf-8"
        );
        assert_eq!(mime_for_path(Path::new("a.pdf")), "application/pdf");
        assert_eq!(
            mime_for_path(Path::new("a.md")),
            "text/markdown; charset=utf-8"
        );
        // Unknown means "sniff the bytes", not "guess".
        assert_eq!(
            mime_for_path(Path::new("a.zip")),
            "application/octet-stream"
        );
        assert_eq!(
            mime_for_path(Path::new("no-extension")),
            "application/octet-stream"
        );
    }
}
