use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EFI_VARIABLE_VOLATILE_BS_RT,
    EfiLoadOption, append_file_path_node_bytes, decode_boot_next, decode_boot_order,
    encode_boot_next, encode_boot_order, format_boot_var_name, parse_boot_var_name,
};
use boot_config::handoff::{
    BootHandoffPayload, HandoffSource, UAPI_LOADER_VENDOR_GUID_STR, UAPI_VAR_LOADER_INFO,
    build_handoff_variables,
};
use boot_config::state::{BootLoopState, BootLoopStateStatus, STATE_BIN_SIZE};
use deckboot_helper::{
    AuditOutcome, BootGuardAction, BootGuardReport, DECKBOOT_CONFIG_FILENAME,
    DECKBOOT_EFI_FILENAME, DECKBOOT_EFI_UEFI_PATH, DECKBOOT_STATE_FILENAME, DeployedServiceInfo,
    DiagnosticCode, DiagnosticRisk, EfiVarRecord, EspBackend, FirmwareBackend, FsEspBackend,
    GPT_ESP_TYPE_GUID, HelperCore, HelperError, HelperPlatform, HostEspCandidate, HostProbe,
    InstallRequest, MIN_ESP_FREE_BYTES, RemovedServiceInfo, SecureBootState, ServiceBackend,
    build_gpt_hd_device_path, sha256_hex,
};
use tempfile::TempDir;

const HOST_ESP_UUID: &str = "e612f95e-1111-4222-8333-444455556666";

fn minimal_valid_uefi_pe(tag: &[u8]) -> Vec<u8> {
    let pe_offset: usize = 0x80;
    let opt_hdr_offset = pe_offset + 24;
    let total_len = (0x200 + tag.len()).max(1024);
    let mut buf = vec![0u8; total_len];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
    buf[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
    buf[pe_offset + 4..pe_offset + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[pe_offset + 20..pe_offset + 22].copy_from_slice(&0x0070u16.to_le_bytes());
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
    buf[0x200..0x200 + tag.len()].copy_from_slice(tag);
    buf
}

fn load_option_for(label: &str, part_uuid: &str, uefi_path: &str) -> EfiLoadOption {
    let hd = build_gpt_hd_device_path(1, 2048, 524_288, part_uuid).unwrap();
    let fp = append_file_path_node_bytes(&hd, uefi_path).unwrap();
    EfiLoadOption::new_active(label, fp, Vec::new())
}

#[derive(Default)]
struct TestFirmware {
    vars: Mutex<BTreeMap<(String, String), EfiVarRecord>>,
    fail_next_order_write: std::sync::atomic::AtomicBool,
    omitted_slot: Mutex<Option<u16>>,
}

impl TestFirmware {
    fn set(&self, guid: &str, name: &str, attributes: u32, data: Vec<u8>) {
        self.vars.lock().unwrap().insert(
            (guid.to_ascii_lowercase(), name.to_string()),
            EfiVarRecord { attributes, data },
        );
    }

    fn set_secure_boot(&self, val: u8) {
        self.set(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "SecureBoot",
            EFI_VARIABLE_VOLATILE_BS_RT,
            vec![val],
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

impl FirmwareBackend for TestFirmware {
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
        if name == "BootOrder"
            && self
                .fail_next_order_write
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(HelperError::FirmwareIo {
                detail: "injected BootOrder write failure".into(),
            });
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
                && Some(num) != *self.omitted_slot.lock().unwrap()
            {
                out.push(num);
            }
        }
        out.sort_unstable();
        Ok(out)
    }
}

#[derive(Default)]
struct TestEsp {
    /// Map of `(mount_path, lowercase_rel_path)` -> bytes.
    files: Mutex<BTreeMap<(String, String), Vec<u8>>>,
    fail_next_write_for: Mutex<Option<String>>,
    fail_after_replace: Mutex<Option<String>>,
    unreadable_slot: std::sync::atomic::AtomicBool,
    interrupt_before_config: std::sync::atomic::AtomicBool,
}

impl TestEsp {
    fn put_file(&self, mount_path: &str, rel_path: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(
            (mount_path.to_string(), rel_path.to_ascii_lowercase()),
            bytes,
        );
    }
}

impl EspBackend for TestEsp {
    fn read_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        let key = (
            esp.mount_path.clone(),
            format!("efi/deckboot/{rel_name}").to_ascii_lowercase(),
        );
        Ok(self.files.lock().unwrap().get(&key).cloned())
    }

    fn atomic_write_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
        data: &[u8],
        expected_sha256: &str,
    ) -> Result<String, HelperError> {
        if rel_name == DECKBOOT_CONFIG_FILENAME
            && self
                .interrupt_before_config
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            panic!("simulated power loss between atomic renames");
        }
        if self
            .fail_next_write_for
            .lock()
            .unwrap()
            .take_if(|n| n == rel_name)
            .is_some()
        {
            return Err(HelperError::StorageIo {
                detail: format!("injected atomic write failure for {rel_name}"),
            });
        }
        let actual = sha256_hex(data);
        if actual != expected_sha256 {
            return Err(HelperError::IntegrityMismatch {
                detail: format!("expected {expected_sha256}, got {actual}"),
            });
        }
        let key = (
            esp.mount_path.clone(),
            format!("efi/deckboot/{rel_name}").to_ascii_lowercase(),
        );
        self.files.lock().unwrap().insert(key, data.to_vec());
        if self
            .fail_after_replace
            .lock()
            .unwrap()
            .take_if(|name| name == rel_name)
            .is_some()
        {
            return Err(HelperError::StorageIo {
                detail: "directory sync after rename failed".into(),
            });
        }
        Ok(format!(
            "{}/EFI/deckboot/{rel_name}",
            esp.mount_path.trim_end_matches('/')
        ))
    }

    fn remove_deckboot_file(&self, esp: &HostEspCandidate, name: &str) -> Result<(), HelperError> {
        self.files
            .lock()
            .unwrap()
            .remove(&(esp.mount_path.clone(), format!("efi/deckboot/{name}")));
        Ok(())
    }

    fn remove_deckboot_dir(&self, esp: &HostEspCandidate) -> Result<bool, HelperError> {
        let mut files = self.files.lock().unwrap();
        let before = files.len();
        files.retain(|(m, p), _| !(m == &esp.mount_path && p.starts_with("efi/deckboot/")));
        Ok(files.len() != before)
    }

    fn file_exists_on_esp(
        &self,
        esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<bool, HelperError> {
        if esp.mount_path == "/efi"
            && self
                .unreadable_slot
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(HelperError::StorageIo {
                detail: "slot read error".into(),
            });
        }
        let key = (esp.mount_path.clone(), rel_path.to_ascii_lowercase());
        Ok(self.files.lock().unwrap().contains_key(&key))
    }

    fn read_esp_file_readonly(
        &self,
        esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        let key = (esp.mount_path.clone(), rel_path.to_ascii_lowercase());
        Ok(self.files.lock().unwrap().get(&key).cloned())
    }
}

struct TestService {
    fail_after_disabling_guard: std::sync::atomic::AtomicBool,
    guard_enabled: Mutex<bool>,
    state_dir: PathBuf,
    snapshots_dir: PathBuf,
}

impl TestService {
    fn new(root: &Path) -> Self {
        let state_dir = root.join("state");
        let snapshots_dir = root.join("snapshots");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&snapshots_dir).unwrap();
        Self {
            guard_enabled: Mutex::new(true),
            fail_after_disabling_guard: Default::default(),
            state_dir,
            snapshots_dir,
        }
    }
}

