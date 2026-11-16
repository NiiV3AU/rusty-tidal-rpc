use std::{
    ffi::c_void,
    fmt::Write as _,
    mem::size_of,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use windows::{
    Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
        WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    },
    core::{Error as WinError, PCWSTR, w},
};

use crate::platform::branding::USER_AGENT;

const CONNECT_TIMEOUT_MS: i32 = 2_000;
const IO_TIMEOUT_MS: i32 = 4_000;
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 1_048_576;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SendHandle(*mut c_void);

// SAFETY: WinHTTP handles can be closed from another thread to abort synchronous I/O;
// access to the active handle pointer is synchronized by a Mutex inside `ActiveHttpCancel`.
unsafe impl Send for SendHandle {}

#[derive(Debug)]
struct WinHttpHandle(*mut c_void);

// SAFETY: WinHTTP session handles are thread-safe per Microsoft docs, and connection handles
// are owned by a single request call.
unsafe impl Send for WinHttpHandle {}
// SAFETY: Shared WinHTTP session handles are safe for concurrent read-only request creation.
unsafe impl Sync for WinHttpHandle {}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null WinHTTP handle closed once on Drop.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Thread-safe cancellation handle holding the currently in-flight `WinHTTP` request `HINTERNET`.
///
/// Calling `cancel()` takes ownership of the active request handle (if any) and closes it
/// exactly once via `WinHttpCloseHandle`, immediately aborting any blocked `WinHTTP` I/O.
#[derive(Clone, Debug, Default)]
pub(crate) struct ActiveHttpCancel {
    active_request: Arc<Mutex<Option<SendHandle>>>,
}

impl ActiveHttpCancel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn cancel(&self) {
        let handle = {
            let Ok(mut guard) = self.active_request.lock() else {
                return;
            };
            guard.take()
        };
        if let Some(handle) = handle {
            // SAFETY: `handle` was exclusively taken from `active_request`, preventing double-close.
            unsafe {
                let _ = WinHttpCloseHandle(handle.0);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn has_active_request(&self) -> bool {
        self.active_request
            .lock()
            .is_ok_and(|guard| guard.is_some())
    }
}

struct RequestRegistration<'a> {
    cancel: &'a ActiveHttpCancel,
    handle: SendHandle,
}

impl<'a> RequestRegistration<'a> {
    fn register(
        cancel: &'a ActiveHttpCancel,
        raw_handle: *mut c_void,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let handle = SendHandle(raw_handle);
        let (cancelled, displaced) = {
            let Ok(mut guard) = cancel.active_request.lock() else {
                // SAFETY: `raw_handle` was newly created and not stored anywhere else.
                unsafe {
                    let _ = WinHttpCloseHandle(raw_handle);
                }
                anyhow::bail!("HTTP cancellation mutex poisoned");
            };
            if is_cancelled() {
                (true, None)
            } else {
                (false, guard.replace(handle))
            }
        };

        if let Some(prev) = displaced {
            // SAFETY: `prev` was exclusively displaced from `cancel`.
            unsafe {
                let _ = WinHttpCloseHandle(prev.0);
            }
        }

        if cancelled {
            // SAFETY: `raw_handle` was never stored in `cancel` and has no other owner.
            unsafe {
                let _ = WinHttpCloseHandle(raw_handle);
            }
            anyhow::bail!("HTTP request cancelled");
        }

        Ok(Self { cancel, handle })
    }

