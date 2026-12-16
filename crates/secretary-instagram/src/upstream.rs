//! Everything that leaves the machine.
//!
//! - **API** (`storyview.yodams.com/api/v1/*`): one request at a time with a minimum spacing
//!   (env, default and floor 1000 ms). 429 and 5xx are retried with exponential backoff plus
//!   jitter, honouring `Retry-After`; when the retries run out on a 429 the service refuses to
//!   call the backend again until the `Retry-After` (or a default) has passed, and the client
//!   gets a clean `429 rate_limited`. A background request (`api_get_low`) gives way to the
//!   owner's, but only for `yield_max`, and the gate is never held across a retry's wait: the
//!   owner never waits behind a refresh that is only sitting out a `Retry-After`.
//! - **Media** (Instagram CDN): only `*.cdninstagram.com` and `*.fbcdn.net`, https, no
//!   redirects, a small concurrency and a spacing of its own (a CDN is not the rate-limited
//!   API; one request per second would make a profile page take a minute). Streams to a file
//!   and enforces a size limit while it goes.

use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::Instant;

use crate::media::{allowed_cdn_url, ctype_from_url};

#[derive(Debug, Clone)]
pub struct UpstreamConfig {
    /// `https://storyview.yodams.com` (tests: the mock server).
    pub base: String,
    /// Tests only: serve `https://<allowlisted host>/<rest>` from `<override>/<host>/<rest>`.
    pub media_base_override: Option<String>,
    pub timeout: Duration,
    /// A media download as a whole (a video takes longer than an API answer).
    pub media_timeout: Duration,
    pub api_interval: Duration,
    pub media_interval: Duration,
    pub media_concurrency: usize,
    pub user_agent: String,
    /// Retries after the first attempt, for 429 and 5xx on the API.
    pub max_retries: u32,
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    /// How long to refuse the backend after a 429 with no usable `Retry-After`.
    pub default_block: Duration,
    /// How long a background request gives way to the owner's requests before asking anyway. Long
    /// enough that an owner reloading a page keeps the lane, short enough that a refresh is not
    /// held off the wire for ever (IGB-02).
    pub yield_max: Duration,
    pub max_image_bytes: u64,
    pub max_video_bytes: u64,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        UpstreamConfig {
            base: instarust_core::BASE_URL.to_string(),
            media_base_override: None,
            timeout: Duration::from_secs(30),
            media_timeout: Duration::from_secs(300),
            api_interval: Duration::from_millis(1000),
            media_interval: Duration::from_millis(250),
            media_concurrency: 2,
            user_agent: "InstaRust/0.1.0".into(),
            max_retries: 2,
            backoff_base: Duration::from_secs(2),
            backoff_cap: Duration::from_secs(30),
            default_block: Duration::from_secs(60),
            yield_max: Duration::from_secs(5),
            max_image_bytes: 32 * 1024 * 1024,
            max_video_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    /// The backend refused (after the retries) or is being left alone; seconds to wait.
    #[error("rate limited, retry after {0}s")]
    RateLimited(u64),
    /// A 4xx/5xx from upstream that is not worth retrying (or ran out of retries).
    #[error("upstream status {0}")]
    Status(u16),
    #[error("upstream unreachable")]
    Network,
    #[error("upstream body too large")]
    TooLarge,
    #[error("host not allowed")]
    Forbidden,
    #[error("upstream sent something that is not an image or video")]
    NotMedia,
}

struct Limiter {
    next: Mutex<Instant>,
    interval: Duration,
}

impl Limiter {
    fn new(interval: Duration) -> Limiter {
        Limiter {
            next: Mutex::new(Instant::now()),
            interval,
        }
    }

