use std::collections::BTreeMap;
use std::sync::Mutex;

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID, EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT,
    EFI_VARIABLE_VOLATILE_BS_RT, EfiLoadOption, append_file_path_node_bytes, encode_boot_order,
    extract_load_option_gpt_uuid_and_path, format_boot_var_name,
};
use boot_config::handoff::{BootHandoffPayload, HandoffSource, build_handoff_variables};
use deckboot_helper::{
    BootGuardReport, DeployedServiceInfo, EfiVarRecord, EspBackend, FirmwareBackend,
    GPT_ESP_TYPE_GUID, HelperCore, HelperError, HelperPlatform, HostEspCandidate, HostProbe,
    MIN_ESP_FREE_BYTES, RemovedServiceInfo, SecureBootState, ServiceBackend,
    build_gpt_hd_device_path, format_uefi_guid, parse_uefi_guid,
};

#[derive(Default)]
struct MockFirmware {
    vars: Mutex<BTreeMap<(String, String), EfiVarRecord>>,
}

impl MockFirmware {
    fn set(&self, guid: &str, name: &str, attributes: u32, data: Vec<u8>) {
        self.vars.lock().unwrap().insert(
            (guid.to_ascii_lowercase(), name.to_string()),
            EfiVarRecord { attributes, data },
        );
    }

    fn set_secure_boot(&self, value: u8) {
        self.set(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "SecureBoot",
            EFI_VARIABLE_VOLATILE_BS_RT,
            vec![value],
        );
    }

    fn set_boot_order(&self, order: &[u16]) {
        self.set(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            encode_boot_order(order),
        );
    }

    fn set_boot_entry(&self, boot_num: u16, opt: &EfiLoadOption) {
        self.set(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &format_boot_var_name(boot_num),
            EFI_VARIABLE_NV_BS_RT,
            opt.encode().unwrap(),
        );
    }
}

impl FirmwareBackend for MockFirmware {
    fn read_var(&self, guid: &str, name: &str) -> Result<Option<EfiVarRecord>, HelperError> {
        Ok(self
            .vars
            .lock()
            .unwrap()
            .get(&(guid.to_ascii_lowercase(), name.to_string()))
            .cloned())
    }

    fn write_var(
        &self,
        guid: &str,
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), HelperError> {
        self.vars.lock().unwrap().insert(
            (guid.to_ascii_lowercase(), name.to_string()),
            EfiVarRecord {
                attributes,
                data: data.to_vec(),
            },
        );
        Ok(())
    }

    fn delete_var(&self, guid: &str, name: &str) -> Result<(), HelperError> {
        self.vars
            .lock()
            .unwrap()
            .remove(&(guid.to_ascii_lowercase(), name.to_string()));
        Ok(())
    }

    fn list_boot_vars(&self) -> Result<Vec<u16>, HelperError> {
        let mut out = Vec::new();
        let global = EFI_GLOBAL_VARIABLE_GUID_STR.to_ascii_lowercase();
        for (guid, name) in self.vars.lock().unwrap().keys() {
            if *guid == global
                && let Some(num) = boot_config::boot_option::parse_boot_var_name(name)
            {
                out.push(num);
            }
        }
        out.sort_unstable();
        Ok(out)
    }
}

#[derive(Default)]
struct MockEsp {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl EspBackend for MockEsp {
    fn read_deckboot_file(
        &self,
        _esp: &HostEspCandidate,
        rel_name: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        Ok(self.files.lock().unwrap().get(rel_name).cloned())
    }

    fn atomic_write_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
        data: &[u8],
        _expected_sha256: &str,
    ) -> Result<String, HelperError> {
        self.files
            .lock()
            .unwrap()
            .insert(rel_name.to_string(), data.to_vec());
        Ok(format!(
            "{}/EFI/deckboot/{rel_name}",
            esp.mount_path.trim_end_matches('/')
        ))
    }

    fn remove_deckboot_dir(&self, _esp: &HostEspCandidate) -> Result<bool, HelperError> {
        let mut guard = self.files.lock().unwrap();
        let had = !guard.is_empty();
        guard.clear();
        Ok(had)
    }

    fn file_exists_on_esp(
        &self,
        _esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<bool, HelperError> {
        Ok(self.files.lock().unwrap().contains_key(rel_path))
    }
}

#[derive(Default)]
struct MockService {
    guard_enabled: Mutex<bool>,
}

impl ServiceBackend for MockService {
    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError> {
        *self.guard_enabled.lock().unwrap() = enable_boot_guard;
        Ok(DeployedServiceInfo {
            helper_dir: "/opt/deckboot".to_string(),
            units: vec!["deckboot-helper.socket".to_string()],
            boot_guard_enabled: enable_boot_guard,
        })
    }