impl ServiceBackend for TestService {
    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError> {
        *self.guard_enabled.lock().unwrap() = enable_boot_guard;
        Ok(DeployedServiceInfo {
            helper_dir: self.state_dir.parent().unwrap().display().to_string(),
            units: vec!["deckboot-guard.service".to_string()],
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
        if self
            .fail_after_disabling_guard
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            *self.guard_enabled.lock().unwrap() = false;
            return Err(HelperError::ServiceIo {
                detail: "socket disable failed".into(),
            });
        }
        Ok(RemovedServiceInfo {
            cleanup_pending_reboot: false,
            removed_units: vec!["deckboot-guard.service".to_string()],
            removed_helper_dir: !keep_snapshots,
            snapshots_preserved: keep_snapshots,
        })
    }

    fn state_dir(&self) -> Option<PathBuf> {
        Some(self.state_dir.clone())
    }

    fn snapshots_dir(&self) -> Option<PathBuf> {
        Some(self.snapshots_dir.clone())
    }
}

#[derive(Default)]
struct TestProbe {
    candidates: Mutex<Vec<HostEspCandidate>>,
    source_efis: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl HostProbe for TestProbe {
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError> {
        Ok(self.candidates.lock().unwrap().clone())
    }

    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError> {
        self.source_efis
            .lock()
            .unwrap()
            .get(source_path)
            .cloned()
            .ok_or_else(|| HelperError::InvalidEfiImage {
                detail: format!("source efi not found: {source_path}"),
            })
    }
}

struct TestPlatform {
    firmware: TestFirmware,
    esp: TestEsp,
    service: TestService,
    probe: TestProbe,
}

impl TestPlatform {
    fn new(root: &Path) -> Self {
        Self {
            firmware: TestFirmware::default(),
            esp: TestEsp::default(),
            service: TestService::new(root),
            probe: TestProbe::default(),
        }
    }
}

impl HelperPlatform for TestPlatform {
    const GUARD_LOADER_PATH: Option<&'static str> = Some(deckboot_helper::STEAMOS_LOADER_UEFI_PATH);
    type Firmware = TestFirmware;
    type Esp = TestEsp;
    type Service = TestService;
    type Probe = TestProbe;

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
        part_uuid: Some(HOST_ESP_UUID.to_string()),
        partition_number: 1,
        partition_start_lba: 2048,
        partition_size_lba: 524_288,
        free_bytes: 128 * 1024 * 1024,
        total_bytes: 256 * 1024 * 1024,
        writable: true,
    }
}

#[test]
fn audit_log_records_install_write_config_and_survives_torn_trailing_line() {
    let tmp = TempDir::new().unwrap();
    let platform = TestPlatform::new(tmp.path());
    platform.firmware.set_secure_boot(0);
    platform
        .probe
        .candidates
        .lock()
        .unwrap()
        .push(valid_host_esp());
    platform.firmware.set_boot_entry(
        0x0001,
        &load_option_for("SteamOS", HOST_ESP_UUID, "\\EFI\\steamos\\steamcl.efi"),
    );
    platform.firmware.set_boot_order(&[0x0001]);
    platform.esp.put_file(
        "/esp",
        "EFI/steamos/steamcl.efi",
        minimal_valid_uefi_pe(b"STEAMCL"),
    );
    let efi_bytes = minimal_valid_uefi_pe(b"DECKBOOT_V1");
    platform
        .probe
        .source_efis
        .lock()
        .unwrap()
        .insert("/tmp/deckboot.efi".to_string(), efi_bytes);

    let core = HelperCore::new(platform);
    core.install(InstallRequest {
        efi_source_path: "/tmp/deckboot.efi".to_string(),
        enable_boot_guard: true,
        initial_config_toml: None,
    })
    .unwrap();
    core.write_config("schema_version = 1\ntimeout_secs = 5\n")
        .unwrap();

    // Simulate power loss leaving a truncated/corrupt partial JSON line at the end of audit.jsonl
    let audit_path = tmp.path().join("state/audit.jsonl");
    assert!(
        audit_path.is_file(),
        "audit.jsonl must be created in state_dir"
    );
    let mut raw = fs::read_to_string(&audit_path).unwrap();
    raw.push_str("{\"timestamp\":\"2026-01-01T00:00:00Z\",\"action\":\"trunca");
    fs::write(&audit_path, raw).unwrap();

    // Subsequent write must cleanly recover and append a new valid record without losing prior records
    core.set_boot_guard(false).unwrap();

    let log = core.read_audit_log(None).unwrap();
    // The six operation boundaries are retained. Each write now also has a
    // durable intent and an observed result (install 6, config 1, toggle 2).
    assert_eq!(log.records.len(), 6 + 2 * (6 + 1 + 2));
    assert_eq!(
        log.records
            .iter()
            .filter(|r| r.outcome != AuditOutcome::Started || r.details == "operation started")
            .count(),
        6
    );
    assert_eq!(
        log.records
            .iter()
            .filter(|r| r.details.starts_with("pending:"))
            .count(),
        9
    );
    assert_eq!(
        log.records
            .iter()
            .filter(|r| r.details == "step recorded" && !r.changes.is_empty())
            .count(),
        9
    );
    let last_three = log.records[log.records.len() - 3..].to_vec();
    assert_eq!(log.records[0].outcome, AuditOutcome::Started);
    let mut log = log;
    log.records
        .retain(|record| record.outcome != AuditOutcome::Started);
    assert_eq!(log.records[0].action, "install");
    assert_eq!(log.records[0].outcome, AuditOutcome::Success);
    assert!(!log.records[0].timestamp.is_empty());
    assert!(!log.records[0].changes.is_empty());

    assert_eq!(log.records[1].action, "write_config");
    assert_eq!(log.records[1].outcome, AuditOutcome::Success);

    assert_eq!(log.records[2].action, "set_boot_guard");
    assert_eq!(log.records[2].outcome, AuditOutcome::Success);

    // Limit returns the most recent N records in chronological order
    let limited = core.read_audit_log(Some(3)).unwrap();
    assert_eq!(limited.records.len(), 3);
    assert_eq!(limited.records, last_three);
    let crossing = core.read_audit_log(Some(7)).unwrap();
    assert_eq!(crossing.records[0].action, "write_config");
    assert_eq!(limited.records[2].action, "set_boot_guard");
}

fn setup_healthy_installed_platform(root: &Path) -> (HelperCore<TestPlatform>, Vec<u8>) {
    let platform = TestPlatform::new(root);
    platform.firmware.set_secure_boot(0);
    platform
        .probe
        .candidates
        .lock()
        .unwrap()
        .push(valid_host_esp());
    platform.firmware.set_boot_entry(
        0x0001,
        &load_option_for("SteamOS", HOST_ESP_UUID, "\\EFI\\steamos\\steamcl.efi"),
    );
    platform.firmware.set_boot_order(&[0x0001]);
    platform.esp.put_file(
        "/esp",
        "EFI/steamos/steamcl.efi",
        minimal_valid_uefi_pe(b"STEAMCL_REAL"),
    );
    let efi_bytes = minimal_valid_uefi_pe(b"DECKBOOT_GOOD_V1");
    platform
        .probe
        .source_efis
        .lock()
        .unwrap()
        .insert("/tmp/deckboot.efi".to_string(), efi_bytes.clone());

    let core = HelperCore::new(platform);
    core.install(InstallRequest {
        efi_source_path: "/tmp/deckboot.efi".to_string(),
        enable_boot_guard: true,
        initial_config_toml: Some("schema_version = 1\ntimeout_secs = 5\n".to_string()),
    })
    .unwrap();
    (core, efi_bytes)
}

#[test]
fn diagnostics_reads_volatile_handoff_for_deckboot_and_non_deckboot_sessions() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());

    // 1. Non-DeckBoot session (no volatile handoff variables)
    let report_plain = core.run_diagnostics().unwrap();
    assert!(
        report_plain.healthy,
        "findings: {:?}",
        report_plain.findings
    );
    assert!(report_plain.findings.is_empty());
    assert!(!report_plain.handoff.booted_via_deckboot);
    assert_eq!(report_plain.handoff.source, None);
    assert_eq!(report_plain.handoff.deckboot_version, None);

    // 2. DeckBoot-booted session where SteamOS GRUB subsequently overwrote UAPI LoaderInfo
    let handoff = BootHandoffPayload {
        version: "0.2.0".to_string(),
        source: HandoffSource::Chainload,
        loader_device_part_uuid: Some(HOST_ESP_UUID.to_string()),
        target_id: "steamos:nvme0n1p1".to_string(),
        target_part_uuid: Some(HOST_ESP_UUID.to_string()),
        time_init_usec: 95_000,
        time_exec_usec: 310_000,
        loader_features: 0,
    };
    for var in build_handoff_variables(&handoff) {
        core.platform()
            .firmware()
            .set(var.vendor.guid_str(), var.name, var.attributes, var.data);
    }
    // Simulate SteamOS GRUB overwriting UAPI LoaderInfo (ADR-0005)
    core.platform().firmware().set(
        UAPI_LOADER_VENDOR_GUID_STR,
        UAPI_VAR_LOADER_INFO,
        EFI_VARIABLE_VOLATILE_BS_RT,
        boot_config::boot_option::encode_utf16le_nul("GRUB 2.14"),
    );

    let report_deckboot = core.run_diagnostics().unwrap();
    assert!(report_deckboot.healthy);
    assert!(report_deckboot.handoff.booted_via_deckboot);
    assert_eq!(
        report_deckboot.handoff.deckboot_version.as_deref(),
        Some("0.2.0")
    );
    assert_eq!(report_deckboot.handoff.source.as_deref(), Some("chainload"));
    assert_eq!(
        report_deckboot.handoff.target_id.as_deref(),
        Some("steamos:nvme0n1p1")
    );
    assert_eq!(report_deckboot.handoff.time_init_usec, Some(95_000));
    assert_eq!(report_deckboot.handoff.time_exec_usec, Some(310_000));
    assert_eq!(
        report_deckboot.handoff.uapi_loader_info.as_deref(),
        Some("GRUB 2.14")
    );
}

#[test]
fn diagnostics_classifies_all_three_low_risk_auto_healable_findings() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();

    // 1. Hijack BootOrder (Windows 0x0003 & SteamOS 0x0001 pushed ahead of DeckBoot)
    core.platform().firmware().set_boot_entry(
        0x0003,
        &load_option_for(
            "Windows Boot Manager",
            HOST_ESP_UUID,
            "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
        ),
    );
    core.platform()
        .firmware()
        .set_boot_order(&[0x0003, 0x0001, deckboot_num]);

    // 2. Plant leftover Ephemeral Boot Slot + stale BootNext pointing to it
    let hd = build_gpt_hd_device_path(1, 2048, 524_288, HOST_ESP_UUID).unwrap();
    let eph_fp = append_file_path_node_bytes(&hd, "\\EFI\\BOOT\\BOOTX64.EFI").unwrap();
    core.platform()
        .firmware()
        .set_boot_entry(0x0080, &EfiLoadOption::new_ephemeral(eph_fp));
    core.platform().firmware().set(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_next(0x0080).to_vec(),
    );

    let report = core.run_diagnostics().unwrap();
    assert!(!report.healthy);
    assert_eq!(report.ephemeral_boot_nums, vec![0x0080]);
    assert_eq!(report.boot_next, Some(0x0080));

    let hijacked = report
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::BootOrderHijacked)
        .expect("BootOrderHijacked expected");
    assert_eq!(hijacked.risk, DiagnosticRisk::AutoHealable);

    let stale_eph = report
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::StaleEphemeralBootSlot)
        .expect("StaleEphemeralBootSlot expected");
    assert_eq!(stale_eph.risk, DiagnosticRisk::AutoHealable);

    // 3. Delete DeckBoot NVRAM entry while deckboot.efi remains intact on Host ESP
    core.platform()
        .firmware()
        .delete_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &format_boot_var_name(deckboot_num),
        )
        .unwrap();
    core.platform().firmware().set_boot_order(&[0x0003, 0x0001]);

    let report_missing = core.run_diagnostics().unwrap();
    let missing_entry = report_missing
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::DeckBootEntryMissing)
        .expect("DeckBootEntryMissing expected");
    assert_eq!(missing_entry.risk, DiagnosticRisk::AutoHealable);
    assert!(
        report_missing
            .findings
            .iter()
            .all(|f| f.code != DiagnosticCode::BootOrderHijacked),
        "BootOrderHijacked should not duplicate DeckBootEntryMissing"
    );
}

#[test]
fn diagnostics_classifies_all_five_high_risk_confirmation_required_findings() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());

    // 1. Remove SteamOS NVRAM entry while \EFI\steamos\steamcl.efi stays intact
    core.platform()
        .firmware()
        .delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(0x0001))
        .unwrap();
    // 2. Corrupt deckboot.efi on Host ESP (fails PE32+ validation)
    core.platform().esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.efi",
        b"CORRUPTED_BIN".to_vec(),
    );
    // 3. Enable Secure Boot
    core.platform().firmware().set_secure_boot(1);
    // 4. Shrink Host ESP free space below MIN_ESP_FREE_BYTES
    {
        let mut cands = core.platform().probe().candidates.lock().unwrap();
        cands[0].free_bytes = MIN_ESP_FREE_BYTES - 1;
        // 5. Add misinstalled DeckBoot inside /efi (A/B Slot EFI efi-A)
        cands.push(HostEspCandidate {
            mount_path: "/efi".to_string(),
            device_path: Some("/dev/nvme0n1p2".to_string()),
            part_label: Some("efi-A".to_string()),
            part_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
            part_uuid: Some("aaaaaaaa-1111-4222-8333-444455556666".to_string()),
            partition_number: 2,
            partition_start_lba: 526_336,
            partition_size_lba: 131_072,
            free_bytes: 32 * 1024 * 1024,
            total_bytes: 64 * 1024 * 1024,
            writable: true,
        });
    }
    core.platform().esp().put_file(
        "/efi",
        "EFI/deckboot/deckboot.efi",
        minimal_valid_uefi_pe(b"MISINSTALLED"),
    );

    let report = core.run_diagnostics().unwrap();
    assert!(!report.healthy);
    assert_eq!(report.secure_boot_state, SecureBootState::Enabled);
    assert!(!report.deckboot_efi_valid);
    assert!(report.steamos_loader_intact);

    for expected_code in [
        DiagnosticCode::SteamosEntryMissing,
        DiagnosticCode::DeckBootEfiMissingOrCorrupt,
        DiagnosticCode::SecureBootEnabled,
        DiagnosticCode::EspLowSpace,
        DiagnosticCode::MisinstalledOnAbSlotEfi,
    ] {
        let f = report
            .findings
            .iter()
            .find(|item| item.code == expected_code)
            .unwrap_or_else(|| {
                panic!(
                    "missing high-risk finding {expected_code:?}: {:?}",
                    report.findings
                )
            });
        assert_eq!(
            f.risk,
            DiagnosticRisk::RequiresConfirmation,
            "{expected_code:?} must be RequiresConfirmation"
        );
    }

    let steamos_finding = report
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::SteamosEntryMissing)
        .unwrap();
    assert!(
        steamos_finding.repair_available,
        "SteamOS one-click repair must be available when steamcl.efi is valid PE32+"
    );
    assert_eq!(
        steamos_finding.repair_action.as_deref(),
        Some("repair_steamos_entry")
    );

    // Also test: tampered deckboot.efi that is valid PE32+ but mismatches recorded expected SHA-256
    core.platform().esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.efi",
        minimal_valid_uefi_pe(b"TAMPERED_VALID_PE_DIFFERENT_HASH"),
    );
    // And corrupt steamcl.efi -> repair_available flips to false
    core.platform().esp().put_file(
        "/esp",
        "EFI/steamos/steamcl.efi",
        b"NOT_A_VALID_PE".to_vec(),
    );

    let report2 = core.run_diagnostics().unwrap();
    assert!(!report2.deckboot_efi_valid);
    assert!(!report2.steamos_loader_intact);
    let efi_tampered = report2
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::DeckBootEfiMissingOrCorrupt)
        .expect("SHA-256 mismatch must be detected as DeckBootEfiMissingOrCorrupt");
    assert_eq!(efi_tampered.risk, DiagnosticRisk::RequiresConfirmation);
    let steamos_unrepairable = report2
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::SteamosEntryMissing)
        .unwrap();
    assert!(!steamos_unrepairable.repair_available);

    // Confirm DECKBOOT_EFI_UEFI_PATH constant matches expected path
    assert_eq!(DECKBOOT_EFI_UEFI_PATH, "\\EFI\\deckboot\\deckboot.efi");
}

