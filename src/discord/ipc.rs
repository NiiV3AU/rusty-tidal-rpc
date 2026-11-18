use std::{
    borrow::Cow,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::Serialize;
use serde::ser::Serializer;
use serde_json::{Value, json};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
            ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
            OPEN_EXISTING, ReadFile, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{PeekNamedPipe, WaitNamedPipeW},
            Threading::{CreateEventW, ResetEvent, WaitForSingleObject},
        },
    },
    core::{HSTRING, PCWSTR},
};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const IPC_PIPE_SLOTS: u32 = 10;
const IPC_HEADER_BYTES: usize = 8;
const MAX_IPC_FRAME_BYTES: usize = 256 * 1024;
const MAX_DRAIN_FRAMES: usize = 16;
const IPC_IO_TIMEOUT: Duration = Duration::from_millis(1_500);
const PIPE_BUSY_WAIT_MS: u32 = 200;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_nonce() -> String {
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("rusty-tidal-rpc-{}-{seq}", std::process::id())
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Activity<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details_url: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamps: Option<Timestamps>,
    #[serde(skip_serializing_if = "Option::is_none")]
    assets: Option<Assets<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buttons: Option<Vec<Button<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "type")]
    kind: Option<ActivityType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status_display_type: Option<StatusDisplayType>,
}

impl<'a> Activity<'a> {
    pub(crate) const fn new() -> Self {
        Self {
            state: None,
            details: None,
            details_url: None,
            timestamps: None,
            assets: None,
            buttons: None,
            kind: None,
            status_display_type: None,
        }
    }

    pub(crate) const fn activity_type(mut self, activity_type: ActivityType) -> Self {
        self.kind = Some(activity_type);
        self
    }

    pub(crate) const fn status_display_type(
        mut self,
        status_display_type: StatusDisplayType,
    ) -> Self {
        self.status_display_type = Some(status_display_type);
        self
    }

    pub(crate) fn details<S: Into<Cow<'a, str>>>(mut self, details: S) -> Self {
        self.details = Some(details.into());
        self
    }

    pub(crate) fn details_url<S: Into<Cow<'a, str>>>(mut self, details_url: S) -> Self {
        self.details_url = Some(details_url.into());
        self
    }

    pub(crate) fn state<S: Into<Cow<'a, str>>>(mut self, state: S) -> Self {
        self.state = Some(state.into());
        self
    }

    pub(crate) fn buttons(mut self, buttons: Vec<Button<'a>>) -> Self {
        self.buttons = Some(buttons);
        self
    }

    pub(crate) const fn timestamps(mut self, timestamps: Timestamps) -> Self {
        self.timestamps = Some(timestamps);
        self
    }

    pub(crate) fn assets(mut self, assets: Assets<'a>) -> Self {
        self.assets = Some(assets);
        self
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(crate) struct Timestamps {
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<i64>,
}

impl Timestamps {
    pub(crate) const fn new() -> Self {
        Self {
            start: None,
            end: None,
        }
    }

    pub(crate) const fn start(mut self, start: i64) -> Self {
        self.start = Some(start);
        self
    }

    pub(crate) const fn end(mut self, end: i64) -> Self {
        self.end = Some(end);
        self
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Assets<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    large_image: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    large_text: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    large_url: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    small_image: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    small_text: Option<Cow<'a, str>>,
}

impl<'a> Assets<'a> {
    pub(crate) const fn new() -> Self {
        Self {
            large_image: None,
            large_text: None,
            large_url: None,
            small_image: None,
            small_text: None,
        }
    }

    pub(crate) fn large_image<S: Into<Cow<'a, str>>>(mut self, large_image: S) -> Self {
        self.large_image = Some(large_image.into());
        self
    }

    pub(crate) fn large_text<S: Into<Cow<'a, str>>>(mut self, large_text: S) -> Self {
        self.large_text = Some(large_text.into());
        self
    }

    pub(crate) fn large_url<S: Into<Cow<'a, str>>>(mut self, large_url: S) -> Self {
        self.large_url = Some(large_url.into());
        self
    }

    pub(crate) fn small_image<S: Into<Cow<'a, str>>>(mut self, small_image: S) -> Self {
        self.small_image = Some(small_image.into());
        self
    }

    pub(crate) fn small_text<S: Into<Cow<'a, str>>>(mut self, small_text: S) -> Self {
        self.small_text = Some(small_text.into());
        self
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Button<'a> {
    label: Cow<'a, str>,
    url: Cow<'a, str>,
}

