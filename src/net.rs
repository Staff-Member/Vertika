//! A small blocking HTTP client for source adapters.
//!
//! Requests run on background threads (source jobs and the decode workers),
//! never on the UI thread, so a blocking client keeps things simple: no async
//! runtime is started and nothing runs while the app is idle. Each source gets
//! its own `Http` with its own cookies and request pacing, so one site's
//! sessions or limits never affect another.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ureq::Agent;

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

/// Largest response accepted (a single page image can be tens of MB).
const MAX_BODY: u64 = 64 * 1024 * 1024;

pub struct Http {
    agent: Agent,
    /// The site's cookies. Kept here rather than in ureq's own jar so a
    /// request carries a single `Cookie` header: ureq would add its jar's
    /// header next to one an adapter sets (a session solved in Edge, say),
    /// and servers read the stale first one.
    cookies: Mutex<cookie_store::CookieStore>,
    /// When each cookie was last set (or cleared) by the site, and when each
    /// value a caller passes was first seen: whichever is newer is sent.
    cookie_times: Mutex<CookieTimes>,
    /// Minimum average time between requests to the source's own site (not
    /// its image CDN), like the rate limits in the Keiyoushi extensions.
    min_interval: Duration,
    /// Requests that may go out at once (`PACE_BURST` at most), and when
    /// that was last worked out.
    allowance: Mutex<Option<(f64, Instant)>>,
}

/// Requests a source may make back to back before pacing starts. Opening a
/// series refreshes its chapters, and the chapter clicked right after
/// shouldn't wait out the pause behind that; a long run of requests (a
/// library update) is still spaced by `min_interval`.
const PACE_BURST: f64 = 2.0;

/// Takes one request's token from the bucket at `now`: how long to wait
/// before sending it.
fn take_token(allowance: &mut Option<(f64, Instant)>, interval: Duration, now: Instant) -> Duration {
    let interval = interval.as_secs_f64();
    let (tokens, at) = allowance.unwrap_or((PACE_BURST, now));
    let tokens = (tokens + now.saturating_duration_since(at).as_secs_f64() / interval).min(PACE_BURST) - 1.0;
    *allowance = Some((tokens, now));
    Duration::from_secs_f64((-tokens).max(0.0) * interval)
}

/// Chapters being opened right now. Background work (the library update,
/// downloads) holds its requests back meanwhile, so a chapter clicked during
/// a library check doesn't queue behind it for the site's pacing.
static FOREGROUND: AtomicUsize = AtomicUsize::new(0);

/// The longest background work waits for a chapter that won't finish
/// opening (a site that never answers).
const MAX_YIELD: Duration = Duration::from_secs(30);

/// Background threads holding back for an opening chapter.
static YIELDING: AtomicUsize = AtomicUsize::new(0);

/// Background requests going on now (for the chapter-open log).
static BACKGROUND_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static BACKGROUND: Cell<bool> = const { Cell::new(false) };
    /// This thread is opening something the user asked for (see `Foreground`).
    static FOREGROUND_HERE: Cell<u32> = const { Cell::new(0) };
}

/// Held while a chapter opens (see `FOREGROUND`).
pub struct Foreground(());

impl Foreground {
    /// On the thread that opens it: its requests also skip the site's
    /// pacing (see `Http::pace`).
    pub fn begin() -> Self {
        FOREGROUND.fetch_add(1, Ordering::Relaxed);
        FOREGROUND_HERE.with(|f| f.set(f.get() + 1));
        Foreground(())
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        FOREGROUND.fetch_sub(1, Ordering::Relaxed);
        FOREGROUND_HERE.with(|f| f.set(f.get().saturating_sub(1)));
    }
}