    fn set_boot_guard_enabled(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        *self.guard_enabled.lock().unwrap() = enabled;
        Ok(BootGuardReport {
            config_synced: false,
            warning: None,
            enabled,
            unit_name: "deckboot-guard.service".to_string(),
        })
    }

    fn is_boot_guard_enabled(&self) -> Result<bool, HelperError> {
        Ok(*self.guard_enabled.lock().unwrap())
    }

    fn remove_service_and_helper(
        &self,
        keep_snapshots: bool,
    ) -> Result<RemovedServiceInfo, HelperError> {
        *self.guard_enabled.lock().unwrap() = false;
        Ok(RemovedServiceInfo {
            cleanup_pending_reboot: false,
            removed_units: vec!["deckboot-helper.socket".to_string()],
            removed_helper_dir: !keep_snapshots,
            snapshots_preserved: keep_snapshots,
        })
    }
}

#[derive(Default)]
struct MockProbe {
    candidates: Mutex<Vec<HostEspCandidate>>,
}

impl HostProbe for MockProbe {
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError> {
        Ok(self.candidates.lock().unwrap().clone())
    }

    fn read_source_efi(&self, _source_path: &str) -> Result<Vec<u8>, HelperError> {
        Err(HelperError::InvalidEfiImage {
            detail: "not configured".to_string(),
        })
    }
}

#[derive(Default)]
struct MockPlatform {
    firmware: MockFirmware,
    esp: MockEsp,
    service: MockService,
    probe: MockProbe,
}

impl HelperPlatform for MockPlatform {
    type Firmware = MockFirmware;
    type Esp = MockEsp;
    type Service = MockService;
    type Probe = MockProbe;

    fn firmware(&self) -> &Self::Firmware {
        &self.firmware
    }

    fn esp(&self) -> &Self::Esp {
        &self.esp
    }

    fn service(&self) -> &Self::Service {
        &self.service
    }

