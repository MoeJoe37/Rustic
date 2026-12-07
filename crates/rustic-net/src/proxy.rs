//! System proxy configuration, bypass matching, HTTP `CONNECT` / SOCKS5
//! codecs, and Proxy Auto-Config (PAC) resolution (`web.proxy`).
//!
//! `rustic-net` owns proxy parsing, bypass rules (`NO_PROXY` / Windows
//! `ProxyOverride` / CIDR / wildcards / `<local>`), PAC helper functions,
//! PAC result parsing (`"PROXY host:port; SOCKS5 host:port; DIRECT"`), and
//! wire codecs for HTTP `CONNECT` tunnels and RFC 1928/1929 SOCKS5 handshakes.
//! Full JavaScript PAC execution plugs in via [`PacScriptRunner`] (backed by
//! `rustic-js` in higher layers), while simple/built-in PAC scripts can also
//! run with [`PacHelpers`].

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use rustic_url::Url;

/// Maximum number of proxy directives returned from a single PAC evaluation.
pub const MAX_PROXY_CHAIN: usize = 16;
/// Maximum number of bypass rules accepted.
pub const MAX_BYPASS_RULES: usize = 256;
/// Maximum PAC script size in bytes (1 MiB).
pub const MAX_PAC_SCRIPT_BYTES: usize = 1024 * 1024;

/// A single resolved route for an outbound request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProxyRoute {
    /// Connect directly to the origin server.
    Direct,
    /// Forward HTTP requests or issue HTTP `CONNECT` via an HTTP proxy.
    Http {
        /// Proxy host (domain or IP literal).
        host: String,
        /// Proxy TCP port.
        port: u16,
    },
    /// Tunnel through a TLS-protected HTTPS proxy.
    Https {
        /// Proxy host (domain or IP literal).
        host: String,
        /// Proxy TCP port.
        port: u16,
    },
    /// Tunnel through a SOCKS5 proxy (RFC 1928).
    Socks5 {
        /// Proxy host (domain or IP literal).
        host: String,
        /// Proxy TCP port.
        port: u16,
    },
}

/// A parsed bypass rule (`NO_PROXY` / system bypass list).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BypassRule {
    /// Match every host (`*`).
    Any,
    /// Match bare hostnames with no dot (`<local>`).
    Local,
    /// Exact host (with optional port).
    Host {
        /// Lowercase ASCII host.
        host: String,
        /// Optional port constraint.
        port: Option<u16>,
    },
    /// Domain suffix match (`.example.com` or `*.example.com`, matching
    /// `example.com` and `sub.example.com`).
    DomainSuffix {
        /// Lowercase suffix without leading dot.
        suffix: String,
        /// Optional port constraint.
        port: Option<u16>,
    },
    /// IPv4 CIDR range (`10.0.0.0/8`).
    Ipv4Cidr {
        /// Masked network address.
        network: u32,
        /// Prefix length `0..=32`.
        prefix: u8,
    },
    /// IPv6 CIDR range (`fd00::/8`).
    Ipv6Cidr {
        /// Masked network address.
        network: u128,
        /// Prefix length `0..=128`.
        prefix: u8,
    },
}