/// Runs two requests to the same site: at the same time for something the user
/// asked for (see `Foreground`), else one after the other.
pub fn both<A, B: Send>(a: impl FnOnce() -> A, b: impl FnOnce() -> B + Send) -> (A, B) {
    if FOREGROUND_HERE.with(Cell::get) == 0 {
        return (a(), b());
    }
    std::thread::scope(|s| {
        let b = s.spawn(|| {
            let _foreground = Foreground::begin();
            b()
        });
        let a = a();
        (a, b.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
    })
}

/// Marks this thread's requests as background work, which waits while a
/// chapter opens.
pub fn background_thread() {
    BACKGROUND.with(|b| b.set(true));
}

/// On a background thread, waits until no chapter is opening.
fn yield_to_foreground() {
    if !BACKGROUND.with(Cell::get) || FOREGROUND.load(Ordering::Relaxed) == 0 {
        return;
    }
    let started = Instant::now();
    YIELDING.fetch_add(1, Ordering::Relaxed);
    while FOREGROUND.load(Ordering::Relaxed) > 0 && started.elapsed() < MAX_YIELD {
        std::thread::sleep(Duration::from_millis(50));
    }
    YIELDING.fetch_sub(1, Ordering::Relaxed);
    crate::app::trace(format_args!("background request waited {} ms for a chapter to open", started.elapsed().as_millis()));
}

/// Background requests going on now, and background threads holding back
/// for an opening chapter (for the chapter-open log).
pub fn background_load() -> (usize, usize) {
    (BACKGROUND_IN_FLIGHT.load(Ordering::Relaxed), YIELDING.load(Ordering::Relaxed))
}

#[derive(Debug)]
pub enum NetError {
    /// An error status, and the URL.
    Status(u16, String),
    /// A Cloudflare challenge page instead of the content (the host).
    Blocked(String),
    /// Non-TLS data (such as a router/ISP filter redirect) came back on an HTTPS port (the host).
    Intercepted(String),
    /// No connection to the host: offline, DNS, refused (the host).
    Unreachable(String),
    /// The host took too long (the host).
    Timeout(String),
    Other(String),
}

/// "example.com" from "https://example.com/a/b".
/// When a site last set each cookie, and when each caller-given cookie
/// value was first seen (see `Http::call`).
#[derive(Default)]
struct CookieTimes {
    set_at: std::collections::HashMap<String, Instant>,
    manual_seen: std::collections::HashMap<(String, String), Instant>,
}

impl CookieTimes {
    fn first_seen(&mut self, name: &str, value: &str) -> Instant {
        // Values change only when a session is solved again; a long-running
        // copy still never holds more than a few hundred.
        if self.manual_seen.len() > 512 {
            self.manual_seen.clear();
        }
        *self.manual_seen.entry((name.to_owned(), value.to_owned())).or_insert_with(Instant::now)
    }
}

/// Whether two hosts belong to the same site (the same last two labels:
/// `www.webtoons.com` and `m.webtoons.com`).
fn same_site(a: &str, b: &str) -> bool {
    let tail = |h: &str| {
        let h = h.rsplit_once(':').filter(|(_, p)| p.bytes().all(|c| c.is_ascii_digit())).map_or(h, |(h, _)| h);
        let parts: Vec<&str> = h.rsplit('.').take(3).collect();
        match parts.as_slice() {
            [tld, sld, reg]
                if tld.len() == 2
                    && matches!(sld.to_ascii_lowercase().as_str(), "co" | "com" | "net" | "org" | "gov" | "edu" | "ac") =>
            {
                format!("{reg}.{sld}.{tld}").to_ascii_lowercase()
            }
            [tld, name, ..] => format!("{name}.{tld}").to_ascii_lowercase(),
            _ => h.to_ascii_lowercase(),
        }
    };
    tail(a) == tail(b)
}

/// `href` as a path on `base`'s site (`/series/x?y`), for use as a key:
/// written relative or absolute, over http or https, with or without `www.`.
/// A link to any other host stays a full URL.
pub fn site_path(base: &str, href: &str) -> String {
    let abs = absolute(base, href);
    let bare = |h: &str| {
        let h = h.to_ascii_lowercase();
        h.strip_prefix("www.").map(str::to_owned).unwrap_or(h)
    };
    let host = host_of(&abs);
    if bare(host) != bare(host_of(base)) {
        return abs;
    }
    let rest = abs.split_once("://").map_or(abs.as_str(), |(_, r)| r);
    let path = &rest[host.len()..];
    // The site's own base path (a site living under `/en`, say) is kept as
    // it was: only scheme and host are taken off.
    if path.is_empty() { "/".to_owned() } else { path.to_owned() }
}

pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Status(code, url) => {
                let host = host_of(url);
                match code {
                    404 | 410 => write!(f, "not found on {host} (it may have been removed or moved)"),
                    401 | 403 => write!(f, "{host} refused the request (HTTP {code})"),
                    429 => write!(f, "{host} is limiting requests; try again in a minute"),
                    500.. => write!(f, "{host} is having problems (HTTP {code}); try again later"),
                    _ => write!(f, "HTTP {code} from {host}"),
                }
            }
            NetError::Blocked(host) => {
                write!(f, "{host} is showing a Cloudflare check that Vertika can't pass; try again later")
            }
            NetError::Intercepted(host) => {
                write!(f, "HTTPS to {host} was intercepted (likely blocked by a router/ISP filter or proxy)")
            }
            NetError::Unreachable(host) => write!(f, "can't reach {host}; check your internet connection"),
            NetError::Timeout(host) => write!(f, "{host} didn't answer in time; try again"),
            NetError::Other(e) => f.write_str(e),
        }
    }
}

