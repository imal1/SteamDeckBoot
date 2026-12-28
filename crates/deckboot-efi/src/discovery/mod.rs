//! Multi-storage UEFI Boot Target discovery, SteamOS A/B Slot EFI filtering,
//! and Fast vs on-demand Deep Scan policy.

pub mod device_path;
mod engine;
pub mod pe;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub use device_path::{
    DeviceBusHint, DevicePathFacts, HardDriveNodeInfo, MediaKind, classify_media_kind,
    format_uefi_guid, inspect_device_path,
};
pub use engine::discover_targets;
pub use pe::{OsReleaseInfo, PeError, PeHeaderInfo, SectionSpan};

/// Classification of a discovered Stage-1 OS Loader (Boot Target).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum TargetKind {
    SteamOs,
    Windows,
    LinuxDistro,
    UapiUki,
    Fallback,
}

impl TargetKind {
    /// Stable lowercase identifier for logs and serialized reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SteamOs => "steamos",
            Self::Windows => "windows",
            Self::LinuxDistro => "linux",
            Self::UapiUki => "uki",
            Self::Fallback => "fallback",
        }
    }
}

/// Discovery scan policy (ADR-0005).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanMode {
    /// Cold-boot default: enumerate only firmware-already-connected `SimpleFileSystem` handles.
    Fast,
    /// Explicit / opt-in deep scan: call UEFI `ConnectController` recursively before scanning.
    Deep,
}

impl ScanMode {
    /// Maps configuration flag `auto_deep_scan` onto the corresponding initial `ScanMode`.
    #[must_use]
    pub const fn from_auto_deep_scan(auto_deep_scan: bool) -> Self {
        if auto_deep_scan {
            Self::Deep
        } else {
            Self::Fast
        }
    }

    /// Stable lowercase tag for diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Deep => "deep",
        }
    }
}

/// Partition table type classification from `EFI_PARTITION_INFO_PROTOCOL` or DevicePath.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PartitionTypeKind {
    EfiSystem,
    MicrosoftBasicData,
    Other([u8; 16]),
    Mbr,
    #[default]
    Unknown,
}

/// Raw storage & partition metadata provided by a `VolumeReader` implementation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PartitionMetadata {
    /// UEFI/GPT mixed-endian 16-byte unique partition GUID, if known.
    pub part_uuid: Option<[u8; 16]>,
    /// GPT partition name (`PARTLABEL`), trimmed of trailing NULs.
    pub part_label: Option<String>,
    pub partition_type: PartitionTypeKind,
    pub partition_number: Option<u32>,
    pub partition_start: Option<u64>,
    pub partition_size: Option<u64>,
    /// `BlockIO::media().is_removable_media()`, if available.
    pub is_removable: Option<bool>,
    /// Packed raw `EFI_DEVICE_PATH_PROTOCOL` bytes of the partition handle (including END_ENTIRE).
    pub device_path_bytes: Vec<u8>,
    /// Optional textual UEFI DevicePath rendering for diagnostics.
    pub device_path_text: Option<String>,
}

impl PartitionMetadata {
    /// Require positive GPT, bus, geometry and BlockIO evidence for the Host ESP.
    #[must_use]
    pub fn is_internal_esp(&self) -> bool {
        let facts = inspect_device_path(&self.device_path_bytes);
        self.partition_type == PartitionTypeKind::EfiSystem
            && self.is_removable == Some(false)
            && matches!(
                facts.bus_hint,
                DeviceBusHint::Nvme | DeviceBusHint::Emmc | DeviceBusHint::SataOrScsi
            )
            && !self.part_label.as_deref().is_some_and(|name| {
                name.trim().eq_ignore_ascii_case("efi-a")
                    || name.trim().eq_ignore_ascii_case("efi-b")
            })
            && facts.hard_drive.is_some_and(|hd| {
                hd.gpt_part_uuid.is_some()
                    && hd.gpt_part_uuid == self.part_uuid
                    && hd.partition_number != 0
                    && self
                        .partition_number
                        .is_none_or(|n| n == hd.partition_number)
                    && hd.partition_start != 0
                    && Some(hd.partition_start) == self.partition_start
                    && hd.partition_size != 0
                    && Some(hd.partition_size) == self.partition_size
            })
    }
}

/// Resolved partition identity attached to every discovered `BootTarget` for downstream
/// Chainload (`#6`), BootNext (`#6`), Config (`#7`), and Boot-Loop Guard (`#8`) consumers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartitionIdentity {
    /// Stable per-partition deduplication key (`<gpt-uuid>` when GPT GUID exists, else device-path hash).
    pub volume_key: String,
    /// UEFI/GPT mixed-endian 16-byte unique partition GUID, if GPT.
    pub part_uuid: Option<[u8; 16]>,
    /// Lowercase hyphenated GPT GUID string, if GPT.
    pub part_uuid_str: Option<String>,
    /// GPT `PARTLABEL`, if available.
    pub part_label: Option<String>,
    pub partition_number: Option<u32>,
    pub partition_start: Option<u64>,
    pub partition_size: Option<u64>,
    pub is_gpt: bool,
    pub is_esp: bool,
    /// Packed raw `EFI_DEVICE_PATH_PROTOCOL` bytes of the partition handle for `#6` chainload/BootNext.
    pub device_path_bytes: Vec<u8>,
    /// Optional human-readable DevicePath text.
    pub device_path_text: Option<String>,
}

impl PartitionIdentity {
    /// A GPT UUID present on more than one physical DevicePath in this scan.
    pub(crate) fn has_cloned_guid(&self) -> bool {
        self.part_uuid.is_some() && self.volume_key.contains('@')
    }
}