impl<'a> Button<'a> {
    pub(crate) fn new<L: Into<Cow<'a, str>>, U: Into<Cow<'a, str>>>(label: L, url: U) -> Self {
        Self {
            label: label.into(),
            url: url.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ActivityType {
    Listening = 2,
}

impl Serialize for ActivityType {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StatusDisplayType {
    Name = 0,
    State = 1,
    Details = 2,
}

impl Serialize for StatusDisplayType {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

#[derive(Debug)]
struct HandleGuard(HANDLE);

unsafe impl Send for HandleGuard {}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct DiscordIpcClient {
    client_id: String,
    pipe: Option<HandleGuard>,
}

impl DiscordIpcClient {
    pub(crate) fn new(client_id: &str) -> Self {
        Self {
            client_id: client_id.to_owned(),
            pipe: None,
        }
    }

    pub(crate) fn connect(&mut self) -> Result<()> {
        self.pipe = None;
        for slot in 0..IPC_PIPE_SLOTS {
            let path = format!(r"\\?\pipe\discord-ipc-{slot}");
            if let Ok(pipe) = open_overlapped_pipe(&path) {
                self.pipe = Some(pipe);
                match self.send_handshake() {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        self.pipe = None;
                        return Err(err);
                    }
                }
            }
        }
        anyhow::bail!("no responsive Discord IPC pipe found")
    }

    #[cfg(test)]
    fn connect_path(&mut self, pipe_path: &str) -> Result<()> {
        self.pipe = None;
        let pipe = open_overlapped_pipe(pipe_path)?;
        self.pipe = Some(pipe);
        if let Err(err) = self.send_handshake() {
            self.pipe = None;
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn set_activity(&self, activity: &Activity<'_>) -> Result<()> {
        let payload = json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": activity,
            },
            "nonce": next_nonce(),
        });
        self.write_json_frame(OP_FRAME, &payload)?;
        self.drain_incoming_frames()
    }

    pub(crate) fn clear_activity(&self) -> Result<()> {
        let payload = json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": Value::Null,
            },
            "nonce": next_nonce(),
        });
        self.write_json_frame(OP_FRAME, &payload)?;
        self.drain_incoming_frames()
    }

    pub(crate) fn close(&mut self) {
        if self.pipe.is_some() {
            let _ = self.write_json_frame(OP_CLOSE, &json!({}));
            self.pipe = None;
        }
    }

    fn send_handshake(&self) -> Result<()> {
        let payload = json!({
            "v": 1,
            "client_id": self.client_id,
        });
        self.write_json_frame(OP_HANDSHAKE, &payload)?;
        let (opcode, response) = self.read_json_frame(IPC_IO_TIMEOUT)?;
        validate_ipc_response(opcode, &response)
    }

    fn drain_incoming_frames(&self) -> Result<()> {
        let handle = self
            .pipe
            .as_ref()
            .map(|guard| guard.0)
            .context("Discord IPC pipe is not connected")?;

        for _ in 0..MAX_DRAIN_FRAMES {
            let mut total_available = 0u32;
            unsafe { PeekNamedPipe(handle, None, 0, None, Some(&raw mut total_available), None) }
                .context("PeekNamedPipe failed")?;

            if usize::try_from(total_available).unwrap_or(0) < IPC_HEADER_BYTES {
                return Ok(());
            }

            let (opcode, response) = self.read_json_frame(IPC_IO_TIMEOUT)?;
            validate_ipc_response(opcode, &response)?;
        }
        Ok(())
    }

    fn write_json_frame(&self, opcode: u32, payload: &Value) -> Result<()> {
        let handle = self
            .pipe
            .as_ref()
            .map(|guard| guard.0)
            .context("Discord IPC pipe is not connected")?;
        let json_bytes = serde_json::to_vec(payload).context("failed to serialize IPC frame")?;
        let frame = pack_frame(opcode, &json_bytes)?;
        write_all_overlapped(handle, &frame, IPC_IO_TIMEOUT)
    }

    fn read_json_frame(&self, timeout: Duration) -> Result<(u32, Value)> {
        let handle = self
            .pipe
            .as_ref()
            .map(|guard| guard.0)
            .context("Discord IPC pipe is not connected")?;
        let deadline = Instant::now() + timeout;

        let mut header = [0u8; IPC_HEADER_BYTES];
        read_exact_overlapped(handle, &mut header, deadline)?;
        let (opcode, length) = unpack_header(header);
        if length > MAX_IPC_FRAME_BYTES {
            anyhow::bail!("Discord IPC frame exceeds maximum size ({length} bytes)");
        }

        let mut body = vec![0u8; length];
        if !body.is_empty() {
            read_exact_overlapped(handle, &mut body, deadline)?;
        }

        let value: Value =
            serde_json::from_slice(&body).context("failed to parse Discord IPC JSON frame")?;
        Ok((opcode, value))
    }
}

