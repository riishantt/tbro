//! An independent cookie jar (§14.1).
//!
//! This browser never reads cookies from Chrome, Firefox, or Safari, and never requires a
//! graphical browser to run. It keeps its own jar with full RFC 6265 semantics: domain
//! and path matching, `Secure`, `HttpOnly`, `SameSite`, expiry, session versus persistent
//! cookies, third-party blocking, and per-site deletion.
//!
//! Persistence is deliberately *not* implemented here. The jar exports and imports plain
//! records, and the engine hands those to `sem-store`. That keeps the one-way dependency
//! rule intact — the network layer never reaches into the persistence layer.

use sem_config::CookiePolicy;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};
use url::Url;

/// `SameSite` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SameSite {
    Strict,
    /// The modern default: sent on top-level navigation, withheld from cross-site POSTs.
    #[default]
    Lax,
    /// Requires `Secure`; we enforce that on ingest.
    None,
}

/// One stored cookie.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Never carries a leading dot; RFC 6265 strips it and matching is by suffix anyway.
    pub domain: String,
    pub path: String,
    /// `None` for a session cookie.
    pub expires: Option<SystemTime>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    /// True when the cookie had no `Domain` attribute, meaning it matches only the exact
    /// host that set it.
    pub host_only: bool,
    /// Used for the "least recently used" ordering when a per-domain cap is hit.
    pub last_access: SystemTime,
    pub created: SystemTime,
}

impl Cookie {
    #[must_use]
    pub fn is_expired(&self, now: SystemTime) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }

    #[must_use]
    pub const fn is_session(&self) -> bool {
        self.expires.is_none()
    }

    /// Does this cookie's domain cover `host`?
    #[must_use]
    pub fn domain_matches(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if self.host_only {
            return host == self.domain;
        }
        host == self.domain
            || (host.ends_with(&self.domain)
                && host.len() > self.domain.len()
                && host.as_bytes()[host.len() - self.domain.len() - 1] == b'.')
    }

    /// RFC 6265 §5.1.4 path matching.
    #[must_use]
    pub fn path_matches(&self, path: &str) -> bool {
        if self.path == path {
            return true;
        }
        if !path.starts_with(&self.path) {
            return false;
        }
        self.path.ends_with('/') || path.as_bytes().get(self.path.len()) == Some(&b'/')
    }

    /// Full send decision for one request.
    #[must_use]
    pub fn should_send(&self, ctx: &RequestContext) -> bool {
        if self.is_expired(ctx.now) {
            return false;
        }
        if self.secure && ctx.scheme != "https" {
            return false;
        }
        if !self.domain_matches(&ctx.host) || !self.path_matches(&ctx.path) {
            return false;
        }
        match self.same_site {
            SameSite::None => true,
            SameSite::Lax => !ctx.cross_site || ctx.top_level_navigation,
            SameSite::Strict => !ctx.cross_site,
        }
    }
}

/// Everything the jar needs to know about a request to decide what to send.
#[derive(Debug, Clone)]
pub struct RequestContext {
    pub scheme: String,
    pub host: String,
    pub path: String,
    /// True when the request's site differs from the top-level document's site.
    pub cross_site: bool,
    /// True for a navigation (a `GET` that changes the page), false for a subresource or
    /// a cross-site form POST.
    pub top_level_navigation: bool,
    pub now: SystemTime,
}

impl RequestContext {
    /// Build from a URL, with the top-level document's URL for the cross-site test.
    #[must_use]
    pub fn new(url: &Url, top_level: Option<&Url>, top_level_navigation: bool) -> Self {
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let cross_site = top_level.is_some_and(|t| {
            let th = t.host_str().unwrap_or_default().to_ascii_lowercase();
            registrable_domain(&th) != registrable_domain(&host)
        });
        Self {
            scheme: url.scheme().to_string(),
            host,
            path: normalize_path(url.path()),
            cross_site,
            top_level_navigation,
            now: SystemTime::now(),
        }
    }
}

/// The jar.
#[derive(Debug, Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
    policy: CookiePolicy,
    /// Cap per registrable domain, so a hostile site cannot grow the jar without bound.
    max_per_domain: usize,
    max_total: usize,
}

