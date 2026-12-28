use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::model::{GPT_ESP_TYPE_GUID, HelperError, HostEspCandidate, MAX_EFI_BYTES};
use crate::traits::HostProbe;

/// SteamOS Linux host probe supporting both live SteamOS (`/esp` automount + `/proc/self/mountinfo`
/// + sysfs/GPT metadata) and strictly isolated `--sandbox-root` mode for unprivileged testing.
#[derive(Clone, Debug)]
pub struct SteamOsHostProbe {
    sandbox_root: Option<PathBuf>,
}

impl SteamOsHostProbe {
    #[must_use]
    pub fn live() -> Self {
        Self { sandbox_root: None }
    }

    #[must_use]
    pub fn sandbox(root: impl Into<PathBuf>) -> Self {
        Self {
            sandbox_root: Some(root.into()),
        }
    }
}

impl HostProbe for SteamOsHostProbe {
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError> {
        if let Some(ref root) = self.sandbox_root {
            return probe_sandbox_esp_candidates(root);
        }
        probe_live_steamos_esp_candidates()
    }

    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError> {
        if source_path.trim().is_empty() {
            return Err(HelperError::InvalidEfiImage {
                detail: "efi_source_path must not be empty".to_string(),
            });
        }
        let path = Path::new(source_path);
        let meta = fs::metadata(path).map_err(|e| HelperError::InvalidEfiImage {
            detail: format!("cannot inspect source EFI '{}': {e}", path.display()),
        })?;
        if !meta.is_file() {
            return Err(HelperError::InvalidEfiImage {
                detail: format!("source EFI '{}' is not a regular file", path.display()),
            });
        }
        if meta.len() > MAX_EFI_BYTES as u64 {
            return Err(HelperError::InvalidEfiImage {
                detail: format!(
                    "source EFI '{}' exceeds maximum allowed size ({} > {MAX_EFI_BYTES} bytes)",
                    path.display(),
                    meta.len()
                ),
            });
        }
        let mut file = fs::File::open(path).map_err(|e| HelperError::InvalidEfiImage {
            detail: format!("cannot open source EFI '{}': {e}", path.display()),
        })?;
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.by_ref()
            .take((MAX_EFI_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| HelperError::InvalidEfiImage {
                detail: format!("cannot read source EFI '{}': {e}", path.display()),
            })?;
        Ok(buf)
    }
}

fn probe_sandbox_esp_candidates(root: &Path) -> Result<Vec<HostEspCandidate>, HelperError> {
    let manifest = root.join("esp-probe.json");
    if manifest.is_file() {
        let raw = fs::read_to_string(&manifest).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to read sandbox {}: {e}", manifest.display()),
        })?;
        return serde_json::from_str::<Vec<HostEspCandidate>>(&raw).map_err(|e| {
            HelperError::StorageIo {
                detail: format!("failed to parse sandbox {}: {e}", manifest.display()),
            }
        });
    }

    let esp_dir = root.join("esp");
    if !esp_dir.is_dir() {
        return Ok(Vec::new());
    }

    let (free_bytes, total_bytes, writable) =
        stat_mount(&esp_dir).unwrap_or((128 * 1024 * 1024, 256 * 1024 * 1024, true));

    Ok(vec![HostEspCandidate {
        mount_path: esp_dir.to_string_lossy().into_owned(),
        device_path: Some("/dev/nvme0n1p1".to_string()),
        part_label: Some("esp".to_string()),
        part_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
        part_uuid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        partition_number: 1,
        partition_start_lba: 2048,
        partition_size_lba: 524_288,
        free_bytes,
        total_bytes,
        writable,
    }])
}