fn pack_frame(opcode: u32, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        anyhow::bail!(
            "Discord IPC payload exceeds maximum size ({} bytes)",
            payload.len()
        );
    }
    let len = u32::try_from(payload.len()).context("Discord IPC payload length overflow")?;
    let mut frame = Vec::with_capacity(IPC_HEADER_BYTES + payload.len());
    frame.extend_from_slice(&opcode.to_le_bytes());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

const fn unpack_header(header: [u8; IPC_HEADER_BYTES]) -> (u32, usize) {
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    (opcode, length)
}

fn validate_ipc_response(opcode: u32, payload: &Value) -> Result<()> {
    if opcode == OP_CLOSE {
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("connection closed by Discord");
        anyhow::bail!("Discord IPC closed: {message}");
    }
    if payload.get("evt").and_then(Value::as_str) == Some("ERROR") {
        let message = payload
            .get("data")
            .and_then(|d| d.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("unknown IPC error");
        anyhow::bail!("Discord IPC error: {message}");
    }
    Ok(())
}

fn open_overlapped_pipe(path: &str) -> Result<HandleGuard> {
    let wide = HSTRING::from(path);
    for attempt in 0..2 {
        match unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            )
        } {
            Ok(handle) => return Ok(HandleGuard(handle)),
            Err(err) if attempt == 0 && err.code() == ERROR_PIPE_BUSY.to_hresult() => {
                let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_BUSY_WAIT_MS) };
            }
            Err(err) => return Err(err).context("CreateFileW failed for Discord IPC pipe"),
        }
    }
    anyhow::bail!("Discord IPC pipe remained busy")
}

fn create_overlapped_event() -> Result<HandleGuard> {
    let event = unsafe { CreateEventW(None, true, false, None) }
        .context("CreateEventW failed for overlapped pipe I/O")?;
    Ok(HandleGuard(event))
}

fn wait_overlapped_result(
    handle: HANDLE,
    event: HANDLE,
    overlapped: &mut OVERLAPPED,
    deadline: Instant,
) -> Result<u32> {
    let remaining_ms = u32::try_from(
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis(),
    )
    .unwrap_or(u32::MAX);
    let wait_status = unsafe { WaitForSingleObject(event, remaining_ms) };
    if wait_status == WAIT_OBJECT_0 {
        let mut transferred = 0u32;
        unsafe { GetOverlappedResult(handle, overlapped, &raw mut transferred, false) }
            .context("GetOverlappedResult failed after signaled wait")?;
        return Ok(transferred);
    }

    // Cancel pending I/O and drain completion before stack-allocated OVERLAPPED drops.
    unsafe {
        let _ = CancelIoEx(handle, Some(overlapped));
        let mut canceled_bytes = 0u32;
        let _ = GetOverlappedResult(handle, overlapped, &raw mut canceled_bytes, true);
    }

    if wait_status == WAIT_TIMEOUT {
        anyhow::bail!("Discord IPC I/O timed out");
    }
    anyhow::bail!("WaitForSingleObject failed with status {}", wait_status.0);
}

const fn is_pipe_eof(code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    matches!(
        code,
        ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
    )
}

fn write_all_overlapped(handle: HANDLE, data: &[u8], timeout: Duration) -> Result<()> {
    let event = create_overlapped_event()?;
    let deadline = Instant::now() + timeout;
    let mut offset = 0usize;

    while offset < data.len() {
        unsafe { ResetEvent(event.0) }.context("ResetEvent failed for IPC write")?;
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        let chunk_end = data.len();
        let write_res = unsafe {
            WriteFile(
                handle,
                Some(&data[offset..chunk_end]),
                None,
                Some(&raw mut overlapped),
            )
        };

        let written = match write_res {
            Ok(()) => {
                let mut transferred = 0u32;
                unsafe {
                    GetOverlappedResult(handle, &raw const overlapped, &raw mut transferred, false)
                }
                .context("GetOverlappedResult failed after sync WriteFile")?;
                transferred
            }
            Err(_) if unsafe { GetLastError() } == ERROR_IO_PENDING => {
                wait_overlapped_result(handle, event.0, &mut overlapped, deadline)?
            }
            Err(err) => {
                let last_err = unsafe { GetLastError() };
                if is_pipe_eof(last_err) {
                    anyhow::bail!("Discord IPC pipe disconnected during write");
                }
                return Err(err).context("WriteFile failed on Discord IPC pipe");
            }
        };

        if written == 0 {
            anyhow::bail!("Discord IPC write transferred 0 bytes");
        }
        offset += written as usize;
    }

    Ok(())
}