/// A discovered, validated Stage-1 OS Loader (Boot Target).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootTarget {
    /// Deterministic canonical identifier (`"<volume_key>:<canonical_path_key>"`).
    pub id: String,
    /// Human-readable display title shown in the Boot Manager menu.
    pub label: String,
    /// Optional secondary detail (e.g. UKI version or loader hint).
    pub detail: Option<String>,
    pub kind: TargetKind,
    pub media: MediaKind,
    /// Normalized UEFI backslash-prefixed path preserving on-disk casing (e.g. `\EFI\steamos\steamcl.efi`).
    pub file_path: String,
    /// Canonical uppercase normalized UEFI path used for deduplication (e.g. `\EFI\STEAMOS\STEAMCL.EFI`).
    pub canonical_path_key: String,
    pub partition: PartitionIdentity,
}

/// Identity of the currently running DeckBoot EFI image so self-chainloading is always blocked
/// even when booted from a non-standard path (e.g. `\EFI\BOOT\BOOTX64.EFI`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelfImageIdentity {
    pub part_uuid: Option<[u8; 16]>,
    pub device_path_bytes: Vec<u8>,
    pub file_path: String,
}

/// Options customizing a discovery pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiscoveryOptions {
    pub self_image: Option<SelfImageIdentity>,
}

/// Category of non-fatal warning or audit note emitted during discovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryWarningKind {
    ConnectControllerFailed,
    VolumeEnumerationFailed,
    DirectoryReadFailed,
    FileReadFailed,
    InvalidPeImage,
    ExcludedAbSlot,
    ExcludedSelfLoader,
}

/// Structured non-fatal diagnostic recorded without aborting discovery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryWarning {
    pub volume_key: String,
    pub path: Option<String>,
    pub kind: DiscoveryWarningKind,
    pub message: String,
}

/// Result of a Fast or Deep Boot Target discovery pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryReport {
    pub scan_mode: ScanMode,
    pub connect_controller_invoked: bool,
    pub connected_controller_count: usize,
    pub volumes_inspected: usize,
    pub volumes_excluded_ab_slot: usize,
    pub targets: Vec<BootTarget>,
    pub warnings: Vec<DiscoveryWarning>,
}

/// Single entry returned by `VolumeReader::read_dir`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsDirEntry {
    pub name: String,
    pub is_dir: bool,
    pub file_size: u64,
}

/// Filesystem abstraction error surfaced by storage backends.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FsError {
    NotFound,
    Io(&'static str),
}

/// Read-only view over a single mounted UEFI FAT filesystem volume.
pub trait VolumeReader {
    fn metadata(&self) -> &PartitionMetadata;

    fn read_dir(&mut self, dir_path: &str) -> Result<Vec<FsDirEntry>, FsError>;

    fn read_file_range(
        &mut self,
        file_path: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FsError>;

    fn path_exists(&mut self, path: &str) -> Result<bool, FsError>;
}

/// Firmware storage backend seam separating pure `no_std` discovery policy from UEFI boot services.
pub trait DiscoveryBackend {
    type Volume: VolumeReader;

    /// Connects all firmware controllers recursively. Only invoked in `ScanMode::Deep`.
    fn connect_all_controllers(&mut self) -> Result<usize, FsError>;

    /// Enumerates currently mounted filesystem volumes.
    fn enumerate_volumes(&mut self) -> Result<Vec<Self::Volume>, FsError>;
}

/// Normalizes a UEFI path to start with `\`, use `\` separators, collapse duplicate slashes,
/// and strip trailing slashes (except root `\`).
#[must_use]
pub fn normalize_uefi_path(raw: &str) -> String {
    let mut out = String::new();
    for segment in raw.split(['\\', '/']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        out.push('\\');
        out.push_str(segment);
    }
    if out.is_empty() {
        out.push('\\');
    }
    out
}

/// Returns the canonical ASCII-uppercase normalized UEFI path used for case-insensitive
/// deduplication on FAT filesystems.
#[must_use]
pub fn canonical_uefi_path_key(raw: &str) -> String {
    normalize_uefi_path(raw).to_ascii_uppercase()
}

/// Formats a `DiscoveryReport` into structured diagnostic lines suitable for UEFI serial logs
/// and automated smoke verification.
#[must_use]
pub fn format_discovery_report_lines(report: &DiscoveryReport) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "[DISCOVERY] mode={} connect_controller={} connected={} volumes={} excluded_ab={} targets={} warnings={}",
        report.scan_mode.as_str(),
        report.connect_controller_invoked,
        report.connected_controller_count,
        report.volumes_inspected,
        report.volumes_excluded_ab_slot,
        report.targets.len(),
        report.warnings.len(),
    ));
    for (idx, target) in report.targets.iter().enumerate() {
        let part_label = target.partition.part_label.as_deref().unwrap_or("-");
        let detail = target.detail.as_deref().unwrap_or("-");
        lines.push(format!(
            "[TARGET #{idx:02}] kind={} media={} label=\"{}\" path={} part_label={} detail=\"{}\" id={}",
            target.kind.as_str(),
            target.media.as_str(),
            target.label,
            target.file_path,
            part_label,
            detail,
            target.id,
        ));
    }
    for warn in &report.warnings {
        let path = warn.path.as_deref().unwrap_or("-");
        lines.push(format!(
            "[DISCOVERY_WARN] kind={:?} volume={} path={} msg={}",
            warn.kind, warn.volume_key, path, warn.message
        ));
    }
    lines
}