impl NetError {
    /// A connection-level failure, named by the host it was for.
    fn from_ureq(e: ureq::Error, url: &str) -> Self {
        let host = host_of(url).to_owned();
        match e {
            ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => NetError::Unreachable(host),
            ureq::Error::Io(ref io)
                if matches!(
                    io.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::NotConnected
                        | std::io::ErrorKind::NetworkUnreachable
                        | std::io::ErrorKind::HostUnreachable
                ) =>
            {
                NetError::Unreachable(host)
            }
            ureq::Error::Io(ref io) if io.kind() == std::io::ErrorKind::TimedOut => NetError::Timeout(host),
            ureq::Error::Timeout(_) => NetError::Timeout(host),
            e if e.to_string().contains("InvalidContentType") => NetError::Intercepted(host),
            e => NetError::Other(format!("{host}: {e}")),
        }
    }
}

impl std::error::Error for NetError {}

impl From<ureq::Error> for NetError {
    fn from(e: ureq::Error) -> Self {
        NetError::Other(e.to_string())
    }
}

pub type NetResult<T> = Result<T, NetError>;

thread_local! {
    /// The last page or API response fetched on this thread, for reports
    /// when an adapter can't make sense of it (see `health`).
    static LAST_RESPONSE: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

/// The last (URL, body) fetched as text on this thread.
pub fn last_response() -> Option<(String, String)> {
    LAST_RESPONSE.with(|l| l.borrow().clone())
}

/// Cap retained response text for breakage reports (matches `health::MAX_SNAPSHOT`).
const MAX_LAST_RESPONSE: usize = 2 << 20;

impl Http {
    pub fn new(min_interval: Duration) -> Self {
        let agent: Agent = Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(60)))
            .max_idle_connections_per_host(8)
            .max_idle_connections(16)
            .http_status_as_error(false)
            // Redirects are followed in `call` so their cookies are kept.
            .max_redirects(0)
            .build()
            .into();
        Self {
            agent,
            cookies: Mutex::new(cookie_store::CookieStore::default()),
            cookie_times: Mutex::default(),
            min_interval,
            allowance: Mutex::new(None),
        }
    }

    fn pace(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        // A token bucket: one request per `min_interval` on average. The
        // token is taken at once (the count may go below zero) and the wait
        // happens after the lock is let go, so requests go out in the order
        // they asked, each one interval after the last.
        let wait = take_token(&mut self.allowance.lock().unwrap(), self.min_interval, Instant::now());
        // What the user clicked goes at once, as in a browser (which sends a
        // site far more than this for one chapter); its token is still taken,
        // so the background work after it (library checks, preloading, the
        // bulk traffic the pacing is for) waits for it instead.
        if !wait.is_zero() && FOREGROUND_HERE.with(Cell::get) == 0 {
            std::thread::sleep(wait);
        }
    }

    fn fetch(&self, url: &str, headers: &[(&str, &str)], paced: bool, limit: Option<u64>) -> NetResult<Vec<u8>> {
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("VERTIKA_FAKE_NET") {
            return fake_fetch(std::path::Path::new(&dir), url, limit);
        }
        let sanitized;
        let url = if needs_sanitize(url) {
            sanitized = sanitize_url(url);
            &sanitized
        } else {
            url
        };
        yield_to_foreground();
        let background = BACKGROUND.with(Cell::get);
        let log = crate::open_log::active();
        let asked = Instant::now();
        if paced {
            self.pace();
        }
        let paced_for = asked.elapsed();
        let others = BACKGROUND_IN_FLIGHT.load(Ordering::Relaxed);
        if background {
            BACKGROUND_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        }
        let mut attempts = Vec::new();
        let result = self.send(url, headers, limit, log.then_some(&mut attempts));
        if background {
            BACKGROUND_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
        }
        if log {
            crate::open_log::took(asked, || {
                let what = if limit.is_some() { "GET first bytes of" } else { "GET" };
                let mut line = format!("{what} {}", crate::open_log::short_url(url));
                if paced {
                    line += &format!(" · waited {} ms for the site's pacing", paced_for.as_millis());
                }
                if others > 0 {
                    line += &format!(" · {others} background requests in flight");
                }
                format!("{line} · {}", attempts.join("; "))
            });
        }
        result
    }

    /// The request itself (with one retry); `log` gets each attempt's
    /// timing when an opening is being recorded.
    fn send(&self, url: &str, headers: &[(&str, &str)], limit: Option<u64>, mut log: Option<&mut Vec<String>>) -> NetResult<Vec<u8>> {
        let mut last_err = None;
        // One retry for transient failures (timeouts, resets, 5xx).
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(500));
            }
            let sent = Instant::now();
            let mut note = |text: String| {
                if let Some(log) = log.as_mut() {
                    log.push(text);
                }
            };
            match self.call(url, headers, limit) {
                Ok(mut resp) => {
                    let answered = sent.elapsed();
                    let status = resp.status().as_u16();
                    let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                    if (status == 403 || status == 503)
                        && (!header("cf-mitigated").is_empty()
                            || header("server").eq_ignore_ascii_case("cloudflare")
                                && header("content-type").starts_with("text/html"))
                    {
                        note(format!("Cloudflare check (HTTP {status}) after {} ms", answered.as_millis()));
                        return Err(NetError::Blocked(host_of(url).to_owned()));
                    }
                    if status >= 400 {
                        note(format!("HTTP {status} after {} ms", answered.as_millis()));
                        if status >= 500 {
                            last_err = Some(NetError::Status(status, url.to_owned()));
                            continue;
                        }
                        return Err(NetError::Status(status, url.to_owned()));
                    }
                    let body = resp.body_mut();
                    let read = Instant::now();
                    let bytes = match limit {
                        // Servers that ignore Range send everything; stop
                        // reading after `n` bytes either way.
                        Some(n) => {
                            let cap = n.min(MAX_BODY);
                            let mut buf = Vec::with_capacity(cap.min(64 * 1024) as usize);
                            std::io::Read::read_to_end(&mut std::io::Read::take(body.as_reader(), cap), &mut buf)
                                .map(|_| buf)
                                .map_err(|e| match e.kind() {
                                    std::io::ErrorKind::TimedOut => NetError::Timeout(host_of(url).to_owned()),
                                    std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                                    | std::io::ErrorKind::UnexpectedEof => NetError::Unreachable(host_of(url).to_owned()),
                                    _ => NetError::Other(e.to_string()),
                                })
                        }
                        None => body
                            .with_config()
                            .limit(MAX_BODY)
                            .read_to_vec()
                            .map_err(|e| NetError::from_ureq(e, url)),
                    };
                    match bytes {
                        Ok(b) => {
                            note(format!(
                                "HTTP {status}, first byte after {} ms, body {} in {} ms",
                                answered.as_millis(),
                                crate::open_log::size(b.len()),
                                read.elapsed().as_millis()
                            ));
                            return Ok(b);
                        }
                        Err(e) => {
                            note(format!("HTTP {status} after {} ms, body failed after {} ms: {e}", answered.as_millis(), read.elapsed().as_millis()));
                            if matches!(e, NetError::Intercepted(_)) {
                                return Err(e);
                            }
                            last_err = Some(e);
                            continue;
                        }
                    }
                }
                Err(e) => {
                    let e = NetError::from_ureq(e, url);
                    note(format!("failed after {} ms: {e}", sent.elapsed().as_millis()));
                    if matches!(e, NetError::Intercepted(_)) {
                        return Err(e);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap())
    }

    /// A GET with the site's cookies, following redirects (as ureq would)
    /// and keeping the cookies each response sets. Every request carries one
    /// `Cookie` header: the jar's cookies, overridden by any the caller
    /// passes (those only go to the caller's own site, not a redirect away).
    fn call(&self, url: &str, headers: &[(&str, &str)], limit: Option<u64>) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        const MAX_REDIRECTS: usize = 10;
        let manual: Vec<(&str, &str)> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .flat_map(|(_, v)| v.split(';'))
            .filter_map(|p| p.trim().split_once('=').map(|(n, v)| (n.trim(), v.trim())))
            .filter(|(n, _)| !n.is_empty())
            .collect();
        // The first time each caller-given value turns up: a fresh session
        // from Edge is new, a session passed on every request is not.
        let manual_since: Vec<Instant> = {
            let mut times = self.cookie_times.lock().unwrap();
            manual.iter().map(|(n, v)| times.first_seen(n, v)).collect()
        };
        let mut current = url.to_owned();
        for hop in 0..=MAX_REDIRECTS {
            let parsed = url::Url::parse(&current).ok();
            let own_site = same_site(host_of(&current), host_of(url));
            let mut req = self.agent.get(&current);
            for (k, v) in headers {
                // Credentials stay with the caller's own site, as ureq's own
                // redirects did.
                let private = k.eq_ignore_ascii_case("cookie") || (!own_site && k.eq_ignore_ascii_case("authorization"));
                if !private {
                    req = req.header(*k, *v);
                }
            }
            if let Some(n) = limit {
                req = req.header("Range", format!("bytes=0-{}", n.saturating_sub(1)));
            }
            let mut pairs: Vec<(String, String)> = parsed.as_ref().map_or_else(Vec::new, |u| {
                self.cookies.lock().unwrap().get_request_values(u).map(|(n, v)| (n.to_owned(), v.to_owned())).collect()
            });
            if own_site {
                let times = self.cookie_times.lock().unwrap();
                for ((n, v), since) in manual.iter().zip(&manual_since) {
                    // The site set or cleared this cookie after the caller's
                    // value appeared (a rotated `cf_clearance`, say): the
                    // site's newer state stands, whatever the caller holds.
                    if times.set_at.get(*n).is_some_and(|set| set > since) {
                        continue;
                    }
                    match pairs.iter_mut().find(|(pn, _)| pn == n) {
                        Some(p) => p.1 = (*v).to_owned(),
                        None => pairs.push(((*n).to_owned(), (*v).to_owned())),
                    }
                }
            }
            if !pairs.is_empty() {
                let joined = pairs.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
                req = req.header("Cookie", joined);
            }
            let resp = req.call()?;
            if let Some(u) = &parsed {
                let mut jar = self.cookies.lock().unwrap();
                let mut times = self.cookie_times.lock().unwrap();
                let now = Instant::now();
                for h in resp.headers().get_all("set-cookie") {
                    if let Ok(s) = h.to_str() {
                        if let Some((name, _)) = s.split(';').next().and_then(|kv| kv.split_once('=')) {
                            let name = name.trim();
                            if !name.is_empty() {
                                times.set_at.insert(name.to_owned(), now);
                            }
                        }
                        let _ = jar.parse(s, u);
                    }
                }
            }
            let status = resp.status().as_u16();
            let location = resp.headers().get("location").and_then(|v| v.to_str().ok());
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(next) = location.and_then(|l| parsed.as_ref()?.join(l).ok())
            {
                if hop == MAX_REDIRECTS {
                    return Err(ureq::Error::TooManyRedirects);
                }
                current = next.to_string();
                continue;
            }
            return Ok(resp);
        }
        Err(ureq::Error::TooManyRedirects)
    }

    /// A page or API response from the source's site.
    pub fn text(&self, url: &str, headers: &[(&str, &str)]) -> NetResult<String> {
        let bytes = self.fetch(url, headers, true, None)?;
        let text = String::from_utf8(bytes).map_err(|e| NetError::Other(e.to_string()))?;
        let snap = if text.len() > MAX_LAST_RESPONSE {
            let end = (0..=MAX_LAST_RESPONSE).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
            text[..end].to_owned()
        } else {
            text.clone()
        };
        LAST_RESPONSE.with(|l| *l.borrow_mut() = Some((url.to_owned(), snap)));
        Ok(text)
    }

    /// An image (not paced: images usually come from a CDN). With `limit`,
    /// only the first bytes (enough to read the image's size).
    pub fn bytes(&self, url: &str, headers: &[(&str, &str)], limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.fetch(url, headers, false, limit)
    }
}

