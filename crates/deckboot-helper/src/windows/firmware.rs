//! Native Windows UEFI NVRAM [`FirmwareBackend`] using `GetFirmwareEnvironmentVariableExW`
//! and `SetFirmwareEnvironmentVariableExW` (zero external commands, ADR-0003).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, decode_boot_order, format_boot_var_name,
};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::System::WindowsProgramming::{
    GetFirmwareEnvironmentVariableExW, SetFirmwareEnvironmentVariableExW,
};
use windows_core::PCWSTR;

use crate::model::{EfiVarRecord, HelperError};
use crate::traits::FirmwareBackend;
use crate::windows::privilege::enable_system_environment_privilege;
use crate::windows_logic::{
    FirmwareReadAction, INITIAL_FIRMWARE_VAR_BUF_BYTES, MAX_FIRMWARE_VAR_BUF_BYTES,
    WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_ENVVAR_NOT_FOUND, WIN32_ERROR_INSUFFICIENT_BUFFER,
    WIN32_ERROR_INVALID_FUNCTION, WIN32_ERROR_PRIVILEGE_NOT_HELD, build_boot_var_probe_plan,
    classify_firmware_read_error, classify_firmware_write_error, format_win32_efi_guid,
    to_wide_nul,
};

/// Native Win32 UEFI firmware variable backend powered by `windows-rs`.
#[derive(Debug, Default)]
pub struct WindowsFirmwareBackend {
    privilege_ready: AtomicBool,
}

impl WindowsFirmwareBackend {
    #[must_use]
    pub fn new() -> Self {
        Self {
            privilege_ready: AtomicBool::new(false),
        }
    }

    fn ensure_privilege(&self) -> Result<(), HelperError> {
        if self.privilege_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        enable_system_environment_privilege()?;
        self.privilege_ready.store(true, Ordering::Release);
        Ok(())
    }
}

impl FirmwareBackend for WindowsFirmwareBackend {
    fn read_var(&self, guid: &str, name: &str) -> Result<Option<EfiVarRecord>, HelperError> {
        self.ensure_privilege()?;
        let braced_guid = format_win32_efi_guid(guid)?;
        let wide_name = to_wide_nul(name)?;
        let wide_guid = to_wide_nul(&braced_guid)?;

        let mut buf = vec![0u8; INITIAL_FIRMWARE_VAR_BUF_BYTES];
        loop {
            let mut attrs = 0u32;
            let buf_len_u32 = u32::try_from(buf.len()).map_err(|_| HelperError::FirmwareIo {
                detail: format!("firmware read buffer length overflow: {}", buf.len()),
            })?;

            // SAFETY: `wide_name` and `wide_guid` are NUL-terminated UTF-16 strings; `buf` is
            // writable for `buf_len_u32` bytes and `attrs` is a valid writable `u32`.
            let written = unsafe {
                GetFirmwareEnvironmentVariableExW(
                    PCWSTR(wide_name.as_ptr()),
                    PCWSTR(wide_guid.as_ptr()),
                    Some(buf.as_mut_ptr().cast::<c_void>()),
                    buf_len_u32,
                    Some(&mut attrs),
                )
            };

            if written > 0 {
                buf.truncate(written as usize);
                return Ok(Some(EfiVarRecord {
                    attributes: attrs,
                    data: buf,
                }));
            }

            // SAFETY: `GetLastError` reads thread-local error set by `GetFirmwareEnvironmentVariableExW`.
            let err = unsafe { GetLastError() }.0;
            if err == 0 {
                return Ok(Some(EfiVarRecord {
                    attributes: attrs,
                    data: Vec::new(),
                }));
            }

            match classify_firmware_read_error(err, buf.len(), MAX_FIRMWARE_VAR_BUF_BYTES) {
                FirmwareReadAction::NotFound => return Ok(None),
                FirmwareReadAction::RetryWithSize(next_len) => {
                    buf.resize(next_len, 0);
                }
                FirmwareReadAction::PermissionDenied(detail) => {
                    return Err(HelperError::PermissionDenied { detail });
                }
                FirmwareReadAction::UnsupportedFirmware(detail)
                | FirmwareReadAction::IoError(detail) => {
                    return Err(HelperError::FirmwareIo { detail });
                }
            }
        }
    }