impl BypassRule {
    /// Parse a single bypass entry (e.g. `localhost`, `.corp.example`,
    /// `*.internal:8080`, `10.0.0.0/8`, `fd00::/8`, `<local>`, `*`).
    pub fn parse(raw: &str) -> Option<Self> {
        let entry = raw.trim();
        if entry.is_empty() {
            return None;
        }
        if entry == "*" {
            return Some(Self::Any);
        }
        if entry.eq_ignore_ascii_case("<local>") {
            return Some(Self::Local);
        }
        if let Some((ip_str, prefix_str)) = entry.split_once('/') {
            let prefix: u8 = prefix_str.parse().ok()?;
            if let Ok(v4) = ip_str.parse::<Ipv4Addr>() {
                if prefix <= 32 {
                    let mask = if prefix == 0 {
                        0
                    } else {
                        u32::MAX << (32 - prefix)
                    };
                    return Some(Self::Ipv4Cidr {
                        network: u32::from(v4) & mask,
                        prefix,
                    });
                }
            }
            if let Ok(v6) = ip_str.parse::<Ipv6Addr>() {
                if prefix <= 128 {
                    let mask = if prefix == 0 {
                        0
                    } else {
                        u128::MAX << (128 - prefix)
                    };
                    return Some(Self::Ipv6Cidr {
                        network: u128::from(v6) & mask,
                        prefix,
                    });
                }
            }
            return None;
        }
        let (host_part, port) = split_host_port(entry)?;
        let lower = host_part.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("*.") {
            if rest.is_empty() {
                return None;
            }
            return Some(Self::DomainSuffix {
                suffix: rest.to_owned(),
                port,
            });
        }
        if let Some(rest) = lower.strip_prefix('.') {
            if rest.is_empty() {
                return None;
            }
            return Some(Self::DomainSuffix {
                suffix: rest.to_owned(),
                port,
            });
        }
        Some(Self::Host { host: lower, port })
    }

    /// Whether `host` (and effective `port`) matches this bypass rule.
    pub fn matches(&self, host: &str, port: u16) -> bool {
        let host_lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
        match self {
            Self::Any => true,
            Self::Local => !host_lower.contains('.') && !host_lower.contains(':'),
            Self::Host {
                host: target,
                port: target_port,
            } => target_port.is_none_or(|p| p == port) && host_lower == *target,
            Self::DomainSuffix {
                suffix,
                port: target_port,
            } => {
                if target_port.is_some_and(|p| p != port) {
                    return false;
                }
                host_lower == *suffix
                    || (host_lower.ends_with(suffix.as_str())
                        && host_lower
                            .as_bytes()
                            .get(host_lower.len() - suffix.len() - 1)
                            == Some(&b'.'))
            }
            Self::Ipv4Cidr { network, prefix } => {
                let Ok(v4) = host_lower.parse::<Ipv4Addr>() else {
                    return false;
                };
                let mask = if *prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - *prefix)
                };
                (u32::from(v4) & mask) == *network
            }
            Self::Ipv6Cidr { network, prefix } => {
                let Ok(v6) = host_lower.parse::<Ipv6Addr>() else {
                    return false;
                };
                let mask = if *prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - *prefix)
                };
                (u128::from(v6) & mask) == *network
            }
        }
    }
}

/// System or user proxy configuration.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProxyConfig {
    /// Proxy for `http://` URLs.
    pub http_proxy: Option<ProxyRoute>,
    /// Proxy for `https://` URLs.
    pub https_proxy: Option<ProxyRoute>,
    /// Fallback proxy for any scheme (`ALL_PROXY`).
    pub all_proxy: Option<ProxyRoute>,
    /// Optional Proxy Auto-Config (PAC) script URL.
    pub pac_url: Option<String>,
    /// Optional inline PAC script body (checked against [`MAX_PAC_SCRIPT_BYTES`]).
    pub pac_script: Option<String>,
    /// Bypass rules (matched before manual proxies).
    pub bypass: Vec<BypassRule>,
}

/// Callback interface allowing higher layers (e.g. `rustic-js` in `rustic-cli`)
/// to evaluate JavaScript PAC scripts (`FindProxyForURL(url, host)`).
pub trait PacScriptRunner: fmt::Debug + Send + Sync {
    /// Execute `script` calling `FindProxyForURL(url, host)` and return the
    /// raw PAC result string (e.g. `"PROXY 10.0.0.1:8080; DIRECT"`).
    fn find_proxy_for_url(&self, script: &str, url: &str, host: &str) -> Result<String, String>;
}

