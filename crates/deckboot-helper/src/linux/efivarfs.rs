use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use boot_config::boot_option::{EFI_GLOBAL_VARIABLE_GUID_STR, parse_boot_var_name};

use crate::model::{EfiVarRecord, HelperError};
use crate::traits::FirmwareBackend;

/// Default Linux `efivarfs` mount point.
pub const DEFAULT_EFIVARS_DIR: &str = "/sys/firmware/efi/efivars";

// Linux <linux/fs.h> ioctl numbers on x86_64/64-bit (`_IOR('f', 1, long)` / `_IOW('f', 2, long)`).
const FS_IOC_GETFLAGS: libc::Ioctl = 0x8008_6601u32 as libc::Ioctl;
const FS_IOC_SETFLAGS: libc::Ioctl = 0x4008_6602u32 as libc::Ioctl;
const FS_IMMUTABLE_FL: libc::c_long = 0x0000_0010;

/// Linux `efivarfs` [`FirmwareBackend`].
///
/// Honors Linux `efivarfs` kernel contracts:
/// - Reads/writes `[4-byte LE UEFI attributes || payload]`
/// - Clears `FS_IMMUTABLE_FL` via `FS_IOC_GETFLAGS`/`FS_IOC_SETFLAGS` before writes/deletes
/// - Writes the complete `[attrs || payload]` buffer in a single `write(2)` syscall
#[derive(Clone, Debug)]
pub struct EfivarfsBackend {
    dir: PathBuf,
}

impl EfivarfsBackend {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    #[must_use]
    pub fn system_default() -> Self {
        Self::new(DEFAULT_EFIVARS_DIR)
    }

    fn var_path(&self, guid: &str, name: &str) -> Result<PathBuf, HelperError> {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\0')
            || guid.is_empty()
            || guid.contains('/')
            || guid.contains('\0')
        {
            return Err(HelperError::FirmwareIo {
                detail: format!("invalid EFI variable identifier '{name}-{guid}'"),
            });
        }
        Ok(self
            .dir
            .join(format!("{name}-{}", guid.to_ascii_lowercase())))
    }
}

impl FirmwareBackend for EfivarfsBackend {
    fn read_var(&self, guid: &str, name: &str) -> Result<Option<EfiVarRecord>, HelperError> {
        let path = self.var_path(guid, name)?;
        let raw = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(HelperError::FirmwareIo {
                    detail: format!("failed to read {}: {e}", path.display()),
                });
            }
        };
        if raw.len() < 4 {
            return Err(HelperError::FirmwareIo {
                detail: format!(
                    "efivar {} truncated ({} bytes < 4-byte attribute header)",
                    path.display(),
                    raw.len()
                ),
            });
        }
        let attributes = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        Ok(Some(EfiVarRecord {
            attributes,
            data: raw[4..].to_vec(),
        }))
    }

    fn write_var(
        &self,
        guid: &str,
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), HelperError> {
        let path = self.var_path(guid, name)?;
        if path.exists() {
            clear_immutable_flag(&path)?;
        }

        let mut wire = Vec::with_capacity(4 + data.len());
        wire.extend_from_slice(&attributes.to_le_bytes());
        wire.extend_from_slice(data);

        single_syscall_write(&path, &wire)
    }

    fn delete_var(&self, guid: &str, name: &str) -> Result<(), HelperError> {
        let path = self.var_path(guid, name)?;
        if !path.exists() {
            return Ok(());
        }
        clear_immutable_flag(&path)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(HelperError::FirmwareIo {
                detail: format!("failed to unlink {}: {e}", path.display()),
            }),
        }
    }

    fn list_boot_vars(&self) -> Result<Vec<u16>, HelperError> {
        let suffix = format!("-{}", EFI_GLOBAL_VARIABLE_GUID_STR.to_ascii_lowercase());
        let entries = match fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(HelperError::FirmwareIo {
                    detail: format!("failed to list {}: {e}", self.dir.display()),
                });
            }
        };

        let mut out = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            if let Some(var_name) = name_str.strip_suffix(&suffix)
                && let Some(num) = parse_boot_var_name(var_name)
            {
                out.push(num);
            }
        }
        out.sort_unstable();
        Ok(out)
    }
}

fn clear_immutable_flag(path: &Path) -> Result<(), HelperError> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(HelperError::FirmwareIo {
                detail: format!(
                    "failed to open {} to inspect immutable flag: {e}",
                    path.display()
                ),
            });
        }
    };
    let mut flags: libc::c_long = 0;
    // SAFETY: `FS_IOC_GETFLAGS` expects a pointer to `c_long` on a valid open file descriptor.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS, &mut flags) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        // Non-efivarfs filesystems (e.g., tmpfs in unprivileged tests) return ENOTTY/EOPNOTSUPP.
        if matches!(
            err.raw_os_error(),
            Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL)
        ) {
            return Ok(());
        }
        return Err(HelperError::FirmwareIo {
            detail: format!("FS_IOC_GETFLAGS failed on {}: {err}", path.display()),
        });
    }

    if (flags & FS_IMMUTABLE_FL) != 0 {
        let cleared = flags & !FS_IMMUTABLE_FL;
        // SAFETY: `FS_IOC_SETFLAGS` expects a pointer to `c_long` on a valid open file descriptor.
        let set_rc = unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_SETFLAGS, &cleared) };
        if set_rc != 0 {
            let err = io::Error::last_os_error();
            return Err(HelperError::FirmwareIo {
                detail: format!(
                    "FS_IOC_SETFLAGS (clear FS_IMMUTABLE_FL) failed on {}: {err}",
                    path.display()
                ),
            });
        }
    }
    Ok(())
}

/// Writes `buf` to `path` in a single `write(2)` syscall as required by Linux `efivarfs`.
fn single_syscall_write(path: &Path, buf: &[u8]) -> Result<(), HelperError> {
    let c_path =
        CString::new(path.as_os_str().as_bytes()).map_err(|_| HelperError::FirmwareIo {
            detail: format!("interior NUL in efivar path: {}", path.display()),
        })?;

    // SAFETY: `c_path` is a valid NUL-terminated C string; `mode` is passed as `c_uint` for O_CREAT.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
            0o644 as libc::c_uint,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return Err(HelperError::FirmwareIo {
            detail: format!("open({}) failed: {err}", path.display()),
        });
    }

    // SAFETY: `fd` is an open writable descriptor and `buf` is valid for `buf.len()` bytes.
    let written = unsafe { libc::write(fd, buf.as_ptr().cast::<libc::c_void>(), buf.len()) };
    let write_err = if written < 0 {
        Some(io::Error::last_os_error())
    } else {
        None
    };

    // SAFETY: Closing our owned descriptor once.
    let close_rc = unsafe { libc::close(fd) };

    if let Some(err) = write_err {
        return Err(HelperError::FirmwareIo {
            detail: format!("single-syscall write({}) failed: {err}", path.display()),
        });
    }
    if written as usize != buf.len() {
        return Err(HelperError::FirmwareIo {
            detail: format!(
                "short write on {}: wrote {written} of {} bytes",
                path.display(),
                buf.len()
            ),
        });
    }
    if close_rc != 0 {
        let err = io::Error::last_os_error();
        return Err(HelperError::FirmwareIo {
            detail: format!("close({}) failed: {err}", path.display()),
        });
    }
    Ok(())
}
