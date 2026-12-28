use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::core::sha256_hex;
use crate::model::{HelperError, HostEspCandidate, MAX_EFI_BYTES};
use crate::traits::EspBackend;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Cross-platform filesystem [`EspBackend`] strictly confined to `<host_esp>/EFI/deckboot/`.
///
/// Guarantees:
/// - Rejects any path traversal (`..`, absolute paths, root/prefix components, `.tmp.` prefixes)
/// - Rejects symlinks anywhere along `<host_esp>/EFI/deckboot/<rel_name>`
/// - Writes via create-new temp file -> `sync_all()` -> read-back SHA-256 verification ->
///   atomic `rename` -> parent directory `sync_all()`
/// - Never touches files outside `<host_esp>/EFI/deckboot/`
#[derive(Clone, Debug, Default)]
pub struct FsEspBackend;

impl FsEspBackend {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl EspBackend for FsEspBackend {
    fn read_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        let target = resolve_confined_deckboot_path(Path::new(&esp.mount_path), rel_name, true)?;
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if !meta.is_file() || meta.len() > MAX_EFI_BYTES as u64 {
                    return Err(HelperError::StorageIo {
                        detail: format!("invalid file or size at {}", target.display()),
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(HelperError::StorageIo {
                    detail: format!("failed to stat {}: {e}", target.display()),
                });
            }
        }
        fs::read(&target)
            .map(Some)
            .map_err(|e| HelperError::StorageIo {
                detail: format!("failed to read {}: {e}", target.display()),
            })
    }

    fn atomic_write_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
        data: &[u8],
        expected_sha256: &str,
    ) -> Result<String, HelperError> {
        let input_hash = sha256_hex(data);
        if input_hash != expected_sha256 {
            return Err(HelperError::IntegrityMismatch {
                detail: format!(
                    "pre-write SHA-256 mismatch for {rel_name}: expected {expected_sha256}, got {input_hash}"
                ),
            });
        }

        let esp_root = Path::new(&esp.mount_path);
        let deckboot_dir = ensure_confined_deckboot_dir(esp_root)?;
        let target = resolve_confined_deckboot_path(esp_root, rel_name, true)?;
        let parent = target.parent().unwrap_or(&deckboot_dir);

        if parent != deckboot_dir {
            ensure_no_symlinks_between(&deckboot_dir, parent)?;
            fs::create_dir_all(parent).map_err(|e| HelperError::StorageIo {
                detail: format!("failed to create {}: {e}", parent.display()),
            })?;
            ensure_no_symlinks_between(&deckboot_dir, parent)?;
        }

        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            return Err(HelperError::StorageIo {
                detail: format!(
                    "refusing to overwrite symlink inside EFI/deckboot: {}",
                    target.display()
                ),
            });
        }

