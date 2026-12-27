//! HTTP fetching with SSRF protection, per-domain pacing, robots.txt handling,
//! redirect validation, and explicit failure classification.

use std::{
    collections::HashMap,
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::Mutex,
    time::Duration,
};

use async_trait::async_trait;
use reqwest::header::{CONTENT_TYPE, LOCATION, RETRY_AFTER};
use thiserror::Error;
use tokio::time::Instant;
use url::Url;

use crate::config::FetchConfig;

const MAX_REDIRECTS: usize = 5;
const ROBOTS_MAX_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub final_url: Url,
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

#[async_trait]
pub trait PageFetcher: Send + Sync {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError>;
}

#[derive(Debug, Error)]
pub enum FetchError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("URL is not a public HTTP(S) target: {0}")]
    ForbiddenTarget(String),
    #[error("host could not be resolved: {0}")]
    DnsResolution(String),
    #[error("robots.txt disallows fetching {url}")]
    RobotsDisallowed { url: String },
    #[error("robots.txt could not be checked: {0}")]
    RobotsUnavailable(String),
    #[error("request failed: {0}")]
    Request(String),
    #[error("response exceeded the configured size limit")]
    TooLarge,
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("invalid redirect: {0}")]
    InvalidRedirect(String),
    #[error("access blocked (HTTP {status}, challenge={challenge})")]
    AccessBlocked { status: u16, challenge: bool },
    #[error("rate limited (retry after {retry_after_seconds:?} seconds)")]
    RateLimited { retry_after_seconds: Option<u64> },
    #[error("unexpected HTTP status {0}")]
    HttpStatus(u16),
}

impl FetchError {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "invalid_url",
            Self::ForbiddenTarget(_) => "forbidden_target",
            Self::DnsResolution(_) => "dns_resolution",
            Self::RobotsDisallowed { .. } => "robots_disallowed",
            Self::RobotsUnavailable(_) => "robots_unavailable",
            Self::Request(_) => "request_failed",
            Self::TooLarge => "response_too_large",
            Self::TooManyRedirects => "too_many_redirects",
            Self::InvalidRedirect(_) => "invalid_redirect",
            Self::AccessBlocked { .. } => "access_blocked",
            Self::RateLimited { .. } => "rate_limited",
            Self::HttpStatus(_) => "http_error",
        }
    }

    pub const fn is_access_blocked(&self) -> bool {
        matches!(
            self,
            Self::ForbiddenTarget(_) | Self::RobotsDisallowed { .. } | Self::AccessBlocked { .. }
        )
    }
}

#[derive(Debug, Clone)]
struct RobotsEntry {
    expires_at: Instant,
    body: Option<String>,
}

#[derive(Debug)]
struct RawResponse {
    final_url: Url,
    status: u16,
    body: String,
    content_type: Option<String>,
    retry_after_seconds: Option<u64>,
    challenge_header: bool,
}

/// Production fetcher over HTTP(S). Redirects, DNS results, and connected peer
/// addresses are checked again so that a public URL cannot redirect or resolve
/// into a private network target.
pub struct HttpFetcher {
    cfg: FetchConfig,
    robots_cache: Mutex<HashMap<String, RobotsEntry>>,
    next_request_at: Mutex<HashMap<String, Instant>>,
}

impl HttpFetcher {
    pub fn new(cfg: FetchConfig) -> Result<Self, FetchError> {
        if cfg.timeout_seconds == 0 {
            return Err(FetchError::InvalidUrl(
                "fetch timeout must be greater than zero".to_owned(),
            ));
        }
        if cfg.max_response_bytes == 0 {
            return Err(FetchError::InvalidUrl(
                "max response size must be greater than zero".to_owned(),
            ));
        }

        Ok(Self {
            cfg,
            robots_cache: Mutex::new(HashMap::new()),
            next_request_at: Mutex::new(HashMap::new()),
        })
    }

