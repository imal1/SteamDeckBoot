use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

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
        // SAFETY: geteuid has no preconditions. Only a root installer may supply
        // a path to the live probe, even when invoked outside Varlink.
        if self.sandbox_root.is_none() && unsafe { libc::geteuid() } != 0 {
            return Err(HelperError::PermissionDenied {
                detail: "live installation requires root".into(),
            });
        }
        if source_path.trim().is_empty() {
            return Err(HelperError::InvalidEfiImage {
                detail: "efi_source_path must not be empty".to_string(),
            });
        }
        let path = Path::new(source_path);
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| HelperError::InvalidEfiImage {
                detail: format!("cannot open source EFI '{}': {e}", path.display()),
            })?;
        let meta = file.metadata().map_err(|e| HelperError::InvalidEfiImage {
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

    let shared_esp = fs::canonicalize("/dev/disk/by-partsets/shared/esp").ok();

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

        // SteamOS assigns the shared partition to /esp. A bind of a subdirectory,
        // a same-label volume elsewhere, or a different device cannot satisfy this proof.
        if pre_fields[3] != "/" || !matches!(mount_point.as_str(), "/esp" | "/efi" | "/boot/efi") {
            continue;
        }
        let Ok(canonical_dev) = fs::canonicalize(mount_source) else {
            continue;
        };
        if mount_point == "/esp" && shared_esp.as_ref() != Some(&canonical_dev) {
            continue;
        }
        let Some(dev_name) = canonical_dev.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let sys_dir = Path::new("/sys/class/block").join(dev_name);
        let Ok(device) = fs::metadata(&canonical_dev) else {
            continue;
        };
        let Ok(mounted) = fs::metadata(&mount_point) else {
            continue;
        };
        if !device.file_type().is_block_device()
            || device.rdev() != mounted.dev()
            || !fs::read_to_string(sys_dir.join("dev")).is_ok_and(|s| s.trim() == pre_fields[2])
        {
            continue;
        }
        let Some((disk, _)) = dev_name.rsplit_once('p') else {
            continue;
        };
        let disk_dir = Path::new("/sys/class/block").join(disk);
        let nonremovable =
            fs::read_to_string(disk_dir.join("removable")).is_ok_and(|s| s.trim() == "0");
        let internal = if disk.starts_with("nvme") {
            disk.rsplit_once('n').is_some_and(|(controller, _)| {
                fs::read_to_string(
                    Path::new("/sys/class/nvme")
                        .join(controller)
                        .join("transport"),
                )
                .is_ok_and(|transport| transport.trim() == "pcie")
            })
        } else {
            disk.starts_with("mmcblk")
                && fs::read_to_string(disk_dir.join("device/type"))
                    .is_ok_and(|kind| kind.trim() == "MMC")
        };
        if !nonremovable || !internal {
            continue;
        }

        // Use partition metadata for this exact device. GPT type is never inferred
        // from a filesystem or partition label (and by-parttypeuuid is not unique).
        let Ok(info) = Command::new("/usr/bin/udevadm")
            .args(["info", "--query=property", "--name"])
            .arg(&canonical_dev)
            .output()
        else {
            continue;
        };
        if !info.status.success() {
            continue;
        }
        let properties = String::from_utf8_lossy(&info.stdout);
        let property = |key: &str| properties.lines().find_map(|line| line.strip_prefix(key));
        if property("ID_PART_ENTRY_SCHEME=") != Some("gpt")
            || property("DEVNAME=") != canonical_dev.to_str()
        {
            continue;
        }
        let part_type_guid = property("ID_PART_ENTRY_TYPE=").map(str::to_ascii_lowercase);
        let part_uuid = property("ID_PART_ENTRY_UUID=").map(str::to_ascii_lowercase);
        let part_label = property("ID_PART_ENTRY_NAME=").map(str::to_string);
        let Some(sector_bytes) = fs::read_to_string(disk_dir.join("queue/logical_block_size"))
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|n| *n >= 512 && n.is_power_of_two())
        else {
            continue;
        };
        let (partition_number, start, size) = read_sysfs_partition_geometry(dev_name);
        if property("ID_PART_ENTRY_NUMBER=").and_then(|n| n.parse().ok()) != Some(partition_number)
            || property("ID_PART_ENTRY_OFFSET=").and_then(|n| n.parse().ok()) != Some(start)
            || property("ID_PART_ENTRY_SIZE=").and_then(|n| n.parse().ok()) != Some(size)
        {
            continue;
        }
        // sysfs counts 512-byte units even when the logical sector size is 4 KiB.
        let ratio = sector_bytes / 512;
        if !start.is_multiple_of(ratio) || !size.is_multiple_of(ratio) {
            continue;
        }
        let partition_start_lba = start / ratio;
        let partition_size_lba = size / ratio;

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
