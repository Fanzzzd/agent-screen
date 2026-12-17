//! Parsing network tool output: macOS `scutil --proxy` and TSS rejections.

/// Proxy scheme to pass to `/usr/bin/curl -x`.
#[cfg(not(test))]
use crate::prelude::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyKind {
    /// HTTP CONNECT proxy (`http://host:port`) — used for both macOS `HTTPSProxy` and `HTTPProxy`.
    Http,
    /// SOCKS5 proxy with remote DNS resolution (`socks5h://host:port`).
    Socks5h,
}

/// System proxy extracted from `/usr/sbin/scutil --proxy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
}

impl SystemProxy {
    /// Format as a `curl -x` proxy URL (bracketing bare IPv6 addresses).
    pub fn curl_arg(&self) -> String {
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            ProxyKind::Socks5h => "socks5h",
        };
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("{scheme}://[{}]:{}", self.host, self.port)
        } else {
            format!("{scheme}://{}:{}", self.host, self.port)
        }
    }
}

/// Parse `/usr/sbin/scutil --proxy` stdout and return the best proxy for HTTPS downloads.
///
/// Priority: enabled `HTTPSProxy` -> enabled `HTTPProxy` -> enabled `SOCKSProxy`.
/// Nested blocks such as `ExceptionsList : <array> { ... }` are skipped.
pub fn parse_scutil_proxy(text: &str) -> Option<SystemProxy> {
    let mut https_enable = false;
    let mut https_host: Option<String> = None;
    let mut https_port: Option<u16> = None;

    let mut http_enable = false;
    let mut http_host: Option<String> = None;
    let mut http_port: Option<u16> = None;

    let mut socks_enable = false;
    let mut socks_host: Option<String> = None;
    let mut socks_port: Option<u16> = None;

    let mut depth = 0usize;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let opens = line.bytes().filter(|&b| b == b'{').count();
        let closes = line.bytes().filter(|&b| b == b'}').count();

        // Top-level dictionary entries sit at depth == 1 (inside `<dictionary> { ... }`).
        if depth == 1
            && opens == 0
            && closes == 0
            && let Some((k, v)) = line.split_once(':')
        {
            let key = k.trim();
            let val = v.trim();
            match key {
                "HTTPSEnable" => https_enable = val == "1",
                "HTTPSProxy" if !val.is_empty() => https_host = Some(val.to_string()),
                "HTTPSPort" => https_port = val.parse::<u16>().ok().filter(|&p| p > 0),
                "HTTPEnable" => http_enable = val == "1",
                "HTTPProxy" if !val.is_empty() => http_host = Some(val.to_string()),
                "HTTPPort" => http_port = val.parse::<u16>().ok().filter(|&p| p > 0),
                "SOCKSEnable" => socks_enable = val == "1",
                "SOCKSProxy" if !val.is_empty() => socks_host = Some(val.to_string()),
                "SOCKSPort" => socks_port = val.parse::<u16>().ok().filter(|&p| p > 0),
                _ => {}
            }
        }

        depth = depth.saturating_add(opens).saturating_sub(closes);
    }

    if https_enable && let (Some(host), Some(port)) = (https_host, https_port) {
        return Some(SystemProxy {
            kind: ProxyKind::Http,
            host,
            port,
        });
    }
    if http_enable && let (Some(host), Some(port)) = (http_host, http_port) {
        return Some(SystemProxy {
            kind: ProxyKind::Http,
            host,
            port,
        });
    }
    if socks_enable && let (Some(host), Some(port)) = (socks_host, socks_port) {
        return Some(SystemProxy {
            kind: ProxyKind::Socks5h,
            host,
            port,
        });
    }
    None
}

/// Parse an Apple TSS rejection error message (`STATUS=<n>&MESSAGE=<text>`) into `(status, message)`.
pub fn parse_tss_rejection(raw: &str) -> Option<(String, String)> {
    let idx = raw.find("STATUS=")?;
    let tail = &raw[idx..];
    let trimmed = tail.trim_end_matches(')').trim();
    let mut status = None;
    let mut message = None;
    for part in trimmed.split('&') {
        if let Some(s) = part.strip_prefix("STATUS=") {
            status = Some(s.trim().to_string());
        } else if let Some(m) = part.strip_prefix("MESSAGE=") {
            message = Some(m.trim().to_string());
        }
    }
    let status = status?;
    let message = message.unwrap_or_else(|| "rejected by Apple TSS".to_string());
    Some((status, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scutil_proxy_variants() {
        let real_macos = r"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : localhost
  }
  FTPPassive : 1
  HTTPEnable : 1
  HTTPPort : 1081
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 1080
  HTTPSProxy : 127.0.0.1
  ProxyAutoConfigEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1082
  SOCKSProxy : 127.0.0.1
}";
        let p = parse_scutil_proxy(real_macos).unwrap();
        assert_eq!(
            p,
            SystemProxy {
                kind: ProxyKind::Http,
                host: "127.0.0.1".into(),
                port: 1080,
            }
        );
        assert_eq!(p.curl_arg(), "http://127.0.0.1:1080");

        let http_only = r"<dictionary> {
  HTTPSEnable : 0
  HTTPSPort : 1080
  HTTPSProxy : 127.0.0.1
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
}";
        let p = parse_scutil_proxy(http_only).unwrap();
        assert_eq!(p.curl_arg(), "http://127.0.0.1:7890");

        let socks_only = r"<dictionary> {
  HTTPSEnable : 0
  HTTPEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1086
  SOCKSProxy : ::1
}";
        let p = parse_scutil_proxy(socks_only).unwrap();
        assert_eq!(p.kind, ProxyKind::Socks5h);
        assert_eq!(p.curl_arg(), "socks5h://[::1]:1086");

        let disabled = r"<dictionary> {
  FTPPassive : 1
  HTTPSEnable : 0
  HTTPEnable : 0
  SOCKSEnable : 0
}";
        assert_eq!(parse_scutil_proxy(disabled), None);
    }

    #[test]
    fn parse_tss_rejection_extracts_status_and_message() {
        assert_eq!(
            parse_tss_rejection(
                "TSS server responded with non-success status (STATUS=94&MESSAGE=This device isn't eligible for the requested build.)"
            ),
            Some((
                "94".into(),
                "This device isn't eligible for the requested build.".into()
            ))
        );
        assert_eq!(parse_tss_rejection("connection reset"), None);
    }
}
