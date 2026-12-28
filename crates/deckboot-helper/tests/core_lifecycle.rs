use std::collections::BTreeMap;
use std::sync::Mutex;

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EFI_VARIABLE_VOLATILE_BS_RT,
    EfiLoadOption, append_file_path_node_bytes, decode_boot_order, encode_boot_order,
    extract_load_option_gpt_uuid_and_path, format_boot_var_name, parse_boot_var_name,
};
use deckboot_helper::{
    BootGuardReport, DECKBOOT_CONFIG_FILENAME, DECKBOOT_EFI_FILENAME, DECKBOOT_EFI_UEFI_PATH,
    DeployedServiceInfo, EfiVarRecord, EspBackend, FirmwareBackend, GPT_ESP_TYPE_GUID, HelperCore,
    HelperError, HelperPlatform, HostEspCandidate, HostProbe, InstallRequest, MAX_CONFIG_BYTES,
    RemovedServiceInfo, ServiceBackend, UninstallRequest, build_gpt_hd_device_path, sha256_hex,
};

/// Minimal valid x86_64 UEFI PE32+ image (`MZ`, `PE\0\0`, machine `0x8664`, PE32+ `0x020B`,
/// subsystem `10` = `IMAGE_SUBSYSTEM_EFI_APPLICATION`).
fn minimal_valid_uefi_pe(extra_payload: &[u8]) -> Vec<u8> {
    let pe_offset: usize = 0x80;
    let opt_hdr_offset = pe_offset + 24;
    let total_len = (0x200 + extra_payload.len()).max(1024);
    let mut buf = vec![0u8; total_len];
    // DOS header
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
    // PE signature
    buf[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
    // COFF File Header: Machine = AMD64 (0x8664), SizeOfOptionalHeader = 0x70
    buf[pe_offset + 4..pe_offset + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[pe_offset + 20..pe_offset + 22].copy_from_slice(&0x0070u16.to_le_bytes());
    // Optional Header PE32+: Magic = 0x020B, Subsystem (offset +68) = 10 (EFI Application)
    buf[opt_hdr_offset..opt_hdr_offset + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
    buf[opt_hdr_offset + 68..opt_hdr_offset + 70].copy_from_slice(&10u16.to_le_bytes());
    buf[pe_offset + 6] = 1;
    buf[pe_offset + 22] = 2;
    buf[opt_hdr_offset + 16..opt_hdr_offset + 20].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[opt_hdr_offset + 56..opt_hdr_offset + 60].copy_from_slice(&0x2000u32.to_le_bytes());
    buf[opt_hdr_offset + 60..opt_hdr_offset + 64].copy_from_slice(&0x200u32.to_le_bytes());
    let section = opt_hdr_offset + 0x70;
    buf[section..section + 5].copy_from_slice(b".text");
    buf[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[section + 16..section + 20].copy_from_slice(&512u32.to_le_bytes());
    buf[section + 20..section + 24].copy_from_slice(&512u32.to_le_bytes());
    buf[section + 36..section + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
    buf[0x200..0x200 + extra_payload.len()].copy_from_slice(extra_payload);
    buf
}

#[derive(Default)]
struct RecordingFirmware {
    vars: Mutex<BTreeMap<(String, String), EfiVarRecord>>,
    ops: Mutex<Vec<String>>,
    fail_boot_order_write: Mutex<bool>,
    ignore_boot_order_write: bool,
}

impl RecordingFirmware {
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

    fn get_boot_order(&self) -> Vec<u16> {
        let rec = self
            .vars
            .lock()
            .unwrap()
            .get(&(
                EFI_GLOBAL_VARIABLE_GUID_STR.to_string(),
                "BootOrder".to_string(),
            ))
            .cloned()
            .expect("BootOrder present");
        decode_boot_order(&rec.data).unwrap()
    }
}

impl FirmwareBackend for RecordingFirmware {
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
        if name == "BootOrder" && *self.fail_boot_order_write.lock().unwrap() {
            self.ops
                .lock()
                .unwrap()
                .push("fw:write:BootOrder:FAIL".to_string());
            return Err(HelperError::FirmwareIo {
                detail: "injected BootOrder write failure".to_string(),
            });
        }
        self.ops.lock().unwrap().push(format!("fw:write:{name}"));
        if name == "BootOrder" && self.ignore_boot_order_write {
            return Ok(());
        }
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
        self.ops.lock().unwrap().push(format!("fw:delete:{name}"));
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
                && let Some(num) = parse_boot_var_name(name)
            {
                out.push(num);
            }
        }
        out.sort_unstable();
        Ok(out)
    }
}

#[derive(Default)]
struct RecordingEsp {
    native: Mutex<BTreeMap<String, Vec<u8>>>,
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    ops: Mutex<Vec<String>>,
}

impl EspBackend for RecordingEsp {
    fn read_esp_file_readonly(
        &self,
        _esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        Ok(self
            .native
            .lock()
            .unwrap()
            .get(&rel_path.to_ascii_lowercase())
            .cloned())
    }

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
        expected_sha256: &str,
    ) -> Result<String, HelperError> {
        let actual = sha256_hex(data);
        if actual != expected_sha256 {
            return Err(HelperError::IntegrityMismatch {
                detail: format!("expected {expected_sha256}, got {actual}"),
            });
        }
        self.ops
            .lock()
            .unwrap()
            .push(format!("esp:write:{rel_name}"));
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
        self.ops.lock().unwrap().push("esp:remove_dir".to_string());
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
struct RecordingService {
    guard_enabled: Mutex<bool>,
    deployed: Mutex<bool>,
    last_keep_snapshots: Mutex<Option<bool>>,
    ops: Mutex<Vec<String>>,
}

impl ServiceBackend for RecordingService {
    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError> {
        self.ops
            .lock()
            .unwrap()
            .push(format!("svc:deploy:guard={enable_boot_guard}"));
        *self.deployed.lock().unwrap() = true;
        *self.guard_enabled.lock().unwrap() = enable_boot_guard;
        Ok(DeployedServiceInfo {
            helper_dir: "/opt/deckboot".to_string(),
            units: vec![
                "deckboot-helper.socket".to_string(),
                "deckboot-helper.service".to_string(),
                "deckboot-guard.service".to_string(),
            ],
            boot_guard_enabled: enable_boot_guard,
        })
    }

    fn set_boot_guard_enabled(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        self.ops
            .lock()
            .unwrap()
            .push(format!("svc:set_guard:{enabled}"));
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
        self.ops
            .lock()
            .unwrap()
            .push(format!("svc:remove:keep_snapshots={keep_snapshots}"));
        *self.deployed.lock().unwrap() = false;
        *self.guard_enabled.lock().unwrap() = false;
        *self.last_keep_snapshots.lock().unwrap() = Some(keep_snapshots);
        Ok(RemovedServiceInfo {
            cleanup_pending_reboot: false,
            removed_units: vec![
                "deckboot-guard.service".to_string(),
                "deckboot-helper.socket".to_string(),
                "deckboot-helper.service".to_string(),
            ],
            removed_helper_dir: !keep_snapshots,
            snapshots_preserved: keep_snapshots,
        })
    }
}

#[derive(Default)]
struct RecordingProbe {
    candidates: Mutex<Vec<HostEspCandidate>>,
    efi_sources: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl HostProbe for RecordingProbe {
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError> {
        Ok(self.candidates.lock().unwrap().clone())
    }

    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError> {
        self.efi_sources
            .lock()
            .unwrap()
            .get(source_path)
            .cloned()
            .ok_or_else(|| HelperError::InvalidEfiImage {
                detail: format!("missing source efi: {source_path}"),
            })
    }
}

#[derive(Default)]
struct SharedLogPlatform {
    firmware: RecordingFirmware,
    esp: RecordingEsp,
    service: RecordingService,
    probe: RecordingProbe,
}

impl HelperPlatform for SharedLogPlatform {
    type Firmware = RecordingFirmware;
    type Esp = RecordingEsp;
    type Service = RecordingService;
    type Probe = RecordingProbe;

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

fn valid_esp() -> HostEspCandidate {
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

fn os_load_option(desc: &str, path: &str) -> EfiLoadOption {
    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let fp = append_file_path_node_bytes(&hd, path).unwrap();
    EfiLoadOption::new_active(desc, fp, Vec::new())
}

fn setup_steam_deck_platform() -> SharedLogPlatform {
    let p = SharedLogPlatform::default();
    p.firmware.set_secure_boot(0);
    p.probe.candidates.lock().unwrap().push(valid_esp());
    p.probe.efi_sources.lock().unwrap().insert(
        "/tmp/deckboot.efi".to_string(),
        minimal_valid_uefi_pe(b"v1"),
    );
    p.firmware.set_boot_entry(
        0x0001,
        &os_load_option("SteamOS", "\\EFI\\steamos\\steamcl.efi"),
    );
    p.firmware.set_boot_entry(
        0x0000,
        &os_load_option(
            "Windows Boot Manager",
            "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
        ),
    );
    p.firmware.set_boot_entry(
        0x2001,
        &EfiLoadOption::new_active("EFI USB Device", vec![0x7F, 0xFF, 0x04, 0x00], vec![]),
    );
    p.firmware.set_boot_entry(
        0x2002,
        &EfiLoadOption::new_active("EFI DVD/CDROM", vec![0x7F, 0xFF, 0x04, 0x00], vec![]),
    );
    p.firmware.set_boot_order(&[0x0001, 0x0000, 0x2001, 0x2002]);
    p.esp.native.lock().unwrap().insert(
        "efi/steamos/steamcl.efi".into(),
        minimal_valid_uefi_pe(b"native"),
    );
    p
}

#[test]
fn install_blocks_immediately_when_secure_boot_enabled_and_writes_nothing() {
    let p = setup_steam_deck_platform();
    p.firmware.set_secure_boot(1);
    let core = HelperCore::new(p);

    let err = core
        .install(InstallRequest {
            efi_source_path: "/tmp/deckboot.efi".to_string(),
            enable_boot_guard: true,
            initial_config_toml: None,
        })
        .unwrap_err();

    assert!(matches!(err, HelperError::SecureBootEnabled { .. }));
    assert!(core.platform().esp.ops.lock().unwrap().is_empty());
    assert!(core.platform().firmware.ops.lock().unwrap().is_empty());
    assert!(core.platform().service.ops.lock().unwrap().is_empty());
}

#[test]
fn install_blocks_when_only_ab_slot_efi_present_and_writes_nothing() {
    let p = setup_steam_deck_platform();
    {
        let mut cands = p.probe.candidates.lock().unwrap();
        cands.clear();
        cands.push(HostEspCandidate {
            mount_path: "/efi".to_string(),
            part_label: Some("efi-A".to_string()),
            device_path: Some("/dev/nvme0n1p2".to_string()),
            ..valid_esp()
        });
        cands.push(HostEspCandidate {
            mount_path: "/boot/efi".to_string(),
            part_label: Some("efi-B".to_string()),
            device_path: Some("/dev/nvme0n1p3".to_string()),
            ..valid_esp()
        });
    }
    let core = HelperCore::new(p);

    let err = core
        .install(InstallRequest {
            efi_source_path: "/tmp/deckboot.efi".to_string(),
            enable_boot_guard: true,
            initial_config_toml: None,
        })
        .unwrap_err();

    assert!(matches!(err, HelperError::HostEspInvalid { .. }));
    assert!(core.platform().esp.ops.lock().unwrap().is_empty());
    assert!(core.platform().firmware.ops.lock().unwrap().is_empty());
    assert!(core.platform().service.ops.lock().unwrap().is_empty());
}

#[test]
fn install_rejects_non_pe32_plus_efi_image_and_writes_nothing() {
    let p = setup_steam_deck_platform();
    p.probe.efi_sources.lock().unwrap().insert(
        "/tmp/not-efi.bin".to_string(),
        b"#!/bin/sh\necho nope\n".to_vec(),
    );
    let core = HelperCore::new(p);

    let err = core
        .install(InstallRequest {
            efi_source_path: "/tmp/not-efi.bin".to_string(),
            enable_boot_guard: false,
            initial_config_toml: None,
        })
        .unwrap_err();

    assert!(matches!(err, HelperError::InvalidEfiImage { .. }));
    assert!(core.platform().esp.ops.lock().unwrap().is_empty());
    assert!(core.platform().firmware.ops.lock().unwrap().is_empty());
}

#[test]
fn install_writes_only_deckboot_efi_creates_nvram_entry_prepends_boot_order_and_preserves_native_and_insyde()
 {
    let p = setup_steam_deck_platform();
    let efi_bytes = minimal_valid_uefi_pe(b"deckboot-v1");
    let expected_hash = sha256_hex(&efi_bytes);
    p.probe
        .efi_sources
        .lock()
        .unwrap()
        .insert("/tmp/deckboot.efi".to_string(), efi_bytes);

    let core = HelperCore::new(p);
    let report = core
        .install(InstallRequest {
            efi_source_path: "/tmp/deckboot.efi".to_string(),
            enable_boot_guard: true,
            initial_config_toml: Some("schema_version = 1\ntimeout_secs = 5\n".to_string()),
        })
        .unwrap();

    assert_eq!(report.host_esp_path, "/esp");
    assert_eq!(report.installed_efi_path, "/esp/EFI/deckboot/deckboot.efi");
    assert_eq!(report.efi_sha256, expected_hash);
    assert!(report.boot_guard_enabled);

    // Slot 0x0000 and 0x0001 are occupied, so DeckBoot picks 0x0002 (never Insyde 0x2000..0x2FFF)
    assert_eq!(report.deckboot_boot_num, 0x0002);
    assert_eq!(
        report.boot_order,
        vec![0x0002, 0x0001, 0x0000, 0x2001, 0x2002]
    );
    assert_eq!(
        core.platform().firmware.get_boot_order(),
        vec![0x0002, 0x0001, 0x0000, 0x2001, 0x2002]
    );

    // Decode created Boot0002 entry and verify exact UEFI DevicePath + label
    let rec = core
        .platform()
        .firmware
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0002")
        .unwrap()
        .expect("Boot0002 written");
    assert_eq!(rec.attributes, EFI_VARIABLE_NV_BS_RT);
    let opt = EfiLoadOption::decode(&rec.data).unwrap();
    assert_eq!(opt.description, "DeckBoot");
    let (_, path) = extract_load_option_gpt_uuid_and_path(&opt.file_path_list);
    assert_eq!(path.as_deref(), Some(DECKBOOT_EFI_UEFI_PATH));

    // Only deckboot.efi and deckboot.toml were written inside EFI/deckboot
    let esp_keys: Vec<String> = core
        .platform()
        .esp
        .files
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        esp_keys,
        vec![
            DECKBOOT_EFI_FILENAME.to_string(),
            DECKBOOT_CONFIG_FILENAME.to_string()
        ]
    );

    // Re-installing reuses slot 0x0002 without duplicating BootOrder
    let report2 = core
        .install(InstallRequest {
            efi_source_path: "/tmp/deckboot.efi".to_string(),
            enable_boot_guard: false,
            initial_config_toml: None,
        })
        .unwrap();
    assert_eq!(report2.deckboot_boot_num, 0x0002);
    assert_eq!(
        report2.boot_order,
        vec![0x0002, 0x0001, 0x0000, 0x2001, 0x2002]
    );
}

#[test]
fn write_config_validates_toml_enforces_size_limit_and_writes_only_deckboot_toml() {
    let p = setup_steam_deck_platform();
    let core = HelperCore::new(p);

    // Invalid TOML is rejected before touching ESP
    let err = core.write_config("not = [valid toml").unwrap_err();
    assert!(matches!(err, HelperError::InvalidConfig { .. }));
    assert!(core.platform().esp.ops.lock().unwrap().is_empty());

    // Oversized config is rejected
    let huge = "a = 1\n".repeat((MAX_CONFIG_BYTES / 6) + 10);
    let err = core.write_config(&huge).unwrap_err();
    assert!(matches!(err, HelperError::InvalidConfig { .. }));

    // Valid TOML succeeds and computes exact SHA-256
    let valid_toml = "schema_version = 1\ndefault_target = \"steamos\"\ntimeout_secs = 3\n";
    let report = core.write_config(valid_toml).unwrap();
    assert_eq!(report.config_path, "/esp/EFI/deckboot/deckboot.toml");
    assert_eq!(report.bytes_written, valid_toml.len() as u64);
    assert_eq!(report.sha256, sha256_hex(valid_toml.as_bytes()));
}

#[test]
fn set_boot_guard_toggles_service_without_modifying_boot_order_or_native_entries() {
    let p = setup_steam_deck_platform();
    let core = HelperCore::new(p);

    let r1 = core.set_boot_guard(true).unwrap();
    assert!(r1.enabled);
    let r2 = core.set_boot_guard(false).unwrap();
    assert!(!r2.enabled);

    // Zero NVRAM mutations!
    assert!(core.platform().firmware.ops.lock().unwrap().is_empty());
    assert_eq!(
        core.platform().firmware.get_boot_order(),
        vec![0x0001, 0x0000, 0x2001, 0x2002]
    );
}

#[test]
fn uninstall_refuses_when_no_valid_native_os_boot_entry_exists() {
    let p = SharedLogPlatform::default();
    p.firmware.set_secure_boot(0);
    p.probe.candidates.lock().unwrap().push(valid_esp());
    // ONLY DeckBoot + Insyde generic USB entry — NO valid native OS entry!
    p.firmware
        .set_boot_entry(0x0002, &os_load_option("DeckBoot", DECKBOOT_EFI_UEFI_PATH));
    p.firmware.set_boot_entry(
        0x2001,
        &EfiLoadOption::new_active("EFI USB Device", vec![0x7F, 0xFF, 0x04, 0x00], vec![]),
    );
    p.firmware.set_boot_order(&[0x0002, 0x2001]);
    p.esp.files.lock().unwrap().insert(
        DECKBOOT_EFI_FILENAME.to_string(),
        minimal_valid_uefi_pe(b"x"),
    );

    let core = HelperCore::new(p);
    let err = core
        .uninstall(UninstallRequest {
            keep_snapshots: false,
        })
        .unwrap_err();

    assert!(matches!(err, HelperError::NoNativeBootEntry { .. }));
    // Nothing was mutated or deleted!
    assert!(core.platform().firmware.ops.lock().unwrap().is_empty());
    assert!(core.platform().esp.ops.lock().unwrap().is_empty());
    assert!(core.platform().service.ops.lock().unwrap().is_empty());
    assert!(
        core.platform()
            .esp
            .files
            .lock()
            .unwrap()
            .contains_key(DECKBOOT_EFI_FILENAME)
    );
}

#[test]
fn uninstall_restores_native_boot_order_before_deleting_deckboot_and_aborts_if_boot_order_write_fails()
 {
    let p = setup_steam_deck_platform();
    let core = HelperCore::new(p);

    // First install DeckBoot + plant a stale ephemeral slot Boot0080
    let installed = core
        .install(InstallRequest {
            efi_source_path: "/tmp/deckboot.efi".to_string(),
            enable_boot_guard: true,
            initial_config_toml: None,
        })
        .unwrap();
    assert_eq!(installed.deckboot_boot_num, 0x0002);

    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let eph_fp = append_file_path_node_bytes(&hd, "\\EFI\\BOOT\\BOOTX64.EFI").unwrap();
    core.platform()
        .firmware
        .set_boot_entry(0x0080, &EfiLoadOption::new_ephemeral(eph_fp));

    // Clear logs and inject BootOrder write failure: uninstall MUST abort before deleting anything!
    core.platform().firmware.ops.lock().unwrap().clear();
    core.platform().esp.ops.lock().unwrap().clear();
    core.platform().service.ops.lock().unwrap().clear();
    *core
        .platform()
        .firmware
        .fail_boot_order_write
        .lock()
        .unwrap() = true;

    let err = core
        .uninstall(UninstallRequest {
            keep_snapshots: true,
        })
        .unwrap_err();
    assert!(matches!(err, HelperError::FirmwareIo { .. }));
    assert_eq!(
        core.platform().firmware.ops.lock().unwrap().as_slice(),
        &["fw:write:BootOrder:FAIL"]
    );
    assert!(core.platform().esp.ops.lock().unwrap().is_empty());
    assert!(core.platform().service.ops.lock().unwrap().is_empty());
    assert!(
        core.platform()
            .firmware
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0002")
            .unwrap()
            .is_some(),
        "Boot0002 must NOT be deleted when BootOrder restore fails"
    );

    // Now allow BootOrder write and verify strict restore-first order + keep_snapshots = true
    *core
        .platform()
        .firmware
        .fail_boot_order_write
        .lock()
        .unwrap() = false;
    core.platform().firmware.ops.lock().unwrap().clear();

    let report = core
        .uninstall(UninstallRequest {
            keep_snapshots: true,
        })
        .unwrap();

    assert_eq!(
        report.restored_boot_order,
        vec![0x0001, 0x0000, 0x2001, 0x2002]
    );
    assert_eq!(report.removed_deckboot_boot_num, Some(0x0002));
    assert_eq!(report.removed_ephemeral_boot_num, Some(0x0080));
    assert!(report.removed_esp_dir);
    assert!(report.snapshots_preserved);
    assert!(!report.removed_helper_dir);

    // Verify exact NVRAM ordering: BootOrder write MUST precede Boot0002 / Boot0080 deletes!
    let fw_ops = core.platform().firmware.ops.lock().unwrap().clone();
    assert_eq!(fw_ops[0], "fw:write:BootOrder");
    assert!(fw_ops[1..].contains(&"fw:delete:Boot0002".to_string()));
    assert!(fw_ops[1..].contains(&"fw:delete:Boot0080".to_string()));

    // Verify Boot0002 & Boot0080 are gone while native SteamOS & Windows remain intact
    assert!(
        core.platform()
            .firmware
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0002")
            .unwrap()
            .is_none()
    );
    assert!(
        core.platform()
            .firmware
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
            .unwrap()
            .is_some()
    );
    assert!(
        core.platform()
            .firmware
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0000")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        *core.platform().service.last_keep_snapshots.lock().unwrap(),
        Some(true)
    );
}

#[test]
fn rejects_efi_images_without_a_backed_executable_entry() {
    let good = minimal_valid_uefi_pe(b"deckboot");
    for (offset, len) in [(0x86, 2), (0x98 + 16, 4), (0x108 + 36, 4)] {
        let mut img = good.clone();
        img[offset..offset + len].fill(0);
        assert!(
            deckboot_helper::validate_uefi_pe32_plus(&img).is_err(),
            "offset {offset}"
        );
    }
    assert!(deckboot_helper::validate_uefi_pe32_plus(&good[..good.len() - 1]).is_err());
    deckboot_helper::validate_uefi_pe32_plus(&good).unwrap();
}

#[test]
fn install_skips_persistent_references_and_filters_ephemeral_entries() {
    let p = setup_steam_deck_platform();
    p.firmware
        .set_boot_entry(0x80, &EfiLoadOption::new_ephemeral(vec![0x7F, 0xFF, 4, 0]));
    p.firmware.set_boot_order(&[1, 0, 2, 0x80]);
    p.firmware.set(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        3u16.to_le_bytes().to_vec(),
    );
    let report = HelperCore::new(p)
        .install(InstallRequest {
            efi_source_path: "/tmp/deckboot.efi".into(),
            enable_boot_guard: true,
            initial_config_toml: None,
        })
        .unwrap();
    assert_eq!(report.deckboot_boot_num, 4);
    assert_eq!(report.boot_order, vec![4, 1, 0, 2]);
}

#[test]
fn uninstall_requires_verified_host_native_loader_and_readback_before_deleting() {
    for fault in [
        "missing",
        "truncated",
        "other-gpt",
        "other-number",
        "tool",
        "inactive",
        "ambiguous",
        "readback",
    ] {
        let mut p = setup_steam_deck_platform();
        let mut option = os_load_option("SteamOS", r"\EFI\steamos\steamcl.efi");
        match fault {
            "missing" => p.esp.native.lock().unwrap().clear(),
            "truncated" => p
                .esp
                .native
                .lock()
                .unwrap()
                .values_mut()
                .next()
                .unwrap()
                .truncate(200),
            "other-gpt" => option.file_path_list[24] ^= 1,
            "other-number" => option.file_path_list[4] ^= 1,
            "tool" => {
                option = os_load_option("SteamOS", r"\EFI\tools\shellx64.efi");
                p.esp.native.lock().unwrap().insert(
                    "efi/tools/shellx64.efi".into(),
                    minimal_valid_uefi_pe(b"tool"),
                );
            }
            "inactive" => option.attributes = 0,
            "ambiguous" => p.probe.candidates.lock().unwrap().push(valid_esp()),
            "readback" => p.firmware.ignore_boot_order_write = true,
            _ => unreachable!(),
        }
        p.firmware.set_boot_entry(1, &option);
        p.firmware
            .set_boot_entry(2, &os_load_option("DeckBoot", DECKBOOT_EFI_UEFI_PATH));
        p.firmware.set_boot_order(&[2, 1]);
        let core = HelperCore::new(p);
        let err = core.uninstall(UninstallRequest {
            keep_snapshots: false,
        });
        assert!(err.is_err(), "accepted {fault}");
        let p = core.platform();
        assert!(p.esp.ops.lock().unwrap().is_empty());
        assert!(p.service.ops.lock().unwrap().is_empty());
        assert!(
            p.firmware
                .ops
                .lock()
                .unwrap()
                .iter()
                .all(|op| fault == "readback" && op == "fw:write:BootOrder")
        );
    }
}
