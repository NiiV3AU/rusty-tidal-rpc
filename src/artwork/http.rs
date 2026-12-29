use std::{
    cell::UnsafeCell,
    ffi::c_void,
    fmt::{self, Write as _},
    mem::size_of,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use windows::{
    Win32::{
        Foundation::WIN32_ERROR,
        Networking::WinHttp::{
            INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ASYNC_RESULT,
            WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING, WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE,
            WINHTTP_CALLBACK_STATUS_READ_COMPLETE, WINHTTP_CALLBACK_STATUS_REQUEST_ERROR,
            WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE, WINHTTP_FLAG_ASYNC, WINHTTP_FLAG_SECURE,
            WINHTTP_OPTION_CONTEXT_VALUE, WINHTTP_OPTION_REDIRECT_POLICY,
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
            WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_FLAG_NUMBER,
            WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
            WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
            WinHttpSendRequest, WinHttpSetOption, WinHttpSetStatusCallback, WinHttpSetTimeouts,
        },
    },
    core::{Error as WinError, PCWSTR, w},
};

use crate::platform::branding::USER_AGENT;

const CONNECT_TIMEOUT_MS: i32 = 2_000;
const IO_TIMEOUT_MS: i32 = 4_000;
/// Upper bound per step in case `WinHTTP` never reports a completion.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
const READ_CHUNK_BYTES: usize = 8_192;
const CALLBACK_NOTIFICATIONS: u32 = WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
    | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE
    | WINHTTP_CALLBACK_STATUS_READ_COMPLETE
    | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
    | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 1_048_576;

#[derive(Debug)]
pub(crate) struct HttpStatusError {
    host: String,
    pub(crate) status: u32,
}

impl fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {} returned status {}", self.host, self.status)
    }
}

impl std::error::Error for HttpStatusError {}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HttpRequest<'a> {
    pub(crate) url: &'a str,
    pub(crate) query: &'a [(&'a str, &'a str)],
    pub(crate) headers: &'a [(&'a str, &'a str)],
    /// Sent as a form with POST. `WinHTTP` reads it asynchronously, so it has to be static.
    pub(crate) form: Option<&'static str>,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Completion {
    Sent,
    HeadersAvailable,
    Read(usize),
    Failed(WIN32_ERROR),
}

#[derive(Debug, Default)]
struct RequestProgress {
    completion: Option<Completion>,
    cancelled: bool,
}

/// State shared between the requesting thread and the `WinHTTP` status callback.
#[derive(Debug)]
struct RequestContext {
    progress: Mutex<RequestProgress>,
    changed: Condvar,
    chunk: UnsafeCell<[u8; READ_CHUNK_BYTES]>,
}

// SAFETY: `chunk` is only written by WinHTTP between `WinHttpReadData` and its completion, and only
// read by the requesting thread after it has observed that completion through `progress`.
unsafe impl Sync for RequestContext {}

impl RequestContext {
    const fn new() -> Self {
        Self {
            progress: Mutex::new(RequestProgress {
                completion: None,
                cancelled: false,
            }),
            changed: Condvar::new(),
            chunk: UnsafeCell::new([0; READ_CHUNK_BYTES]),
        }
    }

    fn complete(&self, completion: Completion) {
        if let Ok(mut progress) = self.progress.lock() {
            progress.completion = Some(completion);
        }
        self.changed.notify_all();
    }

    fn cancel(&self) {
        if let Ok(mut progress) = self.progress.lock() {
            progress.cancelled = true;
        }
        self.changed.notify_all();
    }

    fn wait(&self, is_cancelled: &dyn Fn() -> bool) -> Result<Completion> {
        let deadline = Instant::now() + STEP_TIMEOUT;
        let mut progress = self
            .progress
            .lock()
            .map_err(|_| anyhow::anyhow!("HTTP request state poisoned"))?;
        loop {
            if progress.cancelled || is_cancelled() {
                anyhow::bail!("HTTP request cancelled");
            }
            match progress.completion.take() {
                Some(Completion::Failed(code)) => {
                    return Err(WinError::from_hresult(code.to_hresult()).into());
                }
                Some(completion) => return Ok(completion),
                None => {}
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                anyhow::bail!("HTTP request timed out");
            }
            progress = self
                .changed
                .wait_timeout(progress, remaining)
                .map_err(|_| anyhow::anyhow!("HTTP request state poisoned"))?
                .0;
        }
    }
}

