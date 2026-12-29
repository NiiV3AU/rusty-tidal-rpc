use std::slice;

use windows::Win32::{
    Foundation::{HGLOBAL, HWND},
    System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::CF_UNICODETEXT,
    },
};

struct OpenedClipboard;

impl OpenedClipboard {
    fn open(owner: HWND) -> Option<Self> {
        // SAFETY: `owner` is a window of the calling thread.
        unsafe { OpenClipboard(Some(owner)) }.ok().map(|()| Self)
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: This value only exists while this thread has the clipboard open.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub(crate) fn read_text(owner: HWND) -> Option<String> {
    let _clipboard = OpenedClipboard::open(owner)?;
    // SAFETY: The clipboard is open; the returned memory stays valid until it is closed.
    let handle = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT.0)) }.ok()?;
    let memory = HGLOBAL(handle.0);
    // SAFETY: `memory` is a global memory handle owned by the clipboard.
    let data = unsafe { GlobalLock(memory) };
    if data.is_null() {
        return None;
    }
    // SAFETY: The locked block holds `GlobalSize` bytes and is aligned for UTF-16 text.
    let text = unsafe {
        let units = slice::from_raw_parts(data.cast::<u16>(), GlobalSize(memory) / 2);
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    };
    // SAFETY: Balances the successful `GlobalLock` above.
    unsafe {
        let _ = GlobalUnlock(memory);
    }
    Some(text)
}