/// Debug builds only: answers requests from recorded files, named by the
/// URL with every character but letters and digits replaced by `_`, so the
/// UI can be tested without reaching the sites.
#[cfg(debug_assertions)]
fn fake_fetch(dir: &std::path::Path, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
    let name: String = url.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    std::thread::sleep(Duration::from_millis(300));
    let mut bytes = std::fs::read(dir.join(name)).map_err(|_| NetError::Status(404, url.to_owned()))?;
    if let Some(n) = limit {
        bytes.truncate(n as usize);
    }
    Ok(bytes)
}

/// Resolves `href` against `base` (absolute URLs pass through).
pub fn absolute(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_owned();
    }
    if let Some(rest) = href.strip_prefix("//") {
        return format!("https://{rest}");
    }
    let base_no_qf = base.split(['?', '#']).next().unwrap_or(base);
    let origin_end = base_no_qf
        .find("://")
        .and_then(|i| base_no_qf[i + 3..].find('/').map(|j| i + 3 + j))
        .unwrap_or(base_no_qf.len());
    if href.starts_with('?') {
        format!("{base_no_qf}{href}")
    } else if href.starts_with('/') {
        format!("{}{href}", &base_no_qf[..origin_end])
    } else {
        let dir_end = base_no_qf.rfind('/').filter(|&i| i >= origin_end).unwrap_or(origin_end);
        format!("{}/{href}", &base_no_qf[..dir_end])
    }
}

