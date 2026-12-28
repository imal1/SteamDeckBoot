use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::device_path::{MediaKind, classify_media_kind, format_uefi_guid, inspect_device_path};
use super::pe::{MAX_OSREL_BYTES, PeError, PeHeaderInfo, parse_os_release, validate_prefix};
use super::{
    BootTarget, DiscoveryBackend, DiscoveryOptions, DiscoveryReport, DiscoveryWarning,
    DiscoveryWarningKind, FsDirEntry, FsError, PartitionIdentity, PartitionMetadata,
    PartitionTypeKind, ScanMode, SelfImageIdentity, TargetKind, VolumeReader,
    canonical_uefi_path_key, normalize_uefi_path,
};

const INITIAL_PE_HEADER_READ: usize = 4096;
const MAX_PE_HEADER_READ: usize = 16 * 1024;

/// Known Linux Stage-1 loader priority order inside `\EFI\<vendor>\`.
const LINUX_VENDOR_LOADERS: &[&str] = &[
    "shimx64.efi",
    "grubx64.efi",
    "systemd-bootx64.efi",
    "refind_x64.efi",
    "limine_x64.efi",
    "bootx64.efi",
];

/// Runs a complete Boot Target discovery pass against `backend`.
///
/// - In `ScanMode::Fast`, `connect_all_controllers` is **never** called.
/// - In `ScanMode::Deep`, `connect_all_controllers` is called once before enumerating volumes.
pub fn discover_targets<B: DiscoveryBackend>(
    backend: &mut B,
    mode: ScanMode,
    options: &DiscoveryOptions,
) -> DiscoveryReport {
    let mut warnings = Vec::new();
    let mut connect_controller_invoked = false;
    let mut connected_controller_count = 0usize;

    if mode == ScanMode::Deep {
        connect_controller_invoked = true;
        match backend.connect_all_controllers() {
            Ok(count) => connected_controller_count = count,
            Err(err) => warnings.push(DiscoveryWarning {
                volume_key: String::from("<firmware>"),
                path: None,
                kind: DiscoveryWarningKind::ConnectControllerFailed,
                message: format!("connect_all_controllers failed: {err:?}"),
            }),
        }
    }

    let volumes = match backend.enumerate_volumes() {
        Ok(vols) => vols,
        Err(err) => {
            warnings.push(DiscoveryWarning {
                volume_key: String::from("<firmware>"),
                path: None,
                kind: DiscoveryWarningKind::VolumeEnumerationFailed,
                message: format!("enumerate_volumes failed: {err:?}"),
            });
            return DiscoveryReport {
                scan_mode: mode,
                connect_controller_invoked,
                connected_controller_count,
                volumes_inspected: 0,
                volumes_excluded_ab_slot: 0,
                targets: Vec::new(),
                warnings,
            };
        }
    };

    let self_key = options.self_image.as_ref().map(resolve_self_key);

    // Pre-pass: identify physical disks that carry a GPT `esp` (EFI System Partition) so
    // sibling non-ESP `efi-*` slot partitions can be recognized reliably.
    let mut hosts = BTreeSet::new();
    let mut paths_by_uuid = BTreeMap::new();
    let mut cloned = BTreeSet::new();
    let mut disks_with_esp: BTreeSet<Vec<u8>> = BTreeSet::new();
    for vol in &volumes {
        let meta = vol.metadata();
        let dp_facts = inspect_device_path(&meta.device_path_bytes);
        if let Some(uuid) = meta
            .part_uuid
            .or_else(|| dp_facts.hard_drive.and_then(|hd| hd.gpt_part_uuid))
            && paths_by_uuid
                .insert(uuid, meta.device_path_bytes.clone())
                .is_some_and(|prior| prior != meta.device_path_bytes)
        {
            cloned.insert(uuid);
        }
        if meta.is_internal_esp() {
            hosts.insert(meta.device_path_bytes.clone());
        }
        if meta.partition_type == PartitionTypeKind::EfiSystem && !dp_facts.disk_prefix.is_empty() {
            disks_with_esp.insert(dp_facts.disk_prefix);
        }
    }

    let mut targets = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut volumes_inspected = 0usize;
    let mut volumes_excluded_ab_slot = 0usize;

    for (vol_idx, mut vol) in volumes.into_iter().enumerate() {
        volumes_inspected += 1;
        let meta = vol.metadata().clone();
        let dp_facts = inspect_device_path(&meta.device_path_bytes);
        let mut partition = build_partition_identity(vol_idx, &meta, &dp_facts);
        if partition
            .part_uuid
            .is_some_and(|uuid| cloned.contains(&uuid))
        {
            // A duplicate GPT identifier cannot safely select a physical volume. Keep
            // each real device available for manual boot using its full DevicePath.
            partition.volume_key = format!(
                "{}@{:016x}",
                partition.volume_key,
                fnv1a_64(&meta.device_path_bytes)
            );
        }
        let media = classify_media_kind(dp_facts.bus_hint, meta.is_removable);
        let has_sibling_esp =
            !dp_facts.disk_prefix.is_empty() && disks_with_esp.contains(&dp_facts.disk_prefix);

        let is_host =
            hosts.len() == 1 && meta.is_internal_esp() && hosts.contains(&meta.device_path_bytes);
        // Layer 1 & Layer 2 SteamOS A/B Slot EFI exclusion (ADR-0002).
        if let Some(reason) = detect_steamos_ab_slot(
            &mut vol,
            &meta,
            &partition,
            has_sibling_esp,
            is_host,
            &mut warnings,
        ) {
            volumes_excluded_ab_slot += 1;
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: None,
                kind: DiscoveryWarningKind::ExcludedAbSlot,
                message: String::from(reason),
            });
            continue;
        }

        scan_volume(
            &mut vol,
            &partition,
            media,
            is_host,
            self_key.as_ref(),
            &mut seen_ids,
            &mut targets,
            &mut warnings,
        );
    }

    targets.sort_by(|a, b| {
        a.media
            .cmp(&b.media)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| {
                a.label
                    .to_ascii_lowercase()
                    .cmp(&b.label.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    DiscoveryReport {
        scan_mode: mode,
        connect_controller_invoked,
        connected_controller_count,
        volumes_inspected,
        volumes_excluded_ab_slot,
        targets,
        warnings,
    }
}

fn build_partition_identity(
    vol_idx: usize,
    meta: &PartitionMetadata,
    dp_facts: &super::device_path::DevicePathFacts,
) -> PartitionIdentity {
    let part_uuid = meta
        .part_uuid
        .or_else(|| dp_facts.hard_drive.and_then(|hd| hd.gpt_part_uuid));
    let part_uuid_str = part_uuid.as_ref().map(format_uefi_guid);
    let partition_number = meta
        .partition_number
        .or_else(|| dp_facts.hard_drive.map(|hd| hd.partition_number));
    let partition_start = meta
        .partition_start
        .or_else(|| dp_facts.hard_drive.map(|hd| hd.partition_start));
    let partition_size = meta
        .partition_size
        .or_else(|| dp_facts.hard_drive.map(|hd| hd.partition_size));
    let is_gpt = part_uuid.is_some()
        || dp_facts.hard_drive.is_some_and(|hd| hd.is_gpt)
        || matches!(
            meta.partition_type,
            PartitionTypeKind::EfiSystem
                | PartitionTypeKind::MicrosoftBasicData
                | PartitionTypeKind::Other(_)
        );
    let is_esp = meta.partition_type == PartitionTypeKind::EfiSystem;

    let volume_key = if let Some(ref uuid_str) = part_uuid_str {
        uuid_str.clone()
    } else if !meta.device_path_bytes.is_empty() {
        format!("dp:{:016x}", fnv1a_64(&meta.device_path_bytes))
    } else {
        format!("vol:{vol_idx}")
    };

    PartitionIdentity {
        volume_key,
        part_uuid,
        part_uuid_str,
        part_label: meta.part_label.clone(),
        partition_number,
        partition_start,
        partition_size,
        is_gpt,
        is_esp,
        device_path_bytes: meta.device_path_bytes.clone(),
        device_path_text: meta.device_path_text.clone(),
    }
}

fn resolve_self_key(self_img: &SelfImageIdentity) -> (Option<String>, String) {
    let vol_key = if let Some(uuid) = self_img.part_uuid {
        Some(format_uefi_guid(&uuid))
    } else if !self_img.device_path_bytes.is_empty() {
        let dp_facts = inspect_device_path(&self_img.device_path_bytes);
        if let Some(uuid) = dp_facts.hard_drive.and_then(|hd| hd.gpt_part_uuid) {
            Some(format_uefi_guid(&uuid))
        } else {
            Some(format!("dp:{:016x}", fnv1a_64(&self_img.device_path_bytes)))
        }
    } else {
        None
    };
    (vol_key, canonical_uefi_path_key(&self_img.file_path))
}

fn detect_steamos_ab_slot<V: VolumeReader>(
    vol: &mut V,
    meta: &PartitionMetadata,
    partition: &PartitionIdentity,
    has_sibling_esp: bool,
    is_host: bool,
    warnings: &mut Vec<DiscoveryWarning>,
) -> Option<&'static str> {
    // Layer 1: Explicit SteamOS A/B Slot GPT PARTLABEL (`efi-A` / `efi-B`, case-insensitive).
    if let Some(ref label) = meta.part_label {
        let lower = label.trim().to_ascii_lowercase();
        if lower == "efi-a" || lower == "efi-b" {
            return Some("excluded SteamOS A/B Slot EFI by PARTLABEL");
        }
        if has_sibling_esp && !partition.is_esp && lower.starts_with("efi-") {
            return Some("excluded sibling non-ESP efi-* slot partition");
        }
    }

    // The genuine Host ESP also carries SteamOS/partsets. A stray steamcl.efi
    // on another partition cannot override slot markers or a failed stat.
    for path in [r"\SteamOS\bootconf", r"\SteamOS\partsets"] {
        match check_path_exists(vol, path, partition, warnings) {
            None => return Some("could not rule out SteamOS A/B slot"),
            Some(true)
                if !(is_host
                    && meta
                        .part_label
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("esp"))) =>
            {
                return Some("excluded SteamOS A/B Slot EFI by internal SteamOS slot markers");
            }
            _ => {}
        }
    }

    None
}

fn check_path_exists<V: VolumeReader>(
    vol: &mut V,
    path: &str,
    partition: &PartitionIdentity,
    warnings: &mut Vec<DiscoveryWarning>,
) -> Option<bool> {
    match vol.path_exists(path) {
        Ok(exists) => Some(exists),
        Err(FsError::NotFound) => Some(false),
        Err(FsError::Io(msg)) => {
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: Some(String::from(path)),
                kind: DiscoveryWarningKind::FileReadFailed,
                message: String::from(msg),
            });
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_volume<V: VolumeReader>(
    vol: &mut V,
    partition: &PartitionIdentity,
    media: MediaKind,
    is_host: bool,
    self_key: Option<&(Option<String>, String)>,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) {
    let root_entries = match vol.read_dir("\\") {
        Ok(entries) => entries,
        Err(FsError::NotFound) => return,
        Err(FsError::Io(msg)) => {
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: Some(String::from("\\")),
                kind: DiscoveryWarningKind::DirectoryReadFailed,
                message: String::from(msg),
            });
            return;
        }
    };

    let Some(efi_dir) = root_entries
        .iter()
        .find(|e| e.is_dir && e.name.eq_ignore_ascii_case("efi"))
    else {
        return;
    };

    let efi_path = format!("\\{}", efi_dir.name);
    let efi_entries = match vol.read_dir(&efi_path) {
        Ok(entries) => entries,
        Err(FsError::NotFound) => return,
        Err(FsError::Io(msg)) => {
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: Some(efi_path),
                kind: DiscoveryWarningKind::DirectoryReadFailed,
                message: String::from(msg),
            });
            return;
        }
    };

    let mut fallback_dir_name: Option<String> = None;

    for entry in efi_entries.iter().filter(|e| e.is_dir) {
        let lower = entry.name.to_ascii_lowercase();
        let vendor_path = format!("{efi_path}\\{}", entry.name);

        match lower.as_str() {
            "deckboot" => {
                warnings.push(DiscoveryWarning {
                    volume_key: partition.volume_key.clone(),
                    path: Some(vendor_path),
                    kind: DiscoveryWarningKind::ExcludedSelfLoader,
                    message: String::from("excluded DeckBoot self directory"),
                });
            }
            "boot" => {
                fallback_dir_name = Some(entry.name.clone());
            }
            "steamos" => {
                if !is_host {
                    continue;
                }
                // Layer 3: Under `\EFI\steamos\`, ONLY Stage-1 `steamcl.efi` is ever exposed.
                scan_steamos_dir(
                    vol,
                    &vendor_path,
                    partition,
                    media,
                    self_key,
                    seen_ids,
                    targets,
                    warnings,
                );
            }
            "microsoft" => {
                scan_windows_dir(
                    vol,
                    &vendor_path,
                    partition,
                    media,
                    self_key,
                    seen_ids,
                    targets,
                    warnings,
                );
            }
            "linux" => {
                scan_uapi_uki_dir(
                    vol,
                    &vendor_path,
                    partition,
                    media,
                    self_key,
                    seen_ids,
                    targets,
                    warnings,
                );
            }
            "tools" | "oem" => {
                // Firmware/OEM utility directories are not OS Stage-1 loaders.
            }
            _ => {
                scan_linux_vendor_dir(
                    vol,
                    &entry.name,
                    &vendor_path,
                    partition,
                    media,
                    self_key,
                    seen_ids,
                    targets,
                    warnings,
                );
            }
        }
    }

    if let Some(boot_dir) = fallback_dir_name {
        let boot_path = format!("{efi_path}\\{boot_dir}");
        scan_fallback_dir(
            vol, &boot_path, partition, media, self_key, seen_ids, targets, warnings,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_steamos_dir<V: VolumeReader>(
    vol: &mut V,
    dir_path: &str,
    partition: &PartitionIdentity,
    media: MediaKind,
    self_key: Option<&(Option<String>, String)>,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) -> bool {
    let Some(entries) = read_dir_or_warn(vol, dir_path, partition, warnings) else {
        return false;
    };
    let Some(steamcl) = entries
        .iter()
        .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("steamcl.efi"))
    else {
        return false;
    };
    let path = format!("{dir_path}\\{}", steamcl.name);
    try_register_target(
        vol,
        &path,
        steamcl.file_size,
        String::from("SteamOS"),
        None,
        TargetKind::SteamOs,
        media,
        partition,
        self_key,
        false,
        seen_ids,
        targets,
        warnings,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_windows_dir<V: VolumeReader>(
    vol: &mut V,
    ms_dir_path: &str,
    partition: &PartitionIdentity,
    media: MediaKind,
    self_key: Option<&(Option<String>, String)>,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) -> bool {
    let Some(ms_entries) = read_dir_or_warn(vol, ms_dir_path, partition, warnings) else {
        return false;
    };
    let Some(boot_dir) = ms_entries
        .iter()
        .find(|e| e.is_dir && e.name.eq_ignore_ascii_case("boot"))
    else {
        return false;
    };
    let boot_path = format!("{ms_dir_path}\\{}", boot_dir.name);
    let Some(boot_entries) = read_dir_or_warn(vol, &boot_path, partition, warnings) else {
        return false;
    };
    let Some(bootmgfw) = boot_entries
        .iter()
        .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("bootmgfw.efi"))
    else {
        return false;
    };
    let path = format!("{boot_path}\\{}", bootmgfw.name);
    try_register_target(
        vol,
        &path,
        bootmgfw.file_size,
        String::from("Windows Boot Manager"),
        None,
        TargetKind::Windows,
        media,
        partition,
        self_key,
        false,
        seen_ids,
        targets,
        warnings,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_uapi_uki_dir<V: VolumeReader>(
    vol: &mut V,
    linux_dir_path: &str,
    partition: &PartitionIdentity,
    media: MediaKind,
    self_key: Option<&(Option<String>, String)>,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) -> bool {
    let Some(entries) = read_dir_or_warn(vol, linux_dir_path, partition, warnings) else {
        return false;
    };
    let mut found_any = false;
    for entry in entries
        .iter()
        .filter(|e| !e.is_dir && has_efi_extension(&e.name))
    {
        let path = format!("{linux_dir_path}\\{}", entry.name);
        let fallback_stem = clean_efi_stem(&entry.name);
        if try_register_target(
            vol,
            &path,
            entry.file_size,
            fallback_stem,
            None,
            TargetKind::UapiUki,
            media,
            partition,
            self_key,
            true,
            seen_ids,
            targets,
            warnings,
        ) {
            found_any = true;
        }
    }
    found_any
}

#[allow(clippy::too_many_arguments)]
fn scan_linux_vendor_dir<V: VolumeReader>(
    vol: &mut V,
    vendor_name: &str,
    vendor_path: &str,
    partition: &PartitionIdentity,
    media: MediaKind,
    self_key: Option<&(Option<String>, String)>,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) -> bool {
    let Some(entries) = read_dir_or_warn(vol, vendor_path, partition, warnings) else {
        return false;
    };
    let label = format_vendor_label(vendor_name);

    for &candidate_name in LINUX_VENDOR_LOADERS {
        let Some(entry) = entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case(candidate_name))
        else {
            continue;
        };
        let path = format!("{vendor_path}\\{}", entry.name);
        if try_register_target(
            vol,
            &path,
            entry.file_size,
            label.clone(),
            None,
            TargetKind::LinuxDistro,
            media,
            partition,
            self_key,
            false,
            seen_ids,
            targets,
            warnings,
        ) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn scan_fallback_dir<V: VolumeReader>(
    vol: &mut V,
    boot_path: &str,
    partition: &PartitionIdentity,
    media: MediaKind,
    self_key: Option<&(Option<String>, String)>,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) -> bool {
    let Some(entries) = read_dir_or_warn(vol, boot_path, partition, warnings) else {
        return false;
    };
    let Some(bootx64) = entries
        .iter()
        .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("bootx64.efi"))
    else {
        return false;
    };
    let path = format!("{boot_path}\\{}", bootx64.name);
    // Co-location is not evidence of a duplicate. Compare small images exactly,
    // never stream a potentially huge UKI just to suppress a fallback entry.
    if bootx64.file_size <= MAX_PE_HEADER_READ as u64 {
        let len = bootx64.file_size as usize;
        if let Ok(bytes) = vol.read_file_range(&path, 0, len)
            && bytes.len() == len
            && targets.iter().any(|t| {
                t.partition.volume_key == partition.volume_key
                    && vol
                        .read_file_range(&t.file_path, 0, len + 1)
                        .is_ok_and(|b| b == bytes)
            })
        {
            return false;
        }
    }
    let label = format_fallback_label(partition, media);
    try_register_target(
        vol,
        &path,
        bootx64.file_size,
        label,
        None,
        TargetKind::Fallback,
        media,
        partition,
        self_key,
        false,
        seen_ids,
        targets,
        warnings,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_register_target<V: VolumeReader>(
    vol: &mut V,
    raw_path: &str,
    file_size: u64,
    mut label: String,
    mut detail: Option<String>,
    kind: TargetKind,
    media: MediaKind,
    partition: &PartitionIdentity,
    self_key: Option<&(Option<String>, String)>,
    read_osrel: bool,
    seen_ids: &mut BTreeSet<String>,
    targets: &mut Vec<BootTarget>,
    warnings: &mut Vec<DiscoveryWarning>,
) -> bool {
    let file_path = normalize_uefi_path(raw_path);
    let canonical_path_key = canonical_uefi_path_key(&file_path);

    if is_deckboot_self_path(&canonical_path_key, &partition.volume_key, self_key) {
        warnings.push(DiscoveryWarning {
            volume_key: partition.volume_key.clone(),
            path: Some(file_path),
            kind: DiscoveryWarningKind::ExcludedSelfLoader,
            message: String::from("excluded running DeckBoot image"),
        });
        return false;
    }

    let id = format!("{}:{canonical_path_key}", partition.volume_key);
    if seen_ids.contains(&id) {
        return true;
    }

    let header_info = match validate_pe_on_volume(vol, &file_path, file_size) {
        Ok(info) => info,
        Err(VolumePeCheckError::Io(msg)) => {
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: Some(file_path),
                kind: DiscoveryWarningKind::FileReadFailed,
                message: String::from(msg),
            });
            return false;
        }
        Err(VolumePeCheckError::InvalidPe(pe_err)) => {
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: Some(file_path),
                kind: DiscoveryWarningKind::InvalidPeImage,
                message: format!("invalid PE32+ x86_64 EFI app: {pe_err:?}"),
            });
            return false;
        }
    };

    // UAPI.5 requires .linux. A PE addon or another EFI application is not a UKI.
    if kind == TargetKind::UapiUki && !header_info.has_linux_section {
        return false;
    }
    if read_osrel && let Some(span) = header_info.osrel_section {
        let read_len = usize::try_from(span.length)
            .unwrap_or(MAX_OSREL_BYTES)
            .min(MAX_OSREL_BYTES);
        match vol.read_file_range(&file_path, u64::from(span.offset), read_len) {
            Ok(osrel_bytes) => {
                let parsed = parse_os_release(&osrel_bytes);
                if let Some(osrel_label) = parsed.display_label() {
                    label = osrel_label;
                }
                if detail.is_none() {
                    detail = parsed.version.or(parsed.id);
                }
            }
            Err(FsError::NotFound) => {}
            Err(FsError::Io(msg)) => {
                warnings.push(DiscoveryWarning {
                    volume_key: partition.volume_key.clone(),
                    path: Some(file_path.clone()),
                    kind: DiscoveryWarningKind::FileReadFailed,
                    message: format!("failed reading UKI .osrel section: {msg}"),
                });
            }
        }
    }

    seen_ids.insert(id.clone());
    targets.push(BootTarget {
        id,
        label,
        detail,
        kind,
        media,
        file_path,
        canonical_path_key,
        partition: partition.clone(),
    });
    true
}

enum VolumePeCheckError {
    Io(&'static str),
    InvalidPe(PeError),
}

fn validate_pe_on_volume<V: VolumeReader>(
    vol: &mut V,
    file_path: &str,
    file_size: u64,
) -> Result<PeHeaderInfo, VolumePeCheckError> {
    let read_header = |vol: &mut V, limit: usize| {
        let len = file_size.min(limit as u64) as usize;
        let bytes = vol
            .read_file_range(file_path, 0, len)
            .map_err(|err| match err {
                FsError::NotFound => VolumePeCheckError::Io("file disappeared during PE check"),
                FsError::Io(msg) => VolumePeCheckError::Io(msg),
            })?;
        if bytes.len() != len {
            return Err(VolumePeCheckError::Io("short PE header read"));
        }
        validate_prefix(&bytes, file_size).map_err(VolumePeCheckError::InvalidPe)
    };
    match read_header(vol, INITIAL_PE_HEADER_READ) {
        Err(VolumePeCheckError::InvalidPe(
            PeError::InvalidPeOffset
            | PeError::TooShort
            | PeError::InvalidLayout(boot_config::pe::LayoutError::IncompleteHeaders),
        )) if file_size > INITIAL_PE_HEADER_READ as u64 => read_header(vol, MAX_PE_HEADER_READ),
        other => other,
    }
}

fn is_deckboot_self_path(
    canonical_path_key: &str,
    volume_key: &str,
    self_key: Option<&(Option<String>, String)>,
) -> bool {
    if canonical_path_key.starts_with("\\EFI\\DECKBOOT\\")
        || canonical_path_key == "\\EFI\\DECKBOOT"
    {
        return true;
    }
    if let Some((Some(self_vol), self_path)) = self_key
        && self_vol == volume_key.split('@').next().unwrap_or(volume_key)
        && canonical_path_key == self_path
    {
        return true;
    }
    false
}

fn read_dir_or_warn<V: VolumeReader>(
    vol: &mut V,
    dir_path: &str,
    partition: &PartitionIdentity,
    warnings: &mut Vec<DiscoveryWarning>,
) -> Option<Vec<FsDirEntry>> {
    match vol.read_dir(dir_path) {
        Ok(entries) => Some(entries),
        Err(FsError::NotFound) => None,
        Err(FsError::Io(msg)) => {
            warnings.push(DiscoveryWarning {
                volume_key: partition.volume_key.clone(),
                path: Some(String::from(dir_path)),
                kind: DiscoveryWarningKind::DirectoryReadFailed,
                message: String::from(msg),
            });
            None
        }
    }
}

fn has_efi_extension(name: &str) -> bool {
    name.len() > 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".efi")
}

fn clean_efi_stem(name: &str) -> String {
    let stem = if has_efi_extension(name) {
        &name[..name.len() - 4]
    } else {
        name
    };
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        String::from("Linux UKI")
    } else {
        String::from(trimmed)
    }
}

fn format_vendor_label(vendor: &str) -> String {
    let lower = vendor.to_ascii_lowercase();
    match lower.as_str() {
        "ubuntu" => String::from("Ubuntu"),
        "fedora" => String::from("Fedora"),
        "debian" => String::from("Debian"),
        "arch" => String::from("Arch Linux"),
        "endeavouros" => String::from("EndeavourOS"),
        "manjaro" => String::from("Manjaro"),
        "opensuse" => String::from("openSUSE"),
        "bazzite" => String::from("Bazzite"),
        "cachyos" => String::from("CachyOS"),
        "nobara" => String::from("Nobara"),
        "pop" | "pop_os" => String::from("Pop!_OS"),
        "nixos" => String::from("NixOS"),
        "gentoo" => String::from("Gentoo"),
        "kali" => String::from("Kali Linux"),
        "systemd" => String::from("systemd-boot"),
        "refind" => String::from("rEFInd"),
        "limine" => String::from("Limine"),
        _ => {
            let mut chars = vendor.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = String::with_capacity(vendor.len());
                    out.push(first.to_ascii_uppercase());
                    out.push_str(chars.as_str());
                    out
                }
                None => String::from("Linux"),
            }
        }
    }
}

fn format_fallback_label(partition: &PartitionIdentity, media: MediaKind) -> String {
    if let Some(ref label) = partition.part_label {
        let trimmed = label.trim();
        if !trimmed.is_empty() {
            return format!("{trimmed} (UEFI Fallback)");
        }
    }
    match media {
        MediaKind::External => String::from("External Media (UEFI Fallback)"),
        MediaKind::SdCard => String::from("SD Card (UEFI Fallback)"),
        MediaKind::Internal => String::from("Internal Media (UEFI Fallback)"),
        MediaKind::Unknown => String::from("UEFI Fallback"),
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