unsafe extern "system" fn on_request_status(
    _handle: *mut c_void,
    context: usize,
    status: u32,
    info: *mut c_void,
    info_len: u32,
) {
    let context = context as *const RequestContext;
    if context.is_null() {
        return;
    }
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        // SAFETY: HANDLE_CLOSING is the last callback for a request, so this releases the
        // reference that `ActiveRequest::open` handed to WinHTTP exactly once.
        drop(unsafe { Arc::from_raw(context) });
        return;
    }
    // SAFETY: WinHTTP's own reference keeps the context alive until HANDLE_CLOSING.
    let context = unsafe { &*context };
    let completion = match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => Completion::Sent,
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Completion::HeadersAvailable,
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE => Completion::Read(info_len as usize),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR if !info.is_null() => {
            // SAFETY: For REQUEST_ERROR, `info` points to a WINHTTP_ASYNC_RESULT.
            let result = unsafe { &*info.cast::<WINHTTP_ASYNC_RESULT>() };
            Completion::Failed(WIN32_ERROR(result.dwError))
        }
        _ => return,
    };
    context.complete(completion);
}

/// Cancels the `WinHTTP` request that is currently in flight, if any.
///
/// `cancel()` only signals the requesting thread. That thread owns the handle and closes it, so no
/// other thread can close a handle that is still in use.
#[derive(Clone, Debug, Default)]
pub(crate) struct ActiveHttpCancel {
    active_request: Arc<Mutex<Option<Arc<RequestContext>>>>,
}

impl ActiveHttpCancel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn cancel(&self) {
        let context = self
            .active_request
            .lock()
            .ok()
            .and_then(|mut active| active.take());
        if let Some(context) = context {
            context.cancel();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_active_request(&self) -> bool {
        self.active_request
            .lock()
            .is_ok_and(|active| active.is_some())
    }
}

/// An open asynchronous request handle, closed by the thread that created it.
struct ActiveRequest<'a> {
    cancel: &'a ActiveHttpCancel,
    handle: WinHttpHandle,
    context: Arc<RequestContext>,
}

impl<'a> ActiveRequest<'a> {
    fn open(
        cancel: &'a ActiveHttpCancel,
        handle: WinHttpHandle,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let context = Arc::new(RequestContext::new());
        let context_value = Arc::as_ptr(&context) as usize;
        // SAFETY: `handle.0` is a valid request handle and the option value is pointer-sized.
        unsafe {
            WinHttpSetOption(
                Some(handle.0.cast_const()),
                WINHTTP_OPTION_CONTEXT_VALUE,
                Some(&context_value.to_ne_bytes()),
            )
        }
        .context("WinHttpSetOption(WINHTTP_OPTION_CONTEXT_VALUE) failed")?;

        let callback_reference = Arc::into_raw(Arc::clone(&context));
        // SAFETY: The callback matches the expected signature and its context outlives the handle
        // because `callback_reference` is only released on HANDLE_CLOSING.
        let previous = unsafe {
            WinHttpSetStatusCallback(handle.0, Some(on_request_status), CALLBACK_NOTIFICATIONS, 0)
        };
        if previous.is_some_and(|callback| callback as usize == usize::MAX) {
            let error = WinError::from_thread();
            // SAFETY: Registration failed, so WinHTTP never took over this reference.
            drop(unsafe { Arc::from_raw(callback_reference) });
            return Err(error).context("WinHttpSetStatusCallback failed");
        }

        let request = Self {
            cancel,
            handle,
            context,
        };
        let mut active = cancel
            .active_request
            .lock()
            .map_err(|_| anyhow::anyhow!("HTTP cancellation mutex poisoned"))?;
        let cancelled = is_cancelled();
        if !cancelled {
            *active = Some(Arc::clone(&request.context));
        }
        // Released before `request` can drop, because its destructor takes the same lock.
        drop(active);
        anyhow::ensure!(!cancelled, "HTTP request cancelled");
        Ok(request)
    }