    fn fetch_raw<'a>(
        &'a self,
        url: &'a Url,
        max_bytes: usize,
        enforce_robots: bool,
    ) -> Pin<Box<dyn Future<Output = Result<RawResponse, FetchError>> + Send + 'a>> {
        Box::pin(async move {
            let mut current = url.clone();

            for hop in 0..=MAX_REDIRECTS {
                validate_source_url_shape(&current)?;
                if enforce_robots && !self.robots_allows(&current).await? {
                    return Err(FetchError::RobotsDisallowed {
                        url: current.to_string(),
                    });
                }
                let client = self.client_for(&current).await?;
                self.throttle_domain(&current).await;

                let mut response = client
                    .get(current.clone())
                    .send()
                    .await
                    .map_err(|err| FetchError::Request(err.to_string()))?;

                if let Some(peer) = response.remote_addr() {
                    self.ensure_peer_allowed(peer)?;
                }

                let status = response.status();
                let status_code = status.as_u16();
                let headers = response.headers();
                let retry_after_seconds = headers
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok());
                let challenge_header = headers
                    .get("cf-mitigated")
                    .and_then(|value| value.to_str().ok())
                    .map(|value| value.to_ascii_lowercase().contains("challenge"))
                    .unwrap_or(false);
                let content_type = headers
                    .get(CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned);

                if status.is_redirection() {
                    if hop == MAX_REDIRECTS {
                        return Err(FetchError::TooManyRedirects);
                    }
                    let location = headers.get(LOCATION).and_then(|value| value.to_str().ok());
                    let Some(location) = location else {
                        return Err(FetchError::InvalidRedirect(
                            "redirect response has no Location header".to_owned(),
                        ));
                    };
                    current = current.join(location).map_err(|err| {
                        FetchError::InvalidRedirect(format!("invalid redirect target: {err}"))
                    })?;
                    continue;
                }

                if let Some(length) = response.content_length() {
                    if length > max_bytes as u64 {
                        return Err(FetchError::TooLarge);
                    }
                }

                let bytes = read_body_limited(&mut response, max_bytes).await?;

                return Ok(RawResponse {
                    final_url: current,
                    status: status_code,
                    body: String::from_utf8_lossy(&bytes).into_owned(),
                    content_type,
                    retry_after_seconds,
                    challenge_header,
                });
            }

            Err(FetchError::TooManyRedirects)
        })
    }

    async fn robots_allows(&self, url: &Url) -> Result<bool, FetchError> {
        if !self.cfg.respect_robots {
            return Ok(true);
        }

        let origin = url.origin().ascii_serialization();
        if let Some(entry) = self
            .robots_cache
            .lock()
            .expect("robots cache lock poisoned")
            .get(&origin)
            .cloned()
        {
            if entry.expires_at > Instant::now() {
                return Ok(robots_body_allows(
                    entry.body.as_deref(),
                    &self.cfg.robots_agent,
                    url,
                ));
            }
        }

        let mut robots_url = url.clone();
        robots_url.set_path("/robots.txt");
        robots_url.set_query(None);
        robots_url.set_fragment(None);

        let response = match self.fetch_raw(&robots_url, ROBOTS_MAX_BYTES, false).await {
            Ok(response) => response,
            Err(FetchError::Request(message)) => {
                return Err(FetchError::RobotsUnavailable(message));
            }
            Err(FetchError::TooLarge) => {
                return Err(FetchError::RobotsUnavailable(
                    "robots.txt response is too large".to_owned(),
                ));
            }
            Err(err) => return Err(err),
        };

        let body = if (200..300).contains(&response.status) {
            Some(response.body)
        } else if response.status == 429 || response.status >= 500 {
            return Err(FetchError::RobotsUnavailable(format!(
                "robots.txt returned HTTP {}",
                response.status
            )));
        } else {
            // RFC 9309: 4xx other than rate limiting is treated as unavailable,
            // which allows access to otherwise public resources.
            None
        };

        let allowed = robots_body_allows(body.as_deref(), &self.cfg.robots_agent, url);
        let expires_at = Instant::now() + Duration::from_secs(self.cfg.robots_ttl_seconds.max(1));
        self.robots_cache
            .lock()
            .expect("robots cache lock poisoned")
            .insert(origin, RobotsEntry { expires_at, body });
        Ok(allowed)
    }

    async fn throttle_domain(&self, url: &Url) {
        let interval = Duration::from_millis(self.cfg.domain_interval_ms);
        if interval.is_zero() {
            return;
        }
        let Some(host) = url.host_str() else {
            return;
        };
        let host = host.to_ascii_lowercase();

        let scheduled = {
            let now = Instant::now();
            let mut next = self
                .next_request_at
                .lock()
                .expect("domain rate limit lock poisoned");
            let earliest = next.get(&host).copied().unwrap_or(now);
            let scheduled = if earliest > now { earliest } else { now };
            next.insert(host, scheduled + interval);
            scheduled
        };

        if scheduled > Instant::now() {
            tokio::time::sleep_until(scheduled).await;
        }
    }

    /// Resolve the target once, validate every answer, and pin those addresses
    /// into the reqwest client used for this hop. reqwest will not resolve the
    /// hostname again, so DNS rebinding cannot redirect the actual connection.
    /// System proxy environment variables are deliberately ignored: a proxy
    /// would make the validated DNS result unrelated to the connected peer.
    async fn client_for(&self, url: &Url) -> Result<reqwest::Client, FetchError> {
        validate_source_url_shape(url)?;
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::InvalidUrl("URL has no host".to_owned()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| FetchError::InvalidUrl("URL has no port".to_owned()))?;
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|err| FetchError::DnsResolution(format!("{host}: {err}")))?
            .collect();
        if addresses.is_empty() {
            return Err(FetchError::DnsResolution(format!(
                "{host} resolved to no addresses"
            )));
        }
        if !self.cfg.allow_private_hosts {
            for address in &addresses {
                if is_public_ip(address.ip()) {
                    continue;
                }
                return Err(FetchError::ForbiddenTarget(format!(
                    "{host} resolves to non-public address {}",
                    address.ip()
                )));
            }
        }

        let timeout = Duration::from_secs(self.cfg.timeout_seconds);
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .user_agent(self.cfg.user_agent.clone())
            .no_proxy();
        if let Some(url::Host::Domain(domain)) = url.host() {
            builder = builder.resolve_to_addrs(domain, &addresses);
        }
        builder
            .build()
            .map_err(|err| FetchError::Request(err.to_string()))
    }

    fn ensure_peer_allowed(&self, peer: SocketAddr) -> Result<(), FetchError> {
        if self.cfg.allow_private_hosts || is_public_ip(peer.ip()) {
            Ok(())
        } else {
            Err(FetchError::ForbiddenTarget(format!(
                "connection peer is a non-public address: {}",
                peer.ip()
            )))
        }
    }
}

