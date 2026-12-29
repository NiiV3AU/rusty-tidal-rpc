use std::sync::OnceLock;

use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
};

use crate::config::is_valid_country_code;

struct LocalWinRtGuard(bool);

impl LocalWinRtGuard {
    fn enter() -> Self {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Self(true),
            Err(err) if err.code() == RPC_E_CHANGED_MODE => Self(false),
            Err(_) => Self(false),
        }
    }
}

impl Drop for LocalWinRtGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

pub(crate) fn system_country_code() -> &'static str {
    static COUNTRY_CODE: OnceLock<String> = OnceLock::new();
    COUNTRY_CODE.get_or_init(|| {
        let _winrt = LocalWinRtGuard::enter();
        let code = windows::Globalization::GeographicRegion::new()
            .and_then(|region| region.CodeTwoLetter())
            .map(|c| c.to_string_lossy())
            .ok();

        if let Some(c) = code
            && is_valid_country_code(&c)
        {
            return c;
        }
        "US".to_string()
    })
}