    fn write_var(
        &self,
        guid: &str,
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), HelperError> {
        self.ensure_privilege()?;
        let braced_guid = format_win32_efi_guid(guid)?;
        let wide_name = to_wide_nul(name)?;
        let wide_guid = to_wide_nul(&braced_guid)?;
        let size = u32::try_from(data.len()).map_err(|_| HelperError::FirmwareIo {
            detail: format!(
                "UEFI variable '{name}' payload too large ({} bytes)",
                data.len()
            ),
        })?;
        let ptr = if data.is_empty() {
            None
        } else {
            Some(data.as_ptr().cast::<c_void>())
        };

        // SAFETY: `wide_name` and `wide_guid` are valid NUL-terminated UTF-16 strings; `ptr`
        // points to `size` readable bytes when `Some`.
        let res = unsafe {
            SetFirmwareEnvironmentVariableExW(
                PCWSTR(wide_name.as_ptr()),
                PCWSTR(wide_guid.as_ptr()),
                ptr,
                size,
                attributes,
            )
        };
        if res.is_err() {
            // SAFETY: `GetLastError` reads thread-local error from `SetFirmwareEnvironmentVariableExW`.
            let err = unsafe { GetLastError() }.0;
            return Err(classify_firmware_write_error(err, name));
        }
        Ok(())
    }

    fn delete_var(&self, guid: &str, name: &str) -> Result<(), HelperError> {
        self.ensure_privilege()?;
        let braced_guid = format_win32_efi_guid(guid)?;
        let wide_name = to_wide_nul(name)?;
        let wide_guid = to_wide_nul(&braced_guid)?;

        // SAFETY: Passing `None` and `0` deletes the UEFI variable per Microsoft documentation.
        let res = unsafe {
            SetFirmwareEnvironmentVariableExW(
                PCWSTR(wide_name.as_ptr()),
                PCWSTR(wide_guid.as_ptr()),
                None,
                0,
                EFI_VARIABLE_NV_BS_RT,
            )
        };
        if res.is_err() {
            // SAFETY: `GetLastError` reads thread-local error from `SetFirmwareEnvironmentVariableExW`.
            let err = unsafe { GetLastError() }.0;
            if err == WIN32_ERROR_ENVVAR_NOT_FOUND {
                return Ok(());
            }
            return Err(classify_firmware_write_error(err, name));
        }
        Ok(())
    }

    fn list_boot_vars(&self) -> Result<Vec<u16>, HelperError> {
        self.ensure_privilege()?;

        let boot_order = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")?
            .and_then(|rec| decode_boot_order(&rec.data).ok())
            .unwrap_or_default();
        let boot_current = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootCurrent")?
            .filter(|rec| rec.data.len() == 2)
            .map(|rec| u16::from_le_bytes([rec.data[0], rec.data[1]]));
        let boot_next = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")?
            .filter(|rec| rec.data.len() == 2)
            .map(|rec| u16::from_le_bytes([rec.data[0], rec.data[1]]));

        let candidates = build_boot_var_probe_plan(&boot_order, boot_current, boot_next);
        let braced_guid = format_win32_efi_guid(EFI_GLOBAL_VARIABLE_GUID_STR)?;
        let wide_guid = to_wide_nul(&braced_guid)?;

        let mut probe_buf = [0u8; 256];
        let mut present = Vec::new();
        for slot in candidates {
            let name = format_boot_var_name(slot);
            let wide_name = to_wide_nul(&name)?;
            let mut attrs = 0u32;

            // SAFETY: `wide_name` and `wide_guid` are NUL-terminated UTF-16 strings; `probe_buf`
            // is valid for 256 writable bytes.
            let written = unsafe {
                GetFirmwareEnvironmentVariableExW(
                    PCWSTR(wide_name.as_ptr()),
                    PCWSTR(wide_guid.as_ptr()),
                    Some(probe_buf.as_mut_ptr().cast::<c_void>()),
                    probe_buf.len() as u32,
                    Some(&mut attrs),
                )
            };

            if written > 0 {
                present.push(slot);
                continue;
            }

            // SAFETY: `GetLastError` reads thread-local error code from probe call.
            let err = unsafe { GetLastError() }.0;
            match err {
                WIN32_ERROR_INSUFFICIENT_BUFFER => present.push(slot),
                0 | WIN32_ERROR_ENVVAR_NOT_FOUND => {}
                WIN32_ERROR_PRIVILEGE_NOT_HELD | WIN32_ERROR_ACCESS_DENIED => {
                    return Err(HelperError::PermissionDenied {
                        detail: format!(
                            "missing SeSystemEnvironmentPrivilege while enumerating BootXXXX entries (Win32 error {err})"
                        ),
                    });
                }
                WIN32_ERROR_INVALID_FUNCTION => {
                    return Err(HelperError::FirmwareIo {
                        detail:
                            "UEFI firmware variables unavailable (Win32 ERROR_INVALID_FUNCTION)"
                                .to_string(),
                    });
                }
                other => {
                    return Err(HelperError::FirmwareIo {
                        detail: format!(
                            "GetFirmwareEnvironmentVariableExW('{name}') failed during BootXXXX scan (Win32 error {other})"
                        ),
                    });
                }
            }
        }

        Ok(present)
    }
}