impl CookieJar {
    #[must_use]
    pub fn new(policy: CookiePolicy) -> Self {
        Self {
            cookies: Vec::new(),
            policy,
            max_per_domain: 50,
            max_total: 3_000,
        }
    }

    #[must_use]
    pub const fn policy(&self) -> CookiePolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: CookiePolicy) {
        self.policy = policy;
        if policy == CookiePolicy::Block {
            self.cookies.clear();
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Ingest one `Set-Cookie` header value.
    ///
    /// Returns the reason when a cookie is rejected, so `:cookies` can explain rather
    /// than silently dropping.
    pub fn store(
        &mut self,
        header: &str,
        url: &Url,
        ctx: &RequestContext,
    ) -> Result<(), CookieRejected> {
        match self.policy {
            CookiePolicy::Block => return Err(CookieRejected::PolicyBlocked),
            CookiePolicy::BlockThirdParty if ctx.cross_site => {
                return Err(CookieRejected::ThirdParty)
            }
            _ => {}
        }
        let mut cookie = parse_set_cookie(header, url)?;
        if self.policy == CookiePolicy::SessionOnly {
            cookie.expires = None;
        }
        // A cookie with an expiry in the past is a deletion instruction.
        if cookie.is_expired(SystemTime::now()) {
            self.remove_matching(&cookie);
            return Ok(());
        }
        self.insert(cookie);
        Ok(())
    }

    fn insert(&mut self, cookie: Cookie) {
        if let Some(existing) = self
            .cookies
            .iter_mut()
            .find(|c| c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path)
        {
            // RFC 6265: replacing a cookie preserves its creation time.
            let created = existing.created;
            *existing = Cookie { created, ..cookie };
            return;
        }
        self.cookies.push(cookie);
        self.enforce_caps();
    }

    fn remove_matching(&mut self, c: &Cookie) {
        self.cookies
            .retain(|x| !(x.name == c.name && x.domain == c.domain && x.path == c.path));
    }

    /// Evict the least recently used cookies when a cap is exceeded.
    fn enforce_caps(&mut self) {
        let cap = self.max_per_domain;
        let domains: Vec<String> = {
            let mut d: Vec<String> = self
                .cookies
                .iter()
                .map(|c| registrable_domain(&c.domain))
                .collect();
            d.sort_unstable();
            d.dedup();
            d
        };
        for domain in domains {
            let mut idx: Vec<usize> = self
                .cookies
                .iter()
                .enumerate()
                .filter(|(_, c)| registrable_domain(&c.domain) == domain)
                .map(|(i, _)| i)
                .collect();
            if idx.len() <= cap {
                continue;
            }
            idx.sort_by_key(|&i| self.cookies[i].last_access);
            let drop_count = idx.len() - cap;
            let mut to_drop: Vec<usize> = idx.into_iter().take(drop_count).collect();
            to_drop.sort_unstable_by(|a, b| b.cmp(a));
            for i in to_drop {
                self.cookies.remove(i);
            }
        }
        while self.cookies.len() > self.max_total {
            let oldest = self
                .cookies
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.last_access)
                .map_or(0, |(i, _)| i);
            self.cookies.remove(oldest);
        }
    }

    /// Build the `Cookie` request header, or `None` when nothing matches.
    ///
    /// Ordering follows RFC 6265 §5.4: longer paths first, then older cookies first.
    pub fn header_for(&mut self, ctx: &RequestContext) -> Option<String> {
        let now = ctx.now;
        self.cookies.retain(|c| !c.is_expired(now));

        let mut matching: Vec<usize> = self
            .cookies
            .iter()
            .enumerate()
            .filter(|(_, c)| c.should_send(ctx))
            .map(|(i, _)| i)
            .collect();
        if matching.is_empty() {
            return None;
        }
        matching.sort_by(|&a, &b| {
            let (ca, cb) = (&self.cookies[a], &self.cookies[b]);
            cb.path
                .len()
                .cmp(&ca.path.len())
                .then(ca.created.cmp(&cb.created))
        });
        let mut parts = Vec::with_capacity(matching.len());
        for i in matching {
            self.cookies[i].last_access = now;
            parts.push(format!(
                "{}={}",
                self.cookies[i].name, self.cookies[i].value
            ));
        }
        Some(parts.join("; "))
    }

    /// Cookies for a host, for the `sem://cookies` page.
    #[must_use]
    pub fn for_host(&self, host: &str) -> Vec<&Cookie> {
        self.cookies
            .iter()
            .filter(|c| c.domain_matches(host))
            .collect()
    }

    #[must_use]
    pub fn all(&self) -> &[Cookie] {
        &self.cookies
    }

    /// `:cookies clear [domain]`.
    pub fn clear(&mut self, domain: Option<&str>) -> usize {
        let before = self.cookies.len();
        match domain {
            Some(d) => {
                let d = d.trim_start_matches('.').to_ascii_lowercase();
                self.cookies
                    .retain(|c| !c.domain_matches(&d) && c.domain != d);
            }
            None => self.cookies.clear(),
        }
        before - self.cookies.len()
    }

    /// Drop session cookies. Called on clean shutdown when the policy does not persist.
    pub fn clear_session_cookies(&mut self) {
        self.cookies.retain(|c| !c.is_session());
    }

    pub fn purge_expired(&mut self) -> usize {
        let now = SystemTime::now();
        let before = self.cookies.len();
        self.cookies.retain(|c| !c.is_expired(now));
        before - self.cookies.len()
    }

    /// Cookies worth writing to disk. Session cookies and a non-persisting policy are
    /// both excluded, so "session only" genuinely means nothing hits the disk.
    #[must_use]
    pub fn export_persistent(&self) -> Vec<Cookie> {
        if !self.policy.persists() {
            return Vec::new();
        }
        self.cookies
            .iter()
            .filter(|c| !c.is_session())
            .cloned()
            .collect()
    }

    /// Restore from disk, dropping anything that expired while we were away.
    pub fn import(&mut self, cookies: Vec<Cookie>) {
        let now = SystemTime::now();
        for c in cookies {
            if !c.is_expired(now) {
                self.insert(c);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CookieRejected {
    #[error("cookies are disabled")]
    PolicyBlocked,
    #[error("third-party cookies are blocked")]
    ThirdParty,
    #[error("malformed Set-Cookie header")]
    Malformed,
    #[error("the Domain attribute {0:?} does not cover the setting host")]
    DomainNotAllowed(String),
    #[error("SameSite=None requires Secure")]
    SameSiteNoneInsecure,
    #[error("cookie is too large")]
    TooLarge,
}

/// Maximum size of one cookie's name plus value. RFC 6265 suggests 4096 bytes.
const MAX_COOKIE_BYTES: usize = 4096;

/// Parse one `Set-Cookie` value.
pub fn parse_set_cookie(header: &str, url: &Url) -> Result<Cookie, CookieRejected> {
    let mut parts = header.split(';');
    let pair = parts.next().ok_or(CookieRejected::Malformed)?;
    let (name, value) = pair.split_once('=').ok_or(CookieRejected::Malformed)?;
    let name = name.trim();
    let value = value.trim().trim_matches('"');
    if name.is_empty() {
        return Err(CookieRejected::Malformed);
    }
    if name.len() + value.len() > MAX_COOKIE_BYTES {
        return Err(CookieRejected::TooLarge);
    }

    let request_host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let mut cookie = Cookie {
        name: name.to_string(),
        value: value.to_string(),
        domain: request_host.clone(),
        path: default_path(url.path()),
        expires: None,
        secure: false,
        http_only: false,
        same_site: SameSite::Lax,
        host_only: true,
        last_access: SystemTime::now(),
        created: SystemTime::now(),
    };

    let mut max_age: Option<i64> = None;
    let mut expires_attr: Option<SystemTime> = None;

    for attr in parts {
        let (k, v) = attr
            .split_once('=')
            .map_or((attr.trim(), ""), |(k, v)| (k.trim(), v.trim()));
        match k.to_ascii_lowercase().as_str() {
            "domain" => {
                let d = v
                    .trim_start_matches('.')
                    .trim_end_matches('.')
                    .to_ascii_lowercase();
                if d.is_empty() {
                    continue;
                }
                // A site may only set cookies for itself or a parent it is part of, and
                // never for a public suffix — that is the "supercookie" attack.
                if !host_within_domain(&request_host, &d) || is_public_suffix(&d) {
                    return Err(CookieRejected::DomainNotAllowed(d));
                }
                cookie.domain = d;
                cookie.host_only = false;
            }
            "path" => {
                if v.starts_with('/') {
                    cookie.path = normalize_path(v);
                }
            }
            "max-age" => max_age = v.parse::<i64>().ok(),
            "expires" => expires_attr = parse_http_date(v),
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "samesite" => {
                cookie.same_site = match v.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "none" => SameSite::None,
                    _ => SameSite::Lax,
                };
            }
            _ => {}
        }
    }

    // Max-Age wins over Expires (RFC 6265 §5.3).
    cookie.expires = match max_age {
        Some(secs) if secs <= 0 => Some(SystemTime::UNIX_EPOCH),
        Some(secs) => SystemTime::now().checked_add(Duration::from_secs(secs as u64)),
        None => expires_attr,
    };

    if cookie.same_site == SameSite::None && !cookie.secure {
        return Err(CookieRejected::SameSiteNoneInsecure);
    }
    Ok(cookie)
}

/// RFC 6265 §5.1.4 default-path.
fn default_path(path: &str) -> String {
    if !path.starts_with('/') {
        return "/".into();
    }
    match path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => path[..i].to_string(),
    }
}

fn normalize_path(p: &str) -> String {
    if p.is_empty() {
        "/".into()
    } else {
        p.to_string()
    }
}

/// May `host` set a cookie scoped to `domain`?
fn host_within_domain(host: &str, domain: &str) -> bool {
    host == domain
        || (host.ends_with(domain)
            && host.len() > domain.len()
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

/// The registrable domain, used for the same-site test.
///
/// This is a deliberately small approximation of the Public Suffix List: enough labels to
/// separate `example.co.uk` from `other.co.uk`, without embedding and maintaining the full
/// list. Documented as a limitation in `docs/security-model.md`; getting it wrong is
/// conservative here, since it only affects whether a cookie is treated as third-party.
#[must_use]
pub fn registrable_domain(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() <= 2 {
        return host;
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if MULTIPART_SUFFIXES.contains(&last_two.as_str()) && labels.len() >= 3 {
        format!("{}.{}", labels[labels.len() - 3], last_two)
    } else {
        last_two
    }
}

/// Is `domain` itself a public suffix that no site may claim?
#[must_use]
pub fn is_public_suffix(domain: &str) -> bool {
    let d = domain.trim_end_matches('.').to_ascii_lowercase();
    if !d.contains('.') {
        // A bare TLD, or `localhost`. `localhost` is legitimate for local development.
        return d != "localhost";
    }
    MULTIPART_SUFFIXES.contains(&d.as_str())
}

/// The common multi-label public suffixes. Not exhaustive by design — see the note on
/// [`registrable_domain`].
const MULTIPART_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "net.uk", "sch.uk", "com.au", "net.au",
    "org.au", "edu.au", "gov.au", "id.au", "co.jp", "or.jp", "ne.jp", "ac.jp", "go.jp", "com.cn",
    "net.cn", "org.cn", "gov.cn", "co.in", "net.in", "org.in", "gen.in", "firm.in", "ind.in",
    "gov.in", "ac.in", "com.br", "net.br", "org.br", "gov.br", "com.mx", "com.ar", "com.tr",
    "com.sg", "co.kr", "or.kr", "co.za", "org.za", "co.nz", "net.nz", "org.nz", "govt.nz",
    "com.hk", "org.hk", "com.tw", "org.tw", "co.il", "org.il", "com.pl", "com.ua", "com.ru",
    "com.vn", "com.my", "com.ph", "com.pk", "com.eg", "com.sa", "com.ng",
];

/// Parse the date formats servers actually send in `Expires`.
///
/// RFC 1123 is the standard; RFC 850 and asctime both appear in the wild. All three are
/// handled without a date library, because pulling one in for this alone is not worth the
/// dependency.
#[must_use]
pub fn parse_http_date(s: &str) -> Option<SystemTime> {
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

    let mut tokens: Vec<String> = s
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();

    // Drop a leading day name in any of its forms: "Sun", "Sun,", "Sunday,".
    if tokens
        .first()
        .and_then(|t| t.get(..3))
        .is_some_and(|p| DAYS.contains(&p.to_ascii_lowercase().as_str()))
        && tokens
            .first()
            .is_some_and(|t| !t.chars().next().is_some_and(|c| c.is_ascii_digit()))
    {
        tokens.remove(0);
    }

    // RFC 850 packs the date into one hyphenated token: "06-Nov-94".
    if tokens.first().is_some_and(|t| t.matches('-').count() == 2) {
        let head = tokens.remove(0);
        let parts: Vec<String> = head.split('-').map(str::to_string).collect();
        for (i, p) in parts.into_iter().enumerate() {
            tokens.insert(i, p);
        }
    }

    // Now either "06 Nov 1994 08:49:37 [GMT]" or asctime's "Nov 6 08:49:37 1994".
    let (day, month, year, time) = match tokens.as_slice() {
        [a, b, c, d, ..] if a.chars().all(|c| c.is_ascii_digit()) => {
            (a.clone(), b.clone(), c.clone(), d.clone())
        }
        [m, d, t, y, ..] => (d.clone(), m.clone(), y.clone(), t.clone()),
        _ => return None,
    };

    let day: u64 = day.parse().ok()?;
    let month = month_index(&month)?;
    let mut year: u64 = year.parse().ok()?;
    if year < 100 {
        // Two-digit years, per RFC 6265 §5.1.1.
        year += if year < 70 { 2000 } else { 1900 };
    }

    let mut t = time.split(':');
    let h: u64 = t.next()?.parse().ok()?;
    let mi: u64 = t.next()?.parse().ok()?;
    let sec: u64 = t.next().unwrap_or("0").parse().unwrap_or(0);

    if month == 0 || day == 0 || day > 31 || h > 23 || mi > 59 || sec > 60 || year < 1601 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(h * 3600 + mi * 60 + sec)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

fn month_index(m: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let m = m.get(..3)?.to_ascii_lowercase();
    MONTHS.iter().position(|x| *x == m).map(|i| i as u64 + 1)
}

/// Days since the Unix epoch, from Howard Hinnant's civil-from-days algorithm.
fn days_from_civil(y: u64, m: u64, d: u64) -> u64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe).saturating_sub(719_468)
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

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn ctx(u: &str) -> RequestContext {
        RequestContext::new(&url(u), None, true)
    }

    fn cross_ctx(u: &str, top: &str) -> RequestContext {
        RequestContext::new(&url(u), Some(&url(top)), true)
    }

    #[test]
    fn stores_and_sends_a_basic_cookie() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/app/page");
        jar.store("sid=abc123", &u, &ctx(u.as_str())).unwrap();
        assert_eq!(
            jar.header_for(&ctx("https://example.test/app/page"))
                .as_deref(),
            Some("sid=abc123")
        );
    }

    #[test]
    fn host_only_cookies_do_not_leak_to_subdomains() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/");
        jar.store("a=1", &u, &ctx(u.as_str())).unwrap();
        assert!(jar.header_for(&ctx("https://sub.example.test/")).is_none());
    }

    #[test]
    fn domain_cookies_reach_subdomains() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/");
        jar.store("a=1; Domain=example.test", &u, &ctx(u.as_str()))
            .unwrap();
        assert!(jar.header_for(&ctx("https://sub.example.test/")).is_some());
        // But not to a domain that merely ends with the same string.
        assert!(jar.header_for(&ctx("https://notexample.test/")).is_none());
    }

    #[test]
    fn a_site_cannot_set_a_cookie_for_another_domain() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://evil.test/");
        let err = jar
            .store("a=1; Domain=bank.test", &u, &ctx(u.as_str()))
            .unwrap_err();
        assert!(matches!(err, CookieRejected::DomainNotAllowed(_)));
    }

    #[test]
    fn a_site_cannot_set_a_supercookie_on_a_public_suffix() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://shop.co.uk/");
        assert!(jar
            .store("a=1; Domain=co.uk", &u, &ctx(u.as_str()))
            .is_err());
        let u2 = url("https://example.test/");
        assert!(jar
            .store("a=1; Domain=test", &u2, &ctx(u2.as_str()))
            .is_err());
    }

    #[test]
    fn path_matching_follows_the_spec() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/app/");
        jar.store("a=1; Path=/app", &u, &ctx(u.as_str())).unwrap();
        assert!(jar.header_for(&ctx("https://example.test/app")).is_some());
        assert!(jar
            .header_for(&ctx("https://example.test/app/sub"))
            .is_some());
        // `/application` must NOT match `/app`.
        assert!(jar
            .header_for(&ctx("https://example.test/application"))
            .is_none());
    }

    #[test]
    fn secure_cookies_never_go_over_plain_http() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/");
        jar.store("a=1; Secure", &u, &ctx(u.as_str())).unwrap();
        assert!(jar.header_for(&ctx("http://example.test/")).is_none());
        assert!(jar.header_for(&ctx("https://example.test/")).is_some());
    }

    #[test]
    fn third_party_cookies_are_blocked_by_default() {
        let mut jar = CookieJar::new(CookiePolicy::BlockThirdParty);
        let u = url("https://tracker.test/pixel");
        let c = cross_ctx("https://tracker.test/pixel", "https://news.test/article");
        assert_eq!(
            jar.store("id=1", &u, &c).unwrap_err(),
            CookieRejected::ThirdParty
        );
        // The same cookie is fine first-party.
        let same = cross_ctx("https://tracker.test/pixel", "https://tracker.test/");
        assert!(jar.store("id=1", &u, &same).is_ok());
    }

    #[test]
    fn samesite_lax_withholds_on_cross_site_post() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://bank.test/");
        jar.store("session=x", &u, &ctx(u.as_str())).unwrap();

        let mut post = cross_ctx("https://bank.test/transfer", "https://evil.test/");
        post.top_level_navigation = false;
        assert!(
            jar.header_for(&post).is_none(),
            "Lax must not travel on a cross-site POST"
        );

        let nav = cross_ctx("https://bank.test/", "https://evil.test/");
        assert!(
            jar.header_for(&nav).is_some(),
            "Lax travels on top-level navigation"
        );
    }

    #[test]
    fn samesite_strict_withholds_on_any_cross_site_request() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://bank.test/");
        jar.store("session=x; SameSite=Strict", &u, &ctx(u.as_str()))
            .unwrap();
        assert!(jar
            .header_for(&cross_ctx("https://bank.test/", "https://evil.test/"))
            .is_none());
    }

    #[test]
    fn samesite_none_requires_secure() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/");
        assert_eq!(
            jar.store("a=1; SameSite=None", &u, &ctx(u.as_str()))
                .unwrap_err(),
            CookieRejected::SameSiteNoneInsecure
        );
        assert!(jar
            .store("a=1; SameSite=None; Secure", &u, &ctx(u.as_str()))
            .is_ok());
    }

    #[test]
    fn expired_cookies_are_not_sent_and_max_age_zero_deletes() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/");
        jar.store("a=1", &u, &ctx(u.as_str())).unwrap();
        assert!(jar.header_for(&ctx("https://example.test/")).is_some());
        jar.store("a=1; Max-Age=0", &u, &ctx(u.as_str())).unwrap();
        assert!(jar.header_for(&ctx("https://example.test/")).is_none());
    }

    #[test]
    fn max_age_wins_over_expires() {
        let c = parse_set_cookie(
            "a=1; Expires=Wed, 21 Oct 2015 07:28:00 GMT; Max-Age=3600",
            &url("https://example.test/"),
        )
        .unwrap();
        assert!(c.expires.unwrap() > SystemTime::now());
    }

    #[test]
    fn parses_the_three_http_date_formats() {
        let rfc1123 = parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        let asctime = parse_http_date("Sun Nov  6 08:49:37 1994").unwrap();
        assert_eq!(rfc1123, asctime);
        let rfc850 = parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT").unwrap();
        assert_eq!(rfc1123, rfc850);
    }

    #[test]
    fn rejects_garbage_dates_without_panicking() {
        for s in ["", "not a date", "Sun, 99 Xxx 9999 99:99:99", "1994"] {
            assert!(parse_http_date(s).is_none(), "{s:?}");
        }
    }

    #[test]
    fn longest_path_is_sent_first() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/a/b/");
        jar.store("x=root; Path=/", &u, &ctx(u.as_str())).unwrap();
        jar.store("x2=deep; Path=/a/b", &u, &ctx(u.as_str()))
            .unwrap();
        let h = jar.header_for(&ctx("https://example.test/a/b/c")).unwrap();
        assert!(h.starts_with("x2=deep"), "got {h:?}");
    }

    #[test]
    fn session_only_policy_writes_nothing_to_disk() {
        let mut jar = CookieJar::new(CookiePolicy::SessionOnly);
        let u = url("https://example.test/");
        jar.store("a=1; Max-Age=86400", &u, &ctx(u.as_str()))
            .unwrap();
        assert!(jar.export_persistent().is_empty());
        assert!(
            jar.all()[0].is_session(),
            "expiry must be dropped under session-only"
        );
    }

    #[test]
    fn persistent_export_excludes_session_cookies() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let u = url("https://example.test/");
        jar.store("sess=1", &u, &ctx(u.as_str())).unwrap();
        jar.store("keep=1; Max-Age=86400", &u, &ctx(u.as_str()))
            .unwrap();
        let out = jar.export_persistent();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "keep");
    }

    #[test]
    fn clear_by_domain() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        for host in ["https://a.test/", "https://b.test/"] {
            let u = url(host);
            jar.store("x=1", &u, &ctx(host)).unwrap();
        }
        assert_eq!(jar.clear(Some("a.test")), 1);
        assert_eq!(jar.len(), 1);
        assert_eq!(jar.clear(None), 1);
        assert!(jar.is_empty());
    }

    #[test]
    fn per_domain_cap_evicts_least_recently_used() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        jar.max_per_domain = 3;
        let u = url("https://example.test/");
        for i in 0..10 {
            jar.store(&format!("c{i}=1"), &u, &ctx(u.as_str())).unwrap();
        }
        assert_eq!(jar.len(), 3);
    }

    #[test]
    fn registrable_domain_handles_multipart_suffixes() {
        assert_eq!(registrable_domain("www.example.com"), "example.com");
        assert_eq!(registrable_domain("shop.example.co.uk"), "example.co.uk");
        assert_eq!(registrable_domain("example.com"), "example.com");
        assert_eq!(registrable_domain("localhost"), "localhost");
    }

    #[test]
    fn malformed_headers_are_rejected_not_panicked() {
        let u = url("https://example.test/");
        for h in ["", "novalue", "=novalue", ";;;"] {
            assert!(parse_set_cookie(h, &u).is_err(), "{h:?}");
        }
    }

    #[test]
    fn oversized_cookies_are_rejected() {
        let u = url("https://example.test/");
        let big = format!("a={}", "x".repeat(MAX_COOKIE_BYTES + 1));
        assert_eq!(
            parse_set_cookie(&big, &u).unwrap_err(),
            CookieRejected::TooLarge
        );
    }

    #[test]
    fn import_drops_already_expired_entries() {
        let mut jar = CookieJar::new(CookiePolicy::AcceptAll);
        let stale = Cookie {
            name: "old".into(),
            value: "1".into(),
            domain: "example.test".into(),
            path: "/".into(),
            expires: Some(SystemTime::UNIX_EPOCH),
            secure: false,
            http_only: false,
            same_site: SameSite::Lax,
            host_only: true,
            last_access: SystemTime::now(),
            created: SystemTime::now(),
        };
        jar.import(vec![stale]);
        assert!(jar.is_empty());
    }
}