impl ProxyConfig {
    /// Direct connection configuration (no proxy).
    pub fn direct() -> Self {
        Self::default()
    }

    /// Build a [`ProxyConfig`] from standard environment variables
    /// (`HTTP_PROXY`/`http_proxy`, `HTTPS_PROXY`/`https_proxy`,
    /// `ALL_PROXY`/`all_proxy`, `NO_PROXY`/`no_proxy`).
    pub fn from_env_lookup<F>(mut get: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut pick = |upper: &str, lower: &str| get(lower).or_else(|| get(upper));
        let http_proxy = pick("HTTP_PROXY", "http_proxy").and_then(|v| parse_proxy_url(&v));
        let https_proxy = pick("HTTPS_PROXY", "https_proxy").and_then(|v| parse_proxy_url(&v));
        let all_proxy = pick("ALL_PROXY", "all_proxy").and_then(|v| parse_proxy_url(&v));
        let bypass = pick("NO_PROXY", "no_proxy")
            .map(|v| parse_bypass_list(&v))
            .unwrap_or_default();
        Self {
            http_proxy,
            https_proxy,
            all_proxy,
            pac_url: None,
            pac_script: None,
            bypass,
        }
    }

    /// Read proxy configuration from the current process environment.
    pub fn from_system_env() -> Self {
        Self::from_env_lookup(|name| std::env::var(name).ok())
    }

    /// Parse Windows `ProxyServer` and `ProxyOverride` registry strings
    /// (e.g. `http=127.0.0.1:8080;https=127.0.0.1:8443` or `proxy.corp:3128`).
    pub fn from_windows_settings(proxy_server: &str, proxy_override: &str) -> Self {
        let mut cfg = Self {
            bypass: parse_bypass_list(proxy_override),
            ..Self::default()
        };
        let trimmed = proxy_server.trim();
        if trimmed.contains('=') {
            for entry in trimmed.split(';') {
                let Some((scheme, target)) = entry.split_once('=') else {
                    continue;
                };
                let scheme = scheme.trim().to_ascii_lowercase();
                let target = target.trim();
                match scheme.as_str() {
                    "http" => cfg.http_proxy = parse_proxy_url(&format!("http://{target}")),
                    "https" => cfg.https_proxy = parse_proxy_url(&format!("http://{target}")),
                    "socks" | "socks5" => {
                        cfg.all_proxy = parse_proxy_url(&format!("socks5://{target}"))
                    }
                    _ => {}
                }
            }
        } else if !trimmed.is_empty() {
            let route =
                parse_proxy_url(trimmed).or_else(|| parse_proxy_url(&format!("http://{trimmed}")));
            cfg.http_proxy = route.clone();
            cfg.https_proxy = route;
        }
        cfg
    }