    const fn as_ptr(&self) -> *mut c_void {
        self.handle.0
    }

    fn send(
        &self,
        headers: &[u16],
        body: &'static [u8],
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let body_len = u32::try_from(body.len())?;
        // SAFETY: The handle is open, `headers` holds UTF-16 code units, `body` is never freed,
        // and the context value is the one already registered for this handle.
        unsafe {
            WinHttpSendRequest(
                self.as_ptr(),
                (!headers.is_empty()).then_some(headers),
                (!body.is_empty()).then_some(body.as_ptr().cast()),
                body_len,
                body_len,
                Arc::as_ptr(&self.context) as usize,
            )
        }?;
        self.expect(Completion::Sent, is_cancelled)
    }

    fn receive_headers(&self, is_cancelled: &dyn Fn() -> bool) -> Result<()> {
        // SAFETY: The request was sent completely.
        unsafe { WinHttpReceiveResponse(self.as_ptr(), core::ptr::null_mut()) }?;
        self.expect(Completion::HeadersAvailable, is_cancelled)
    }

    fn status_code(&self) -> Result<u32> {
        let mut status_code: u32 = 0;
        let mut status_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
        // SAFETY: The request has received headers; `status_code` is a 4-byte integer buffer.
        unsafe {
            WinHttpQueryHeaders(
                self.as_ptr(),
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status_code).cast::<c_void>()),
                &raw mut status_len,
                core::ptr::null_mut(),
            )
        }
        .context("WinHttpQueryHeaders(STATUS_CODE) failed")?;
        Ok(status_code)
    }

    /// Reads the next chunk of the response body into `body` and returns its length.
    fn read_chunk(
        &self,
        body: &mut Vec<u8>,
        max_len: usize,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<usize> {
        let max_len = max_len.min(READ_CHUNK_BYTES);
        // SAFETY: The chunk buffer lives in the context until HANDLE_CLOSING, no other read is
        // pending, and asynchronous reads require a null byte counter.
        unsafe {
            WinHttpReadData(
                self.as_ptr(),
                self.context.chunk.get().cast(),
                u32::try_from(max_len)?,
                core::ptr::null_mut(),
            )
        }?;
        let Completion::Read(len) = self.context.wait(is_cancelled)? else {
            anyhow::bail!("Unexpected WinHTTP completion while reading");
        };
        // SAFETY: The read has completed, so WinHTTP no longer writes to the buffer.
        let chunk = unsafe { &*self.context.chunk.get() };
        let chunk = chunk
            .get(..len)
            .context("WinHTTP reported more bytes than requested")?;
        body.extend_from_slice(chunk);
        Ok(len)
    }

    fn expect(&self, expected: Completion, is_cancelled: &dyn Fn() -> bool) -> Result<()> {
        let completion = self.context.wait(is_cancelled)?;
        anyhow::ensure!(
            completion == expected,
            "Unexpected WinHTTP completion {completion:?}"
        );
        Ok(())
    }
}

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.cancel.active_request.lock()
            && active
                .as_ref()
                .is_some_and(|context| Arc::ptr_eq(context, &self.context))
        {
            active.take();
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
                WINHTTP_FLAG_ASYNC,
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
        let request = HttpRequest {
            url,
            query,
            headers,
            form: None,
        };
        self.fetch_json(&request, cancel, is_cancelled)
    }

    pub(crate) fn fetch_json<T: DeserializeOwned>(
        &self,
        request: &HttpRequest<'_>,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<T> {
        let bytes = self.fetch(request, cancel, is_cancelled)?;
        serde_json::from_slice(&bytes).context("Failed to parse JSON response body")
    }

    fn fetch(
        &self,
        spec: &HttpRequest<'_>,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>> {
        if is_cancelled() {
            anyhow::bail!("HTTP request cancelled");
        }

        let parsed = parse_https_url(spec.url)?;
        let full_path = build_request_path(&parsed.path_and_query, spec.query);
        let formatted_headers = format_headers(spec.headers)?;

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
                if spec.form.is_some() {
                    w!("POST")
                } else {
                    w!("GET")
                },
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
        let request = ActiveRequest::open(cancel, WinHttpHandle(raw_request), is_cancelled)?;
        let req = request.as_ptr();

        // SAFETY: `req` is an active WinHTTP request handle owned by `request`.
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

        // Following a redirect would pass the credentials on to the new address.
        let carries_credentials = spec
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        let redirect_policy = if carries_credentials {
            WINHTTP_OPTION_REDIRECT_POLICY_NEVER
        } else {
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP
        };
        // SAFETY: `req` is valid and `redirect_policy` is a 4-byte DWORD value.
        unsafe {
            WinHttpSetOption(
                Some(req.cast_const()),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&redirect_policy.to_ne_bytes()),
            )
        }
        .context("WinHttpSetOption(WINHTTP_OPTION_REDIRECT_POLICY) failed")?;

        let headers_wide: Vec<u16> = formatted_headers.encode_utf16().collect();
        request
            .send(
                &headers_wide,
                spec.form.unwrap_or_default().as_bytes(),
                is_cancelled,
            )
            .with_context(|| format!("Sending the request to {} failed", parsed.host))?;
        request
            .receive_headers(is_cancelled)
            .with_context(|| format!("Receiving the response from {} failed", parsed.host))?;

        let status = request.status_code()?;
        if !(200..300).contains(&status) {
            return Err(HttpStatusError {
                host: parsed.host,
                status,
            }
            .into());
        }

        read_response_body(&request, &parsed.host, is_cancelled)
    }
}