    fn probe(&self) -> &Self::Probe {
        &self.probe
    }
}

fn valid_host_esp() -> HostEspCandidate {
    HostEspCandidate {
        mount_path: "/esp".to_string(),
        device_path: Some("/dev/nvme0n1p1".to_string()),
        part_label: Some("esp".to_string()),
        part_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
        part_uuid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        partition_number: 1,
        partition_start_lba: 2048,
        partition_size_lba: 524_288,
        free_bytes: 128 * 1024 * 1024,
        total_bytes: 256 * 1024 * 1024,
        writable: true,
    }
}

fn sample_steamos_load_option() -> EfiLoadOption {
    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let fp = append_file_path_node_bytes(&hd, "\\EFI\\steamos\\steamcl.efi").unwrap();
    EfiLoadOption::new_active("SteamOS", fp, Vec::new())
}

#[test]
fn uuid_mixed_endian_and_hd_device_path_round_trip_matches_uefi_spec() {
    // Independent source of truth: EFI_GLOBAL_VARIABLE_GUID constant from UEFI Spec
    let parsed = parse_uefi_guid(EFI_GLOBAL_VARIABLE_GUID_STR).expect("valid UEFI GUID");
    assert_eq!(parsed, EFI_GLOBAL_VARIABLE_GUID);
    assert_eq!(format_uefi_guid(&parsed), EFI_GLOBAL_VARIABLE_GUID_STR);

    let esp_uuid = "e612f95e-1111-4222-8333-444455556666";
    let hd = build_gpt_hd_device_path(1, 2048, 524_288, esp_uuid).expect("valid HD node");
    let fp = append_file_path_node_bytes(&hd, "\\EFI\\deckboot\\deckboot.efi").unwrap();
    let (decoded_guid, decoded_path) = extract_load_option_gpt_uuid_and_path(&fp);
    assert_eq!(
        decoded_guid.map(|g| format_uefi_guid(&g)).as_deref(),
        Some(esp_uuid)
    );
    assert_eq!(
        decoded_path.as_deref(),
        Some("\\EFI\\deckboot\\deckboot.efi")
    );
}

#[test]
fn preflight_blocks_when_secure_boot_is_enabled() {
    let platform = MockPlatform::default();
    platform.firmware.set_secure_boot(1);
    platform
        .probe
        .candidates
        .lock()
        .unwrap()
        .push(valid_host_esp());
    platform
        .firmware
        .set_boot_entry(0x0001, &sample_steamos_load_option());
    platform.firmware.set_boot_order(&[0x0001]);

    let core = HelperCore::new(platform);
    let report = core.preflight().unwrap();

    assert!(!report.ok);
    assert_eq!(report.secure_boot_state, SecureBootState::Enabled);
    assert!(
        report
            .blockers
            .iter()
            .any(|b| b.to_ascii_lowercase().contains("secure boot")),
        "expected Secure Boot blocker, got: {:?}",
        report.blockers
    );
}

#[test]
fn preflight_blocks_when_secure_boot_is_unknown() {
    let platform = MockPlatform::default();
    platform
        .probe
        .candidates
        .lock()
        .unwrap()
        .push(valid_host_esp());
    platform
        .firmware
        .set_boot_entry(0x0001, &sample_steamos_load_option());
    platform.firmware.set_boot_order(&[0x0001]);

    let core = HelperCore::new(platform);
    let report = core.preflight().unwrap();

    assert!(!report.ok);
    assert_eq!(report.secure_boot_state, SecureBootState::Unknown);
    assert!(!report.blockers.is_empty());
}

#[test]
fn preflight_rejects_steamos_ab_slot_efi_and_slash_efi() {
    let platform = MockPlatform::default();
    platform.firmware.set_secure_boot(0);
    platform
        .firmware
        .set_boot_entry(0x0001, &sample_steamos_load_option());
    platform.firmware.set_boot_order(&[0x0001]);

    // Populate ONLY forbidden candidates: /efi, /boot/efi, efi-A, efi-B, and non-ESP GPT type
    let mut bad_candidates = platform.probe.candidates.lock().unwrap();
    bad_candidates.push(HostEspCandidate {
        mount_path: "/efi".to_string(),
        part_label: Some("efi-A".to_string()),
        device_path: Some("/dev/nvme0n1p2".to_string()),
        ..valid_host_esp()
    });
    bad_candidates.push(HostEspCandidate {
        mount_path: "/boot/efi".to_string(),
        part_label: Some("efi-B".to_string()),
        device_path: Some("/dev/nvme0n1p3".to_string()),
        ..valid_host_esp()
    });
    bad_candidates.push(HostEspCandidate {
        mount_path: "/mnt/slot-a".to_string(),
        part_label: Some("efi-A".to_string()),
        device_path: Some("/dev/disk/by-partlabel/efi-A".to_string()),
        ..valid_host_esp()
    });
    bad_candidates.push(HostEspCandidate {
        mount_path: "/mnt/data".to_string(),
        part_label: Some("esp".to_string()),
        part_type_guid: Some("0fc63daf-8483-4772-8e79-3d69d8477de4".to_string()),
        ..valid_host_esp()
    });
    drop(bad_candidates);

    let core = HelperCore::new(platform);
    let report = core.preflight().unwrap();

    assert!(!report.ok);
    assert!(report.host_esp.is_none());
    assert!(
        report.blockers.iter().any(|b| b.contains("Host ESP")),
        "expected Host ESP blocker, got: {:?}",
        report.blockers
    );
}

#[test]
fn preflight_blocks_when_host_esp_has_insufficient_free_space() {
    let platform = MockPlatform::default();
    platform.firmware.set_secure_boot(0);
    platform
        .probe
        .candidates
        .lock()
        .unwrap()
        .push(HostEspCandidate {
            free_bytes: MIN_ESP_FREE_BYTES - 1,
            ..valid_host_esp()
        });
    platform
        .firmware
        .set_boot_entry(0x0001, &sample_steamos_load_option());
    platform.firmware.set_boot_order(&[0x0001]);

    let core = HelperCore::new(platform);
    let report = core.preflight().unwrap();

    assert!(!report.ok);
    assert!(report.host_esp.is_some());
    assert!(
        report
            .blockers
            .iter()
            .any(|b| b.to_ascii_lowercase().contains("space")),
        "expected space blocker, got: {:?}",
        report.blockers
    );
}

#[test]
fn preflight_succeeds_with_valid_host_esp_and_identifies_native_entries_and_insyde_generics() {
    let platform = MockPlatform::default();
    platform.firmware.set_secure_boot(0);
    // Include both forbidden /efi and genuine /esp — must select genuine /esp!
    {
        let mut cands = platform.probe.candidates.lock().unwrap();
        cands.push(HostEspCandidate {
            mount_path: "/efi".to_string(),
            part_label: Some("efi-B".to_string()),
            ..valid_host_esp()
        });
        cands.push(valid_host_esp());
    }
    platform
        .firmware
        .set_boot_entry(0x0001, &sample_steamos_load_option());
    // Insyde firmware generic Boot2001 (EFI USB Device) has non-file path
    platform.firmware.set_boot_entry(
        0x2001,
        &EfiLoadOption::new_active("EFI USB Device", vec![0x7F, 0xFF, 0x04, 0x00], vec![]),
    );
    platform.firmware.set_boot_order(&[0x0001, 0x2001]);

    let core = HelperCore::new(platform);
    let report = core.preflight().unwrap();

    assert!(report.ok, "unexpected blockers: {:?}", report.blockers);
    assert_eq!(report.secure_boot_state, SecureBootState::Disabled);
    assert_eq!(report.host_esp.as_ref().unwrap().mount_path, "/esp");
    assert_eq!(report.native_boot_entries.len(), 1);
    assert_eq!(report.native_boot_entries[0].boot_num, 0x0001);
    assert_eq!(report.native_boot_entries[0].description, "SteamOS");
}

#[test]
fn status_reports_handoff_metadata_from_volatile_deckboot_and_uapi_vars() {
    let platform = MockPlatform::default();
    platform.firmware.set_secure_boot(0);
    platform
        .probe
        .candidates
        .lock()
        .unwrap()
        .push(valid_host_esp());
    platform
        .firmware
        .set_boot_entry(0x0001, &sample_steamos_load_option());
    platform.firmware.set_boot_order(&[0x0001]);

    let handoff = BootHandoffPayload {
        version: "0.1.0".to_string(),
        source: HandoffSource::Chainload,
        loader_device_part_uuid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        target_id: "steamos:nvme0n1p1".to_string(),
        target_part_uuid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        time_init_usec: 120_000,
        time_exec_usec: 450_000,
        loader_features: 0,
    };
    for var in build_handoff_variables(&handoff) {
        platform
            .firmware
            .set(var.vendor.guid_str(), var.name, var.attributes, var.data);
    }

    let core = HelperCore::new(platform);
    let status = core.status().unwrap();

    assert_eq!(status.secure_boot_state, SecureBootState::Disabled);
    assert!(!status.installed);
    assert_eq!(status.boot_order, vec![0x0001]);
    assert!(status.handoff.booted_via_deckboot);
    assert_eq!(status.handoff.deckboot_version.as_deref(), Some("0.1.0"));
    assert_eq!(status.handoff.source.as_deref(), Some("chainload"));
    assert_eq!(
        status.handoff.target_id.as_deref(),
        Some("steamos:nvme0n1p1")
    );
    assert_eq!(status.handoff.time_init_usec, Some(120_000));
    assert_eq!(status.handoff.time_exec_usec, Some(450_000));
    assert_eq!(
        status.handoff.uapi_loader_info.as_deref(),
        Some("DeckBoot 0.1.0")
    );
}

#[test]
fn preflight_requires_one_verified_internal_host_before_considering_writability() {
    let host = valid_host_esp();
    let duplicate = HostEspCandidate {
        mount_path: "/second/esp".into(),
        device_path: Some("/dev/nvme1n1p1".into()),
        part_uuid: Some("36d6f4cc-3e04-4797-b2f8-8217cfbbac15".into()),
        ..host.clone()
    };
    for candidates in [
        vec![host.clone(), duplicate.clone()],
        vec![duplicate.clone(), host.clone()],
        vec![
            HostEspCandidate {
                writable: false,
                ..host.clone()
            },
            duplicate,
        ],
        vec![HostEspCandidate {
            device_path: Some("/dev/sdb1".into()),
            ..host.clone()
        }],
        vec![HostEspCandidate {
            device_path: None,
            ..host.clone()
        }],
        vec![HostEspCandidate {
            partition_start_lba: 0,
            ..host.clone()
        }],
        vec![HostEspCandidate {
            partition_size_lba: 0,
            ..host.clone()
        }],
        vec![HostEspCandidate {
            mount_path: "/mnt/usb".into(),
            ..host.clone()
        }],
    ] {
        let platform = MockPlatform::default();
        platform.firmware.set_secure_boot(0);
        *platform.probe.candidates.lock().unwrap() = candidates.clone();
        let report = HelperCore::new(platform).preflight().unwrap();
        assert!(
            report.host_esp.is_none() && !report.ok,
            "accepted {candidates:?}"
        );
    }
}