#[test]
fn boot_guard_noop_when_disabled_and_runs_when_forced() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();

    // Disable Boot Guard, hijack BootOrder, and arm state.bin
    core.set_boot_guard(false).unwrap();
    core.platform()
        .firmware()
        .set_boot_order(&[0x0001, deckboot_num]);
    let armed = BootLoopState::idle()
        .arm_for_guarded_auto_boot(&format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI"), false);
    core.platform().esp().put_file(
        "/esp",
        &format!("EFI/deckboot/{DECKBOOT_STATE_FILENAME}"),
        armed.encode().to_vec(),
    );

    // Non-forced run must exit cleanly as no-op without mutating BootOrder or state.bin
    let noop = core.run_boot_guard(false).unwrap();
    assert!(!noop.boot_guard_enabled);
    assert!(!noop.executed);
    assert!(!noop.state_bin_confirmed);
    assert!(noop.healed_actions.is_empty());

    let raw_order = core
        .platform()
        .firmware()
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")
        .unwrap()
        .unwrap();
    assert_eq!(
        decode_boot_order(&raw_order.data).unwrap(),
        vec![0x0001, deckboot_num]
    );

    let esp = valid_host_esp();
    let state_raw = core
        .platform()
        .esp()
        .read_deckboot_file(&esp, DECKBOOT_STATE_FILENAME)
        .unwrap()
        .unwrap();
    assert_eq!(
        BootLoopState::decode(&state_raw).unwrap().status,
        BootLoopStateStatus::PendingConfirm
    );

    // Audit log recorded the disabled no-op
    let log = core.read_audit_log(Some(1)).unwrap();
    assert_eq!(log.records[0].action, "boot_guard");
    assert_eq!(log.records[0].outcome, AuditOutcome::NoOp);

    // Forced run heals even when Boot Guard unit is disabled
    let forced = core.run_boot_guard(true).unwrap();
    assert!(forced.executed);
    assert!(
        !forced.state_bin_confirmed,
        "force must not confirm a disabled guard"
    );
    assert!(
        forced
            .healed_actions
            .contains(&BootGuardAction::RestoredBootOrderPriority)
    );
}

#[test]
fn boot_guard_confirms_state_bin_and_heals_all_three_low_risk_items_safely() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();
    let esp = valid_host_esp();

    // Plant Windows entry alongside SteamOS, hijack BootOrder, add stale ephemeral slot + BootNext
    let win_opt = load_option_for(
        "Windows Boot Manager",
        HOST_ESP_UUID,
        "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
    );
    let win_bytes_before = win_opt.encode().unwrap();
    let steam_bytes_before = core
        .platform()
        .firmware()
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(0x0001))
        .unwrap()
        .unwrap()
        .data;
    core.platform().firmware().set_boot_entry(0x0003, &win_opt);
    core.platform()
        .firmware()
        .set_boot_order(&[0x0003, 0x0001, deckboot_num]);

    let hd = build_gpt_hd_device_path(1, 2048, 524_288, HOST_ESP_UUID).unwrap();
    let eph_fp = append_file_path_node_bytes(&hd, "\\EFI\\BOOT\\BOOTX64.EFI").unwrap();
    core.platform()
        .firmware()
        .set_boot_entry(0x0080, &EfiLoadOption::new_ephemeral(eph_fp));
    core.platform().firmware().set(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_next(0x0080).to_vec(),
    );

    // Arm state.bin PendingConfirm
    let armed = BootLoopState::idle()
        .arm_for_guarded_auto_boot(&format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI"), false);
    core.platform().esp().put_file(
        "/esp",
        &format!("EFI/deckboot/{DECKBOOT_STATE_FILENAME}"),
        armed.encode().to_vec(),
    );

    for var in build_handoff_variables(&BootHandoffPayload {
        version: "0.1.0".into(),
        source: HandoffSource::Chainload,
        loader_device_part_uuid: Some(HOST_ESP_UUID.into()),
        target_id: format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI"),
        target_part_uuid: Some(HOST_ESP_UUID.into()),
        time_init_usec: 1,
        time_exec_usec: 2,
        loader_features: 0,
    }) {
        core.platform()
            .firmware()
            .set(var.vendor.guid_str(), var.name, var.attributes, var.data);
    }
    let run1 = core.run_boot_guard(false).unwrap();
    assert!(run1.executed);
    assert!(run1.state_bin_confirmed);
    assert!(
        run1.healed_actions
            .contains(&BootGuardAction::ConfirmedBootLoopState)
    );
    assert!(
        run1.healed_actions
            .contains(&BootGuardAction::CleanedStaleEphemeralSlot)
    );
    assert!(
        run1.healed_actions
            .contains(&BootGuardAction::RestoredBootOrderPriority)
    );
    assert!(run1.diagnostics.healthy);

    // Verify state.bin was atomically rewritten as Confirmed (128B valid CRC)
    let confirmed_raw = core
        .platform()
        .esp()
        .read_deckboot_file(&esp, DECKBOOT_STATE_FILENAME)
        .unwrap()
        .unwrap();
    assert_eq!(confirmed_raw.len(), STATE_BIN_SIZE);
    let confirmed_state = BootLoopState::decode(&confirmed_raw).unwrap();
    assert_eq!(confirmed_state.status, BootLoopStateStatus::Confirmed);
    assert!(!confirmed_state.needs_os_confirm());
    assert_eq!(confirmed_state.consecutive_unconfirmed, 0);

    // Verify BootOrder restored, Boot0080 & stale BootNext deleted, native entries byte-identical
    let order1 = decode_boot_order(
        &core
            .platform()
            .firmware()
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")
            .unwrap()
            .unwrap()
            .data,
    )
    .unwrap();
    assert_eq!(order1, vec![deckboot_num, 0x0003, 0x0001]);
    assert!(
        core.platform()
            .firmware()
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0080")
            .unwrap()
            .is_none()
    );
    assert!(
        core.platform()
            .firmware()
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        core.platform()
            .firmware()
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
            .unwrap()
            .unwrap()
            .data,
        steam_bytes_before
    );
    assert_eq!(
        core.platform()
            .firmware()
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0003")
            .unwrap()
            .unwrap()
            .data,
        win_bytes_before
    );

    // Round 2: Delete DeckBoot NVRAM entry (keeping intact deckboot.efi), plant corrupt state.bin,
    // and set a NON-ephemeral BootNext = 0x0003 (Windows) that Boot Guard must NOT delete!
    core.platform()
        .firmware()
        .delete_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &format_boot_var_name(deckboot_num),
        )
        .unwrap();
    core.platform().firmware().set_boot_order(&[0x0003, 0x0001]);
    core.platform().firmware().set(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_next(0x0003).to_vec(),
    );
    core.platform().esp().put_file(
        "/esp",
        &format!("EFI/deckboot/{DECKBOOT_STATE_FILENAME}"),
        b"CORRUPT_STATE_BIN".to_vec(),
    );

    let run2 = core.run_boot_guard(false).unwrap();
    assert!(run2.executed);
    assert!(!run2.state_bin_confirmed);
    assert!(
        run2.warnings.iter().any(|w| w.contains("state.bin")),
        "corrupt state.bin must be recorded as warning without crashing: {:?}",
        run2.warnings
    );
    assert!(
        run2.healed_actions
            .contains(&BootGuardAction::RecreatedDeckBootEntry)
    );
    let new_db_num = run2
        .diagnostics
        .deckboot_boot_num
        .expect("DeckBoot recreated");
    assert_eq!(
        run2.diagnostics.boot_order,
        vec![new_db_num, 0x0003, 0x0001]
    );
    // Non-ephemeral BootNext = 0x0003 must remain intact!
    let boot_next_after = decode_boot_next(
        &core
            .platform()
            .firmware()
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")
            .unwrap()
            .unwrap()
            .data,
    )
    .unwrap();
    assert_eq!(boot_next_after, 0x0003);
}

