//! Host strings: sanitizing a typed host and joining or splitting `host:port`.

#[cfg(not(test))]
use crate::prelude::*;
use core::net::IpAddr;

/// Format `host` and `port` as `host:port`, bracketing bare IPv6 literals
/// as `[host]:port`.
pub fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn sanitize_host(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let v6 = inner.parse::<core::net::Ipv6Addr>().ok()?;
        return Some(v6.to_string());
    }
    if trimmed.contains('[') || trimmed.contains(']') {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    let host = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            return None;
        }
    }
    Some(host.to_ascii_lowercase())
}

pub(crate) fn split_host_port(raw: &str) -> Option<(String, Option<u16>)> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host_raw, after) = rest.split_once(']')?;
        let v6 = host_raw.trim().parse::<core::net::Ipv6Addr>().ok()?;
        let host = v6.to_string();
        if after.is_empty() {
            return Some((host, None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    // Bare IPv6 address without port.
    if trimmed.matches(':').count() >= 2
        && let Ok(IpAddr::V6(v6)) = trimmed.parse::<IpAddr>()
    {
        return Some((v6.to_string(), None));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        let host = sanitize_host(host)?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    let host = sanitize_host(trimmed)?;
    Some((host, None))
}