    /// Resolve the ordered failover proxy chain for `url`.
    ///
    /// If a PAC script and [`PacScriptRunner`] are configured, PAC runs first;
    /// on PAC error it fails open to `Direct` (or manual fallback if set)
    /// without panicking.
    pub fn resolve(&self, url: &Url, pac_runner: Option<&dyn PacScriptRunner>) -> Vec<ProxyRoute> {
        let host = url.host().map(|h| h.serialize()).unwrap_or_default();
        let port = url.port().unwrap_or(match url.scheme() {
            "https" | "wss" => 443,
            _ => 80,
        });

        if let (Some(script), Some(runner)) = (&self.pac_script, pac_runner) {
            if script.len() <= MAX_PAC_SCRIPT_BYTES {
                if let Ok(raw) = runner.find_proxy_for_url(script, &url.serialize(), &host) {
                    let parsed = parse_pac_result(&raw);
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
        }

        if self.bypass.iter().any(|rule| rule.matches(&host, port)) {
            return vec![ProxyRoute::Direct];
        }

        let selected = match url.scheme() {
            "https" | "wss" => self.https_proxy.clone().or_else(|| self.all_proxy.clone()),
            "http" | "ws" => self.http_proxy.clone().or_else(|| self.all_proxy.clone()),
            _ => self.all_proxy.clone(),
        };
        match selected {
            Some(route) => vec![route],
            None => vec![ProxyRoute::Direct],
        }
    }
}

/// Parse a comma- or semicolon-separated bypass list (`NO_PROXY`,
/// `ProxyOverride`).
pub fn parse_bypass_list(raw: &str) -> Vec<BypassRule> {
    raw.split([',', ';'])
        .filter_map(BypassRule::parse)
        .take(MAX_BYPASS_RULES)
        .collect()
}

/// Parse a proxy URL (`http://host:port`, `https://host:port`,
/// `socks5://host:port`, `socks5h://host:port`, or bare `host:port`).
pub fn parse_proxy_url(raw: &str) -> Option<ProxyRoute> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let url = Url::parse(&normalized, None).ok()?;
    let host = url.host()?.serialize();
    match url.scheme() {
        "http" => Some(ProxyRoute::Http {
            host,
            port: url.port().unwrap_or(8080),
        }),
        "https" => Some(ProxyRoute::Https {
            host,
            port: url.port().unwrap_or(443),
        }),
        "socks5" | "socks5h" | "socks" => Some(ProxyRoute::Socks5 {
            host,
            port: url.port().unwrap_or(1080),
        }),
        _ => None,
    }
}

/// Parse a PAC `FindProxyForURL` result string such as
/// `"PROXY proxy.corp:8080; SOCKS5 10.0.0.2:1080; DIRECT"`.
pub fn parse_pac_result(result: &str) -> Vec<ProxyRoute> {
    let mut routes = Vec::new();
    for directive in result.split(';') {
        if routes.len() >= MAX_PROXY_CHAIN {
            break;
        }
        let mut parts = directive.split_ascii_whitespace();
        let Some(kind) = parts.next() else {
            continue;
        };
        if kind.eq_ignore_ascii_case("DIRECT") {
            routes.push(ProxyRoute::Direct);
            continue;
        }
        let Some(host_port) = parts.next() else {
            continue;
        };
        let Some((host, Some(port))) = split_host_port(host_port) else {
            continue;
        };
        if host.is_empty() || port == 0 {
            continue;
        }
        let route = if kind.eq_ignore_ascii_case("PROXY") || kind.eq_ignore_ascii_case("HTTP") {
            ProxyRoute::Http { host, port }
        } else if kind.eq_ignore_ascii_case("HTTPS") {
            ProxyRoute::Https { host, port }
        } else if kind.eq_ignore_ascii_case("SOCKS") || kind.eq_ignore_ascii_case("SOCKS5") {
            ProxyRoute::Socks5 { host, port }
        } else {
            continue;
        };
        routes.push(route);
    }
    routes
}

// ---------------------------------------------------------------------------
// Standard PAC helper functions (usable from Rust or bound into rustic-js)
// ---------------------------------------------------------------------------

/// Standard Netscape/browser PAC helper library.
pub struct PacHelpers;

impl PacHelpers {
    /// `isPlainHostName(host)`: true if `host` contains no dots.
    pub fn is_plain_host_name(host: &str) -> bool {
        !host.contains('.')
    }

    /// `dnsDomainIs(host, domain)`: true if `host` ends with `domain`
    /// (ASCII case-insensitive).
    pub fn dns_domain_is(host: &str, domain: &str) -> bool {
        host.to_ascii_lowercase()
            .ends_with(&domain.to_ascii_lowercase())
    }

    /// `localHostOrDomainIs(host, hostdom)`: true if `host` equals `hostdom`
    /// or `host` is a plain hostname prefix of `hostdom`.
    pub fn local_host_or_domain_is(host: &str, hostdom: &str) -> bool {
        let h = host.to_ascii_lowercase();
        let d = hostdom.to_ascii_lowercase();
        h == d || (!h.contains('.') && d.starts_with(&format!("{h}.")))
    }