#[test]
fn boot_guard_strictly_respects_silent_boundary_on_high_risk_conditions() {
    // --- Case A: SteamOS entry missing -> Boot Guard NEVER creates SteamOS entry ---
    {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();
        core.platform()
            .firmware()
            .delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
            .unwrap();
        core.platform().firmware().set_boot_entry(
            0x0003,
            &load_option_for(
                "Windows Boot Manager",
                HOST_ESP_UUID,
                "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
            ),
        );
        core.platform()
            .firmware()
            .set_boot_order(&[0x0003, deckboot_num]);

        let report = core.run_boot_guard(false).unwrap();
        assert!(
            report
                .healed_actions
                .contains(&BootGuardAction::RestoredBootOrderPriority)
        );
        assert_eq!(report.diagnostics.steamos_boot_num, None);
        assert!(
            report
                .diagnostics
                .has_code(DiagnosticCode::SteamosEntryMissing)
        );
        // Confirm no BootXXXX entry pointing to steamcl.efi was silently created
        let status = core.status().unwrap();
        assert!(
            status
                .boot_entries
                .iter()
                .all(|e| !e.description.eq_ignore_ascii_case("SteamOS"))
        );
    }

    // --- Case B: Corrupt deckboot.efi -> REFUSES to alter NVRAM or overwrite binary ---
    {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();
        let corrupt_bytes = b"CORRUPTED_DECKBOOT_EFI".to_vec();
        core.platform().esp().put_file(
            "/esp",
            &format!("EFI/deckboot/{DECKBOOT_EFI_FILENAME}"),
            corrupt_bytes.clone(),
        );
        core.platform()
            .firmware()
            .delete_var(
                EFI_GLOBAL_VARIABLE_GUID_STR,
                &format_boot_var_name(deckboot_num),
            )
            .unwrap();
        core.platform().firmware().set_boot_order(&[0x0001]);

        let report = core.run_boot_guard(false).unwrap();
        assert!(report.blocked);
        assert!(report.healed_actions.is_empty());
        assert_eq!(report.diagnostics.boot_order, vec![0x0001]);
        assert_eq!(report.diagnostics.deckboot_boot_num, None);
        // Binary on ESP was NEVER overwritten
        assert_eq!(
            core.platform()
                .esp()
                .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
                .unwrap()
                .unwrap(),
            corrupt_bytes
        );
        let audit = core.read_audit_log(Some(1)).unwrap();
        assert_eq!(audit.records[0].outcome, AuditOutcome::Blocked);
    }

    // --- Case C: Secure Boot enabled -> REFUSES to alter NVRAM ---
    {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();
        core.platform().firmware().set_secure_boot(1);
        core.platform()
            .firmware()
            .set_boot_order(&[0x0001, deckboot_num]);

        let report = core.run_boot_guard(false).unwrap();
        assert!(report.blocked);
        assert!(report.healed_actions.is_empty());
        assert_eq!(report.diagnostics.boot_order, vec![0x0001, deckboot_num]);
        let audit = core.read_audit_log(Some(1)).unwrap();
        assert_eq!(audit.records[0].outcome, AuditOutcome::Blocked);
    }

    // --- Case D: Misinstalled in /efi -> REFUSES to alter NVRAM ---
    {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();
        core.platform()
            .firmware()
            .set_boot_order(&[0x0001, deckboot_num]);
        core.platform()
            .probe()
            .candidates
            .lock()
            .unwrap()
            .push(HostEspCandidate {
                mount_path: "/efi".to_string(),
                device_path: Some("/dev/nvme0n1p2".to_string()),
                part_label: Some("efi-A".to_string()),
                part_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
                part_uuid: Some("bbbbbbbb-1111-4222-8333-444455556666".to_string()),
                partition_number: 2,
                partition_start_lba: 526_336,
                partition_size_lba: 131_072,
                free_bytes: 32 * 1024 * 1024,
                total_bytes: 64 * 1024 * 1024,
                writable: true,
            });
        core.platform().esp().put_file(
            "/efi",
            "EFI/deckboot/deckboot.efi",
            minimal_valid_uefi_pe(b"BAD_LOC"),
        );

        let report = core.run_boot_guard(false).unwrap();
        assert!(report.blocked);
        assert!(report.healed_actions.is_empty());
        assert_eq!(report.diagnostics.boot_order, vec![0x0001, deckboot_num]);
    }
}

#[test]
fn repair_steamos_entry_requires_confirmation_verifies_steamcl_and_restores_nvram_without_overwriting_efi()
 {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();
    let esp = valid_host_esp();

    let steamcl_bytes_before = core
        .platform()
        .esp()
        .read_esp_file_readonly(&esp, "EFI/steamos/steamcl.efi")
        .unwrap()
        .unwrap();
    let steamcl_sha_before = sha256_hex(&steamcl_bytes_before);

    // Delete SteamOS NVRAM entry
    core.platform()
        .firmware()
        .delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
        .unwrap();
    core.platform().firmware().set_boot_order(&[deckboot_num]);

    // 1. Unconfirmed call MUST be rejected with ConfirmationRequired & audited as Blocked
    let err_unconfirmed = core.repair_steamos_entry(false).unwrap_err();
    assert!(
        matches!(err_unconfirmed, HelperError::ConfirmationRequired { .. }),
        "expected ConfirmationRequired, got {err_unconfirmed:?}"
    );
    assert_eq!(core.run_diagnostics().unwrap().steamos_boot_num, None);
    let last_audit = core.read_audit_log(Some(1)).unwrap();
    assert_eq!(last_audit.records[0].action, "repair_steamos_entry");
    assert_eq!(last_audit.records[0].outcome, AuditOutcome::Blocked);

    // 2. Corrupt steamcl.efi -> confirmed call MUST fail with SteamosLoaderInvalid without modifying NVRAM
    core.platform()
        .esp()
        .put_file("/esp", "EFI/steamos/steamcl.efi", b"BAD_STEAMCL".to_vec());
    let err_corrupt = core.repair_steamos_entry(true).unwrap_err();
    assert!(
        matches!(err_corrupt, HelperError::SteamosLoaderInvalid { .. }),
        "expected SteamosLoaderInvalid, got {err_corrupt:?}"
    );
    assert_eq!(core.run_diagnostics().unwrap().steamos_boot_num, None);

    // 3. Restore intact steamcl.efi -> confirmed repair succeeds with zero overwrite
    core.platform().esp().put_file(
        "/esp",
        "EFI/steamos/steamcl.efi",
        steamcl_bytes_before.clone(),
    );
    let repaired = core.repair_steamos_entry(true).unwrap();
    assert!(repaired.created_new_entry);
    assert_eq!(repaired.steamcl_sha256, steamcl_sha_before);
    assert_eq!(
        repaired.boot_order,
        vec![deckboot_num, repaired.steamos_boot_num]
    );

    // Verify NVRAM entry decodes cleanly to SteamOS + \EFI\steamos\steamcl.efi
    let raw_opt = core
        .platform()
        .firmware()
        .read_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &format_boot_var_name(repaired.steamos_boot_num),
        )
        .unwrap()
        .unwrap();
    let decoded = EfiLoadOption::decode(&raw_opt.data).unwrap();
    assert_eq!(decoded.description, "SteamOS");
    let (_, path) =
        boot_config::boot_option::extract_load_option_gpt_uuid_and_path(&decoded.file_path_list);
    assert_eq!(path.as_deref(), Some("\\EFI\\steamos\\steamcl.efi"));

    // Verify zero overwrite of steamcl.efi on Host ESP
    let steamcl_bytes_after = core
        .platform()
        .esp()
        .read_esp_file_readonly(&esp, "EFI/steamos/steamcl.efi")
        .unwrap()
        .unwrap();
    assert_eq!(steamcl_bytes_after, steamcl_bytes_before);

    // Diagnostics now healthy and audit records Success
    let diag = core.run_diagnostics().unwrap();
    assert!(diag.healthy, "findings: {:?}", diag.findings);
    assert_eq!(diag.steamos_boot_num, Some(repaired.steamos_boot_num));
    let last_audit = core.read_audit_log(Some(1)).unwrap();
    assert_eq!(last_audit.records[0].action, "repair_steamos_entry");
    assert_eq!(last_audit.records[0].outcome, AuditOutcome::Success);
}

#[test]
fn snapshot_create_list_ignores_interrupted_tmp_dirs_and_performs_atomic_rollback() {
    let tmp = TempDir::new().unwrap();
    let (core, v1_efi) = setup_healthy_installed_platform(tmp.path());
    let v1_sha = sha256_hex(&v1_efi);
    let esp = valid_host_esp();
    let v1_cfg = core
        .platform()
        .esp()
        .read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)
        .unwrap()
        .unwrap();
    let deckboot_num = core.status().unwrap().deckboot_boot_num.unwrap();

    // Plant an Ephemeral Boot Slot to verify snapshots exclude ephemeral slots
    let hd = build_gpt_hd_device_path(1, 2048, 524_288, HOST_ESP_UUID).unwrap();
    let eph_fp = append_file_path_node_bytes(&hd, "\\EFI\\BOOT\\BOOTX64.EFI").unwrap();
    core.platform()
        .firmware()
        .set_boot_entry(0x0080, &EfiLoadOption::new_ephemeral(eph_fp));

    let snap = core
        .create_snapshot(Some("pre-upgrade".to_string()))
        .unwrap();
    assert_eq!(snap.prev_efi_sha256, v1_sha);
    assert!(snap.config_present);
    assert!(snap.integrity_ok);
    assert_eq!(snap.reason, "pre-upgrade");
    assert!(!snap.boot_order.contains(&0x0080));

    let snap_dir = tmp.path().join("snapshots").join(&snap.snapshot_id);
    assert!(snap_dir.join("manifest.json").is_file());
    assert!(snap_dir.join("prev.efi").is_file());
    assert!(snap_dir.join("deckboot.toml").is_file());
    // Must be lightweight — NEVER whole ESP image!
    assert!(!snap_dir.join("steamcl.efi").exists());
    let manifest_raw = fs::read_to_string(snap_dir.join("manifest.json")).unwrap();
    assert!(
        !manifest_raw.contains("DeckBoot-Temp"),
        "ephemeral slot must not be recorded in snapshot manifest"
    );

    // Simulate interrupted power-loss staging dir `.tmp-*` inside snapshots dir
    let interrupted = tmp.path().join("snapshots/.tmp-snap-crashed-99999");
    fs::create_dir_all(&interrupted).unwrap();
    fs::write(interrupted.join("prev.efi"), b"PARTIAL_WRITE").unwrap();

    let listed = core.list_snapshots().unwrap();
    assert_eq!(listed.snapshots.len(), 1);
    assert_eq!(listed.snapshots[0].snapshot_id, snap.snapshot_id);
    assert!(listed.snapshots[0].integrity_ok);

    // Reject rollback targeting `.tmp-*` or traversal path
    assert!(matches!(
        core.rollback_snapshot(".tmp-snap-crashed-99999", true),
        Err(HelperError::SnapshotNotFound { .. })
    ));
    assert!(matches!(
        core.rollback_snapshot("../state", true),
        Err(HelperError::SnapshotNotFound { .. })
    ));

    // Mutate system to V2 (new EFI, new config, deleted DeckBoot NVRAM entry, hijacked BootOrder)
    let v2_efi = minimal_valid_uefi_pe(b"DECKBOOT_V2_BROKEN_THEME");
    let v2_sha = sha256_hex(&v2_efi);
    core.platform()
        .esp()
        .atomic_write_deckboot_file(&esp, DECKBOOT_EFI_FILENAME, &v2_efi, &v2_sha)
        .unwrap();
    core.write_config("schema_version = 1\ntimeout_secs = 15\n")
        .unwrap();
    core.platform()
        .firmware()
        .delete_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &format_boot_var_name(deckboot_num),
        )
        .unwrap();
    core.platform().firmware().set_boot_order(&[0x0001]);

    // Unconfirmed rollback MUST be rejected without modifying ESP or NVRAM
    let err_unconfirmed = core
        .rollback_snapshot(&snap.snapshot_id, false)
        .unwrap_err();
    assert!(matches!(
        err_unconfirmed,
        HelperError::ConfirmationRequired { .. }
    ));
    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v2_efi
    );

    // Confirmed rollback atomically restores V1 prev.efi, deckboot.toml, DeckBoot NVRAM, and BootOrder
    let rolled = core.rollback_snapshot(&snap.snapshot_id, true).unwrap();
    assert_eq!(rolled.snapshot_id, snap.snapshot_id);
    assert_eq!(rolled.restored_efi_sha256, v1_sha);
    assert!(rolled.restored_config);
    assert_eq!(rolled.deckboot_boot_num, deckboot_num);
    assert_eq!(rolled.boot_order, vec![deckboot_num, 0x0001]);

    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v1_efi
    );
    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)
            .unwrap()
            .unwrap(),
        v1_cfg
    );

    // Delete leftover ephemeral slot from earlier so diagnostics is cleanly healthy
    core.platform()
        .firmware()
        .delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0080")
        .unwrap();
    let diag = core.run_diagnostics().unwrap();
    assert!(diag.healthy, "post-rollback findings: {:?}", diag.findings);
    assert_eq!(diag.expected_efi_sha256.as_deref(), Some(v1_sha.as_str()));
}