        let file_name =
            target
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| HelperError::StorageIo {
                    detail: format!("invalid filename in target path: {rel_name}"),
                })?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> Result<(), HelperError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .map_err(|e| HelperError::StorageIo {
                    detail: format!("failed to create temp file {}: {e}", tmp_path.display()),
                })?;
            file.write_all(data).map_err(|e| HelperError::StorageIo {
                detail: format!("failed to write temp file {}: {e}", tmp_path.display()),
            })?;
            file.sync_all().map_err(|e| HelperError::StorageIo {
                detail: format!("failed to fsync temp file {}: {e}", tmp_path.display()),
            })?;
            drop(file);

            // Read-back SHA-256 verification before atomic rename.
            let verify_bytes = fs::read(&tmp_path).map_err(|e| HelperError::StorageIo {
                detail: format!(
                    "failed to read back temp file {} for verification: {e}",
                    tmp_path.display()
                ),
            })?;
            let actual_hash = sha256_hex(&verify_bytes);
            if actual_hash != expected_sha256 {
                return Err(HelperError::IntegrityMismatch {
                    detail: format!(
                        "read-back SHA-256 mismatch on {}: expected {expected_sha256}, got {actual_hash}",
                        tmp_path.display()
                    ),
                });
            }

            fs::rename(&tmp_path, &target).map_err(|e| HelperError::StorageIo {
                detail: format!(
                    "atomic rename {} -> {} failed: {e}",
                    tmp_path.display(),
                    target.display()
                ),
            })?;

            sync_directory(parent)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;

        Ok(target.to_string_lossy().into_owned())
    }

    fn remove_deckboot_file(&self, esp: &HostEspCandidate, name: &str) -> Result<(), HelperError> {
        if !matches!(
            name,
            crate::DECKBOOT_EFI_FILENAME
                | crate::DECKBOOT_CONFIG_FILENAME
                | boot_config::ROLLBACK_MARKER
        ) {
            return Err(HelperError::StorageIo {
                detail: "unexpected rollback filename".into(),
            });
        }
        let target = resolve_confined_deckboot_path(Path::new(&esp.mount_path), name, true)?;
        match fs::remove_file(&target) {
            Ok(()) => sync_directory(&deckboot_dir_path(Path::new(&esp.mount_path))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(HelperError::StorageIo {
                detail: format!("failed to remove {}: {e}", target.display()),
            }),
        }
    }

    fn remove_deckboot_dir(&self, esp: &HostEspCandidate) -> Result<bool, HelperError> {
        let esp_root = Path::new(&esp.mount_path);
        let efi_dir = esp_root.join("EFI");
        let deckboot_dir = deckboot_dir_path(esp_root);

        if let Ok(meta) = fs::symlink_metadata(&efi_dir)
            && meta.file_type().is_symlink()
        {
            return Err(HelperError::StorageIo {
                detail: format!("refusing to traverse symlink at {}", efi_dir.display()),
            });
        }

        match fs::symlink_metadata(&deckboot_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(HelperError::StorageIo {
                        detail: format!("refusing to remove symlink at {}", deckboot_dir.display()),
                    });
                }
                fs::remove_dir_all(&deckboot_dir).map_err(|e| HelperError::StorageIo {
                    detail: format!("failed to remove {}: {e}", deckboot_dir.display()),
                })?;
                if efi_dir.exists() {
                    let _ = sync_directory(&efi_dir);
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(HelperError::StorageIo {
                detail: format!("failed to stat {}: {e}", deckboot_dir.display()),
            }),
        }
    }

    fn file_exists_on_esp(
        &self,
        esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<bool, HelperError> {
        let Some(resolved) = resolve_readonly_esp_path(Path::new(&esp.mount_path), rel_path)?
        else {
            return Ok(false);
        };
        Ok(resolved.is_file())
    }

    fn native_efi_header(
        &self,
        esp: &HostEspCandidate,
        path: &str,
    ) -> Result<Option<(Vec<u8>, u64)>, HelperError> {
        let Some(resolved) = resolve_readonly_esp_path(Path::new(&esp.mount_path), path)? else {
            return Ok(None);
        };
        let io = |e| HelperError::StorageIo {
            detail: format!("cannot read native EFI {}: {e}", resolved.display()),
        };
        let file = fs::File::open(&resolved).map_err(io)?;
        let meta = file.metadata().map_err(io)?;
        if !meta.is_file() {
            return Ok(None);
        }
        let mut header = vec![0; meta.len().min(16 * 1024) as usize];
        (&file).read_exact(&mut header).map_err(io)?;
        Ok(Some((header, meta.len())))
    }

    fn read_esp_file_readonly(
        &self,
        esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        let Some(resolved) = resolve_readonly_esp_path(Path::new(&esp.mount_path), rel_path)?
        else {
            return Ok(None);
        };
        let meta = fs::symlink_metadata(&resolved).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to stat {}: {e}", resolved.display()),
        })?;
        if meta.file_type().is_symlink() {
            return Err(HelperError::StorageIo {
                detail: format!("refusing to follow symlink at {}", resolved.display()),
            });
        }
        if !meta.is_file() {
            return Ok(None);
        }
        if meta.len() > MAX_EFI_BYTES as u64 {
            return Err(HelperError::StorageIo {
                detail: format!(
                    "ESP file {} exceeds maximum read limit ({} > {MAX_EFI_BYTES} bytes)",
                    resolved.display(),
                    meta.len()
                ),
            });
        }
        let file = fs::File::open(&resolved).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to open {}: {e}", resolved.display()),
        })?;
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.take((MAX_EFI_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| HelperError::StorageIo {
                detail: format!("failed to read {}: {e}", resolved.display()),
            })?;
        if buf.len() > MAX_EFI_BYTES {
            return Err(HelperError::StorageIo {
                detail: format!(
                    "ESP file {} exceeds maximum read limit ({MAX_EFI_BYTES} bytes)",
                    resolved.display()
                ),
            });
        }
        Ok(Some(buf))
    }
}