    /// `dnsDomainLevels(host)`: number of dots in `host`.
    pub fn dns_domain_levels(host: &str) -> usize {
        host.bytes().filter(|&b| b == b'.').count()
    }

    /// `shExpMatch(str, shexp)`: shell-style wildcard matching (`*` and `?`),
    /// iterative $O(|s|\cdot|p|)$ with no recursion.
    pub fn sh_exp_match(text: &str, pattern: &str) -> bool {
        let s = text.as_bytes();
        let p = pattern.as_bytes();
        let (mut si, mut pi) = (0usize, 0usize);
        let (mut star_p, mut star_s) = (None, 0usize);
        while si < s.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
                si += 1;
                pi += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star_p = Some(pi);
                pi += 1;
                star_s = si;
            } else if let Some(sp) = star_p {
                pi = sp + 1;
                star_s += 1;
                si = star_s;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }
        pi == p.len()
    }

    /// `isInNet(host_ip, pattern, mask)`: IPv4 subnet mask test.
    pub fn is_in_net(host_ip: &str, pattern: &str, mask: &str) -> bool {
        let (Ok(h), Ok(p), Ok(m)) = (
            host_ip.parse::<Ipv4Addr>(),
            pattern.parse::<Ipv4Addr>(),
            mask.parse::<Ipv4Addr>(),
        ) else {
            return false;
        };
        (u32::from(h) & u32::from(m)) == (u32::from(p) & u32::from(m))
    }
}

// ---------------------------------------------------------------------------
// HTTP CONNECT tunnel & RFC 1928/1929 SOCKS5 wire codecs
// ---------------------------------------------------------------------------

/// Format an HTTP `CONNECT` tunnel request (RFC 9110 §9.3.6).
/// Rejects host names containing CR/LF or whitespace to prevent header injection.
pub fn format_http_connect(
    target_host: &str,
    target_port: u16,
    proxy_authorization: Option<&str>,
) -> Result<Vec<u8>, &'static str> {
    if target_host.is_empty()
        || target_port == 0
        || target_host
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("invalid CONNECT target host or port");
    }
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy_authorization {
        if auth.bytes().any(|b| b == b'\r' || b == b'\n') {
            return Err("invalid Proxy-Authorization value");
        }
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");
    Ok(req.into_bytes())
}

/// Parsed HTTP `CONNECT` tunnel response status.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectResponse {
    /// HTTP status code (`200` indicates tunnel established, `407` auth required).
    pub status: u16,
    /// Optional `Proxy-Authenticate` header value on 407.
    pub proxy_authenticate: Option<String>,
}

/// Parse an HTTP `CONNECT` response head (terminated by `\r\n\r\n`).
pub fn parse_http_connect_response(head: &[u8]) -> Result<ConnectResponse, &'static str> {
    let text = std::str::from_utf8(head).map_err(|_| "non-UTF-8 CONNECT response")?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or("empty CONNECT response")?;
    let mut parts = status_line.split_ascii_whitespace();
    let version = parts.next().ok_or("missing HTTP version")?;
    if !version.starts_with("HTTP/1.") {
        return Err("invalid HTTP version in CONNECT response");
    }
    let status: u16 = parts
        .next()
        .ok_or("missing status code")?
        .parse()
        .map_err(|_| "invalid status code")?;
    let mut proxy_authenticate = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("proxy-authenticate") {
                proxy_authenticate = Some(value.trim().to_owned());
            }
        }
    }
    Ok(ConnectResponse {
        status,
        proxy_authenticate,
    })
}

/// Build an RFC 1928 SOCKS5 method-negotiation greeting (`NO AUTH` + optional
/// `USERNAME/PASSWORD`).
pub fn encode_socks5_greeting(with_auth: bool) -> Vec<u8> {
    if with_auth {
        vec![0x05, 0x02, 0x00, 0x02]
    } else {
        vec![0x05, 0x01, 0x00]
    }
}