#[test]
fn snapshot_rollback_detects_tampering_and_preserves_existing_efi_on_write_failure() {
    let tmp = TempDir::new().unwrap();
    let (core, v1_efi) = setup_healthy_installed_platform(tmp.path());
    let esp = valid_host_esp();

    let snap = core.create_snapshot(Some("baseline".to_string())).unwrap();
    let snap_dir = tmp.path().join("snapshots").join(&snap.snapshot_id);
    let original_manifest = fs::read(snap_dir.join("manifest.json")).unwrap();

    // Upgrade ESP to V2
    let v2_efi = minimal_valid_uefi_pe(b"DECKBOOT_V2_LIVE");
    let v2_sha = sha256_hex(&v2_efi);
    core.platform()
        .esp()
        .atomic_write_deckboot_file(&esp, DECKBOOT_EFI_FILENAME, &v2_efi, &v2_sha)
        .unwrap();

    // 1. Tamper with prev.efi -> list_snapshots flags integrity_ok=false and rollback refuses BEFORE mutating ESP
    let mut tampered = v1_efi.clone();
    tampered[0x120] ^= 0xFF;
    fs::write(snap_dir.join("prev.efi"), &tampered).unwrap();

    let listed = core.list_snapshots().unwrap();
    assert!(!listed.snapshots[0].integrity_ok);
    let err_tampered = core.rollback_snapshot(&snap.snapshot_id, true).unwrap_err();
    assert!(
        matches!(err_tampered, HelperError::SnapshotCorrupted { .. }),
        "expected SnapshotCorrupted, got {err_tampered:?}"
    );
    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v2_efi
    );

    // 2. Replace prev.efi with non-PE garbage AND forge manifest SHA-256 -> PE32+ check STILL refuses!
    let garbage = b"FORGED_NON_PE32_PAYLOAD".to_vec();
    let garbage_sha = sha256_hex(&garbage);
    fs::write(snap_dir.join("prev.efi"), &garbage).unwrap();
    let mut manifest_json: serde_json::Value = serde_json::from_slice(&original_manifest).unwrap();
    manifest_json["prev_efi_sha256"] = serde_json::Value::String(garbage_sha);
    fs::write(
        snap_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();

    let err_bad_pe = core.rollback_snapshot(&snap.snapshot_id, true).unwrap_err();
    assert!(
        matches!(err_bad_pe, HelperError::SnapshotCorrupted { .. }),
        "forged non-PE32+ prev.efi must fail with SnapshotCorrupted, got {err_bad_pe:?}"
    );
    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v2_efi
    );

    // 3. Restore valid snapshot, inject ESP write failure -> existing V2 deckboot.efi stays untouched!
    fs::write(snap_dir.join("prev.efi"), &v1_efi).unwrap();
    fs::write(snap_dir.join("manifest.json"), &original_manifest).unwrap();
    *core.platform().esp().fail_next_write_for.lock().unwrap() =
        Some(DECKBOOT_EFI_FILENAME.to_string());

    let err_io = core.rollback_snapshot(&snap.snapshot_id, true).unwrap_err();
    assert!(matches!(err_io, HelperError::StorageIo { .. }));
    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v2_efi
    );
    let audit = core.read_audit_log(Some(1)).unwrap();
    assert_eq!(audit.records[0].action, "rollback_snapshot");
    assert_eq!(audit.records[0].outcome, AuditOutcome::Failed);

    // 4. Verify real FsEspBackend leaves existing deckboot.efi untouched and cleans temp file on mismatch
    let fs_tmp = TempDir::new().unwrap();
    let fs_esp = HostEspCandidate {
        mount_path: fs_tmp.path().to_string_lossy().into_owned(),
        ..valid_host_esp()
    };
    let backend = FsEspBackend::new();
    backend
        .atomic_write_deckboot_file(&fs_esp, DECKBOOT_EFI_FILENAME, &v2_efi, &v2_sha)
        .unwrap();
    let bad_write = backend.atomic_write_deckboot_file(
        &fs_esp,
        DECKBOOT_EFI_FILENAME,
        &v1_efi,
        "0000000000000000000000000000000000000000000000000000000000000000",
    );
    assert!(matches!(
        bad_write,
        Err(HelperError::IntegrityMismatch { .. })
    ));
    assert_eq!(
        backend
            .read_deckboot_file(&fs_esp, DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v2_efi
    );
    let leftover_tmps: Vec<_> = fs::read_dir(fs_tmp.path().join("EFI/deckboot"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "temp file leaked: {leftover_tmps:?}"
    );
}

#[test]
fn rollback_never_overwrites_a_boot_number_reassigned_to_another_os() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let snapshot = core.create_snapshot(None).unwrap();
    let reused = snapshot.deckboot_boot_num.unwrap();
    let fw = core.platform().firmware();
    let windows = load_option_for(
        "Windows Boot Manager",
        HOST_ESP_UUID,
        r"\EFI\Microsoft\Boot\bootmgfw.efi",
    );
    fw.set_boot_entry(reused, &windows);
    fw.set_boot_order(&[reused, 1]);

    let report = core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    assert_ne!(report.deckboot_boot_num, reused);
    let after = fw
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(reused))
        .unwrap()
        .unwrap();
    assert_eq!(after.data, windows.encode().unwrap());
    assert_eq!(report.boot_order, [report.deckboot_boot_num, 1, reused]);
}

#[test]
fn snapshots_reject_a_changed_image_even_if_it_is_a_valid_efi_application() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    core.platform().esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.efi",
        minimal_valid_uefi_pe(b"untrusted"),
    );
    assert!(matches!(
        core.create_snapshot(None),
        Err(HelperError::IntegrityMismatch { .. })
    ));
    assert!(core.list_snapshots().unwrap().snapshots.is_empty());
}

#[test]
fn rollback_verifies_manifest_and_live_host_identity_before_writing() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let snapshot = core.create_snapshot(None).unwrap();
    let file = tmp
        .path()
        .join("snapshots")
        .join(&snapshot.snapshot_id)
        .join("manifest.json");
    let manifest = fs::read(&file).unwrap();
    let mut edited: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    edited["deckboot_boot_num"] = 1.into();
    fs::write(&file, serde_json::to_vec_pretty(&edited).unwrap()).unwrap();
    let fw_before = core.platform().firmware().vars.lock().unwrap().clone();
    assert!(!core.list_snapshots().unwrap().snapshots[0].integrity_ok);
    assert!(matches!(
        core.rollback_snapshot(&snapshot.snapshot_id, true),
        Err(HelperError::SnapshotCorrupted { .. })
    ));
    fs::write(file, manifest).unwrap();
    core.platform().probe().candidates.lock().unwrap()[0].part_uuid =
        Some("bbbbbbbb-1111-4222-8333-444455556666".to_string());
    core.platform()
        .esp()
        .put_file("/esp", "EFI/deckboot/deckboot.efi", b"other host".to_vec());
    assert!(matches!(
        core.rollback_snapshot(&snapshot.snapshot_id, true),
        Err(HelperError::HostEspInvalid { .. })
    ));
    assert_eq!(
        core.platform()
            .esp()
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        b"other host"
    );
    assert_eq!(*core.platform().firmware().vars.lock().unwrap(), fw_before);
}

#[test]
fn rollback_compensates_on_second_file_and_boot_order_write_failures() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let snapshot = core.create_snapshot(None).unwrap();
    core.write_config("schema_version = 1\ntimeout_secs = 9\n")
        .unwrap();
    let p = core.platform();
    p.esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.efi",
        minimal_valid_uefi_pe(b"V2"),
    );
    p.firmware()
        .delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0000")
        .unwrap();
    p.firmware().set_boot_order(&[1]);
    let previous_files = p.esp().files.lock().unwrap().clone();
    let previous_vars = p.firmware().vars.lock().unwrap().clone();
    let previous_hash = core.run_diagnostics().unwrap().expected_efi_sha256;
    for fail_order in [false, true] {
        if fail_order {
            p.firmware()
                .fail_next_order_write
                .store(true, std::sync::atomic::Ordering::SeqCst);
        } else {
            *p.esp().fail_next_write_for.lock().unwrap() = Some(DECKBOOT_CONFIG_FILENAME.into());
        }
        assert!(core.rollback_snapshot(&snapshot.snapshot_id, true).is_err());
        assert_eq!(*p.esp().files.lock().unwrap(), previous_files);
        assert_eq!(*p.firmware().vars.lock().unwrap(), previous_vars);
        assert_eq!(
            core.run_diagnostics().unwrap().expected_efi_sha256,
            previous_hash
        );
        let log = core.read_audit_log(Some(1)).unwrap();
        assert_eq!(log.records[0].outcome, AuditOutcome::Failed);
        assert!(!log.records[0].changes.is_empty());
    }
    core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    assert!(core.run_diagnostics().unwrap().healthy);
}

#[test]
fn interrupted_rollback_is_detected_after_restart_and_resumes_only_with_confirmation() {
    let tmp = TempDir::new().unwrap();
    let (core, v1) = setup_healthy_installed_platform(tmp.path());
    let snapshot = core.create_snapshot(None).unwrap();
    core.write_config("schema_version = 1\ntimeout_secs = 9\n")
        .unwrap();
    let p = core.platform();
    let v2_cfg = p
        .esp()
        .read_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
        .unwrap()
        .unwrap();
    p.esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.efi",
        minimal_valid_uefi_pe(b"V2"),
    );
    p.esp()
        .interrupt_before_config
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let stopped = std::panic::catch_unwind(|| core.rollback_snapshot(&snapshot.snapshot_id, true));
    assert!(stopped.is_err());

    let log = core.read_audit_log(Some(1)).unwrap();
    let partial = &log.records[0];
    assert_eq!(partial.outcome, AuditOutcome::Started);
    assert!(
        partial
            .changes
            .iter()
            .any(|c| c.contains(DECKBOOT_EFI_FILENAME) && c.contains(&sha256_hex(&v1)))
    );
    assert!(partial.details.contains(DECKBOOT_CONFIG_FILENAME));
    let restarted = HelperCore::new(TestPlatform::new(tmp.path()));
    *restarted.platform().esp().files.lock().unwrap() = p.esp().files.lock().unwrap().clone();
    *restarted.platform().firmware().vars.lock().unwrap() =
        p.firmware().vars.lock().unwrap().clone();
    restarted
        .platform()
        .probe()
        .candidates
        .lock()
        .unwrap()
        .push(valid_host_esp());
    let marker = restarted
        .platform()
        .esp()
        .read_deckboot_file(&valid_host_esp(), boot_config::ROLLBACK_MARKER)
        .unwrap();
    assert_eq!(marker.as_deref(), Some(snapshot.snapshot_id.as_bytes()));
    assert!(restarted.write_config("schema_version = 1\n").is_err());
    assert!(restarted.set_boot_guard(true).is_err());
    assert!(restarted.create_snapshot(None).is_err());
    assert!(restarted.repair_steamos_entry(true).is_err());
    assert!(
        restarted
            .uninstall(deckboot_helper::UninstallRequest {
                keep_snapshots: false
            })
            .is_err()
    );
    let report = restarted.run_diagnostics().unwrap();
    assert!(report.findings.iter().any(|finding| finding.risk
        == DiagnosticRisk::RequiresConfirmation
        && finding.detail.contains(&snapshot.snapshot_id)));
    assert!(restarted.run_boot_guard(false).unwrap().blocked);
    assert!(
        restarted
            .rollback_snapshot(&snapshot.snapshot_id, false)
            .is_err()
    );
    let files = restarted.platform().esp();
    assert_eq!(
        files
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v1
    );
    assert_eq!(
        files
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
            .unwrap()
            .unwrap(),
        v2_cfg
    );
    let report = restarted
        .rollback_snapshot(&snapshot.snapshot_id, true)
        .unwrap();
    assert_eq!(report.restored_config_sha256, snapshot.config_sha256);
    assert!(
        files
            .read_deckboot_file(&valid_host_esp(), boot_config::ROLLBACK_MARKER)
            .unwrap()
            .is_none()
    );
    assert!(restarted.run_diagnostics().unwrap().healthy);
}