fn probe_live_steamos_esp_candidates() -> Result<Vec<HostEspCandidate>, HelperError> {
    // Trigger SteamOS systemd automount (`esp.mount` uses x-systemd.automount) just like
    // Valve's `/usr/bin/steamcl-install`, before inspecting `/proc/self/mountinfo`.
    let _ = fs::read_dir("/esp");

    let mountinfo =
        fs::read_to_string("/proc/self/mountinfo").map_err(|e| HelperError::StorageIo {
            detail: format!("failed to read /proc/self/mountinfo: {e}"),
        })?;

    let by_partuuid = index_dev_disk_symlinks(Path::new("/dev/disk/by-partuuid"));
    let by_partlabel = index_dev_disk_symlinks(Path::new("/dev/disk/by-partlabel"));
    let by_parttype = index_dev_disk_symlinks(Path::new("/dev/disk/by-parttypeuuid"));

    let mut candidates = Vec::new();
    for line in mountinfo.lines() {
        let Some((pre_sep, post_sep)) = line.split_once(" - ") else {
            continue;
        };
        let pre_fields: Vec<&str> = pre_sep.split_whitespace().collect();
        let post_fields: Vec<&str> = post_sep.split_whitespace().collect();
        if pre_fields.len() < 6 || post_fields.len() < 2 {
            continue;
        }
        let mount_point = unescape_mountinfo_path(pre_fields[4]);
        let fs_type = post_fields[0];
        let mount_source = post_fields[1];

        if !matches!(fs_type, "vfat" | "fat32" | "msdos") {
            continue;
        }
        if !mount_source.starts_with("/dev/") {
            continue;
        }

        let canonical_dev =
            fs::canonicalize(mount_source).unwrap_or_else(|_| PathBuf::from(mount_source));
        let dev_name = canonical_dev
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();

        let part_uuid = by_partuuid
            .iter()
            .find(|(_, target)| *target == canonical_dev)
            .map(|(name, _)| name.to_ascii_lowercase());
        let part_label = by_partlabel
            .iter()
            .find(|(_, target)| *target == canonical_dev)
            .map(|(name, _)| name.clone());
        let part_type_guid = by_parttype
            .iter()
            .find(|(_, target)| *target == canonical_dev)
            .map(|(name, _)| name.to_ascii_lowercase())
            .or_else(|| {
                // Fallback: on SteamOS `/dev/disk/by-partsets/shared/esp` points to the Host ESP.
                if part_label
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case("esp"))
                {
                    Some(GPT_ESP_TYPE_GUID.to_string())
                } else {
                    None
                }
            });

        let (partition_number, partition_start_lba, partition_size_lba) =
            read_sysfs_partition_geometry(dev_name);

        let (free_bytes, total_bytes, writable) =
            stat_mount(Path::new(&mount_point)).unwrap_or((0, 0, false));

        candidates.push(HostEspCandidate {
            mount_path: mount_point,
            device_path: Some(canonical_dev.to_string_lossy().into_owned()),
            part_label,
            part_type_guid,
            part_uuid,
            partition_number,
            partition_start_lba,
            partition_size_lba,
            free_bytes,
            total_bytes,
            writable,
        });
    }

    Ok(candidates)
}

fn index_dev_disk_symlinks(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if let Ok(target) = fs::canonicalize(entry.path()) {
            out.push((name, target));
        }
    }
    out
}

fn read_sysfs_partition_geometry(dev_name: &str) -> (u32, u64, u64) {
    if dev_name.is_empty() {
        return (0, 0, 0);
    }
    let sys_dir = Path::new("/sys/class/block").join(dev_name);
    let read_u64 = |file: &str| -> u64 {
        fs::read_to_string(sys_dir.join(file))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    let part_num = read_u64("partition") as u32;
    let start_lba = read_u64("start");
    let size_lba = read_u64("size");
    (part_num, start_lba, size_lba)
}

fn stat_mount(path: &Path) -> Option<(u64, u64, bool)> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated string and `stat` is writable storage for `statvfs`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `statvfs` returned 0 so `stat` is initialized.
    let st = unsafe { stat.assume_init() };
    let frsize = if st.f_frsize > 0 {
        st.f_frsize
    } else {
        st.f_bsize
    };
    let free_bytes = st.f_bavail.saturating_mul(frsize);
    let total_bytes = st.f_blocks.saturating_mul(frsize);
    let readonly = (st.f_flag & libc::ST_RDONLY) != 0;
    Some((free_bytes, total_bytes, !readonly))
}

fn unescape_mountinfo_path(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}
