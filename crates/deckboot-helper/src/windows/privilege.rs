//! Native Windows privilege, UAC elevation status, and `ShellExecuteExW("runas")` helpers.

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW,
    SE_PRIVILEGE_ENABLED, SE_SYSTEM_ENVIRONMENT_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION,
    TOKEN_PRIVILEGES, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::PCWSTR;

use crate::model::HelperError;
use crate::windows_logic::{
    ElevationStatus, UacElevationPlan, WIN32_ERROR_CANCELLED, classify_privilege_adjust_error,
    classify_token_elevation, to_wide_nul,
};

/// RAII wrapper ensuring Win32 `HANDLE` values are always closed on drop.
pub(crate) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    pub(crate) fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `self.0` is an owned valid Win32 handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Inspects the current process access token via `GetTokenInformation(TokenElevation)`.
pub fn check_elevation_status() -> Result<ElevationStatus, HelperError> {
    let mut raw_token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the lifetime of this process;
    // `raw_token` is initialized on success and wrapped in `OwnedHandle`.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }.map_err(|e| {
        HelperError::PermissionDenied {
            detail: format!("OpenProcessToken(TOKEN_QUERY) failed: {e}"),
        }
    })?;
    let token = OwnedHandle::new(raw_token);

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len = 0u32;
    // SAFETY: `token` is a valid queryable token handle and `elevation` is writable for `size_of::<TOKEN_ELEVATION>()`.
    unsafe {
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned_len,
        )
    }
    .map_err(|e| HelperError::PermissionDenied {
        detail: format!("GetTokenInformation(TokenElevation) failed: {e}"),
    })?;

    Ok(classify_token_elevation(elevation.TokenIsElevated))
}

/// Returns `true` iff the current process token is UAC-elevated (Administrator / SYSTEM).
pub fn is_process_elevated() -> Result<bool, HelperError> {
    Ok(check_elevation_status()? == ElevationStatus::Elevated)
}

/// Enables `SeSystemEnvironmentPrivilege` on the current process token as required by
/// `GetFirmwareEnvironmentVariableExW` and `SetFirmwareEnvironmentVariableExW`.
///
/// Explicitly verifies `GetLastError() != ERROR_NOT_ALL_ASSIGNED` after `AdjustTokenPrivileges`
/// because Win32 returns success even when the privilege could not be assigned.
pub fn enable_system_environment_privilege() -> Result<(), HelperError> {
    let mut raw_token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle; `raw_token` is wrapped in `OwnedHandle`.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut raw_token,
        )
    }
    .map_err(|e| HelperError::PermissionDenied {
        detail: format!("OpenProcessToken(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY) failed: {e}"),
    })?;
    let token = OwnedHandle::new(raw_token);

    let mut luid = LUID::default();
    // SAFETY: `SE_SYSTEM_ENVIRONMENT_NAME` is a valid static NUL-terminated wide string and `luid` is writable.
    unsafe { LookupPrivilegeValueW(PCWSTR::null(), SE_SYSTEM_ENVIRONMENT_NAME, &mut luid) }
        .map_err(|e| HelperError::PermissionDenied {
            detail: format!("LookupPrivilegeValueW(SE_SYSTEM_ENVIRONMENT_NAME) failed: {e}"),
        })?;

    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };

    // SAFETY: `token` is an open token with `TOKEN_ADJUST_PRIVILEGES` and `tp` is a valid `TOKEN_PRIVILEGES`.
    let adjust_res = unsafe { AdjustTokenPrivileges(token.raw(), false, Some(&tp), 0, None, None) };
    // SAFETY: `GetLastError` reads thread-local last error set by `AdjustTokenPrivileges`.
    let last_err = unsafe { GetLastError() }.0;

    if let Err(e) = adjust_res {
        if last_err != 0 {
            classify_privilege_adjust_error(last_err)?;
        }
        return Err(HelperError::PermissionDenied {
            detail: format!("AdjustTokenPrivileges failed: {e}"),
        });
    }

    // Mandatory verification: `AdjustTokenPrivileges` can return Ok(()) while setting ERROR_NOT_ALL_ASSIGNED!
    classify_privilege_adjust_error(last_err)
}

/// Launches an elevated copy of the helper executable via `ShellExecuteExW("runas", ...)`
/// and waits for completion, returning the child process exit code.
pub fn relaunch_elevated_uac(plan: &UacElevationPlan) -> Result<u32, HelperError> {
    let verb_w = to_wide_nul(plan.verb)?;
    let file_w = to_wide_nul(&plan.file)?;
    let params_w = to_wide_nul(&plan.parameters)?;

    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: All wide buffers remain alive across the `ShellExecuteExW` call and `info.cbSize` is exact.
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        // SAFETY: `GetLastError` reads thread-local error code from `ShellExecuteExW`.
        let err_code = unsafe { GetLastError() }.0;
        if err_code == WIN32_ERROR_CANCELLED {
            return Err(HelperError::PermissionDenied {
                detail: "UAC elevation request was cancelled by the user (ERROR_CANCELLED)"
                    .to_string(),
            });
        }
        return Err(HelperError::PermissionDenied {
            detail: format!("ShellExecuteExW(\"runas\") failed (Win32 error {err_code}): {e}"),
        });
    }

    if info.hProcess.is_invalid() || info.hProcess.0.is_null() {
        return Err(HelperError::ServiceIo {
            detail: "ShellExecuteExW(\"runas\") did not return a child process handle".to_string(),
        });
    }
    let child = OwnedHandle::new(info.hProcess);

    // SAFETY: `child` is a valid process handle returned by `ShellExecuteExW`.
    let _ = unsafe { WaitForSingleObject(child.raw(), INFINITE) };
    let mut exit_code = 1u32;
    // SAFETY: `child` is a valid completed process handle and `exit_code` is writable.
    unsafe { GetExitCodeProcess(child.raw(), &mut exit_code) }.map_err(|e| {
        HelperError::ServiceIo {
            detail: format!("GetExitCodeProcess failed after UAC relaunch: {e}"),
        }
    })?;
    Ok(exit_code)
}