#[test]
fn helper_and_firmware_accept_the_same_schema_and_preserve_existing_configuration() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let p = core.platform();
    let esp = valid_host_esp();
    let read = || {
        p.esp()
            .read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)
            .unwrap()
            .unwrap()
    };
    let config = read();
    let mut request = InstallRequest {
        efi_source_path: "/tmp/deckboot.efi".to_string(),
        enable_boot_guard: true,
        initial_config_toml: None,
    };
    for invalid in ["version = 1\n", "schema_version = 1\ntimeout_secs = -1\n"] {
        request.initial_config_toml = Some(invalid.into());
        assert!(matches!(
            core.write_config(invalid),
            Err(HelperError::InvalidConfig { .. })
        ));
        assert!(matches!(
            core.install(request.clone()),
            Err(HelperError::InvalidConfig { .. })
        ));
        assert_eq!(read(), config);
        p.esp().put_file(
            "/esp",
            "EFI/deckboot/deckboot.toml",
            invalid.as_bytes().to_vec(),
        );
        assert!(matches!(
            core.create_snapshot(None),
            Err(HelperError::InvalidConfig { .. })
        ));
        p.esp()
            .put_file("/esp", "EFI/deckboot/deckboot.toml", config.clone());
    }
    request.initial_config_toml = None;
    core.install(request.clone()).unwrap();
    assert_eq!(read(), config);
    p.esp()
        .remove_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)
        .unwrap();
    core.install(request).unwrap();
    let default_config = boot_config::BootConfig::from_toml_bytes(&read()).unwrap();
    assert_eq!(
        default_config.timeout_secs,
        boot_config::BootConfig::default().timeout_secs
    );
}

#[test]
fn guard_registration_tracks_only_the_local_loader_and_survives_configuration_edits() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let read = || {
        core.platform()
            .esp()
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
            .unwrap()
            .unwrap()
    };
    let id = format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI");
    assert!(
        boot_config::BootConfig::from_toml_bytes(&read())
            .unwrap()
            .is_boot_guard_target(&id)
    );
    let windows = format!(r"{HOST_ESP_UUID}:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI");
    let edited = format!(
        "schema_version = 1\n# custom\n[boot_guard]\nboot_guard_targets = ['{windows}']\n[theme]\ntitle = 'User'\n"
    );
    core.write_config(&edited).unwrap();
    let persisted = read();
    assert!(String::from_utf8_lossy(&persisted).contains("# custom"));
    let cfg = boot_config::BootConfig::from_toml_bytes(&persisted).unwrap();
    assert!(cfg.is_boot_guard_target(&id));
    assert!(cfg.is_boot_guard_target(&windows));
    core.set_boot_guard(false).unwrap();
    let cfg = boot_config::BootConfig::from_toml_bytes(&read()).unwrap();
    assert_eq!(cfg.boot_guard_targets, [windows]);
    core.set_boot_guard(true).unwrap();
    core.set_boot_guard(true).unwrap();
    assert_eq!(
        boot_config::BootConfig::from_toml_bytes(&read())
            .unwrap()
            .boot_guard_targets
            .len(),
        2
    );
    *core.platform().esp().fail_next_write_for.lock().unwrap() =
        Some(DECKBOOT_CONFIG_FILENAME.into());
    let report = core.set_boot_guard(false).unwrap();
    assert!(!report.config_synced && report.warning.is_some());
    assert!(!core.status().unwrap().boot_guard_enabled);
}

#[test]
fn guard_never_confirms_another_os_or_an_unregistered_or_conflicting_handoff() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let p = core.platform();
    let windows = format!(r"{HOST_ESP_UUID}:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI");
    let steam = format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI");
    let pending = |id: &str| {
        let armed = BootLoopState::idle().arm_for_guarded_auto_boot(id, false);
        p.esp()
            .put_file("/esp", "EFI/deckboot/state.bin", armed.encode().to_vec());
    };
    pending(&windows);
    assert!(!core.run_boot_guard(true).unwrap().state_bin_confirmed);
    pending(&steam);
    assert!(
        !core.run_boot_guard(false).unwrap().state_bin_confirmed,
        "native bypass is not a confirmed chainload"
    );
    p.esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.toml",
        b"schema_version = 1\n".to_vec(),
    );
    assert!(!core.run_boot_guard(false).unwrap().state_bin_confirmed);
    core.set_boot_guard(true).unwrap();
    let publish_target = |id: &str| {
        p.firmware().set(
            boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR,
            boot_config::handoff::DECKBOOT_VAR_TARGET_ID,
            EFI_VARIABLE_VOLATILE_BS_RT,
            boot_config::boot_option::encode_utf16le_nul(id),
        )
    };
    publish_target(&windows);
    assert!(!core.run_boot_guard(false).unwrap().state_bin_confirmed);
    publish_target(&steam);
    assert!(!core.run_boot_guard(false).unwrap().state_bin_confirmed);
    p.firmware().set(
        boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        boot_config::handoff::DECKBOOT_VAR_SOURCE,
        EFI_VARIABLE_VOLATILE_BS_RT,
        boot_config::boot_option::encode_utf16le_nul("chainload"),
    );
    assert!(core.run_boot_guard(false).unwrap().state_bin_confirmed);
}

#[test]
fn guard_requires_the_exact_active_entry_on_the_host_esp_and_never_touches_lookalikes() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    let other_uuid = "bbbbbbbb-1111-4222-8333-444455556666";
    let mut inactive = load_option_for("DeckBoot", HOST_ESP_UUID, DECKBOOT_EFI_UEFI_PATH);
    inactive.attributes = 0;
    let variants = [
        (
            0,
            load_option_for(
                "DeckBoot",
                HOST_ESP_UUID,
                r"\EFI\Microsoft\Boot\bootmgfw.efi",
            ),
        ),
        (
            1,
            load_option_for("SteamOS", other_uuid, r"\EFI\steamos\steamcl.efi"),
        ),
        (
            2,
            load_option_for("DeckBoot", other_uuid, DECKBOOT_EFI_UEFI_PATH),
        ),
        (
            3,
            load_option_for("Foreign", HOST_ESP_UUID, DECKBOOT_EFI_UEFI_PATH),
        ),
        (4, inactive),
        (
            0x0080,
            load_option_for("DeckBoot-Temp", HOST_ESP_UUID, r"\EFI\Linux\linux.efi"),
        ),
    ];
    for (n, option) in &variants {
        fw.set_boot_entry(*n, option);
    }
    fw.set_boot_order(&[1, 0, 2, 3, 4, 0x0080]);
    let diag = core.run_diagnostics().unwrap();
    assert_eq!(diag.deckboot_boot_num, None);
    assert!(diag.has_code(DiagnosticCode::SteamosEntryMissing));
    assert!(diag.has_code(DiagnosticCode::DeckBootEntryMissing));
    assert!(diag.ephemeral_boot_nums.is_empty());
    let report = core.run_boot_guard(false).unwrap();
    assert_eq!(report.diagnostics.boot_order, [5, 1, 0, 2, 3, 4, 0x0080]);
    let repaired = core.repair_steamos_entry(true).unwrap();
    assert_eq!(repaired.steamos_boot_num, 6);
    for (n, opt) in variants {
        assert_eq!(
            fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(n))
                .unwrap()
                .unwrap()
                .data,
            opt.encode().unwrap()
        );
    }
}

#[test]
fn guard_fails_closed_for_unknown_secure_boot_or_unverified_install_metadata_or_missing_host() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    fw.set_boot_order(&[1, 0]);
    fw.set_secure_boot(2);
    assert!(core.run_boot_guard(false).unwrap().blocked);
    fw.set_secure_boot(0);
    let meta = tmp.path().join("state/install_state.json");
    fs::write(&meta, b"{\"schema_version\":1,").unwrap();
    let report = core.run_boot_guard(false).unwrap();
    assert!(report.blocked);
    assert!(!report.diagnostics.deckboot_efi_valid);
    fs::remove_file(&meta).unwrap();
    assert!(core.run_boot_guard(false).unwrap().blocked);
    core.platform().probe().candidates.lock().unwrap().clear();
    let report = core.run_boot_guard(false).unwrap();
    assert!(report.blocked);
    assert!(!report.diagnostics.healthy);
    assert_eq!(report.diagnostics.boot_order, [1, 0]);
}

#[test]
fn failed_guard_write_records_partial_changes_and_unavailable_audit_prevents_mutation() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0000")
        .unwrap();
    fw.set_boot_order(&[1]);
    fw.fail_next_order_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        core.run_boot_guard(false),
        Err(HelperError::FirmwareIo { .. })
    ));
    let last = core.read_audit_log(Some(1)).unwrap().records.pop().unwrap();
    assert_eq!(last.action, "boot_guard");
    assert_eq!(last.outcome, AuditOutcome::Failed);
    assert!(last.changes.iter().any(|c| c.contains("Boot0000")));
    let raw = tmp.path().join("state/audit.jsonl");
    fs::remove_file(&raw).unwrap();
    fs::create_dir(&raw).unwrap();
    assert!(matches!(
        core.run_boot_guard(false),
        Err(HelperError::StorageIo { .. })
    ));
    assert_eq!(core.status().unwrap().boot_order, [1]);
    let before = core.platform().esp().files.lock().unwrap().clone();
    assert!(
        core.write_config("schema_version = 1\ntimeout_secs = 2\n")
            .is_err()
    );
    assert_eq!(*core.platform().esp().files.lock().unwrap(), before);
}

#[test]
fn diagnostics_never_use_persistent_firmware_variables_as_handoff_evidence() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    for (guid, name, value) in [
        (
            UAPI_LOADER_VENDOR_GUID_STR,
            UAPI_VAR_LOADER_INFO,
            "DeckBoot 1.0",
        ),
        (
            boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR,
            boot_config::handoff::DECKBOOT_VAR_VERSION,
            "1.0",
        ),
        (
            boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR,
            boot_config::handoff::DECKBOOT_VAR_TIME_INIT_USEC,
            "123",
        ),
    ] {
        fw.set(
            guid,
            name,
            EFI_VARIABLE_NV_BS_RT,
            boot_config::boot_option::encode_utf16le_nul(value),
        );
    }
    let diag = core.run_diagnostics().unwrap();
    assert!(!diag.handoff.booted_via_deckboot);
    assert!(diag.handoff.time_init_usec.is_none());
}