    const fn as_ptr(&self) -> *mut c_void {
        self.handle.0
    }
}

impl Drop for RequestRegistration<'_> {
    fn drop(&mut self) {
        let to_close = {
            let Ok(mut guard) = self.cancel.active_request.lock() else {
                return;
            };
            if guard.as_ref().is_some_and(|active| *active == self.handle) {
                guard.take()
            } else {
                None
            }
        };
        if let Some(handle) = to_close {
            // SAFETY: `handle` was exclusively taken from `cancel`, so `cancel()` will not close it.
            unsafe {
                let _ = WinHttpCloseHandle(handle.0);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedHttpsUrl {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) path_and_query: String,
}

pub(crate) fn parse_https_url(url: &str) -> Result<ParsedHttpsUrl> {
    if url.bytes().any(|b| matches!(b, b'\0' | b'\r' | b'\n')) {
        anyhow::bail!("URL contains invalid control characters");
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| anyhow::anyhow!("Only HTTPS URLs are supported"))?;
    let without_fragment = rest.split('#').next().unwrap_or(rest);
    let (authority, path_and_query) = match without_fragment.find(['/', '?']) {
        Some(idx) => {
            let (auth, tail) = without_fragment.split_at(idx);
            if tail.starts_with('?') {
                (auth, format!("/{tail}"))
            } else {
                (auth, tail.to_owned())
            }
        }
        None => (without_fragment, "/".to_owned()),
    };

    if authority.is_empty() || authority.contains('@') {
        anyhow::bail!("URL authority is empty or contains userinfo");
    }

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(end_bracket) = after_open.find(']') else {
            anyhow::bail!("Malformed IPv6 host in URL");
        };
        let ipv6_host = &after_open[..end_bracket];
        let remainder = &after_open[end_bracket + 1..];
        let port = parse_optional_port(remainder)?;
        (ipv6_host, port)
    } else if let Some((h, port_str)) = authority.split_once(':') {
        let port = parse_port_number(port_str)?;
        (h, port)
    } else {
        (authority, INTERNET_DEFAULT_HTTPS_PORT)
    };

    if host.is_empty() || host.chars().any(char::is_whitespace) {
        anyhow::bail!("URL host is invalid");
    }

    Ok(ParsedHttpsUrl {
        host: host.to_owned(),
        port,
        path_and_query,
    })
}

fn parse_optional_port(remainder: &str) -> Result<u16> {
    if remainder.is_empty() {
        return Ok(INTERNET_DEFAULT_HTTPS_PORT);
    }
    let port_str = remainder
        .strip_prefix(':')
        .ok_or_else(|| anyhow::anyhow!("Unexpected characters after host"))?;
    parse_port_number(port_str)
}

fn parse_port_number(port_str: &str) -> Result<u16> {
    let port: u16 = port_str.parse().context("Invalid URL port number")?;
    if port == 0 {
        anyhow::bail!("URL port must be non-zero");
    }
    Ok(port)
}

const fn is_unreserved_query_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~')
}

pub(crate) fn encode_query_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if is_unreserved_query_byte(byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(crate) fn build_request_path(base_path: &str, query: &[(&str, &str)]) -> String {
    let normalized_base = if base_path.is_empty() { "/" } else { base_path };
    if query.is_empty() {
        return normalized_base.to_owned();
    }

    let mut out = String::with_capacity(normalized_base.len() + query.len() * 24);
    out.push_str(normalized_base);
    let mut sep = if normalized_base.contains('?') {
        if normalized_base.ends_with('?') || normalized_base.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    for &(key, val) in query {
        out.push_str(sep);
        sep = "&";
        out.push_str(&encode_query_component(key));
        out.push('=');
        out.push_str(&encode_query_component(val));
    }
    out
}

pub(crate) fn format_headers(headers: &[(&str, &str)]) -> Result<String> {
    let mut out = String::new();
    let mut has_accept = false;
    for &(name, value) in headers {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty()
            || trimmed_name
                .bytes()
                .any(|b| matches!(b, b'\r' | b'\n' | b'\0' | b':'))
            || value.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
        {
            anyhow::bail!("Invalid HTTP header name or value");
        }
        if trimmed_name.eq_ignore_ascii_case("accept") {
            has_accept = true;
        }
        let _ = write!(out, "{trimmed_name}: {value}\r\n");
    }
    if !has_accept {
        out.push_str("Accept: application/json\r\n");
    }
    Ok(out)
}

fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

#[derive(Debug)]
pub(crate) struct WinHttpClient {
    session: WinHttpHandle,
}

impl WinHttpClient {
    pub(crate) fn new() -> Result<Self> {
        let user_agent = to_wide_null(USER_AGENT);
        // SAFETY: `user_agent` is null-terminated UTF-16 valid for the call duration.
        let raw_session = unsafe {
            WinHttpOpen(
                PCWSTR::from_raw(user_agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if raw_session.is_null() {
            return Err(WinError::from_thread()).context("WinHttpOpen failed");
        }
        let session = WinHttpHandle(raw_session);

        // SAFETY: `session.0` is a valid WinHTTP session handle.
        let _ = unsafe {
            WinHttpSetTimeouts(
                session.0,
                CONNECT_TIMEOUT_MS,
                CONNECT_TIMEOUT_MS,
                IO_TIMEOUT_MS,
                IO_TIMEOUT_MS,
            )
        };

        Ok(Self { session })
    }

    pub(crate) fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<T> {
        let bytes = self.get_bytes(url, query, headers, cancel, is_cancelled)?;
        serde_json::from_slice(&bytes).context("Failed to parse JSON response body")
    }

    pub(crate) fn get_bytes(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>> {
        if is_cancelled() {
            anyhow::bail!("HTTP request cancelled");
        }

        let parsed = parse_https_url(url)?;
        let full_path = build_request_path(&parsed.path_and_query, query);
        let formatted_headers = format_headers(headers)?;

        let host_wide = to_wide_null(&parsed.host);
        // SAFETY: `self.session.0` is a valid session handle and `host_wide` is null-terminated.
        let raw_connect = unsafe {
            WinHttpConnect(
                self.session.0,
                PCWSTR::from_raw(host_wide.as_ptr()),
                parsed.port,
                0,
            )
        };
        if raw_connect.is_null() {
            return Err(WinError::from_thread())
                .with_context(|| format!("WinHttpConnect failed for {}", parsed.host));
        }
        let connect = WinHttpHandle(raw_connect);

        if is_cancelled() {
            anyhow::bail!("HTTP request cancelled");
        }

        let path_wide = to_wide_null(&full_path);
        // SAFETY: `connect.0` is a valid connection handle and `path_wide` is null-terminated.
        let raw_request = unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                PCWSTR::from_raw(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                core::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if raw_request.is_null() {
            return Err(WinError::from_thread())
                .with_context(|| format!("WinHttpOpenRequest failed for {}", parsed.host));
        }
        let req_guard = RequestRegistration::register(cancel, raw_request, is_cancelled)?;
        let req = req_guard.as_ptr();

        // SAFETY: `req` is an active WinHTTP request handle owned by `req_guard`.
        unsafe {
            WinHttpSetTimeouts(
                req,
                CONNECT_TIMEOUT_MS,
                CONNECT_TIMEOUT_MS,
                IO_TIMEOUT_MS,
                IO_TIMEOUT_MS,
            )
        }
        .context("WinHttpSetTimeouts failed")?;

        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        // SAFETY: `req` is valid and `redirect_policy` is a 4-byte DWORD value.
        unsafe {
            WinHttpSetOption(
                Some(req.cast_const()),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&redirect_policy.to_ne_bytes()),
            )
        }
        .context("WinHttpSetOption(WINHTTP_OPTION_REDIRECT_POLICY) failed")?;

        if is_cancelled() {
            anyhow::bail!("HTTP request cancelled");
        }

        let headers_wide: Vec<u16> = formatted_headers.encode_utf16().collect();
        let headers_opt = (!headers_wide.is_empty()).then_some(headers_wide.as_slice());

        // SAFETY: `req` is valid and `headers_opt` holds UTF-16 code units matching its slice length.
        unsafe { WinHttpSendRequest(req, headers_opt, None, 0, 0, 0) }
            .with_context(|| format!("WinHttpSendRequest failed for {}", parsed.host))?;

        if is_cancelled() {
            anyhow::bail!("HTTP request cancelled");
        }

        // SAFETY: `req` has completed sending and awaits response headers.
        unsafe { WinHttpReceiveResponse(req, core::ptr::null_mut()) }
            .with_context(|| format!("WinHttpReceiveResponse failed for {}", parsed.host))?;

        let mut status_code: u32 = 0;
        let mut status_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
        // SAFETY: `req` has received headers; `status_code` is a 4-byte integer buffer.
        unsafe {
            WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status_code).cast::<c_void>()),
                &raw mut status_len,
                core::ptr::null_mut(),
            )
        }
        .context("WinHttpQueryHeaders(STATUS_CODE) failed")?;

        if !(200..300).contains(&status_code) {
            anyhow::bail!("HTTP {} returned status {status_code}", parsed.host);
        }

        read_response_body(req, &parsed.host, is_cancelled)
    }
}

fn read_response_body(
    req: *mut c_void,
    host: &str,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if is_cancelled() {
            anyhow::bail!("HTTP request cancelled");
        }
        if body.len() >= MAX_HTTP_BODY_BYTES {
            let mut probe = [0u8; 1];
            let mut probe_read: u32 = 0;
            // SAFETY: `req` is valid and `probe` is a 1-byte mutable stack buffer.
            unsafe {
                WinHttpReadData(
                    req,
                    probe.as_mut_ptr().cast::<c_void>(),
                    1,
                    &raw mut probe_read,
                )
            }
            .context("WinHttpReadData size probe failed")?;
            if probe_read > 0 {
                anyhow::bail!(
                    "HTTP response from {host} exceeded {MAX_HTTP_BODY_BYTES} byte limit",
                );
            }
            break;
        }
        let max_read = chunk.len().min(MAX_HTTP_BODY_BYTES - body.len());
        let max_read_u32 = u32::try_from(max_read).unwrap_or(u32::MAX);
        let mut bytes_read: u32 = 0;
        // SAFETY: `req` is valid and `chunk` can hold at least `max_read_u32` bytes.
        unsafe {
            WinHttpReadData(
                req,
                chunk.as_mut_ptr().cast::<c_void>(),
                max_read_u32,
                &raw mut bytes_read,
            )
        }
        .with_context(|| format!("WinHttpReadData failed for {host}"))?;

        if bytes_read == 0 {
            break;
        }
        let count = usize::try_from(bytes_read)
            .unwrap_or(max_read)
            .min(max_read);
        body.extend_from_slice(&chunk[..count]);
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_https_url_accepts_standard_and_custom_ports() {
        assert_eq!(
            parse_https_url("https://api.tidal.com/v1/search").expect("standard url"),
            ParsedHttpsUrl {
                host: "api.tidal.com".to_owned(),
                port: 443,
                path_and_query: "/v1/search".to_owned(),
            }
        );

        assert_eq!(
            parse_https_url("https://example.com").expect("root url"),
            ParsedHttpsUrl {
                host: "example.com".to_owned(),
                port: 443,
                path_and_query: "/".to_owned(),
            }
        );

        assert_eq!(
            parse_https_url("https://api.example.com:8443/search?q=1#frag").expect("custom port"),
            ParsedHttpsUrl {
                host: "api.example.com".to_owned(),
                port: 8443,
                path_and_query: "/search?q=1".to_owned(),
            }
        );

        assert_eq!(
            parse_https_url("https://[::1]:9443?k=v").expect("ipv6 with query"),
            ParsedHttpsUrl {
                host: "::1".to_owned(),
                port: 9443,
                path_and_query: "/?k=v".to_owned(),
            }
        );
    }

    #[test]
    fn parse_https_url_rejects_insecure_or_malformed_urls() {
        assert!(parse_https_url("http://api.tidal.com/v1/search").is_err());
        assert!(parse_https_url("https://").is_err());
        assert!(parse_https_url("https://user:pass@api.tidal.com/search").is_err());
        assert!(parse_https_url("https://api.tidal.com:0/search").is_err());
        assert!(parse_https_url("https://api.tidal.com:notaport/search").is_err());
        assert!(parse_https_url("https://api.tidal.com/search\r\nHost: evil").is_err());
    }

    #[test]
    fn query_encoding_handles_reserved_and_utf8_bytes() {
        assert_eq!(
            encode_query_component("Beyoncé & Jay-Z / 100%"),
            "Beyonc%C3%A9%20%26%20Jay-Z%20%2F%20100%25"
        );
        assert_eq!(encode_query_component("a_b-c.d~1"), "a_b-c.d~1");
        assert_eq!(
            build_request_path(
                "/v1/search",
                &[
                    ("query", "Get Lucky"),
                    ("limit", "5"),
                    ("countryCode", "DE")
                ]
            ),
            "/v1/search?query=Get%20Lucky&limit=5&countryCode=DE"
        );
        assert_eq!(
            build_request_path("/search?existing=1", &[("q", "a+b")]),
            "/search?existing=1&q=a%2Bb"
        );
        assert_eq!(build_request_path("/search", &[]), "/search");
    }

    #[test]
    fn format_headers_builds_crlf_block_and_blocks_injection() {
        let formatted = format_headers(&[("x-tidal-token", "CzET4vdadNUFQ5JU")])
            .expect("valid headers should format");
        assert_eq!(
            formatted,
            "x-tidal-token: CzET4vdadNUFQ5JU\r\nAccept: application/json\r\n"
        );

        let custom_accept = format_headers(&[("Accept", "application/vnd.api+json")])
            .expect("custom accept should not duplicate Accept");
        assert_eq!(custom_accept, "Accept: application/vnd.api+json\r\n");

        assert!(format_headers(&[("X-Test", "val\r\nInjected: bad")]).is_err());
        assert!(format_headers(&[("Bad:Name", "val")]).is_err());
        assert!(format_headers(&[("   ", "val")]).is_err());
    }

    #[test]
    fn cancel_token_is_idempotent_and_shared_across_clones() {
        let token = ActiveHttpCancel::new();
        let clone = token.clone();
        assert!(!token.has_active_request());
        token.cancel();
        clone.cancel();
        token.cancel();
        assert!(!clone.has_active_request());
    }

    #[test]
    fn cancel_token_closes_local_handle_without_double_close() {
        let client = WinHttpClient::new().expect("WinHttpOpen should succeed");
        let host = to_wide_null("example.invalid");
        let connect = WinHttpHandle(unsafe {
            WinHttpConnect(
                client.session.0,
                PCWSTR::from_raw(host.as_ptr()),
                INTERNET_DEFAULT_HTTPS_PORT,
                0,
            )
        });
        assert!(!connect.0.is_null());

        let path = to_wide_null("/");
        let raw_req = unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                PCWSTR::from_raw(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                core::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        assert!(!raw_req.is_null());

        let cancel = ActiveHttpCancel::new();
        let guard = RequestRegistration::register(&cancel, raw_req, &|| false)
            .expect("registration should succeed");
        assert!(cancel.has_active_request());

        cancel.cancel();
        assert!(!cancel.has_active_request());

        // Second cancel and guard drop must both be safe no-ops without double-closing `raw_req`.
        cancel.cancel();
        drop(guard);
        assert!(!cancel.has_active_request());
    }
}
