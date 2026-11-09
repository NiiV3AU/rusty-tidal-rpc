use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
        },
        System::Threading::CreateMutexW,
    },
    core::PCWSTR,
};

#[derive(Debug)]
pub(crate) struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    #[allow(clippy::match_same_arms)]
    pub(crate) fn acquire(name: PCWSTR) -> Option<Self> {
        // SAFETY: Calling CreateMutexW with None attributes and a valid PCWSTR wide-string literal.
        let handle = match unsafe { CreateMutexW(None, true, name) } {
            Ok(handle) => handle,
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return None,
            Err(_) => return None,
        };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            None
        } else {
            Some(Self { handle })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;

    #[test]
    fn single_instance_guard_prevents_duplicate_acquisition() {
        let name = w!("Local\\tidal-discord-rpc-test-instance-lock");
        let first = SingleInstanceGuard::acquire(name);
        assert!(first.is_some(), "First acquisition must succeed");

        let second = SingleInstanceGuard::acquire(name);
        assert!(
            second.is_none(),
            "Second acquisition must fail while first is held"
        );

        drop(first);

        let third = SingleInstanceGuard::acquire(name);
        assert!(
            third.is_some(),
            "Acquisition must succeed after previous guard is dropped"
        );
    }
}