#[test]
fn damaged_efi_offers_only_verified_host_snapshots_and_restores_an_absent_config() {
    let tmp = TempDir::new().unwrap();
    let (core, image) = setup_healthy_installed_platform(tmp.path());
    let files = core.platform().esp();
    files
        .remove_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
        .unwrap();
    let snapshot = core.create_snapshot(None).unwrap();
    assert!(!snapshot.config_present);
    core.write_config("schema_version = 1\n").unwrap();
    files.put_file("/esp", "EFI/deckboot/deckboot.efi", b"broken".to_vec());
    let guard = core.run_boot_guard(false).unwrap();
    assert!(guard.blocked);
    let finding = guard
        .diagnostics
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::DeckBootEfiMissingOrCorrupt)
        .unwrap();
    assert_eq!(finding.repair_action.as_deref(), Some("rollback_snapshot"));
    assert!(finding.repair_available);
    let restored = core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    assert!(!restored.restored_config);
    assert_eq!(
        files
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
            .unwrap(),
        None
    );
    assert_eq!(
        files
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
            .unwrap(),
        Some(image)
    );
}

#[test]
fn guard_and_repair_recheck_the_candidate_slot_even_when_an_adapter_omits_it() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    let other = load_option_for("other", HOST_ESP_UUID, r"\EFI\OTHER\other.efi");
    fw.set_boot_entry(0, &other);
    fw.set_boot_order(&[1]);
    *fw.omitted_slot.lock().unwrap() = Some(0);
    let report = core.run_boot_guard(false).unwrap();
    assert_eq!(report.diagnostics.deckboot_boot_num, Some(2));
    fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
        .unwrap();
    fw.set_boot_order(&[2]);
    let repaired = core.repair_steamos_entry(true).unwrap();
    assert_eq!(repaired.steamos_boot_num, 1);
    assert_eq!(
        fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0000")
            .unwrap()
            .unwrap()
            .data,
        other.encode().unwrap()
    );
}

#[test]
fn audit_survives_a_power_loss_in_the_middle_of_a_multibyte_log_record() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let path = tmp.path().join("state/audit.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"details\":\"\xe7\x8e");
    fs::write(path, bytes).unwrap();
    core.set_boot_guard(false).unwrap();
    let report = core.read_audit_log(Some(1)).unwrap();
    assert_eq!(report.skipped_corrupt_lines, 1);
    assert_eq!(report.records.len(), 1);
    assert_eq!(report.records[0].action, "set_boot_guard");
    assert_eq!(report.total_valid_records, 4 + 2 * (6 + 2));
    assert!(core.read_audit_log(Some(0)).unwrap().records.is_empty());
}

#[cfg(unix)]
#[test]
fn snapshot_and_audit_storage_refuse_symlinked_directories_and_managed_files() {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let outside = tmp.path().join("unrelated");
    fs::create_dir(&outside).unwrap();
    let original = tmp.path().join("snapshots");
    fs::remove_dir(&original).unwrap();
    symlink(&outside, original).unwrap();
    assert!(core.create_snapshot(None).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    let esp = HostEspCandidate {
        mount_path: tmp.path().display().to_string(),
        ..valid_host_esp()
    };
    fs::create_dir(tmp.path().join("EFI")).unwrap();
    symlink(&outside, tmp.path().join("EFI/deckboot")).unwrap();
    fs::write(outside.join("deckboot.efi"), b"not on ESP").unwrap();
    assert!(
        FsEspBackend::new()
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)
            .is_err()
    );
    let log = tmp.path().join("state/audit.jsonl");
    let moved = outside.join("private.jsonl");
    fs::rename(&log, &moved).unwrap();
    symlink(&moved, log).unwrap();
    assert!(core.read_audit_log(None).is_err());
}

#[test]
fn diagnostics_distinguish_broken_native_loader_and_unknown_slot_without_modifying_files() {
    for cause in ["missing", "invalid", "unknown slot"] {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let p = core.platform();
        match cause {
            "missing" => {
                p.esp
                    .files
                    .lock()
                    .unwrap()
                    .remove(&("/esp".into(), "efi/steamos/steamcl.efi".into()));
            }
            "invalid" => p
                .esp
                .put_file("/esp", "EFI/steamos/steamcl.efi", b"truncated".to_vec()),
            _ => {
                p.probe.candidates.lock().unwrap().push(HostEspCandidate {
                    mount_path: "/efi".into(),
                    part_label: Some("efi-A".into()),
                    part_uuid: Some("aaaaaaaa-cccc-4433-aaaa-eeeeeeeeeeee".into()),
                    ..valid_host_esp()
                });
                p.esp
                    .unreadable_slot
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let before = p.esp.files.lock().unwrap().clone();
        let report = core.run_diagnostics().unwrap();
        assert!(!report.healthy, "reported {cause} as healthy");
        assert!(!report.has_code(DiagnosticCode::SteamosEntryMissing));
        assert!(
            report
                .findings
                .iter()
                .any(|f| !f.repair_available && f.risk == DiagnosticRisk::RequiresConfirmation)
        );
        if cause == "unknown slot" {
            assert!(core.run_boot_guard(false).unwrap().blocked);
        }
        assert_eq!(before, *p.esp.files.lock().unwrap());
    }
}

#[test]
fn disable_guard_stops_service_on_invalid_or_unavailable_host_config() {
    for fault in ["broken", "missing esp", "write error"] {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let p = core.platform();
        match fault {
            "broken" => p.esp.put_file(
                "/esp",
                "EFI/deckboot/deckboot.toml",
                b"schema_version = 1\ntimeout_secs = 01".to_vec(),
            ),
            "missing esp" => p.probe.candidates.lock().unwrap().clear(),
            _ => *p.esp.fail_next_write_for.lock().unwrap() = Some(DECKBOOT_CONFIG_FILENAME.into()),
        }
        let before = p.esp.files.lock().unwrap().clone();
        let result = core.set_boot_guard(false).unwrap();
        assert!(!result.enabled && !p.service.is_boot_guard_enabled().unwrap());
        assert_eq!(before, *p.esp.files.lock().unwrap());
        assert_eq!(
            serde_json::to_value(&result).unwrap()["config_synced"],
            false
        );
    }
}

#[test]
fn rollback_reconciles_local_guard_with_service_preserving_other_os_and_comments() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let local = format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI");
    let other = format!(r"{HOST_ESP_UUID}:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI");
    for enabled in [false, true] {
        core.set_boot_guard(!enabled).unwrap();
        core.write_config(&format!("schema_version = 1\n# test preserved\ntimeout_secs = 5\nboot_guard_targets = ['{other}']\n")).unwrap();
        let snapshot = core.create_snapshot(None).unwrap();
        core.set_boot_guard(enabled).unwrap();
        core.write_config(&format!(
            "schema_version = 1\ntimeout_secs = 12\nboot_guard_targets = ['{other}']\n"
        ))
        .unwrap();
        let result = core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
        let bytes = core
            .platform()
            .esp()
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
            .unwrap()
            .unwrap();
        let config = boot_config::BootConfig::from_toml_bytes(&bytes).unwrap();
        assert_eq!(config.is_boot_guard_target(&local), enabled);
        assert!(config.is_boot_guard_target(&other));
        assert_eq!(config.timeout_secs, 5);
        assert_eq!(result.restored_config_sha256, Some(sha256_hex(&bytes)));
        assert!(String::from_utf8_lossy(&bytes).contains("# test preserved"));
    }
}

#[test]
fn rollback_does_not_promote_recycled_native_slots_or_fill_dangling_references() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    let own = core.status().unwrap().deckboot_boot_num.unwrap();
    fw.set_boot_entry(
        5,
        &load_option_for(
            "Windows",
            HOST_ESP_UUID,
            r"\EFI\Microsoft\Boot\bootmgfw.efi",
        ),
    );
    fw.set_boot_order(&[own, 1, 5]);
    let snapshot = core.create_snapshot(None).unwrap();
    fw.set_boot_entry(
        1,
        &load_option_for("Shell", HOST_ESP_UUID, r"\EFI\tools\shellx64.efi"),
    );
    fw.set_boot_order(&[own, 5, 1]);
    let result = core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    assert_eq!(result.boot_order, [own, 5, 1]);
    fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(own))
        .unwrap();
    fw.set(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        own.to_le_bytes().to_vec(),
    );
    let restored = core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    assert_ne!(restored.deckboot_boot_num, own);
    assert!(
        fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(own))
            .unwrap()
            .is_none()
    );
}

#[test]
fn audit_reports_actual_esp_content_when_directory_sync_fails_after_rename() {
    let temp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(temp.path());
    let p = core.platform();
    let next = minimal_valid_uefi_pe(b"EFI-after-rename");
    p.probe
        .source_efis
        .lock()
        .unwrap()
        .insert("/tmp/new.efi".into(), next.clone());
    *p.esp.fail_after_replace.lock().unwrap() = Some(DECKBOOT_EFI_FILENAME.into());
    assert!(
        core.install(InstallRequest {
            efi_source_path: "/tmp/new.efi".into(),
            enable_boot_guard: true,
            initial_config_toml: None
        })
        .is_err()
    );
    let bytes = p
        .esp
        .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
        .unwrap()
        .unwrap();
    assert_eq!(bytes, next);
    let record = core.read_audit_log(Some(1)).unwrap().records.pop().unwrap();
    assert_eq!(record.outcome, AuditOutcome::Failed);
    assert!(
        record
            .changes
            .iter()
            .any(|c| c.contains(DECKBOOT_EFI_FILENAME) && c.contains(&sha256_hex(&bytes)))
    );
    assert!(record.details.contains("directory sync"));
}

#[test]
fn guard_does_not_delete_a_temporary_slot_still_referenced_by_order() {
    let temp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(temp.path());
    let fw = core.platform().firmware();
    fw.set_boot_entry(0x80, &EfiLoadOption::new_ephemeral(vec![0x7F, 0xFF, 4, 0]));
    fw.set_boot_order(&[0x80, 0, 1]);
    fw.fail_next_order_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(core.run_boot_guard(false).is_err());
    assert!(
        fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0080")
            .unwrap()
            .is_some()
    );
}
fn review_foreign_membership(snapshot_registered: bool) {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let local = format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI");
    let other = format!(r"{HOST_ESP_UUID}:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI");
    let file = |enabled: bool, timeout: u8| {
        let foreign = if enabled {
            format!(", '{other}'")
        } else {
            String::new()
        };
        format!(
            "schema_version = 1\ntimeout_secs = {timeout}\n[boot_guard]\nboot_guard_targets = ['{local}'{foreign}]\n"
        )
    };
    let esp = core.platform().esp();
    let update_as_foreign_helper = |enabled, timeout| {
        esp.put_file(
            "/esp",
            "EFI/deckboot/deckboot.toml",
            file(enabled, timeout).into_bytes(),
        )
    };
    let read = || {
        boot_config::BootConfig::from_toml_bytes(
            &esp.read_deckboot_file(&valid_host_esp(), DECKBOOT_CONFIG_FILENAME)
                .unwrap()
                .unwrap(),
        )
        .unwrap()
    };
    update_as_foreign_helper(snapshot_registered, 5);
    assert_eq!(read().is_boot_guard_target(&other), snapshot_registered);
    let snapshot = core.create_snapshot(None).unwrap();
    update_as_foreign_helper(!snapshot_registered, 12);
    assert_eq!(read().is_boot_guard_target(&other), !snapshot_registered);
    core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    let restored = read();
    assert_eq!(restored.timeout_secs, 5);
    assert!(restored.is_boot_guard_target(&local));
    assert_eq!(
        restored.is_boot_guard_target(&other),
        !snapshot_registered,
        "rollback changed the current Windows guard registration"
    );
}
#[test]
fn review_foreign_removed_after_snapshot() {
    review_foreign_membership(true)
}
#[test]
fn review_foreign_added_after_snapshot() {
    review_foreign_membership(false)
}