    /// Wait for this caller's slot (slots are `interval` apart).
    async fn wait(&self) {
        let at = {
            let mut next = self.next.lock().await;
            let at = (*next).max(Instant::now());
            *next = at + self.interval;
            at
        };
        tokio::time::sleep_until(at).await;
    }
}

pub struct Upstream {
    cfg: UpstreamConfig,
    http: reqwest::Client,
    /// Earliest start of the next API request; held across one request and its body, so there is
    /// never more than one in flight. Never held across a retry's wait (IGB-01).
    api_gate: Mutex<Instant>,
    blocked_until: std::sync::Mutex<Option<Instant>>,
    media_limiter: Limiter,
    media_slots: Semaphore,
    /// Requests from the owner that are waiting for (or holding) the API gate; the warmer yields
    /// to them, for `yield_max` at most.
    users_waiting: AtomicUsize,
    pub api_requests: AtomicU64,
}

const MAX_JSON: usize = 8 * 1024 * 1024;

/// How often a background request looks to see whether the owner is done.
const YIELD_STEP: Duration = Duration::from_millis(100);

fn jitter_ms(max: u64) -> u64 {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() || max == 0 {
        return 0;
    }
    u64::from_le_bytes(b) % max
}

/// `Retry-After` in seconds (the delta form; an HTTP date is treated as absent).
fn retry_after(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

impl Upstream {
    pub fn new(cfg: UpstreamConfig) -> anyhow::Result<Upstream> {
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(cfg.user_agent.clone())
            .build()?;
        Ok(Upstream {
            api_gate: Mutex::new(Instant::now()),
            blocked_until: std::sync::Mutex::new(None),
            media_limiter: Limiter::new(cfg.media_interval),
            media_slots: Semaphore::new(cfg.media_concurrency.max(1)),
            users_waiting: AtomicUsize::new(0),
            api_requests: AtomicU64::new(0),
            cfg,
            http,
        })
    }

    /// Seconds left of a block set by an earlier 429.
    pub fn blocked_for(&self) -> Option<u64> {
        let g = self.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
        let until = (*g)?;
        let now = Instant::now();
        (until > now).then(|| (until - now).as_secs() + 1)
    }

    fn block(&self, secs: u64) {
        let mut g = self.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(Instant::now() + Duration::from_secs(secs));
    }

    /// `GET <base><path_and_query>` for the owner, the body as text. Owner requests go first:
    /// the background warmer (`api_get_low`) waits until none is pending.
    pub async fn api_get(&self, path_and_query: &str) -> Result<String, UpstreamError> {
        struct Pending<'a>(&'a AtomicUsize);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.users_waiting.fetch_add(1, Ordering::SeqCst);
        let _pending = Pending(&self.users_waiting);
        self.api_get_inner(path_and_query).await
    }

    /// The same request for the background warmer: yields to any owner request, and shares the one
    /// gate, spacing, backoff and 429 block. The yielding has a deadline: an owner who keeps
    /// reloading a page must not hold a refresh off the wire for ever, and a refresh that never
    /// asks is a refresh that never ends (IGB-02).
    pub async fn api_get_low(&self, path_and_query: &str) -> Result<String, UpstreamError> {
        let until = Instant::now() + self.cfg.yield_max;
        while self.users_waiting.load(Ordering::SeqCst) > 0 && Instant::now() < until {
            tokio::time::sleep(YIELD_STEP).await;
        }
        self.api_get_inner(path_and_query).await
    }

    /// How long a media download may take: a `.part` file older than this belongs to no request.
    pub fn media_timeout(&self) -> Duration {
        self.cfg.media_timeout
    }

    /// The request, and one log line with how long it took (the queue for the gate included):
    /// the backend is what makes a page slow, and the request log has only the route.
    async fn api_get_inner(&self, path_and_query: &str) -> Result<String, UpstreamError> {
        let started = Instant::now();
        let mut attempts = 0u32;
        let r = self.api_call(path_and_query, &mut attempts).await;
        // The path without the account or the cursor: `/api/v1/users/{u}/bundle` -> `users/bundle`.
        let parts: Vec<&str> = path_and_query
            .split('?')
            .next()
            .unwrap_or("")
            .trim_start_matches("/api/v1/")
            .split('/')
            .collect();
        let kind: Vec<&str> = match parts.as_slice() {
            ["users", _, rest @ ..] => std::iter::once("users")
                .chain(rest.iter().copied())
                .collect(),
            _ => parts,
        };
        let ms = started.elapsed().as_millis() as u64;
        match &r {
            Ok(_) => tracing::info!(kind = kind.join("/"), ms, attempts, "instagram backend"),
            Err(e) => {
                tracing::warn!(kind = kind.join("/"), ms, attempts, error = %e, "instagram backend")
            }
        }
        r
    }

    async fn api_call(
        &self,
        path_and_query: &str,
        sent_count: &mut u32,
    ) -> Result<String, UpstreamError> {
        if let Some(s) = self.blocked_for() {
            return Err(UpstreamError::RateLimited(s));
        }
        let url = format!("{}{}", self.cfg.base.trim_end_matches('/'), path_and_query);
        let mut attempt = 0u32;
        loop {
            // One attempt, one holding of the gate: the request and its body, never the wait for
            // the next attempt. An owner request must not queue behind a background refresh that
            // is only sitting out a Retry-After (IGB-01).
            let mut gate = self.api_gate.lock().await;
            // Another caller may have hit a 429 while this one waited for the gate.
            if let Some(s) = self.blocked_for() {
                return Err(UpstreamError::RateLimited(s));
            }
            tokio::time::sleep_until(*gate).await;
            self.api_requests.fetch_add(1, Ordering::Relaxed);
            *sent_count += 1;
            let sent = self
                .http
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await;
            *gate = Instant::now() + self.cfg.api_interval;
            let mut resp = match sent {
                Ok(r) => r,
                Err(_) => return Err(UpstreamError::Network),
            };
            let status = resp.status().as_u16();
            if (200..300).contains(&status) {
                let mut body = Vec::new();
                while let Some(chunk) = resp.chunk().await.map_err(|_| UpstreamError::Network)? {
                    if body.len() + chunk.len() > MAX_JSON {
                        return Err(UpstreamError::TooLarge);
                    }
                    body.extend_from_slice(&chunk);
                }
                return String::from_utf8(body).map_err(|_| UpstreamError::Network);
            }
            let retryable = status == 429 || (500..600).contains(&status);
            if !retryable {
                return Err(UpstreamError::Status(status));
            }
            let hinted = retry_after(&resp);
            if attempt < self.cfg.max_retries {
                let backoff = self.cfg.backoff_base * 2u32.pow(attempt)
                    + Duration::from_millis(jitter_ms(
                        (self.cfg.backoff_base.as_millis() as u64 / 4).max(1),
                    ));
                let wait = match hinted {
                    Some(s) => Duration::from_secs(s),
                    None => backoff,
                };
                // A Retry-After beyond the cap is not waited out inside a request.
                if wait <= self.cfg.backoff_cap {
                    attempt += 1;
                    drop(gate);
                    drop(resp);
                    tokio::time::sleep(wait).await;
                    continue;
                }
            }
            return Err(if status == 429 {
                let secs = hinted.unwrap_or(self.cfg.default_block.as_secs()).max(1);
                self.block(secs);
                UpstreamError::RateLimited(secs)
            } else {
                UpstreamError::Status(status)
            });
        }
    }

    /// Where an allowlisted CDN URL is actually requested.
    fn media_target(&self, cdn: &str) -> Result<String, UpstreamError> {
        let url = allowed_cdn_url(cdn).ok_or(UpstreamError::Forbidden)?;
        match &self.cfg.media_base_override {
            None => Ok(url),
            Some(base) => {
                let u = url::Url::parse(&url).map_err(|_| UpstreamError::Forbidden)?;
                let mut out = format!(
                    "{}/{}{}",
                    base.trim_end_matches('/'),
                    u.host_str().unwrap_or(""),
                    u.path()
                );
                if let Some(q) = u.query() {
                    out.push('?');
                    out.push_str(q);
                }
                Ok(out)
            }
        }
    }

    /// Download an allowlisted CDN URL into `dest`. Returns the content type
    /// (`image/…`/`video/…` only) and the byte count. Whatever the outcome — an error, a timeout,
    /// a caller that gave up and dropped this future — no half-written file is left at `dest`.
    pub async fn media_to_file(
        &self,
        cdn: &str,
        dest: &Path,
    ) -> Result<(&'static str, u64), UpstreamError> {
        let mut part = crate::cache::PartGuard::new(dest.to_path_buf());
        let r = self.media_inner(cdn, dest).await;
        if r.is_ok() {
            // Whose file it is now: the caller moves it to its real name.
            part.disarm();
        }
        r
    }

    async fn media_inner(
        &self,
        cdn: &str,
        dest: &Path,
    ) -> Result<(&'static str, u64), UpstreamError> {
        let target = self.media_target(cdn)?;
        let _slot = self
            .media_slots
            .acquire()
            .await
            .map_err(|_| UpstreamError::Network)?;
        self.media_limiter.wait().await;
        let mut resp = self
            .http
            .get(&target)
            .timeout(self.cfg.media_timeout)
            .header(reqwest::header::ACCEPT, "image/*,video/*;q=0.9,*/*;q=0.5")
            .send()
            .await
            .map_err(|_| UpstreamError::Network)?;
        let status = resp.status().as_u16();
        if status == 429 {
            return Err(UpstreamError::RateLimited(
                retry_after(&resp).unwrap_or(30).max(1),
            ));
        }
        if !resp.status().is_success() {
            return Err(UpstreamError::Status(status));
        }
        let header_ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        // The CDN sometimes answers `binary/octet-stream` or `application/octet-stream` for
        // video; then the path extension decides. Anything else (HTML error pages…) is refused.
        let ctype: &'static str = crate::cache::MEDIA_TYPES
            .iter()
            .find(|(_, t)| *t == header_ctype)
            .map(|(_, t)| *t)
            .or_else(|| {
                (header_ctype.is_empty() || header_ctype.contains("octet-stream"))
                    .then(|| ctype_from_url(cdn))
                    .flatten()
            })
            .ok_or(UpstreamError::NotMedia)?;
        let limit = if ctype.starts_with("video/") {
            self.cfg.max_video_bytes
        } else {
            self.cfg.max_image_bytes
        };
        if resp.content_length().is_some_and(|n| n > limit) {
            return Err(UpstreamError::TooLarge);
        }
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|_| UpstreamError::Network)?;
        let mut written: u64 = 0;
        while let Some(chunk) = resp.chunk().await.map_err(|_| UpstreamError::Network)? {
            written += chunk.len() as u64;
            if written > limit {
                return Err(UpstreamError::TooLarge);
            }
            file.write_all(&chunk)
                .await
                .map_err(|_| UpstreamError::Network)?;
        }
        file.flush().await.map_err(|_| UpstreamError::Network)?;
        if written == 0 {
            return Err(UpstreamError::Network);
        }
        Ok((ctype, written))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn asked(server: &MockServer, p: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == p)
            .count()
    }

