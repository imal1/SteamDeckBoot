#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EFI_VARIABLE_VOLATILE_BS_RT,
    EfiLoadOption, append_file_path_node_bytes, encode_boot_order, format_boot_var_name,
};
use deckboot_helper::linux::{
    EfivarfsBackend, SandboxConfig, SteamOsPlatform, render_boot_guard_service_unit,
    render_helper_service_unit, render_helper_socket_unit,
};
use deckboot_helper::{
    DECKBOOT_EFI_FILENAME, EspBackend, FirmwareBackend, FsEspBackend, GPT_ESP_TYPE_GUID,
    HelperCore, HelperError, HostEspCandidate, InstallRequest, UninstallRequest,
    build_gpt_hd_device_path, sha256_hex,
};
use tempfile::TempDir;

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

fn write_efivar_file(dir: &Path, guid: &str, name: &str, attrs: u32, payload: &[u8]) {
    let mut bytes = Vec::with_capacity(4 + payload.len());
    bytes.extend_from_slice(&attrs.to_le_bytes());
    bytes.extend_from_slice(payload);
    fs::write(dir.join(format!("{name}-{guid}")), bytes).unwrap();
}

#[test]
fn efivarfs_backend_reads_writes_lists_and_deletes_with_4_byte_le_attrs_in_sandbox() {
    let tmp = TempDir::new().unwrap();
    let backend = EfivarfsBackend::new(tmp.path());

    // Write SecureBoot = 0 and BootOrder = [0x0001, 0x2001]
    backend
        .write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "SecureBoot",
            EFI_VARIABLE_VOLATILE_BS_RT,
            &[0],
        )
        .unwrap();
    backend
        .write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&[0x0001, 0x2001]),
        )
        .unwrap();
    backend
        .write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "Boot0001",
            EFI_VARIABLE_NV_BS_RT,
            b"entry1",
        )
        .unwrap();
    backend
        .write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "Boot2001",
            EFI_VARIABLE_NV_BS_RT,
            b"usb",
        )
        .unwrap();

    // Verify raw wire format on disk: [4-byte LE attrs || payload]
    let raw = fs::read(
        tmp.path()
            .join(format!("SecureBoot-{EFI_GLOBAL_VARIABLE_GUID_STR}")),
    )
    .unwrap();
    assert_eq!(raw, vec![0x06, 0x00, 0x00, 0x00, 0x00]);

    let rec = backend
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "SecureBoot")
        .unwrap()
        .unwrap();
    assert_eq!(rec.attributes, EFI_VARIABLE_VOLATILE_BS_RT);
    assert_eq!(rec.data, vec![0]);

    assert_eq!(backend.list_boot_vars().unwrap(), vec![0x0001, 0x2001]);

    backend
        .delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
        .unwrap();
    assert_eq!(backend.list_boot_vars().unwrap(), vec![0x2001]);
    assert!(
        backend
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "Boot0001")
            .unwrap()
            .is_none()
    );
}

#[test]
fn fs_esp_backend_rejects_path_traversal_and_symlink_escape_outside_efi_deckboot() {
    let tmp = TempDir::new().unwrap();
    let esp_root = tmp.path().join("esp");
    fs::create_dir_all(esp_root.join("EFI/BOOT")).unwrap();
    fs::create_dir_all(esp_root.join("EFI/deckboot")).unwrap();
    let bootx64 = esp_root.join("EFI/BOOT/BOOTX64.EFI");
    fs::write(&bootx64, b"ORIGINAL_BOOTX64").unwrap();

    let esp = HostEspCandidate {
        mount_path: esp_root.to_string_lossy().into_owned(),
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
    };

    let backend = FsEspBackend::new();
    let payload = b"ATTACKER";
    let sha = sha256_hex(payload);

    // Path traversal rejected
    assert!(matches!(
        backend.atomic_write_deckboot_file(&esp, "../BOOT/BOOTX64.EFI", payload, &sha),
        Err(HelperError::StorageIo { .. })
    ));
    assert!(matches!(
        backend.atomic_write_deckboot_file(&esp, "/etc/passwd", payload, &sha),
        Err(HelperError::StorageIo { .. })
    ));

    // Symlink escape inside EFI/deckboot rejected
    symlink(&bootx64, esp_root.join("EFI/deckboot/evil.efi")).unwrap();
    assert!(matches!(
        backend.atomic_write_deckboot_file(&esp, "evil.efi", payload, &sha),
        Err(HelperError::StorageIo { .. })
    ));

    // Native BOOTX64.EFI remained 100% untouched!
    assert_eq!(fs::read(&bootx64).unwrap(), b"ORIGINAL_BOOTX64");
}