/// Build an RFC 1929 SOCKS5 username/password authentication packet.
pub fn encode_socks5_auth(username: &str, password: &str) -> Result<Vec<u8>, &'static str> {
    let u = username.as_bytes();
    let p = password.as_bytes();
    if u.len() > 255 || p.len() > 255 {
        return Err("SOCKS5 credentials exceed 255 bytes");
    }
    let mut out = Vec::with_capacity(3 + u.len() + p.len());
    out.push(0x01);
    out.push(u.len() as u8);
    out.extend_from_slice(u);
    out.push(p.len() as u8);
    out.extend_from_slice(p);
    Ok(out)
}

/// Build an RFC 1928 SOCKS5 `CONNECT` request for an IPv4, IPv6, or domain
/// target.
pub fn encode_socks5_connect(target_host: &str, target_port: u16) -> Result<Vec<u8>, &'static str> {
    if target_host.is_empty() || target_port == 0 {
        return Err("invalid SOCKS5 target");
    }
    let clean = target_host.trim_matches(['[', ']']);
    let mut out = vec![0x05, 0x01, 0x00];
    if let Ok(ip) = clean.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                out.push(0x01);
                out.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                out.push(0x04);
                out.extend_from_slice(&v6.octets());
            }
        }
    } else {
        let host_bytes = clean.as_bytes();
        if host_bytes.len() > 255 {
            return Err("SOCKS5 domain name exceeds 255 bytes");
        }
        out.push(0x03);
        out.push(host_bytes.len() as u8);
        out.extend_from_slice(host_bytes);
    }
    out.extend_from_slice(&target_port.to_be_bytes());
    Ok(out)
}

/// Validate an RFC 1928 SOCKS5 `CONNECT` reply header. Returns `Ok(())` when
/// reply code is `0x00` (succeeded), or a typed error message.
pub fn parse_socks5_connect_reply(reply: &[u8]) -> Result<(), &'static str> {
    if reply.len() < 4 || reply[0] != 0x05 {
        return Err("invalid SOCKS5 reply header");
    }
    match reply[1] {
        0x00 => {}
        0x01 => return Err("SOCKS5 general server failure"),
        0x02 => return Err("SOCKS5 connection not allowed by ruleset"),
        0x03 => return Err("SOCKS5 network unreachable"),
        0x04 => return Err("SOCKS5 host unreachable"),
        0x05 => return Err("SOCKS5 connection refused"),
        0x06 => return Err("SOCKS5 TTL expired"),
        0x07 => return Err("SOCKS5 command not supported"),
        0x08 => return Err("SOCKS5 address type not supported"),
        _ => return Err("SOCKS5 unknown failure"),
    }
    let needed = match reply[3] {
        0x01 => 4 + 4 + 2,
        0x04 => 4 + 16 + 2,
        0x03 => {
            if reply.len() < 5 {
                return Err("truncated SOCKS5 domain reply");
            }
            4 + 1 + usize::from(reply[4]) + 2
        }
        _ => return Err("invalid SOCKS5 bound address type"),
    };
    if reply.len() < needed {
        return Err("truncated SOCKS5 reply");
    }
    Ok(())
}

fn split_host_port(input: &str) -> Option<(String, Option<u16>)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        let port = if let Some(p) = tail.strip_prefix(':') {
            Some(p.parse::<u16>().ok()?)
        } else if tail.is_empty() {
            None
        } else {
            return None;
        };
        return Some((addr.to_owned(), port));
    }
    if trimmed.matches(':').count() == 1 {
        let (host, p) = trimmed.split_once(':')?;
        let port = p.parse::<u16>().ok()?;
        return Some((host.to_owned(), Some(port)));
    }
    Some((trimmed.to_owned(), None))
}