    /// A background refresh parks itself in front of the owner's requests so it cannot take the one
    /// gate from them. Two things must follow: an owner request still goes at once, and the parked
    /// refresh asks before long — a refresh that waits for the owner for ever is an account that
    /// stays "refreshing" for ever (IGB-01, IGB-02).
    #[tokio::test]
    async fn an_owner_call_is_not_blocked_by_a_low_call_yielding_to_another_owner() {
        let server = MockServer::start().await;
        for p in ["/api/v1/users/warm/bundle", "/api/v1/users/open/bundle"] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
        }
        let up = Arc::new(
            Upstream::new(UpstreamConfig {
                base: server.uri(),
                api_interval: Duration::from_millis(1),
                yield_max: Duration::from_millis(1_500),
                ..Default::default()
            })
            .unwrap(),
        );
        // An owner request is pending, and the warmer has stopped in front of it.
        up.users_waiting.fetch_add(1, Ordering::SeqCst);
        let low = {
            let up = up.clone();
            tokio::spawn(async move { up.api_get_low("/api/v1/users/warm/bundle").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(asked(&server, "/api/v1/users/warm/bundle").await, 0);

        let t = Instant::now();
        up.api_get("/api/v1/users/open/bundle").await.unwrap();
        let took = t.elapsed();
        assert!(
            took < Duration::from_millis(300),
            "the owner waited behind the parked refresh: {took:?}"
        );
        assert_eq!(
            asked(&server, "/api/v1/users/warm/bundle").await,
            0,
            "the refresh is still parked, and the owner never noticed it"
        );

        // That owner is still pending: the refresh asks anyway once its yield is up.
        let r = tokio::time::timeout(Duration::from_secs(8), low)
            .await
            .expect("the refresh was starved by the owner")
            .expect("the refresh task died");
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(asked(&server, "/api/v1/users/warm/bundle").await, 1);
    }
}