fn read_response_body(
    request: &ActiveRequest<'_>,
    host: &str,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        // One byte beyond the limit is enough to detect oversized responses.
        let max_len = MAX_HTTP_BODY_BYTES + 1 - body.len();
        let len = request
            .read_chunk(&mut body, max_len, is_cancelled)
            .with_context(|| format!("Reading the response from {host} failed"))?;
        if len == 0 {
            return Ok(body);
        }
        if body.len() > MAX_HTTP_BODY_BYTES {
            anyhow::bail!("HTTP response from {host} exceeded {MAX_HTTP_BODY_BYTES} byte limit");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{net::TcpListener, thread};

    use super::*;

    const fn get_request(url: &str) -> HttpRequest<'_> {
        HttpRequest {
            url,
            query: &[],
            headers: &[],
            form: None,
        }
    }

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
        let formatted =
            format_headers(&[("X-Test", "value")]).expect("valid headers should format");
        assert_eq!(formatted, "X-Test: value\r\nAccept: application/json\r\n");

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
    fn cancel_aborts_blocked_request_and_releases_its_context() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent server");
        let url = format!("https://{}/", listener.local_addr().expect("local address"));
        let client = WinHttpClient::new().expect("WinHttpOpen should succeed");
        let cancel = ActiveHttpCancel::new();

        let request = {
            let cancel = cancel.clone();
            thread::spawn(move || client.fetch(&get_request(&url), &cancel, &|| false))
        };
        let (_silent_connection, _) = listener.accept().expect("client should connect");
        let context = cancel
            .active_request
            .lock()
            .expect("cancellation mutex")
            .as_ref()
            .map(Arc::downgrade)
            .expect("request should be registered");

        let cancelled_at = Instant::now();
        cancel.cancel();
        let error = request
            .join()
            .expect("request thread should not panic")
            .expect_err("cancelled request must fail");

        assert!(format!("{error:#}").contains("cancelled"), "{error:#}");
        assert!(cancelled_at.elapsed() < Duration::from_secs(1));
        assert!(!cancel.has_active_request());
        while context.strong_count() > 0 {
            assert!(
                cancelled_at.elapsed() < Duration::from_secs(5),
                "WinHTTP should release the context after closing the handle"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn refused_connection_reports_an_error() {
        let address = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("reserve a closed port");
        let client = WinHttpClient::new().expect("WinHttpOpen should succeed");
        let cancel = ActiveHttpCancel::new();

        let error = client
            .fetch(
                &get_request(&format!("https://{address}/")),
                &cancel,
                &|| false,
            )
            .expect_err("connection should be refused");

        assert!(!format!("{error:#}").contains("cancelled"), "{error:#}");
        assert!(!cancel.has_active_request());
    }
}