fn read_exact_overlapped(handle: HANDLE, buf: &mut [u8], deadline: Instant) -> Result<()> {
    let event = create_overlapped_event()?;
    let mut offset = 0usize;

    while offset < buf.len() {
        if Instant::now() >= deadline {
            anyhow::bail!("Discord IPC read timed out");
        }
        unsafe { ResetEvent(event.0) }.context("ResetEvent failed for IPC read")?;
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        let chunk_len = (buf.len() - offset).min(u32::MAX as usize);
        let read_res = unsafe {
            ReadFile(
                handle,
                Some(&mut buf[offset..offset + chunk_len]),
                None,
                Some(&raw mut overlapped),
            )
        };

        let read_bytes = match read_res {
            Ok(()) => {
                let mut transferred = 0u32;
                unsafe {
                    GetOverlappedResult(handle, &raw const overlapped, &raw mut transferred, false)
                }
                .context("GetOverlappedResult failed after sync ReadFile")?;
                transferred
            }
            Err(_) if unsafe { GetLastError() } == ERROR_IO_PENDING => {
                wait_overlapped_result(handle, event.0, &mut overlapped, deadline)?
            }
            Err(err) => {
                let last_err = unsafe { GetLastError() };
                if is_pipe_eof(last_err) {
                    anyhow::bail!("Discord IPC pipe disconnected during read");
                }
                return Err(err).context("ReadFile failed on Discord IPC pipe");
            }
        };

        if read_bytes == 0 {
            anyhow::bail!("Discord IPC read hit EOF");
        }
        offset += read_bytes as usize;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::thread;

    use windows::Win32::{
        Foundation::ERROR_PIPE_CONNECTED,
        Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX},
        System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
        },
    };

    use super::*;

    #[test]
    fn pack_and_unpack_roundtrip() {
        let payload = br#"{"v":1}"#;
        let frame = pack_frame(OP_HANDSHAKE, payload).expect("pack should succeed");
        assert_eq!(frame.len(), 8 + payload.len());
        let (op, len) = unpack_header(frame[..8].try_into().expect("8-byte header"));
        assert_eq!(op, OP_HANDSHAKE);
        assert_eq!(len, payload.len());
        assert_eq!(&frame[8..], payload);
    }

    #[test]
    fn pack_rejects_oversized_payload() {
        let huge = vec![b'a'; MAX_IPC_FRAME_BYTES + 1];
        assert!(pack_frame(OP_FRAME, &huge).is_err());
    }

    #[test]
    fn activity_serializes_listening_fields_and_skips_none() {
        let activity = Activity::new()
            .activity_type(ActivityType::Listening)
            .status_display_type(StatusDisplayType::Details)
            .details("Get Lucky")
            .details_url("https://tidal.com/browse/track/1")
            .state("Daft Punk • Playing")
            .timestamps(Timestamps::new().start(1000).end(5000))
            .assets(
                Assets::new()
                    .large_image("https://example.com/cover.jpg")
                    .large_url("https://tidal.com/browse/track/1"),
            )
            .buttons(vec![Button::new("Listen on TIDAL", "https://tidal.com/1")]);

        let json = serde_json::to_value(&activity).expect("serialize");
        assert_eq!(json["type"], 2);
        assert_eq!(json["status_display_type"], 2);
        assert_eq!(json["details"], "Get Lucky");
        assert_eq!(json["details_url"], "https://tidal.com/browse/track/1");
        assert_eq!(json["state"], "Daft Punk • Playing");
        assert_eq!(json["timestamps"]["start"], 1000);
        assert_eq!(json["timestamps"]["end"], 5000);
        assert_eq!(
            json["assets"]["large_image"],
            "https://example.com/cover.jpg"
        );
        assert_eq!(
            json["assets"]["large_url"],
            "https://tidal.com/browse/track/1"
        );
        assert!(json["assets"].get("small_image").is_none());
        assert_eq!(json["buttons"][0]["label"], "Listen on TIDAL");
        assert_eq!(json["buttons"][0]["url"], "https://tidal.com/1");

        let minimal = serde_json::to_value(Activity::new().details("Song")).expect("serialize");
        assert!(minimal.get("details_url").is_none());
        assert!(minimal.get("buttons").is_none());
    }

    #[test]
    fn validate_ipc_response_detects_close_and_error_events() {
        assert!(validate_ipc_response(OP_FRAME, &json!({ "evt": "READY" })).is_ok());
        assert!(
            validate_ipc_response(
                OP_FRAME,
                &json!({ "evt": "ERROR", "data": { "message": "bad client" } })
            )
            .is_err()
        );
        assert!(
            validate_ipc_response(OP_CLOSE, &json!({ "message": "Invalid Client ID" })).is_err()
        );
    }

    #[test]
    fn nonces_are_unique_and_non_empty() {
        let a = next_nonce();
        let b = next_nonce();
        assert_ne!(a, "");
        assert_ne!(a, b);
    }

    #[test]
    fn overlapped_named_pipe_roundtrip_connects_publishes_and_clears() {
        let pipe_name = format!(
            r"\\.\pipe\rusty-tidal-rpc-ipc-test-{}-{}",
            std::process::id(),
            NONCE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let wide = HSTRING::from(pipe_name.as_str());
        let server_raw = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                1_000,
                None,
            )
        };
        assert!(!server_raw.is_invalid(), "CreateNamedPipeW should succeed");
        let server = HandleGuard(server_raw);

        let server_thread = thread::spawn(move || {
            let server = server;
            if let Err(err) = unsafe { ConnectNamedPipe(server.0, None) } {
                assert_eq!(err.code(), ERROR_PIPE_CONNECTED.to_hresult());
            }
            let read_frame = |pipe: HANDLE| -> (u32, Value) {
                let mut hdr = [0u8; 8];
                let mut read = 0u32;
                let mut off = 0usize;
                while off < 8 {
                    unsafe { ReadFile(pipe, Some(&mut hdr[off..]), Some(&raw mut read), None) }
                        .expect("server read header");
                    off += read as usize;
                }
                let (op, len) = unpack_header(hdr);
                let mut body = vec![0u8; len];
                let mut body_off = 0usize;
                while body_off < len {
                    unsafe {
                        ReadFile(pipe, Some(&mut body[body_off..]), Some(&raw mut read), None)
                    }
                    .expect("server read body");
                    body_off += read as usize;
                }
                let val: Value = serde_json::from_slice(&body).expect("server json");
                (op, val)
            };

            let (op0, hs) = read_frame(server.0);
            assert_eq!(op0, OP_HANDSHAKE);
            assert_eq!(hs["client_id"], "123456789012345678");
            let ready = pack_frame(OP_FRAME, br#"{"cmd":"DISPATCH","evt":"READY","data":{}}"#)
                .expect("pack ready");
            let mut written = 0u32;
            unsafe { WriteFile(server.0, Some(&ready), Some(&raw mut written), None) }
                .expect("write ready");
            let _ = unsafe { FlushFileBuffers(server.0) };

            let (op1, act) = read_frame(server.0);
            assert_eq!(op1, OP_FRAME);
            assert_eq!(act["cmd"], "SET_ACTIVITY");
            assert_eq!(act["args"]["activity"]["details"], "Test Song");

            let (op2, clr) = read_frame(server.0);
            assert_eq!(op2, OP_FRAME);
            assert!(clr["args"]["activity"].is_null());

            let (op3, _) = read_frame(server.0);
            assert_eq!(op3, OP_CLOSE);
        });

        let mut client = DiscordIpcClient::new("123456789012345678");
        client
            .connect_path(&pipe_name)
            .expect("client connect should succeed");
        let activity = Activity::new().details("Test Song");
        client
            .set_activity(&activity)
            .expect("set_activity should succeed");
        client
            .clear_activity()
            .expect("clear_activity should succeed");
        client.close();

        server_thread.join().expect("server thread finished");
    }

    #[test]
    fn overlapped_read_times_out_cleanly_when_server_is_silent() {
        let pipe_name = format!(
            r"\\.\pipe\rusty-tidal-rpc-timeout-test-{}-{}",
            std::process::id(),
            NONCE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let wide = HSTRING::from(pipe_name.as_str());
        let server_raw = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                1_000,
                None,
            )
        };
        assert!(!server_raw.is_invalid(), "CreateNamedPipeW should succeed");
        let _server = HandleGuard(server_raw);

        let pipe = open_overlapped_pipe(&pipe_name).expect("open pipe");
        let client = DiscordIpcClient {
            client_id: "123456789012345678".to_owned(),
            pipe: Some(pipe),
        };
        let err = client
            .read_json_frame(Duration::from_millis(60))
            .expect_err("silent pipe should time out cleanly");
        assert!(err.to_string().contains("timed out"));
    }
}
