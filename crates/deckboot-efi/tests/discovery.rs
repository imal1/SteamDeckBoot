use std::collections::{BTreeMap, BTreeSet};

use deckboot_efi::discovery::device_path::{
    DeviceBusHint, MediaKind, classify_media_kind, format_uefi_guid, inspect_device_path,
};
use deckboot_efi::discovery::pe::{
    PeError, PeHeaderInfo, SectionSpan, parse_os_release, validate_efi_pe_header,
};
use deckboot_efi::discovery::{
    DiscoveryBackend, DiscoveryOptions, DiscoveryWarningKind, FsDirEntry, FsError,
    PartitionMetadata, PartitionTypeKind, ScanMode, SelfImageIdentity, TargetKind, VolumeReader,
    canonical_uefi_path_key, discover_targets, format_discovery_report_lines, normalize_uefi_path,
};

fn build_test_pe_image(
    machine: u16,
    opt_magic: u16,
    subsystem: u16,
    osrel_payload: Option<&[u8]>,
) -> Vec<u8> {
    let e_lfanew: usize = 0x80;
    let coff_offset = e_lfanew + 4;
    let opt_offset = coff_offset + 20;
    let opt_size: usize = 240;
    let section_table_offset = opt_offset + opt_size;
    let num_sections: u16 = if osrel_payload.is_some() { 3 } else { 1 };
    let data_offset: usize = 0x400;

    let total_len = match osrel_payload {
        Some(payload) => data_offset + payload.len().next_multiple_of(0x200).max(0x200),
        None => data_offset,
    };
    let mut img = vec![0u8; total_len];

    // DOS header
    img[0..2].copy_from_slice(b"MZ");
    img[0x3c..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());

    // PE signature
    img[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");

    // COFF File Header
    img[coff_offset..coff_offset + 2].copy_from_slice(&machine.to_le_bytes());
    img[coff_offset + 2..coff_offset + 4].copy_from_slice(&num_sections.to_le_bytes());
    img[coff_offset + 16..coff_offset + 18].copy_from_slice(&(opt_size as u16).to_le_bytes());

    // Optional Header (PE32+)
    img[opt_offset..opt_offset + 2].copy_from_slice(&opt_magic.to_le_bytes());
    img[opt_offset + 68..opt_offset + 70].copy_from_slice(&subsystem.to_le_bytes());

    img[coff_offset + 18] = 2;
    img[opt_offset + 16..opt_offset + 20].copy_from_slice(&0x1000u32.to_le_bytes());
    img[opt_offset + 56..opt_offset + 60].copy_from_slice(&0x8000u32.to_le_bytes());
    img[opt_offset + 60..opt_offset + 64].copy_from_slice(&0x200u32.to_le_bytes());
    let text = section_table_offset + 40 * (num_sections as usize - 1);
    img[text..text + 5].copy_from_slice(b".text");
    img[text + 12..text + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    img[text + 16..text + 20].copy_from_slice(&256u32.to_le_bytes());
    img[text + 20..text + 24].copy_from_slice(&512u32.to_le_bytes());
    img[text + 36..text + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
    if let Some(payload) = osrel_payload {
        let linux = section_table_offset + 40;
        img[linux..linux + 6].copy_from_slice(b".linux");
        img[linux + 12..linux + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        img[linux + 16..linux + 20].copy_from_slice(&256u32.to_le_bytes());
        img[linux + 20..linux + 24].copy_from_slice(&768u32.to_le_bytes());
        let sec = section_table_offset;
        img[sec..sec + 8].copy_from_slice(b".osrel\0\0");
        img[sec + 8..sec + 12].copy_from_slice(&(payload.len() as u32).to_le_bytes()); // VirtualSize
        let raw_size = payload.len().next_multiple_of(512).max(512) as u32;
        img[sec + 16..sec + 20].copy_from_slice(&raw_size.to_le_bytes()); // SizeOfRawData
        img[sec + 20..sec + 24].copy_from_slice(&(data_offset as u32).to_le_bytes()); // PointerToRawData
        img[data_offset..data_offset + payload.len()].copy_from_slice(payload);
    }

    img
}

#[test]
fn pe_validator_accepts_valid_amd64_efi_app_and_locates_osrel_section() {
    let osrel = b"NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux (UKI)\"\nVERSION_ID=2026.12\n";
    let image = build_test_pe_image(0x8664, 0x020B, 10, Some(osrel));

    let info: PeHeaderInfo = validate_efi_pe_header(&image).expect("valid PE32+ EFI app");
    assert_eq!(
        info.osrel_section,
        Some(SectionSpan {
            offset: 0x400,
            length: osrel.len() as u32,
        })
    );
}

#[test]
fn pe_validator_rejects_corrupt_non_x64_and_non_efi_app_binaries() {
    assert_eq!(validate_efi_pe_header(&[]), Err(PeError::TooShort));
    assert_eq!(
        validate_efi_pe_header(b"NOT_A_PE_IMAGE"),
        Err(PeError::TooShort)
    );

    let mut bad_mz = build_test_pe_image(0x8664, 0x020B, 10, None);
    bad_mz[0] = b'X';
    assert_eq!(
        validate_efi_pe_header(&bad_mz),
        Err(PeError::InvalidDosMagic)
    );

    let mut bad_lfanew = build_test_pe_image(0x8664, 0x020B, 10, None);
    bad_lfanew[0x3c..0x40].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
    assert_eq!(
        validate_efi_pe_header(&bad_lfanew),
        Err(PeError::InvalidPeOffset)
    );

    let mut bad_sig = build_test_pe_image(0x8664, 0x020B, 10, None);
    bad_sig[0x80..0x84].copy_from_slice(b"NE\0\0");
    assert_eq!(
        validate_efi_pe_header(&bad_sig),
        Err(PeError::InvalidPeSignature)
    );

    // ARM64 machine instead of AMD64
    let arm64 = build_test_pe_image(0xAA64, 0x020B, 10, None);
    assert_eq!(
        validate_efi_pe_header(&arm64),
        Err(PeError::UnsupportedMachine(0xAA64))
    );

    // PE32 (0x010B) instead of PE32+ (0x020B)
    let pe32 = build_test_pe_image(0x8664, 0x010B, 10, None);
    assert_eq!(
        validate_efi_pe_header(&pe32),
        Err(PeError::UnsupportedOptionalMagic(0x010B))
    );

    // EFI Boot Service Driver (11) and Windows CUI (3) are NOT EFI Applications (10)
    let boot_drv = build_test_pe_image(0x8664, 0x020B, 11, None);
    assert_eq!(
        validate_efi_pe_header(&boot_drv),
        Err(PeError::UnsupportedSubsystem(11))
    );
    let win_cui = build_test_pe_image(0x8664, 0x020B, 3, None);
    assert_eq!(
        validate_efi_pe_header(&win_cui),
        Err(PeError::UnsupportedSubsystem(3))
    );
}

#[test]
fn os_release_parser_extracts_pretty_name_and_fallbacks_cleanly() {
    let parsed = parse_os_release(
        b"# comment line\r\nNAME=\"CachyOS\"\r\nPRETTY_NAME=\"CachyOS \\\"Handheld\\\" Edition\"\r\nVERSION_ID=\"2026.12\"\r\nID=cachyos\r\n",
    );
    assert_eq!(
        parsed.display_label().as_deref(),
        Some("CachyOS \"Handheld\" Edition")
    );
    assert_eq!(parsed.version.as_deref(), Some("2026.12"));
    assert_eq!(parsed.id.as_deref(), Some("cachyos"));

    // Falls back to NAME + VERSION_ID when PRETTY_NAME is absent
    let fallback = parse_os_release(b"NAME='Fedora Linux'\nVERSION='42 (Workstation)'\n");
    assert_eq!(fallback.display_label().as_deref(), Some("Fedora Linux"));
    assert_eq!(fallback.version.as_deref(), Some("42 (Workstation)"));

    // Invalid UTF-8 yields empty info without panicking
    let corrupt = parse_os_release(&[0xff, 0xfe, 0x00, 0x80]);
    assert_eq!(corrupt.display_label(), None);
}

fn push_dp_node(buf: &mut Vec<u8>, dev_type: u8, sub_type: u8, payload: &[u8]) {
    let len = (4 + payload.len()) as u16;
    buf.push(dev_type);
    buf.push(sub_type);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(payload);
}

fn build_gpt_hd_dp(
    bus_type: Option<(u8, u8)>,
    part_num: u32,
    start: u64,
    size: u64,
    guid: [u8; 16],
) -> Vec<u8> {
    let mut buf = Vec::new();
    // ACPI PciRoot(0) + Hardware PCI(1,0)
    push_dp_node(&mut buf, 0x02, 0x01, &[0x41, 0xD0, 0x0A, 0x03, 0, 0, 0, 0]);
    push_dp_node(&mut buf, 0x01, 0x01, &[0x00, 0x01]);
    if let Some((t, st)) = bus_type {
        push_dp_node(&mut buf, t, st, &[0x01, 0x00, 0x00, 0x00]);
    }
    let mut hd = Vec::with_capacity(38);
    hd.extend_from_slice(&part_num.to_le_bytes());
    hd.extend_from_slice(&start.to_le_bytes());
    hd.extend_from_slice(&size.to_le_bytes());
    hd.extend_from_slice(&guid);
    hd.push(0x02); // PartitionFormat::GPT
    hd.push(0x02); // SignatureType::GUID
    push_dp_node(&mut buf, 0x04, 0x01, &hd);
    push_dp_node(&mut buf, 0x7F, 0xFF, &[]); // END_ENTIRE
    buf
}

#[test]
fn device_path_inspector_extracts_bus_gpt_guid_and_classifies_media_kind() {
    // Known UEFI mixed-endian bytes for c12a7328-f81f-11d2-ba4b-00a0c93ec93b
    let esp_type_guid: [u8; 16] = [
        0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9,
        0x3b,
    ];
    assert_eq!(
        format_uefi_guid(&esp_type_guid),
        "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
    );

    let nvme_dp = build_gpt_hd_dp(Some((0x03, 23)), 1, 2048, 524_288, esp_type_guid);
    let nvme_facts = inspect_device_path(&nvme_dp);
    assert_eq!(nvme_facts.bus_hint, DeviceBusHint::Nvme);
    assert_eq!(
        classify_media_kind(nvme_facts.bus_hint, Some(false)),
        MediaKind::Internal
    );
    let hd = nvme_facts.hard_drive.expect("HardDrive node parsed");
    assert_eq!(hd.partition_number, 1);
    assert_eq!(hd.partition_start, 2048);
    assert_eq!(hd.partition_size, 524_288);
    assert!(hd.is_gpt);
    assert_eq!(hd.gpt_part_uuid, Some(esp_type_guid));

    let sd_dp = build_gpt_hd_dp(Some((0x03, 26)), 1, 2048, 1_000_000, esp_type_guid);
    let sd_facts = inspect_device_path(&sd_dp);
    assert_eq!(sd_facts.bus_hint, DeviceBusHint::SdCard);
    assert_eq!(
        classify_media_kind(sd_facts.bus_hint, Some(true)),
        MediaKind::SdCard
    );

    let usb_dp = build_gpt_hd_dp(Some((0x03, 5)), 1, 2048, 1_000_000, esp_type_guid);
    let usb_facts = inspect_device_path(&usb_dp);
    assert_eq!(usb_facts.bus_hint, DeviceBusHint::Usb);
    // USB external SSDs often report is_removable = false, must still classify as External!
    assert_eq!(
        classify_media_kind(usb_facts.bus_hint, Some(false)),
        MediaKind::External
    );

    // Malformed/truncated device path bytes must never panic
    let broken = inspect_device_path(&[0x03, 0x05, 0x02, 0x00, 0xFF]);
    assert_eq!(broken.bus_hint, DeviceBusHint::Unknown);
    assert_eq!(broken.hard_drive, None);
    assert_eq!(
        classify_media_kind(broken.bus_hint, None),
        MediaKind::Unknown
    );
}

#[derive(Clone)]
struct FakeVolume {
    metadata: PartitionMetadata,
    /// Map of uppercase normalized path -> (original_name, file_bytes)
    files: BTreeMap<String, (String, Vec<u8>)>,
    /// Map of uppercase normalized dir path -> original_name
    dirs: BTreeMap<String, String>,
    /// Uppercase normalized paths that fail with I/O error
    io_error_paths: BTreeSet<String>,
}

impl FakeVolume {
    fn new(metadata: PartitionMetadata) -> Self {
        let mut dirs = BTreeMap::new();
        dirs.insert(String::from("\\"), String::from("\\"));
        Self {
            metadata,
            files: BTreeMap::new(),
            dirs,
            io_error_paths: BTreeSet::new(),
        }
    }

    fn normalize_key(path: &str) -> String {
        let mut parts = Vec::new();
        for seg in path.split(['\\', '/']) {
            if !seg.is_empty() {
                parts.push(seg.to_ascii_uppercase());
            }
        }
        if parts.is_empty() {
            String::from("\\")
        } else {
            format!("\\{}", parts.join("\\"))
        }
    }

    fn add_dir(&mut self, path: &str) {
        let mut cur = String::new();
        for seg in path.split(['\\', '/']).filter(|s| !s.is_empty()) {
            cur.push('\\');
            cur.push_str(&seg.to_ascii_uppercase());
            self.dirs
                .entry(cur.clone())
                .or_insert_with(|| String::from(seg));
        }
    }

    fn add_file(&mut self, path: &str, bytes: Vec<u8>) {
        let segs: Vec<&str> = path.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        assert!(!segs.is_empty());
        if segs.len() > 1 {
            let parent = format!("\\{}", segs[..segs.len() - 1].join("\\"));
            self.add_dir(&parent);
        }
        let key = Self::normalize_key(path);
        let name = String::from(*segs.last().unwrap());
        self.files.insert(key, (name, bytes));
    }

    fn inject_io_error(&mut self, path: &str) {
        self.io_error_paths.insert(Self::normalize_key(path));
    }
}

impl VolumeReader for FakeVolume {
    fn metadata(&self) -> &PartitionMetadata {
        &self.metadata
    }

    fn read_dir(&mut self, dir_path: &str) -> Result<Vec<FsDirEntry>, FsError> {
        let dir_key = Self::normalize_key(dir_path);
        if self.io_error_paths.contains(&dir_key) {
            return Err(FsError::Io("simulated directory I/O error"));
        }
        if !self.dirs.contains_key(&dir_key) {
            return Err(FsError::NotFound);
        }
        let prefix = if dir_key == "\\" {
            String::from("\\")
        } else {
            format!("{dir_key}\\")
        };

        let mut entries = Vec::new();
        for (k, orig_name) in &self.dirs {
            if let Some(rest) = k.strip_prefix(&prefix)
                && !rest.is_empty()
                && !rest.contains('\\')
            {
                entries.push(FsDirEntry {
                    name: orig_name.clone(),
                    is_dir: true,
                    file_size: 0,
                });
            }
        }
        for (k, (orig_name, data)) in &self.files {
            if let Some(rest) = k.strip_prefix(&prefix)
                && !rest.is_empty()
                && !rest.contains('\\')
            {
                entries.push(FsDirEntry {
                    name: orig_name.clone(),
                    is_dir: false,
                    file_size: data.len() as u64,
                });
            }
        }
        Ok(entries)
    }

    fn read_file_range(
        &mut self,
        file_path: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FsError> {
        let key = Self::normalize_key(file_path);
        if self.io_error_paths.contains(&key) {
            return Err(FsError::Io("simulated file read error"));
        }
        let Some((_, data)) = self.files.get(&key) else {
            return Err(FsError::NotFound);
        };
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= data.len() {
            return Ok(Vec::new());
        }
        let end = start.saturating_add(max_bytes).min(data.len());
        Ok(data[start..end].to_vec())
    }

    fn path_exists(&mut self, path: &str) -> Result<bool, FsError> {
        let key = Self::normalize_key(path);
        if self.io_error_paths.contains(&key) {
            return Err(FsError::Io("simulated stat error"));
        }
        Ok(self.files.contains_key(&key) || self.dirs.contains_key(&key))
    }
}

struct FakeBackend {
    fast_volumes: Vec<FakeVolume>,
    deep_only_volumes: Vec<FakeVolume>,
    connected: bool,
    connect_calls: usize,
}

impl FakeBackend {
    fn new(fast_volumes: Vec<FakeVolume>, deep_only_volumes: Vec<FakeVolume>) -> Self {
        Self {
            fast_volumes,
            deep_only_volumes,
            connected: false,
            connect_calls: 0,
        }
    }
}

impl DiscoveryBackend for FakeBackend {
    type Volume = FakeVolume;

    fn connect_all_controllers(&mut self) -> Result<usize, FsError> {
        self.connect_calls += 1;
        self.connected = true;
        Ok(self.fast_volumes.len() + self.deep_only_volumes.len())
    }

    fn enumerate_volumes(&mut self) -> Result<Vec<Self::Volume>, FsError> {
        let mut vols = self.fast_volumes.clone();
        if self.connected {
            vols.extend(self.deep_only_volumes.clone());
        }
        Ok(vols)
    }
}

fn valid_efi_app() -> Vec<u8> {
    build_test_pe_image(0x8664, 0x020B, 10, None)
}

fn valid_uki_with_osrel(osrel: &[u8]) -> Vec<u8> {
    build_test_pe_image(0x8664, 0x020B, 10, Some(osrel))
}

fn make_guid(seed: u8) -> [u8; 16] {
    [
        seed, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x47, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        seed,
    ]
}

fn make_partition_meta(
    bus: (u8, u8),
    part_num: u32,
    guid: [u8; 16],
    part_label: Option<&str>,
    partition_type: PartitionTypeKind,
    is_removable: bool,
) -> PartitionMetadata {
    PartitionMetadata {
        part_uuid: Some(guid),
        part_label: part_label.map(String::from),
        partition_type,
        partition_number: Some(part_num),
        partition_start: Some(2048 * u64::from(part_num)),
        partition_size: Some(524_288),
        is_removable: Some(is_removable),
        device_path_bytes: build_gpt_hd_dp(
            Some(bus),
            part_num,
            2048 * u64::from(part_num),
            524_288,
            guid,
        ),
        device_path_text: None,
    }
}

#[test]
fn discovers_steamos_windows_linux_distros_ukis_and_external_fallback_while_excluding_deckboot() {
    let esp_guid = make_guid(0x01);
    let mut esp = FakeVolume::new(make_partition_meta(
        (0x03, 23), // NVMe
        1,
        esp_guid,
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    esp.add_file("\\EFI\\steamos\\steamcl.efi", valid_efi_app());
    esp.add_file("\\EFI\\Microsoft\\Boot\\bootmgfw.efi", valid_efi_app());
    // Fedora with both shim and grub should expose a single primary Fedora Stage-1 entry
    esp.add_file("\\EFI\\fedora\\shimx64.efi", valid_efi_app());
    esp.add_file("\\EFI\\fedora\\grubx64.efi", valid_efi_app());
    // systemd-boot and rEFInd
    esp.add_file("\\EFI\\systemd\\systemd-bootx64.efi", valid_efi_app());
    // UAPI Type #2 UKIs (one with .osrel, one without)
    esp.add_file(
        "\\EFI\\Linux\\arch-linux.efi",
        valid_uki_with_osrel(b"PRETTY_NAME=\"Arch Linux\"\nVERSION_ID=2026.12\n"),
    );
    let mut rescue = valid_uki_with_osrel(b"");
    rescue[0x188..0x190].copy_from_slice(b".data\0\0\0");
    esp.add_file("\\EFI\\Linux\\rescue-uki.efi", rescue);
    // DeckBoot itself must NEVER appear
    esp.add_file("\\EFI\\deckboot\\deckboot.efi", valid_efi_app());
    esp.add_file("\\EFI\\deckboot\\prev.efi", valid_efi_app());
    // Redundant BOOTX64.EFI co-located with primary loaders on internal ESP should be suppressed
    esp.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    // microSD card with a FAT32 Basic Data partition holding a UKI
    let sd_guid = make_guid(0x02);
    let mut sd = FakeVolume::new(make_partition_meta(
        (0x03, 26), // SD
        1,
        sd_guid,
        Some("SD_BOOT"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    sd.add_file(
        "\\EFI\\Linux\\bazzite-sd.efi",
        valid_uki_with_osrel(b"PRETTY_NAME=\"Bazzite Deck\"\n"),
    );

    // External USB stick with FAT32 Basic Data partition holding only standard removable fallback
    let usb_guid = make_guid(0x03);
    let mut usb = FakeVolume::new(make_partition_meta(
        (0x03, 5), // USB
        1,
        usb_guid,
        Some("LIVE_USB"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    usb.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    let mut backend = FakeBackend::new(vec![esp, sd, usb], vec![]);
    let report = discover_targets(
        &mut backend,
        ScanMode::Fast,
        &DiscoveryOptions {
            self_image: Some(SelfImageIdentity {
                part_uuid: Some(esp_guid),
                device_path_bytes: Vec::new(),
                file_path: String::from("\\EFI\\deckboot\\deckboot.efi"),
            }),
        },
    );

    assert_eq!(report.scan_mode, ScanMode::Fast);
    assert!(!report.connect_controller_invoked);
    assert_eq!(backend.connect_calls, 0);

    let summary: Vec<(TargetKind, MediaKind, &str, &str)> = report
        .targets
        .iter()
        .map(|t| {
            (
                t.kind,
                t.media,
                t.label.as_str(),
                t.canonical_path_key.as_str(),
            )
        })
        .collect();

    assert_eq!(
        summary,
        vec![
            (
                TargetKind::SteamOs,
                MediaKind::Internal,
                "SteamOS",
                "\\EFI\\STEAMOS\\STEAMCL.EFI"
            ),
            (
                TargetKind::Windows,
                MediaKind::Internal,
                "Windows Boot Manager",
                "\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI"
            ),
            (
                TargetKind::LinuxDistro,
                MediaKind::Internal,
                "Fedora",
                "\\EFI\\FEDORA\\SHIMX64.EFI"
            ),
            (
                TargetKind::LinuxDistro,
                MediaKind::Internal,
                "systemd-boot",
                "\\EFI\\SYSTEMD\\SYSTEMD-BOOTX64.EFI"
            ),
            (
                TargetKind::UapiUki,
                MediaKind::Internal,
                "Arch Linux",
                "\\EFI\\LINUX\\ARCH-LINUX.EFI"
            ),
            (
                TargetKind::UapiUki,
                MediaKind::Internal,
                "rescue-uki",
                "\\EFI\\LINUX\\RESCUE-UKI.EFI"
            ),
            (
                TargetKind::UapiUki,
                MediaKind::SdCard,
                "Bazzite Deck",
                "\\EFI\\LINUX\\BAZZITE-SD.EFI"
            ),
            (
                TargetKind::Fallback,
                MediaKind::External,
                "LIVE_USB (UEFI Fallback)",
                "\\EFI\\BOOT\\BOOTX64.EFI"
            ),
        ]
    );

    // Ensure DeckBoot binaries were completely excluded
    assert!(
        report
            .targets
            .iter()
            .all(|t| !t.canonical_path_key.contains("DECKBOOT"))
    );

    // Ensure PartitionIdentity carries full metadata for #6 chainload / BootNext
    let steamos = &report.targets[0];
    assert_eq!(steamos.partition.part_uuid, Some(esp_guid));
    assert_eq!(steamos.partition.part_label.as_deref(), Some("esp"));
    assert!(steamos.partition.is_gpt);
    assert!(steamos.partition.is_esp);
    assert!(!steamos.partition.device_path_bytes.is_empty());
}

#[test]
fn strictly_filters_steamos_ab_slot_efis_while_preserving_host_esp_and_external_basic_data() {
    let esp_guid = make_guid(0x10);
    let mut host_esp = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        1,
        esp_guid,
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    // Real SteamOS Host ESP can contain SteamOS/partsets alongside Stage-1 steamcl.efi,
    // and must NEVER expose any secondary grubx64.efi under \EFI\steamos\.
    host_esp.add_file("\\SteamOS\\partsets\\shared\\esp", b"partset".to_vec());
    host_esp.add_file("\\EFI\\steamos\\steamcl.efi", valid_efi_app());
    host_esp.add_file("\\EFI\\steamos\\grubx64.efi", valid_efi_app());

    // efi-A (mixed case PARTLABEL)
    let mut efi_a = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        2,
        make_guid(0x11),
        Some("efi-A"),
        PartitionTypeKind::MicrosoftBasicData,
        false,
    ));
    efi_a.add_file("\\SteamOS\\bootconf", b"slot=A".to_vec());
    efi_a.add_file("\\EFI\\SteamOS\\grubx64.efi", valid_efi_app());
    efi_a.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    // efi-B (uppercase PARTLABEL)
    let mut efi_b = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        3,
        make_guid(0x12),
        Some("EFI-B"),
        PartitionTypeKind::MicrosoftBasicData,
        false,
    ));
    efi_b.add_file("\\SteamOS\\bootconf", b"slot=B".to_vec());
    efi_b.add_file("\\EFI\\SteamOS\\grubx64.efi", valid_efi_app());
    efi_b.add_file(
        "\\EFI\\Linux\\should-never-show.efi",
        valid_uki_with_osrel(b"NAME=Slot"),
    );

    // Unlabeled A/B slot identifiable only via SteamOS/bootconf marker (no steamcl.efi)
    let mut unlabeled_slot = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        4,
        make_guid(0x13),
        None,
        PartitionTypeKind::MicrosoftBasicData,
        false,
    ));
    unlabeled_slot.add_file("\\SteamOS\\bootconf", b"slot=unlabeled".to_vec());
    unlabeled_slot.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    // Legitimate external USB FAT32 Basic Data partition must STILL be scanned!
    let usb_guid = make_guid(0x14);
    let mut usb_basic = FakeVolume::new(make_partition_meta(
        (0x03, 5),
        1,
        usb_guid,
        Some("USB_DATA"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    usb_basic.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    let mut backend = FakeBackend::new(
        vec![host_esp, efi_a, efi_b, unlabeled_slot, usb_basic],
        vec![],
    );
    let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());

    assert_eq!(report.volumes_inspected, 5);
    assert_eq!(report.volumes_excluded_ab_slot, 3);
    assert_eq!(report.targets.len(), 2);

    assert_eq!(report.targets[0].kind, TargetKind::SteamOs);
    assert_eq!(report.targets[0].media, MediaKind::Internal);
    assert_eq!(
        report.targets[0].canonical_path_key,
        "\\EFI\\STEAMOS\\STEAMCL.EFI"
    );

    assert_eq!(report.targets[1].kind, TargetKind::Fallback);
    assert_eq!(report.targets[1].media, MediaKind::External);
    assert_eq!(report.targets[1].partition.part_uuid, Some(usb_guid));

    // Confirm zero A/B slot GRUB or marker-partition entries leaked
    assert!(
        report
            .targets
            .iter()
            .all(|t| !t.canonical_path_key.contains("GRUBX64"))
    );
    assert!(
        report
            .targets
            .iter()
            .all(|t| { !matches!(t.partition.part_label.as_deref(), Some("efi-A" | "EFI-B")) })
    );
}

#[test]
fn ignores_invalid_pe_deduplicates_paths_survives_io_errors_and_reads_far_uki_osrel() {
    let esp_guid = make_guid(0x20);
    let mut esp = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        1,
        esp_guid,
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    esp.add_file("\\EFI\\steamos\\steamcl.efi", valid_efi_app());
    // Corrupt shimx64.efi falls back cleanly to valid grubx64.efi in same vendor dir
    esp.add_file(
        "\\EFI\\ubuntu\\shimx64.efi",
        b"not a valid pe binary".to_vec(),
    );
    esp.add_file("\\EFI\\ubuntu\\grubx64.efi", valid_efi_app());
    // Invalid UKIs (ARM64, EFI driver, truncated garbage) must be skipped with warnings
    esp.add_file(
        "\\EFI\\Linux\\arm64-bad.efi",
        build_test_pe_image(0xAA64, 0x020B, 10, None),
    );
    esp.add_file(
        "\\EFI\\Linux\\driver-bad.efi",
        build_test_pe_image(0x8664, 0x020B, 11, None),
    );
    esp.add_file("\\EFI\\Linux\\truncated.efi", b"MZ\x90\x00".to_vec());

    // Realistic UKI whose `.osrel` section lives far past the 4 KiB header read (at 128 KiB)
    let mut far_uki = vec![0u8; 0x20000 + 512];
    let osrel_payload = b"PRETTY_NAME=\"SteamOS Custom UKI\"\nVERSION=\"2026.12\"\n";
    let base_hdr = build_test_pe_image(0x8664, 0x020B, 10, Some(osrel_payload));
    far_uki[..0x400].copy_from_slice(&base_hdr[..0x400]);
    let sec = 0x80 + 4 + 20 + 240;
    far_uki[sec + 20..sec + 24].copy_from_slice(&0x20000u32.to_le_bytes()); // PointerToRawData = 128 KiB
    far_uki[0x20000..0x20000 + osrel_payload.len()].copy_from_slice(osrel_payload);
    esp.add_file("\\EFI\\Linux\\far-osrel.efi", far_uki);

    // Inject a directory I/O failure on one vendor dir: must warn and continue scanning!
    esp.add_file("\\EFI\\broken_distro\\grubx64.efi", valid_efi_app());
    esp.inject_io_error("\\EFI\\broken_distro");

    // Duplicate handle pointing to the exact same partition UUID with different filename casing
    let mut esp_duplicate = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        1,
        esp_guid,
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    esp_duplicate.add_file("\\efi\\STEAMOS\\STEAMCL.EFI", valid_efi_app());

    // Completely unreadable volume must record warning and not abort discovery
    let mut bad_vol = FakeVolume::new(make_partition_meta(
        (0x03, 5),
        1,
        make_guid(0x21),
        Some("CORRUPT_USB"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    bad_vol.inject_io_error("\\");

    let mut backend = FakeBackend::new(vec![esp, esp_duplicate, bad_vol], vec![]);
    let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());

    let found: Vec<(TargetKind, &str, &str)> = report
        .targets
        .iter()
        .map(|t| (t.kind, t.label.as_str(), t.canonical_path_key.as_str()))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                TargetKind::SteamOs,
                "SteamOS",
                "\\EFI\\STEAMOS\\STEAMCL.EFI"
            ),
            (
                TargetKind::LinuxDistro,
                "Ubuntu",
                "\\EFI\\UBUNTU\\GRUBX64.EFI"
            ),
            (
                TargetKind::UapiUki,
                "SteamOS Custom UKI",
                "\\EFI\\LINUX\\FAR-OSREL.EFI"
            ),
        ]
    );
    assert_eq!(report.targets[2].detail.as_deref(), Some("2026.12"));

    // Verify invalid PE and I/O errors were recorded as non-fatal warnings
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.kind == DiscoveryWarningKind::InvalidPeImage)
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.kind == DiscoveryWarningKind::DirectoryReadFailed)
    );

    // Path normalization helper contract
    assert_eq!(
        normalize_uefi_path("//EFI/steamos//steamcl.efi/"),
        "\\EFI\\steamos\\steamcl.efi"
    );
    assert_eq!(
        canonical_uefi_path_key("/efi/Microsoft/Boot/bootmgfw.efi"),
        "\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI"
    );
}

#[test]
fn self_image_exclusion_blocks_running_bootx64_without_hiding_external_usb_bootx64() {
    let disk1_guid = make_guid(0x30);
    let mut disk1 = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        1,
        disk1_guid,
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    // Suppose DeckBoot itself is temporarily booted from \EFI\BOOT\BOOTX64.EFI on disk 1
    disk1.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    let usb_guid = make_guid(0x31);
    let mut usb = FakeVolume::new(make_partition_meta(
        (0x03, 5),
        1,
        usb_guid,
        Some("EXT_USB"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    usb.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    let mut backend = FakeBackend::new(vec![disk1, usb], vec![]);
    let report = discover_targets(
        &mut backend,
        ScanMode::Fast,
        &DiscoveryOptions {
            self_image: Some(SelfImageIdentity {
                part_uuid: Some(disk1_guid),
                device_path_bytes: Vec::new(),
                file_path: String::from("\\EFI\\BOOT\\BOOTX64.EFI"),
            }),
        },
    );

    // Disk 1 self-image excluded; external USB BOOTX64.EFI MUST remain visible!
    assert_eq!(report.targets.len(), 1);
    assert_eq!(report.targets[0].media, MediaKind::External);
    assert_eq!(report.targets[0].partition.part_uuid, Some(usb_guid));

    // Also verify missing self partition identity does NOT accidentally hide unrelated disks
    let mut backend2 = FakeBackend::new(vec![backend.fast_volumes[1].clone()], vec![]);
    let report2 = discover_targets(
        &mut backend2,
        ScanMode::Fast,
        &DiscoveryOptions {
            self_image: Some(SelfImageIdentity {
                part_uuid: None,
                device_path_bytes: Vec::new(),
                file_path: String::from("\\EFI\\BOOT\\BOOTX64.EFI"),
            }),
        },
    );
    assert_eq!(
        report2.targets.len(),
        1,
        "unknown self partition must not globally suppress external BOOTX64.EFI"
    );
}

#[test]
fn fast_scan_skips_connect_controller_and_deep_scan_connects_external_media() {
    let mut internal = FakeVolume::new(make_partition_meta(
        (0x03, 23),
        1,
        make_guid(0x40),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    internal.add_file("\\EFI\\steamos\\steamcl.efi", valid_efi_app());

    let mut usb_deep = FakeVolume::new(make_partition_meta(
        (0x03, 5),
        1,
        make_guid(0x41),
        Some("USB_RESCUE"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    usb_deep.add_file("\\EFI\\BOOT\\BOOTX64.EFI", valid_efi_app());

    let mut sd_deep = FakeVolume::new(make_partition_meta(
        (0x03, 26),
        1,
        make_guid(0x42),
        Some("SD_LINUX"),
        PartitionTypeKind::MicrosoftBasicData,
        true,
    ));
    sd_deep.add_file("\\EFI\\arch\\grubx64.efi", valid_efi_app());

    let mut backend = FakeBackend::new(vec![internal], vec![usb_deep, sd_deep]);

    // Default cold boot (`auto_deep_scan = false`) -> ScanMode::Fast, 0 ConnectController calls
    let fast_mode = ScanMode::from_auto_deep_scan(false);
    assert_eq!(fast_mode, ScanMode::Fast);
    let fast_report = discover_targets(&mut backend, fast_mode, &DiscoveryOptions::default());
    assert!(!fast_report.connect_controller_invoked);
    assert_eq!(backend.connect_calls, 0);
    assert_eq!(fast_report.targets.len(), 1);
    assert_eq!(fast_report.targets[0].kind, TargetKind::SteamOs);

    // Explicit Deep Scan / `auto_deep_scan = true` -> invokes ConnectController & refreshes list
    let deep_mode = ScanMode::from_auto_deep_scan(true);
    assert_eq!(deep_mode, ScanMode::Deep);
    let deep_report = discover_targets(&mut backend, deep_mode, &DiscoveryOptions::default());
    assert!(deep_report.connect_controller_invoked);
    assert_eq!(backend.connect_calls, 1);
    assert_eq!(deep_report.connected_controller_count, 3);
    assert_eq!(deep_report.targets.len(), 3);
    assert_eq!(deep_report.targets[0].media, MediaKind::Internal);
    assert_eq!(deep_report.targets[1].media, MediaKind::SdCard);
    assert_eq!(deep_report.targets[2].media, MediaKind::External);

    // Formatted diagnostic lines include structured headers and targets
    let lines = format_discovery_report_lines(&deep_report);
    assert!(lines[0].contains("mode=deep connect_controller=true"));
    assert!(
        lines
            .iter()
            .any(|l| l.contains("media=sd") && l.contains("Arch Linux"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("media=external") && l.contains("USB_RESCUE"))
    );
}

#[test]
fn device_path_fallback_populates_gpt_identity_ignores_helper_bins_and_survives_backend_errors() {
    // Volume without EFI_PARTITION_INFO_PROTOCOL (only DevicePath + BlockIO)
    let fallback_guid = make_guid(0x55);
    let dp = build_gpt_hd_dp(Some((0x03, 18)), 3, 4096, 131_072, fallback_guid); // SATA
    let mut vol = FakeVolume::new(PartitionMetadata {
        part_uuid: None,
        part_label: None,
        partition_type: PartitionTypeKind::Unknown,
        partition_number: None,
        partition_start: None,
        partition_size: None,
        is_removable: Some(false),
        device_path_bytes: dp,
        device_path_text: None,
    });
    vol.add_file("\\EFI\\refind\\refind_x64.efi", valid_efi_app());
    // MokManager / fallback helpers alone must NOT be exposed as OS loaders
    vol.add_file("\\EFI\\debian\\mmx64.efi", valid_efi_app());
    vol.add_file("\\EFI\\debian\\fbx64.efi", valid_efi_app());

    struct FailingConnectBackend {
        vols: Vec<FakeVolume>,
    }
    impl DiscoveryBackend for FailingConnectBackend {
        type Volume = FakeVolume;
        fn connect_all_controllers(&mut self) -> Result<usize, FsError> {
            Err(FsError::Io("simulated connect error"))
        }
        fn enumerate_volumes(&mut self) -> Result<Vec<Self::Volume>, FsError> {
            Ok(self.vols.clone())
        }
    }

    let mut backend = FailingConnectBackend { vols: vec![vol] };
    let report = discover_targets(&mut backend, ScanMode::Deep, &DiscoveryOptions::default());
    assert!(report.connect_controller_invoked);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.kind == DiscoveryWarningKind::ConnectControllerFailed)
    );
    assert_eq!(report.targets.len(), 1);
    let t = &report.targets[0];
    assert_eq!(t.kind, TargetKind::LinuxDistro);
    assert_eq!(t.label, "rEFInd");
    assert_eq!(t.media, MediaKind::Internal);
    assert_eq!(t.partition.part_uuid, Some(fallback_guid));
    assert_eq!(t.partition.partition_number, Some(3));
    assert_eq!(t.partition.partition_start, Some(4096));
    assert_eq!(t.partition.partition_size, Some(131_072));
    assert!(t.partition.is_gpt);
}
#[test]
fn review_unicode_non_efi_file_ignored() {
    let mut esp = FakeVolume::new(make_partition_meta(
        (3, 23),
        1,
        make_guid(1),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    esp.add_file(r"\EFI\Linux\说明", Vec::new());
    esp.add_file(
        r"\EFI\Linux\系统.efi",
        valid_uki_with_osrel(b"PRETTY_NAME=OS"),
    );
    let mut backend = FakeBackend::new(vec![esp], vec![]);
    let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());
    assert_eq!(report.targets.len(), 1);
}
#[test]
fn review_truncated_efi_image_ignored() {
    let mut esp = FakeVolume::new(make_partition_meta(
        (3, 23),
        1,
        make_guid(1),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    let mut truncated = valid_uki_with_osrel(b"PRETTY_NAME=OS");
    truncated.truncate(0x80 + 24 + 70);
    esp.add_file(r"\EFI\Linux\incomplete.efi", truncated);
    let mut backend = FakeBackend::new(vec![esp], vec![]);
    let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());
    assert!(
        report.targets.is_empty(),
        "truncated candidate incorrectly exposed: {:?}",
        report.targets[0].file_path
    );
}

#[test]
fn uki_requires_a_nonempty_backed_linux_section_not_a_pe_addon() {
    let mut esp = FakeVolume::new(make_partition_meta(
        (3, 23),
        1,
        make_guid(1),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    esp.add_file(r"\EFI\Linux\addon.efi", valid_efi_app());
    let mut bad = valid_uki_with_osrel(b"NAME=Truncated");
    bad.truncate(bad.len() - 1);
    esp.add_file(r"\EFI\Linux\truncated.efi", bad);
    esp.add_file(r"\EFI\Linux\good.efi", valid_uki_with_osrel(b"NAME=Linux"));
    let mut backend = FakeBackend::new(vec![esp], vec![]);
    let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());
    assert_eq!(
        report
            .targets
            .iter()
            .map(|t| t.label.as_str())
            .collect::<Vec<_>>(),
        ["Linux"]
    );
}
#[test]
fn review_distinct_fallback_and_uki_together() {
    let mut usb = FakeVolume::new(make_partition_meta(
        (3, 5),
        1,
        make_guid(7),
        Some("USB"),
        PartitionTypeKind::EfiSystem,
        true,
    ));
    usb.add_file(
        r"\EFI\Linux\kernel.efi",
        valid_uki_with_osrel(b"PRETTY_NAME=Linux"),
    );
    usb.add_file(r"\EFI\BOOT\BOOTX64.EFI", valid_efi_app());
    let mut backend = FakeBackend::new(vec![usb], vec![]);
    let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());
    assert_eq!(report.targets.len(), 2);
}

#[test]
fn uncertain_slot_markers_and_stray_steamcl_never_authorize_a_volume() {
    let mut primary = FakeVolume::new(make_partition_meta(
        (3, 23),
        1,
        make_guid(1),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    primary.add_file(r"\EFI\steamos\steamcl.efi", valid_efi_app());
    let mut slot = FakeVolume::new(make_partition_meta(
        (3, 23),
        2,
        make_guid(2),
        None,
        PartitionTypeKind::MicrosoftBasicData,
        false,
    ));
    slot.add_file(r"\EFI\steamos\steamcl.efi", valid_efi_app());
    slot.add_file(r"\EFI\BOOT\BOOTX64.EFI", valid_efi_app());
    slot.add_file(r"\EFI\Linux\hidden.efi", valid_uki_with_osrel(b"NAME=Slot"));
    let mut unreadable = slot.clone();
    unreadable.inject_io_error(r"\SteamOS\bootconf");
    slot.add_file(r"\SteamOS\bootconf", Vec::new());
    let mut usb = FakeVolume::new(make_partition_meta(
        (3, 5),
        1,
        make_guid(3),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    usb.add_file(r"\EFI\steamos\steamcl.efi", valid_efi_app());
    usb.add_file(r"\EFI\Microsoft\Boot\bootmgfw.efi", valid_efi_app());
    for suspect in [unreadable, slot] {
        let mut backend = FakeBackend::new(vec![suspect, primary.clone(), usb.clone()], vec![]);
        let report = discover_targets(&mut backend, ScanMode::Fast, &DiscoveryOptions::default());
        assert_eq!(
            report.targets.iter().map(|t| t.kind).collect::<Vec<_>>(),
            [TargetKind::SteamOs, TargetKind::Windows]
        );
        assert_eq!(report.volumes_excluded_ab_slot, 1);
    }
}

#[test]
fn recheck_cloned_partuuid_does_not_autostart_by_enumeration_order() {
    use boot_config::{BootConfig, LoadedConfig};
    use deckboot_efi::menu::{MenuAction, MenuController};
    let mut internal = FakeVolume::new(make_partition_meta(
        (3, 23),
        1,
        make_guid(1),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    internal.add_file(r"\EFI\Microsoft\Boot\bootmgfw.efi", valid_efi_app());
    let mut usb = FakeVolume::new(make_partition_meta(
        (3, 5),
        1,
        make_guid(1),
        Some("esp"),
        PartitionTypeKind::EfiSystem,
        false,
    ));
    usb.add_file(r"\EFI\Microsoft\Boot\bootmgfw.efi", valid_efi_app());
    let original = discover_targets(
        &mut FakeBackend::new(vec![internal.clone()], vec![]),
        ScanMode::Fast,
        &DiscoveryOptions::default(),
    );
    let mut cfg = BootConfig {
        default_target: Some(original.targets[0].id.clone()),
        timeout_secs: 1,
        ..Default::default()
    };
    for volumes in [vec![usb.clone(), internal.clone()], vec![internal, usb]] {
        let now = discover_targets(
            &mut FakeBackend::new(volumes, vec![]),
            ScanMode::Fast,
            &DiscoveryOptions::default(),
        );
        assert_eq!(now.targets.len(), 2);
        assert_ne!(now.targets[0].id, now.targets[1].id);
        for key in [
            cfg.default_target.clone(),
            None,
            Some(now.targets[0].id.clone()),
        ] {
            cfg.default_target = key;
            let mut ctrl =
                MenuController::new(LoadedConfig::Graphical(cfg.clone()), now.clone(), true);
            assert_eq!(ctrl.countdown_secs(), None);
            assert!(!matches!(
                ctrl.tick_countdown_second(),
                MenuAction::BootTarget { .. }
            ));
            ctrl.handle_input(deckboot_efi::menu::MenuInputEvent::MoveDown);
            assert!(
                matches!(ctrl.handle_input(deckboot_efi::menu::MenuInputEvent::Confirm),MenuAction::BootTarget{target,..} if target.media==MediaKind::External)
            );
        }
        cfg.default_target = Some(original.targets[0].id.clone());
    }
}