#[test]
fn steamos_sandbox_end_to_end_zero_overwrite_permissions_and_keep_snapshots() {
    let tmp = TempDir::new().unwrap();
    let sandbox = SandboxConfig::from_root(tmp.path());
    sandbox.ensure_base_dirs().unwrap();

    // Seed genuine native OS files on sandbox Host ESP
    let esp_root = sandbox.esp_dir();
    let bootx64 = esp_root.join("EFI/BOOT/BOOTX64.EFI");
    let steamcl = esp_root.join("EFI/steamos/steamcl.efi");
    let bootmgfw = esp_root.join("EFI/Microsoft/Boot/bootmgfw.efi");
    fs::create_dir_all(bootx64.parent().unwrap()).unwrap();
    fs::create_dir_all(steamcl.parent().unwrap()).unwrap();
    fs::create_dir_all(bootmgfw.parent().unwrap()).unwrap();
    fs::write(&bootx64, b"NATIVE_BOOTX64_BYTES").unwrap();
    fs::write(&steamcl, minimal_valid_uefi_pe(b"NATIVE_STEAMCL_BYTES")).unwrap();
    fs::write(&bootmgfw, b"NATIVE_BOOTMGFW_BYTES").unwrap();
    let h_bootx64 = sha256_hex(b"NATIVE_BOOTX64_BYTES");
    let h_steamcl = sha256_hex(&minimal_valid_uefi_pe(b"NATIVE_STEAMCL_BYTES"));
    let h_bootmgfw = sha256_hex(b"NATIVE_BOOTMGFW_BYTES");

    // Seed SecureBoot=0, SteamOS Boot0001, Insyde Boot2001, BootOrder=[0x0001, 0x2001]
    write_efivar_file(
        &sandbox.efivars_dir(),
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "SecureBoot",
        EFI_VARIABLE_VOLATILE_BS_RT,
        &[0],
    );
    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let steam_opt = EfiLoadOption::new_active(
        "SteamOS",
        append_file_path_node_bytes(&hd, "\\EFI\\steamos\\steamcl.efi").unwrap(),
        Vec::new(),
    );
    write_efivar_file(
        &sandbox.efivars_dir(),
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x0001),
        EFI_VARIABLE_NV_BS_RT,
        &steam_opt.encode().unwrap(),
    );
    write_efivar_file(
        &sandbox.efivars_dir(),
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        &encode_boot_order(&[0x0001]),
    );

    // Stage a valid UEFI PE32+ source binary inside sandbox
    let staged_efi = tmp.path().join("staged-deckboot.efi");
    let efi_bytes = minimal_valid_uefi_pe(b"SANDBOX_EFI_V1");
    fs::write(&staged_efi, &efi_bytes).unwrap();

    let platform = SteamOsPlatform::sandbox(sandbox.clone());
    let core = HelperCore::new(platform);

    let report = core
        .install(InstallRequest {
            efi_source_path: staged_efi.to_string_lossy().into_owned(),
            enable_boot_guard: true,
            initial_config_toml: Some("schema_version = 1\ntimeout_secs = 4\n".to_string()),
        })
        .unwrap();

    let config = boot_config::BootConfig::from_toml_bytes(
        &fs::read(esp_root.join("EFI/deckboot/deckboot.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config.boot_guard_targets,
        [r"e612f95e-1111-4222-8333-444455556666:\EFI\STEAMOS\STEAMCL.EFI"]
    );

    // Verify deckboot.efi exists and matches hash, with zero temp debris
    let installed_efi = esp_root.join("EFI/deckboot").join(DECKBOOT_EFI_FILENAME);
    assert_eq!(
        sha256_hex(&fs::read(&installed_efi).unwrap()),
        report.efi_sha256
    );
    for entry in fs::read_dir(esp_root.join("EFI/deckboot")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "leftover temp file: {name}");
    }

    // Verify /opt/deckboot permissions: 0755 dir & binary, 0700 state & snapshots!
    let opt_dir = sandbox.opt_dir();
    assert_eq!(
        fs::metadata(&opt_dir).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        fs::metadata(opt_dir.join("deckboot-helper"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(
        fs::metadata(opt_dir.join("state"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(opt_dir.join("snapshots"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    // Plant a snapshot file to test keep_snapshots = true
    let snap_file = opt_dir.join("snapshots/snap-001.json");
    fs::write(&snap_file, b"{\"id\":\"snap-001\"}").unwrap();

    // Verify systemd units & wants symlinks were written
    let systemd_dir = sandbox.systemd_dir();
    assert!(systemd_dir.join("deckboot-helper.socket").exists());
    assert!(systemd_dir.join("deckboot-helper.service").exists());
    assert!(systemd_dir.join("deckboot-guard.service").exists());
    assert!(
        systemd_dir
            .join("sockets.target.wants/deckboot-helper.socket")
            .symlink_metadata()
            .is_ok()
    );
    assert!(
        systemd_dir
            .join("multi-user.target.wants/deckboot-guard.service")
            .symlink_metadata()
            .is_ok()
    );

    // Uninstall with keep_snapshots = true
    let uninstall = core
        .uninstall(UninstallRequest {
            keep_snapshots: true,
        })
        .unwrap();
    assert_eq!(uninstall.restored_boot_order, vec![0x0001]);
    assert!(!esp_root.join("EFI/deckboot").exists());
    assert!(!systemd_dir.join("deckboot-helper.socket").exists());
    assert!(!opt_dir.join("deckboot-helper").exists());
    assert!(
        snap_file.exists(),
        "snapshot should be preserved when keep_snapshots=true"
    );

    // Re-install then uninstall with keep_snapshots = false -> snapshots cleaned too
    core.install(InstallRequest {
        efi_source_path: staged_efi.to_string_lossy().into_owned(),
        enable_boot_guard: false,
        initial_config_toml: None,
    })
    .unwrap();
    let uninstall2 = core
        .uninstall(UninstallRequest {
            keep_snapshots: false,
        })
        .unwrap();
    assert!(!uninstall2.snapshots_preserved);
    assert!(uninstall2.removed_helper_dir);
    assert!(!opt_dir.exists());

    // Strict zero-overwrite: all 3 native OS EFI binaries remain 100% untouched!
    assert_eq!(sha256_hex(&fs::read(&bootx64).unwrap()), h_bootx64);
    assert_eq!(sha256_hex(&fs::read(&steamcl).unwrap()), h_steamcl);
    assert_eq!(sha256_hex(&fs::read(&bootmgfw).unwrap()), h_bootmgfw);
}

#[test]
fn packaging_steamos_systemd_units_match_generator_and_atomic_update_preservation_rules() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pkg_dir = repo_root.join("packaging/steamos");

    let socket_file = fs::read_to_string(pkg_dir.join("deckboot-helper.socket")).unwrap();
    let service_file = fs::read_to_string(pkg_dir.join("deckboot-helper.service")).unwrap();
    let guard_file = fs::read_to_string(pkg_dir.join("deckboot-guard.service")).unwrap();

    assert_eq!(socket_file, render_helper_socket_unit());
    assert_eq!(service_file, render_helper_service_unit());
    assert_eq!(guard_file, render_boot_guard_service_unit());

    // Verify SteamOS A/B preservation & security compliance
    assert!(socket_file.contains("ListenStream=/run/deckboot/helper.sock"));
    assert!(socket_file.contains("WantedBy=sockets.target"));

    assert!(service_file.contains("ExecStart=/opt/deckboot/deckboot-helper serve"));
    assert!(
        !service_file.contains("Requires=deckboot-helper.socket"),
        "socket removal would stop the serving process"
    );
    assert!(service_file.contains("User=root"));
    assert!(service_file.contains("Group=root"));
    assert!(!service_file.contains("/var/lib/deckboot"));
    assert!(!service_file.contains("/etc/polkit-1"));
    assert!(!service_file.contains("/home/deck"));

    assert!(guard_file.contains("ExecStart=/opt/deckboot/deckboot-helper boot-guard"));
    assert!(guard_file.contains("User=root"));
    assert!(guard_file.contains("WantedBy=multi-user.target"));
}

#[test]
fn ordinary_source_is_only_accepted_by_the_unprivileged_sandbox() {
    use deckboot_helper::{HostProbe, linux::SteamOsHostProbe};
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("untrusted.efi");
    let payload = minimal_valid_uefi_pe(b"user");
    fs::write(&source, &payload).unwrap();
    let path = source.to_str().unwrap();
    assert_eq!(
        SteamOsHostProbe::sandbox(tmp.path())
            .read_source_efi(path)
            .unwrap(),
        payload
    );
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        assert!(SteamOsHostProbe::live().read_source_efi(path).is_err());
    }
    let peer = deckboot_helper::PeerCredentials {
        uid: 1000,
        gid: 1000,
        supplementary_gids: vec![],
        pid: None,
    };
    let auth = deckboot_helper::PeerAuthPolicy::steamos_default();
    assert!(auth.authorize(&peer).is_ok());
    assert!(auth.authorize_install(&peer, 0).is_err());
    assert!(auth.authorize_install(&peer, 1000).is_ok());
    assert!(
        auth.authorize_install(&deckboot_helper::PeerCredentials { uid: 0, ..peer }, 0)
            .is_ok()
    );
}

#[test]
fn steamos_sandbox_source_requires_a_bounded_regular_file() {
    use deckboot_helper::{HostProbe, linux::SteamOsHostProbe};
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("staged.efi");
    let payload = minimal_valid_uefi_pe(b"source");
    fs::write(&source, &payload).unwrap();
    let probe = SteamOsHostProbe::sandbox(tmp.path());
    let read = || probe.read_source_efi(source.to_str().unwrap());
    assert_eq!(read().unwrap(), payload);
    assert!(probe.read_source_efi(tmp.path().to_str().unwrap()).is_err());
    let link = tmp.path().join("redirect.efi");
    std::os::unix::fs::symlink(&source, &link).unwrap();
    assert!(probe.read_source_efi(link.to_str().unwrap()).is_err());
    fs::File::create(&source)
        .unwrap()
        .set_len(deckboot_helper::MAX_EFI_BYTES as u64 + 1)
        .unwrap();
    assert!(read().is_err());
}