#[cfg(test)]
mod site_path_tests {
    use super::site_path;

    #[test]
    fn site_paths() {
        let base = "https://manhuaplus.org";
        assert_eq!(site_path(base, "/manga/x/"), "/manga/x/");
        assert_eq!(site_path(base, "https://manhuaplus.org/manga/x/"), "/manga/x/");
        assert_eq!(site_path(base, "http://www.manhuaplus.org/manga/x/?p=2"), "/manga/x/?p=2");
        assert_eq!(site_path(base, "https://manhuaplus.org"), "/");
        assert_eq!(site_path(base, "https://other.site/manga/x"), "https://other.site/manga/x");
        assert_eq!(site_path("https://www.webtoons.com", "https://www.webtoons.com/en/a/b/list?title_no=1"), "/en/a/b/list?title_no=1");
    }
}

fn needs_sanitize(url: &str) -> bool {
    url.bytes().any(|b| {
        b <= 0x20 || b >= 0x7F || matches!(b, b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}')
    })
}

/// Sanitizes a URL for HTTP requests, percent-encoding characters that `ureq` / `http::Uri`
/// rejects (spaces, non-ASCII UTF-8 bytes, and unsafe ASCII characters).
pub fn sanitize_url(url: &str) -> String {
    if !needs_sanitize(url) {
        return url.to_owned();
    }
    let mut out = String::with_capacity(url.len() + 16);
    for b in url.bytes() {
        if b <= 0x20 || b >= 0x7F || matches!(b, b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}') {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Percent-encodes a query or path component.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_run_together_only_for_a_click() {
        let here = std::thread::current().id();
        let run = || both(|| (), || (std::thread::current().id(), FOREGROUND_HERE.with(Cell::get)));
        assert_eq!(run().1, (here, 0));
        let _foreground = Foreground::begin();
        let (thread, foreground) = run().1;
        assert!(thread != here && foreground == 1);
    }

    #[test]
    fn resolves_urls() {
        let base = "https://example.com/a/b.html";
        assert_eq!(absolute(base, "/x"), "https://example.com/x");
        assert_eq!(absolute(base, "y"), "https://example.com/a/y");
        assert_eq!(absolute(base, "//cdn.example.com/z"), "https://cdn.example.com/z");
        assert_eq!(absolute("https://example.com", "/x"), "https://example.com/x");
        assert_eq!(encode("one piece&"), "one%20piece%26");
        assert_eq!(
            sanitize_url("https://media.qimanga.com/file/00 SpearD-6-Cred.webp"),
            "https://media.qimanga.com/file/00%20SpearD-6-Cred.webp"
        );
    }

    #[test]
    fn pacing_allows_a_short_burst() {
        let http = Http::new(Duration::from_millis(100));
        let t = Instant::now();
        http.pace();
        http.pace();
        assert!(t.elapsed() < Duration::from_millis(50));
        http.pace();
        assert!(t.elapsed() >= Duration::from_millis(90));
        http.pace();
        assert!(t.elapsed() >= Duration::from_millis(190));
    }

    #[test]
    fn waiting_requests_queue_in_order() {
        // Two threads at once with no tokens left: one goes after one
        // interval, the other after two, and neither holds the lock while
        // it waits.
        let interval = Duration::from_millis(100);
        let now = Instant::now();
        let mut allowance = Some((0.0, now));
        assert_eq!(take_token(&mut allowance, interval, now), interval);
        assert_eq!(take_token(&mut allowance, interval, now), 2 * interval);
        // Idle for long enough, the burst comes back.
        let later = now + 10 * interval;
        assert!(take_token(&mut allowance, interval, later).is_zero());
        assert!(take_token(&mut allowance, interval, later).is_zero());
        assert_eq!(take_token(&mut allowance, interval, later), interval);
    }

    #[test]
    fn a_chapter_being_opened_skips_the_pacing() {
        let http = Http::new(Duration::from_millis(200));
        // The burst, then the bucket is empty: a request would wait.
        http.pace();
        http.pace();
        let t = Instant::now();
        {
            let _fg = Foreground::begin();
            http.pace();
            http.pace();
        }
        assert!(t.elapsed() < Duration::from_millis(50), "foreground waited");
        // Its tokens were still taken: what comes after waits for them.
        let t = Instant::now();
        http.pace();
        assert!(t.elapsed() >= Duration::from_millis(500));
    }

    #[test]
    fn background_requests_wait_for_a_chapter() {
        let fg = Foreground::begin();
        let waited = std::thread::spawn(|| {
            background_thread();
            let t = Instant::now();
            yield_to_foreground();
            t.elapsed()
        });
        std::thread::sleep(Duration::from_millis(200));
        drop(fg);
        assert!(waited.join().unwrap() >= Duration::from_millis(150));
        // Foreground threads never wait.
        let _fg = Foreground::begin();
        let t = Instant::now();
        yield_to_foreground();
        assert!(t.elapsed() < Duration::from_millis(20));
    }

    #[test]
    fn errors_name_the_site() {
        assert_eq!(host_of("https://asuracomic.net/series/x?y=1"), "asuracomic.net");
        let e = NetError::Status(404, "https://flamecomics.xyz/series/1".into());
        assert_eq!(e.to_string(), "not found on flamecomics.xyz (it may have been removed or moved)");
        assert!(NetError::Status(503, "https://a.b/c".into()).to_string().starts_with("a.b is having problems"));
        assert!(NetError::Unreachable("a.b".into()).to_string().contains("internet connection"));
        let io_err = std::io::Error::new(std::io::ErrorKind::InvalidData, "received corrupt message of type InvalidContentType");
        let intercepted = NetError::from_ureq(ureq::Error::Io(io_err), "https://stonescape.xyz/manga/x");
        assert!(matches!(intercepted, NetError::Intercepted(ref h) if h == "stonescape.xyz"));
        assert!(intercepted.to_string().contains("router/ISP filter or proxy"));
    }
}