/// Resolves a validated relative ESP path read-only, rejecting symlinks at every segment and
/// falling back to ASCII case-insensitive directory lookup so both VFAT and ext4 sandboxes match.
fn resolve_readonly_esp_path(
    esp_root: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, HelperError> {
    let clean = validate_safe_relative_path(rel_path)?;
    let mut cur = esp_root.to_path_buf();
    for comp in clean.components() {
        let Component::Normal(target_seg) = comp else {
            return Err(HelperError::StorageIo {
                detail: format!("disallowed path component in '{rel_path}'"),
            });
        };
        let direct = cur.join(target_seg);
        match fs::symlink_metadata(&direct) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(HelperError::StorageIo {
                        detail: format!(
                            "symlink not permitted inside ESP path: {}",
                            direct.display()
                        ),
                    });
                }
                cur = direct;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let target_lower = target_seg.to_string_lossy().to_ascii_lowercase();
                let entries = match fs::read_dir(&cur) {
                    Ok(rd) => rd,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => {
                        return Err(HelperError::StorageIo {
                            detail: format!("failed to scan {}: {err}", cur.display()),
                        });
                    }
                };
                let mut matched = None;
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().to_ascii_lowercase() == target_lower {
                        let candidate = entry.path();
                        let meta = fs::symlink_metadata(&candidate).map_err(|err| {
                            HelperError::StorageIo {
                                detail: format!("failed to stat {}: {err}", candidate.display()),
                            }
                        })?;
                        if meta.file_type().is_symlink() {
                            return Err(HelperError::StorageIo {
                                detail: format!(
                                    "symlink not permitted inside ESP path: {}",
                                    candidate.display()
                                ),
                            });
                        }
                        matched = Some(candidate);
                        break;
                    }
                }
                let Some(next) = matched else {
                    return Ok(None);
                };
                cur = next;
            }
            Err(e) => {
                return Err(HelperError::StorageIo {
                    detail: format!("failed to stat {}: {e}", direct.display()),
                });
            }
        }
    }
    Ok(Some(cur))
}

fn validate_safe_relative_path(raw: &str) -> Result<PathBuf, HelperError> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(HelperError::StorageIo {
            detail: format!("invalid relative ESP path: '{raw}'"),
        });
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.starts_with('.') {
                    return Err(HelperError::StorageIo {
                        detail: format!("disallowed path component '{s}' in '{raw}'"),
                    });
                }
                clean.push(seg);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(HelperError::StorageIo {
                    detail: format!("path traversal or absolute path forbidden: '{raw}'"),
                });
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(HelperError::StorageIo {
            detail: format!("empty relative ESP path: '{raw}'"),
        });
    }
    Ok(clean)
}

fn deckboot_dir_path(esp_root: &Path) -> PathBuf {
    // Join component-by-component so Windows `\\?\Volume{GUID}\` paths always receive `\` separators.
    esp_root.join("EFI").join("deckboot")
}

fn resolve_confined_deckboot_path(
    esp_root: &Path,
    rel_name: &str,
    check_existing_ancestors: bool,
) -> Result<PathBuf, HelperError> {
    let clean_rel = validate_safe_relative_path(rel_name)?;
    let deckboot_dir = deckboot_dir_path(esp_root);
    let target = deckboot_dir.join(clean_rel);
    if check_existing_ancestors {
        ensure_no_symlinks_between(esp_root, &target)?;
    }
    Ok(target)
}

fn ensure_confined_deckboot_dir(esp_root: &Path) -> Result<PathBuf, HelperError> {
    let efi_dir = esp_root.join("EFI");
    let deckboot_dir = deckboot_dir_path(esp_root);
    ensure_no_symlinks_between(esp_root, &deckboot_dir)?;
    fs::create_dir_all(&deckboot_dir).map_err(|e| HelperError::StorageIo {
        detail: format!("failed to create {}: {e}", deckboot_dir.display()),
    })?;
    if let Ok(meta) = fs::symlink_metadata(&efi_dir)
        && meta.file_type().is_symlink()
    {
        return Err(HelperError::StorageIo {
            detail: format!("refusing to use symlinked EFI dir {}", efi_dir.display()),
        });
    }
    if let Ok(meta) = fs::symlink_metadata(&deckboot_dir)
        && meta.file_type().is_symlink()
    {
        return Err(HelperError::StorageIo {
            detail: format!(
                "refusing to use symlinked deckboot dir {}",
                deckboot_dir.display()
            ),
        });
    }
    Ok(deckboot_dir)
}

fn ensure_no_symlinks_between(base: &Path, target: &Path) -> Result<(), HelperError> {
    let Ok(rel) = target.strip_prefix(base) else {
        return Err(HelperError::StorageIo {
            detail: format!(
                "target {} escaped base directory {}",
                target.display(),
                base.display()
            ),
        });
    };

    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(HelperError::StorageIo {
                    detail: format!("symlink not permitted inside ESP path: {}", cur.display()),
                });
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(HelperError::StorageIo {
                    detail: format!("failed to inspect {}: {e}", cur.display()),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn sync_directory(dir: &Path) -> Result<(), HelperError> {
    #[cfg(unix)]
    {
        let handle = fs::File::open(dir).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to open directory {} for sync: {e}", dir.display()),
        })?;
        handle.sync_all().map_err(|e| HelperError::StorageIo {
            detail: format!("failed to sync directory {}: {e}", dir.display()),
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}