#[test]
fn review_steam_repair_of_wrong_partition_number() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    let mut bad = load_option_for("SteamOS", HOST_ESP_UUID, r"\EFI\steamos\steamcl.efi");
    bad.file_path_list[4..8].copy_from_slice(&99u32.to_le_bytes());
    fw.set_boot_entry(1, &bad);
    let before = core.run_diagnostics().unwrap();
    assert!(before.has_code(DiagnosticCode::SteamosEntryMissing));
    assert!(before.steamos_loader_intact);
    assert!(core.repair_steamos_entry(false).is_err());
    let repaired = core.repair_steamos_entry(true).unwrap();
    assert_ne!(repaired.steamos_boot_num, 1);
    assert_eq!(
        fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
            .unwrap()
            .unwrap()
            .data,
        bad.encode().unwrap()
    );
    let after = core.run_diagnostics().unwrap();
    assert!(
        !after.has_code(DiagnosticCode::SteamosEntryMissing),
        "repair returned {:?}, still missing SteamOS entry",
        repaired
    );
}
#[test]
fn review_uninstall_with_only_category_app_option() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    let mut opt = load_option_for("SteamOS", HOST_ESP_UUID, r"\EFI\steamos\steamcl.efi");
    opt.attributes |= 0x100;
    fw.set_boot_entry(1, &opt);
    let outcome = core.uninstall(deckboot_helper::UninstallRequest {
        keep_snapshots: false,
    });
    assert!(
        outcome.is_err(),
        "uninstall with CATEGORY_APP succeeded: {:?}",
        outcome
    );
}

#[test]
fn review_invalid_deckboot_geometry_cannot_be_promoted() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let fw = core.platform().firmware();
    let own = core.status().unwrap().deckboot_boot_num.unwrap();
    let mut bad = load_option_for("DeckBoot", HOST_ESP_UUID, DECKBOOT_EFI_UEFI_PATH);
    bad.file_path_list[4..8].copy_from_slice(&99u32.to_le_bytes());
    fw.set_boot_entry(own, &bad);
    fw.set_boot_order(&[1, own]);
    let report = core.run_boot_guard(false).unwrap();
    let chosen = report.diagnostics.boot_order[0];
    let data = fw
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(chosen))
        .unwrap()
        .unwrap()
        .data;
    let opt = EfiLoadOption::decode(&data).unwrap();
    let number = u32::from_le_bytes(opt.file_path_list[4..8].try_into().unwrap());
    assert_eq!(
        number,
        valid_host_esp().partition_number,
        "guard promoted Boot{chosen:04X} and reported healthy={}",
        report.diagnostics.healthy
    );
}
#[test]
fn review_marker_from_another_os_cannot_offer_a_local_repair() {
    let origin = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(origin.path());
    let snapshot = core.create_snapshot(None).unwrap();
    core.write_config("schema_version = 1\ntimeout_secs = 12\n")
        .unwrap();
    core.platform()
        .esp()
        .interrupt_before_config
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        std::panic::catch_unwind(|| core.rollback_snapshot(&snapshot.snapshot_id, true)).is_err()
    );
    let other_os = TempDir::new().unwrap();
    let (other, _) = setup_healthy_installed_platform(other_os.path());
    *other.platform().esp().files.lock().unwrap() =
        core.platform().esp().files.lock().unwrap().clone();
    *other.platform().firmware().vars.lock().unwrap() =
        core.platform().firmware().vars.lock().unwrap().clone();
    let diag = other.run_diagnostics().unwrap();
    let finding = diag
        .findings
        .iter()
        .find(|f| f.code == DiagnosticCode::SnapshotRollbackInterrupted)
        .unwrap();
    let result = other.rollback_snapshot(&snapshot.snapshot_id, true);
    assert!(matches!(result, Err(HelperError::SnapshotNotFound { .. })));
    assert!(
        !finding.repair_available,
        "diagnostics offer an unavailable repair with no local snapshot"
    );
}
#[test]
fn review_double_interruption_then_failed_retry_and_successful_recovery() {
    let tmp = TempDir::new().unwrap();
    let (core, v1) = setup_healthy_installed_platform(tmp.path());
    let snapshot = core.create_snapshot(None).unwrap();
    core.write_config("schema_version = 1\ntimeout_secs = 12\n")
        .unwrap();
    let p = core.platform();
    p.esp().put_file(
        "/esp",
        "EFI/deckboot/deckboot.efi",
        minimal_valid_uefi_pe(b"V2"),
    );
    let check = || {
        assert_eq!(
            p.esp()
                .read_deckboot_file(&valid_host_esp(), boot_config::ROLLBACK_MARKER)
                .unwrap()
                .unwrap(),
            snapshot.snapshot_id.as_bytes()
        );
        assert!(core.run_boot_guard(false).unwrap().blocked);
        assert!(
            core.rollback_snapshot(&snapshot.snapshot_id, false)
                .is_err()
        );
        assert!(
            core.run_diagnostics()
                .unwrap()
                .has_code(DiagnosticCode::SnapshotRollbackInterrupted)
        );
    };
    for _ in 0..2 {
        p.esp()
            .interrupt_before_config
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            std::panic::catch_unwind(|| core.rollback_snapshot(&snapshot.snapshot_id, true))
                .is_err()
        );
        check();
    }
    p.firmware()
        .fail_next_order_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(core.rollback_snapshot(&snapshot.snapshot_id, true).is_err());
    check();
    core.rollback_snapshot(&snapshot.snapshot_id, true).unwrap();
    assert!(core.run_diagnostics().unwrap().healthy);
    assert_eq!(
        p.esp()
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
            .unwrap()
            .unwrap(),
        v1
    );
    assert!(
        p.esp()
            .read_deckboot_file(&valid_host_esp(), boot_config::ROLLBACK_MARKER)
            .unwrap()
            .is_none()
    );
}
#[test]
fn review_p2_ambiguity_and_p1_missing_file_prevent_uninstall() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let p = core.platform();
    let initial = p.firmware().vars.lock().unwrap().clone();
    let mut second = valid_host_esp();
    second.part_uuid = Some("331122ab-cdef-4321-abcd-778899221122".into());
    second.device_path = Some("/dev/nvme1n1p1".into());
    p.probe().candidates.lock().unwrap().push(second);
    for _ in 0..2 {
        assert!(
            core.uninstall(deckboot_helper::UninstallRequest {
                keep_snapshots: false
            })
            .is_err()
        );
        assert_eq!(*p.firmware().vars.lock().unwrap(), initial);
        p.probe().candidates.lock().unwrap().reverse();
    }
    p.probe().candidates.lock().unwrap().pop();
    p.esp()
        .files
        .lock()
        .unwrap()
        .remove(&("/esp".into(), "efi/steamos/steamcl.efi".into()));
    assert!(
        core.uninstall(deckboot_helper::UninstallRequest {
            keep_snapshots: false
        })
        .is_err()
    );
    assert_eq!(*p.firmware().vars.lock().unwrap(), initial);
    assert!(
        p.esp()
            .read_deckboot_file(&valid_host_esp(), DECKBOOT_EFI_FILENAME)
            .unwrap()
            .is_some()
    );
}

#[test]
fn review_confirmation_checks_chainload_and_bootnext_identities() {
    for bootnext in [false, true] {
        for correct in [false, true] {
            let tmp = TempDir::new().unwrap();
            let (core, _) = setup_healthy_installed_platform(tmp.path());
            let p = core.platform();
            let steam = format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI");
            let windows = format!(r"{HOST_ESP_UUID}:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI");
            let pending = BootLoopState::idle().arm_for_guarded_auto_boot(&steam, bootnext);
            p.esp()
                .put_file("/esp", "EFI/deckboot/state.bin", pending.encode().to_vec());
            if bootnext {
                p.firmware().set_boot_entry(
                    2,
                    &load_option_for(
                        "Windows",
                        HOST_ESP_UUID,
                        r"\EFI\Microsoft\Boot\bootmgfw.efi",
                    ),
                );
                p.firmware().set(
                    EFI_GLOBAL_VARIABLE_GUID_STR,
                    "BootCurrent",
                    EFI_VARIABLE_VOLATILE_BS_RT,
                    encode_boot_next(if correct { 1 } else { 2 }).to_vec(),
                );
            } else {
                let payload = BootHandoffPayload {
                    version: "0.2.0".into(),
                    source: HandoffSource::Chainload,
                    loader_device_part_uuid: Some(HOST_ESP_UUID.into()),
                    target_id: if correct {
                        steam.clone()
                    } else {
                        windows.clone()
                    },
                    target_part_uuid: Some(HOST_ESP_UUID.into()),
                    time_init_usec: 1300,
                    time_exec_usec: 2000,
                    loader_features: 0,
                };
                for var in build_handoff_variables(&payload) {
                    p.firmware()
                        .set(var.vendor.guid_str(), var.name, var.attributes, var.data);
                }
            }
            let result = core.run_boot_guard(false).unwrap();
            assert_eq!(result.state_bin_confirmed, correct);
            let bytes = p
                .esp()
                .read_deckboot_file(&valid_host_esp(), DECKBOOT_STATE_FILENAME)
                .unwrap()
                .unwrap();
            let state = BootLoopState::decode(&bytes).unwrap();
            assert_eq!(state.needs_os_confirm(), !correct);
        }
    }
}

#[test]
fn bootnext_current_ephemeral_requires_matching_host_partition() {
    for (number, expected) in [(1, true), (99, false)] {
        let tmp = TempDir::new().unwrap();
        let (core, _) = setup_healthy_installed_platform(tmp.path());
        let p = core.platform();
        let steam = format!(r"{HOST_ESP_UUID}:\EFI\STEAMOS\STEAMCL.EFI");
        let pending = BootLoopState::idle().arm_for_guarded_auto_boot(&steam, true);
        p.esp()
            .put_file("/esp", "EFI/deckboot/state.bin", pending.encode().to_vec());
        let mut path =
            load_option_for("SteamOS", HOST_ESP_UUID, r"\EFI\steamos\steamcl.efi").file_path_list;
        path[4..8].copy_from_slice(&u32::to_le_bytes(number));
        p.firmware()
            .set_boot_entry(0x80, &EfiLoadOption::new_ephemeral(path));
        p.firmware().set(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootCurrent",
            EFI_VARIABLE_VOLATILE_BS_RT,
            encode_boot_next(0x80).to_vec(),
        );
        let result = core.run_boot_guard(false).unwrap();
        assert_eq!(result.state_bin_confirmed, expected);
    }
}

#[test]
fn failed_service_removal_audits_the_observed_guard_state() {
    let tmp = TempDir::new().unwrap();
    let (core, _) = setup_healthy_installed_platform(tmp.path());
    let service = core.platform().service();
    service
        .fail_after_disabling_guard
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(service.is_boot_guard_enabled().unwrap());
    assert!(
        core.uninstall(deckboot_helper::UninstallRequest {
            keep_snapshots: false
        })
        .is_err()
    );
    assert!(!service.is_boot_guard_enabled().unwrap());
    let records = core.read_audit_log(Some(1)).unwrap().records;
    assert_eq!(records[0].outcome, AuditOutcome::Failed);
    assert!(records[0].details.contains("socket disable failed"));
    assert!(
        records[0]
            .changes
            .iter()
            .any(|change| change.contains("guard:enabled=false"))
    );
}