async fn read_body_limited(
    response: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, FetchError> {
    let mut body = Vec::with_capacity(max_bytes.min(64 * 1024));
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| FetchError::Request(err.to_string()))?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(FetchError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[async_trait]
impl PageFetcher for HttpFetcher {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        let raw = self
            .fetch_raw(url, self.cfg.max_response_bytes, true)
            .await?;
        let challenge = raw.challenge_header
            || raw
                .body
                .to_ascii_lowercase()
                .contains("<title>just a moment");

        if challenge {
            return Err(FetchError::AccessBlocked {
                status: raw.status,
                challenge: true,
            });
        }

        match raw.status {
            200..=299 => Ok(FetchedPage {
                final_url: raw.final_url,
                status: raw.status,
                content_type: raw.content_type,
                body: raw.body,
            }),
            401 | 403 => Err(FetchError::AccessBlocked {
                status: raw.status,
                challenge: false,
            }),
            429 => Err(FetchError::RateLimited {
                retry_after_seconds: raw.retry_after_seconds,
            }),
            status => Err(FetchError::HttpStatus(status)),
        }
    }
}

/// Validate syntax and reject credentials, unsupported schemes, missing hosts,
/// and overlong URLs before storing or requesting a source.
pub fn validate_source_url_shape(url: &Url) -> Result<(), FetchError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(FetchError::InvalidUrl(format!(
            "unsupported scheme: {}",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::InvalidUrl(
            "URL credentials are not allowed".to_owned(),
        ));
    }
    if url.host_str().is_none() {
        return Err(FetchError::InvalidUrl("URL has no host".to_owned()));
    }
    if url.as_str().len() > 2_048 {
        return Err(FetchError::InvalidUrl("URL is too long".to_owned()));
    }
    Ok(())
}

/// Validate an operator-supplied URL before storing it as a source. The same
/// URL is fully validated again at fetch/redirect/connect time.
pub async fn validate_source_url(url: &Url, allow_private_hosts: bool) -> Result<(), FetchError> {
    validate_source_url_shape(url)?;
    if allow_private_hosts {
        return Ok(());
    }

    let host = url
        .host_str()
        .ok_or_else(|| FetchError::InvalidUrl("URL has no host".to_owned()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| FetchError::InvalidUrl("URL has no port".to_owned()))?;
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|err| FetchError::DnsResolution(format!("{host}: {err}")))?;
    let mut saw_address = false;
    for address in addresses {
        saw_address = true;
        if !is_public_ip(address.ip()) {
            return Err(FetchError::ForbiddenTarget(format!(
                "{host} resolves to non-public address {}",
                address.ip()
            )));
        }
    }
    if !saw_address {
        return Err(FetchError::DnsResolution(format!(
            "{host} resolved to no addresses"
        )));
    }
    Ok(())
}

fn robots_body_allows(body: Option<&str>, agent: &str, url: &Url) -> bool {
    let Some(body) = body else {
        return true;
    };
    let mut matcher = robotstxt::DefaultMatcher::default();
    matcher.one_agent_allowed_by_robots(body, agent, url.as_str())
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    !matches!(
        u32::from(ip),
        0x0000_0000..=0x00ff_ffff // 0.0.0.0/8
            | 0x0a00_0000..=0x0aff_ffff // 10.0.0.0/8
            | 0x6440_0000..=0x647f_ffff // 100.64.0.0/10 CGNAT
            | 0x7f00_0000..=0x7fff_ffff // loopback
            | 0xa9fe_0000..=0xa9fe_ffff // link-local
            | 0xac10_0000..=0xac1f_ffff // 172.16.0.0/12
            | 0xc000_0000..=0xc000_00ff // 192.0.0.0/24
            | 0xc000_0200..=0xc000_02ff // 192.0.2.0/24 documentation
            | 0xc0a8_0000..=0xc0a8_ffff // 192.168.0.0/16
            | 0xc612_0000..=0xc613_ffff // 198.18.0.0/15 benchmarking
            | 0xc633_6400..=0xc633_64ff // 198.51.100.0/24 documentation
            | 0xcb00_7100..=0xcb00_71ff // 203.0.113.0/24 documentation
            | 0xe000_0000..=0xefff_ffff // multicast
            | 0xf000_0000..=0xffff_ffff // reserved + broadcast
    )
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(ipv4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(ipv4);
    }
    let segments = ip.segments();
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return false;
    }
    // Link-local fe80::/10
    if (segments[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Unique local fc00::/7
    if (segments[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Site-local fec0::/10
    if (segments[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Documentation 2001:db8::/32
    if segments[0] == 0x2001 && segments[1] == 0x0db8 {
        return false;
    }
    // Deprecated IPv4-compatible ::/96 and IPv4-translated
    // ::ffff:0:0:0/96 forms can carry an embedded private IPv4 address in a
    // representation that bypasses the mapped-address check above.
    if segments[0] == 0
        && segments[1] == 0
        && segments[2] == 0
        && segments[3] == 0
        && ((segments[4] == 0 && segments[5] == 0) || (segments[4] == 0xffff && segments[5] == 0))
    {
        return false;
    }
    // NAT64 well-known and local-use prefixes (64:ff9b::/96, 64:ff9b:1::/48).
    if segments[0] == 0x0064 && segments[1] == 0xff9b {
        return false;
    }
    // 6to4 (2002::/16) and Teredo (2001::/32) embed IPv4 and are commonly
    // reachable through transition gateways we cannot audit.
    if segments[0] == 0x2002 {
        return false;
    }
    if segments[0] == 0x2001 && segments[1] == 0x0000 {
        return false;
    }
    // Discard-only 100::/64.
    if segments[0] == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0 {
        return false;
    }
    // Benchmarking 2001:2::/48 and ORCHID/ORCHIDv2 (2001:10::/28,
    // 2001:20::/28).
    if segments[0] == 0x2001
        && (segments[1] == 0x0002
            || (segments[1] & 0xfff0) == 0x0010
            || (segments[1] & 0xfff0) == 0x0020)
    {
        return false;
    }
    // Documentation 3fff::/20.
    if segments[0] == 0x3fff && (segments[1] & 0xf000) == 0 {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_reserved_addresses_are_rejected() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::1",
            "2002:7f00:1::1",
            "2001::1",
            "100::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "3fff::1",
            "::7f00:1",
            "::ffff:0:7f00:1",
        ] {
            assert!(
                !is_public_ip(ip.parse().unwrap()),
                "{ip} should be non-public"
            );
        }
    }

    #[test]
    fn globally_routable_addresses_are_accepted() {
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be public");
        }
    }

    #[test]
    fn robots_rules_are_honored() {
        let url = Url::parse("https://example.test/private/page").unwrap();
        let body = "User-agent: *\nDisallow: /private\n";
        assert!(!robots_body_allows(Some(body), "tgmo", &url));
        assert!(robots_body_allows(None, "tgmo", &url));
    }

    #[test]
    fn source_url_shape_rejects_non_http_and_credentials() {
        for raw in [
            "ftp://example.test/",
            "file:///etc/passwd",
            "https://user:pass@example.test/",
        ] {
            let url = Url::parse(raw).unwrap();
            assert!(validate_source_url_shape(&url).is_err(), "{raw}");
        }
        let url = Url::parse("https://example.test/store").unwrap();
        assert!(validate_source_url_shape(&url).is_ok());
    }

    #[tokio::test]
    async fn private_host_validation_can_be_disabled_only_explicitly() {
        let url = Url::parse("http://127.0.0.1:9/store").unwrap();
        assert!(matches!(
            validate_source_url(&url, false).await,
            Err(FetchError::ForbiddenTarget(_))
        ));
        assert!(validate_source_url(&url, true).await.is_ok());
    }
}
