#![cfg(target_os = "linux")]

use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EFI_VARIABLE_VOLATILE_BS_RT,
    EfiLoadOption, append_file_path_node_bytes, encode_boot_order, format_boot_var_name,
};
use deckboot_helper::linux::{
    DeckBootVarlinkService, SandboxConfig, SteamOsPlatform, adopt_listener_from_fd,
    bind_unix_listener, serve_varlink_with_shutdown,
};
use deckboot_helper::{HelperCore, PeerAuthPolicy, build_gpt_hd_device_path, sha256_hex};
use tempfile::TempDir;
use tokio::sync::oneshot;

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

fn write_efivar(dir: &Path, guid: &str, name: &str, attrs: u32, payload: &[u8]) {
    let mut bytes = Vec::with_capacity(4 + payload.len());
    bytes.extend_from_slice(&attrs.to_le_bytes());
    bytes.extend_from_slice(payload);
    fs::write(dir.join(format!("{name}-{guid}")), bytes).unwrap();
}

fn seed_sandbox(tmp: &Path) -> (SandboxConfig, std::path::PathBuf) {
    let sandbox = SandboxConfig::from_root(tmp);
    sandbox.ensure_base_dirs().unwrap();

    let esp = sandbox.esp_dir();
    fs::create_dir_all(esp.join("EFI/BOOT")).unwrap();
    fs::create_dir_all(esp.join("EFI/steamos")).unwrap();
    fs::write(esp.join("EFI/BOOT/BOOTX64.EFI"), b"UNMODIFIED_BOOTX64").unwrap();
    fs::write(
        esp.join("EFI/steamos/steamcl.efi"),
        minimal_valid_uefi_pe(b"UNMODIFIED_STEAMCL"),
    )
    .unwrap();

    write_efivar(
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
    write_efivar(
        &sandbox.efivars_dir(),
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x0001),
        EFI_VARIABLE_NV_BS_RT,
        &steam_opt.encode().unwrap(),
    );
    write_efivar(
        &sandbox.efivars_dir(),
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        &encode_boot_order(&[0x0001]),
    );

    let staged = tmp.join("deckboot.efi");
    fs::write(&staged, minimal_valid_uefi_pe(b"VARLINK_TEST_EFI")).unwrap();
    (sandbox, staged)
}

fn run_varlinkctl(args: &[&str]) -> std::process::Output {
    Command::new("/usr/bin/varlinkctl")
        .args(args)
        .output()
        .expect("execute /usr/bin/varlinkctl")
}

#[test]
fn varlink_server_introspection_and_lifecycle_round_trip_with_varlinkctl() {
    let tmp = TempDir::new().unwrap();
    let (sandbox, staged_efi) = seed_sandbox(tmp.path());
    let sock_path = tmp.path().join("helper.sock");
    let sock_addr = format!("unix:{}", sock_path.display());

    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let core = Arc::new(HelperCore::new(SteamOsPlatform::sandbox(sandbox.clone())));
    let service = DeckBootVarlinkService::new(core, PeerAuthPolicy::new([uid], []));

    let (tx, rx) = oneshot::channel::<()>();
    let sock_for_thread = sock_path.clone();
    let server_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = bind_unix_listener(&sock_for_thread).unwrap();
            serve_varlink_with_shutdown(listener, service, None, async move {
                let _ = rx.await;
            })
            .await
            .unwrap();
        });
    });

    // Wait briefly until socket exists
    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(sock_path.exists(), "varlink socket was not created");

    // 1. varlinkctl info
    let info = run_varlinkctl(&["info", &sock_addr]);
    assert!(
        info.status.success(),
        "varlinkctl info failed: {}",
        String::from_utf8_lossy(&info.stderr)
    );
    let info_out = String::from_utf8_lossy(&info.stdout);
    assert!(info_out.contains("io.deckboot.Helper"), "info: {info_out}");

    // 2. varlinkctl introspect io.deckboot.Helper
    let intro = run_varlinkctl(&["introspect", &sock_addr, "io.deckboot.Helper"]);
    assert!(
        intro.status.success(),
        "varlinkctl introspect failed: {}",
        String::from_utf8_lossy(&intro.stderr)
    );
    let intro_out = String::from_utf8_lossy(&intro.stdout);
    for method in [
        "GetStatus",
        "RunPreflight",
        "Install",
        "Uninstall",
        "SetBootGuard",
        "WriteConfig",
    ] {
        assert!(
            intro_out.contains(method),
            "IDL missing method {method}:\n{intro_out}"
        );
    }

    // 3. RunPreflight
    let preflight = run_varlinkctl(&["call", &sock_addr, "io.deckboot.Helper.RunPreflight", "{}"]);
    assert!(
        preflight.status.success(),
        "RunPreflight failed: {}",
        String::from_utf8_lossy(&preflight.stderr)
    );
    let pf_json: serde_json::Value = serde_json::from_slice(&preflight.stdout).unwrap();
    assert_eq!(pf_json["ok"], true);
    assert_eq!(pf_json["secure_boot_state"], "disabled");

    // 4. Install
    let install_args = serde_json::json!({
        "efi_source_path": staged_efi.to_string_lossy(),
        "enable_boot_guard": true
    })
    .to_string();
    let install = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.Install",
        &install_args,
    ]);
    assert!(
        install.status.success(),
        "Install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let ins_json: serde_json::Value = serde_json::from_slice(&install.stdout).unwrap();
    assert_eq!(ins_json["boot_guard_enabled"], true);
    assert_eq!(ins_json["boot_order"][1], 1);

    // 5. WriteConfig
    let cfg_args = serde_json::json!({
        "toml_content": "schema_version = 1\ntimeout_secs = 7\n"
    })
    .to_string();
    let write_cfg = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.WriteConfig",
        &cfg_args,
    ]);
    assert!(
        write_cfg.status.success(),
        "WriteConfig failed: {}",
        String::from_utf8_lossy(&write_cfg.stderr)
    );

    // 6. SetBootGuard -> false
    let guard = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.SetBootGuard",
        "{\"enabled\":false}",
    ]);
    assert!(
        guard.status.success(),
        "SetBootGuard failed: {}",
        String::from_utf8_lossy(&guard.stderr)
    );
    let guard_json: serde_json::Value = serde_json::from_slice(&guard.stdout).unwrap();
    assert_eq!(guard_json["enabled"], false);

    // 7. GetStatus confirms installed == true, boot_guard_enabled == false
    let status = run_varlinkctl(&["call", &sock_addr, "io.deckboot.Helper.GetStatus", "{}"]);
    assert!(status.status.success());
    let st_json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(st_json["installed"], true);
    assert_eq!(st_json["boot_guard_enabled"], false);

    // 8. Uninstall
    let uninstall = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.Uninstall",
        "{\"keep_snapshots\":true}",
    ]);
    assert!(
        uninstall.status.success(),
        "Uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let un_json: serde_json::Value = serde_json::from_slice(&uninstall.stdout).unwrap();
    assert_eq!(un_json["restored_boot_order"], serde_json::json!([1]));
    assert_eq!(un_json["removed_esp_dir"], true);

    // Zero-overwrite check on native OS files
    assert_eq!(
        sha256_hex(&fs::read(sandbox.esp_dir().join("EFI/BOOT/BOOTX64.EFI")).unwrap()),
        sha256_hex(b"UNMODIFIED_BOOTX64")
    );
    assert_eq!(
        sha256_hex(&fs::read(sandbox.esp_dir().join("EFI/steamos/steamcl.efi")).unwrap()),
        sha256_hex(&minimal_valid_uefi_pe(b"UNMODIFIED_STEAMCL"))
    );

    // The complete reply and audit must survive self-uninstall without an external signal.
    for _ in 0..100 {
        if server_thread.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        server_thread.is_finished(),
        "uninstalled service remained available"
    );
    let _ = tx.send(());
    server_thread.join().unwrap();
}

#[test]
fn varlink_server_denies_unauthorized_peer_via_so_peercred() {
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // Test only meaningful when running unprivileged (standard CI/dev user).
        return;
    }

    let tmp = TempDir::new().unwrap();
    let (sandbox, _) = seed_sandbox(tmp.path());
    let sock_path = tmp.path().join("restricted.sock");
    let sock_addr = format!("unix:{}", sock_path.display());

    let core = Arc::new(HelperCore::new(SteamOsPlatform::sandbox(sandbox)));
    // Policy allows ONLY root (uid 0) -> current non-root caller MUST be denied via SO_PEERCRED!
    let service = DeckBootVarlinkService::new(core, PeerAuthPolicy::root_only());

    let (tx, rx) = oneshot::channel::<()>();
    let sock_for_thread = sock_path.clone();
    let server_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = bind_unix_listener(&sock_for_thread).unwrap();
            serve_varlink_with_shutdown(
                listener,
                service,
                Some(Duration::from_millis(1600)),
                async move {
                    let _ = rx.await;
                },
            )
            .await
            .unwrap();
        });
    });

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let denied = run_varlinkctl(&["call", &sock_addr, "io.deckboot.Helper.GetStatus", "{}"]);
    assert!(
        !denied.status.success(),
        "expected SO_PEERCRED denial, but call succeeded: {}",
        String::from_utf8_lossy(&denied.stdout)
    );
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        stderr.contains("PermissionDenied") || stderr.contains("Permission denied"),
        "expected PermissionDenied error from varlinkctl, got: {stderr}"
    );

    std::thread::sleep(Duration::from_millis(900));
    // Also verify the exact Varlink wire error identifier directly over the Unix stream socket.
    {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(&sock_path).unwrap();
        stream
            .write_all(b"{\"method\":\"io.deckboot.Helper.GetStatus\",\"parameters\":{}}\0")
            .unwrap();
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while stream.read_exact(&mut byte).is_ok() && byte[0] != 0 {
            buf.push(byte[0]);
        }
        let wire: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(wire["error"], "org.varlink.service.PermissionDenied");
    }

    for _ in 0..120 {
        if server_thread.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        server_thread.is_finished(),
        "denied calls extended service lifetime"
    );
    let _ = tx.send(());
    server_thread.join().unwrap();
}

#[test]
fn systemd_socket_activation_adopts_unix_stream_fd_and_idle_timeout_exits() {
    let tmp = TempDir::new().unwrap();
    let (sandbox, _) = seed_sandbox(tmp.path());
    let sock_path = tmp.path().join("activated.sock");
    let sock_addr = format!("unix:{}", sock_path.display());

    // Pre-bind Unix socket as systemd would before passing fd 3
    let std_listener = StdUnixListener::bind(&sock_path).unwrap();
    let owned_fd: OwnedFd = std_listener.into();

    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let core = Arc::new(HelperCore::new(SteamOsPlatform::sandbox(sandbox)));
    let service = DeckBootVarlinkService::new(core, PeerAuthPolicy::new([uid], []));

    let started = Instant::now();
    let server_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = adopt_listener_from_fd(owned_fd).unwrap();
            // Short idle timeout: server handles one request then exits cleanly on idle!
            serve_varlink_with_shutdown(
                listener,
                service,
                Some(Duration::from_millis(250)),
                std::future::pending::<()>(),
            )
            .await
            .unwrap();
        });
    });

    let status = run_varlinkctl(&["call", &sock_addr, "io.deckboot.Helper.GetStatus", "{}"]);
    assert!(
        status.status.success(),
        "socket-activated GetStatus failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    server_thread.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "idle shutdown took too long: {:?}",
        started.elapsed()
    );
}

#[test]
fn varlink_server_diagnostics_boot_guard_repair_snapshots_and_audit_via_varlinkctl() {
    let tmp = TempDir::new().unwrap();
    let (sandbox, staged_efi) = seed_sandbox(tmp.path());
    // Seed valid PE32+ steamcl.efi so RepairSteamOsEntry can verify and restore SteamOS entry
    fs::write(
        sandbox.esp_dir().join("EFI/steamos/steamcl.efi"),
        minimal_valid_uefi_pe(b"STEAMCL_VARLINK"),
    )
    .unwrap();
    let sock_path = tmp.path().join("t11.sock");
    let sock_addr = format!("unix:{}", sock_path.display());

    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let core = Arc::new(HelperCore::new(SteamOsPlatform::sandbox(sandbox.clone())));
    let service = DeckBootVarlinkService::new(core, PeerAuthPolicy::new([uid], []));

    let (tx, rx) = oneshot::channel::<()>();
    let sock_for_thread = sock_path.clone();
    let server_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = bind_unix_listener(&sock_for_thread).unwrap();
            serve_varlink_with_shutdown(listener, service, None, async move {
                let _ = rx.await;
            })
            .await
            .unwrap();
        });
    });

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // 1. Introspection lists all 7 new whitelisted methods
    let intro = run_varlinkctl(&["introspect", &sock_addr, "io.deckboot.Helper"]);
    assert!(intro.status.success());
    let intro_out = String::from_utf8_lossy(&intro.stdout);
    for method in [
        "RunDiagnostics",
        "RunBootGuard",
        "RepairSteamOsEntry",
        "CreateSnapshot",
        "ListSnapshots",
        "RollbackSnapshot",
        "ReadAuditLog",
    ] {
        assert!(
            intro_out.contains(method),
            "IDL missing method {method}:\n{intro_out}"
        );
    }

    // 2. Install & write initial config
    let install_args = serde_json::json!({
        "efi_source_path": staged_efi.to_string_lossy(),
        "enable_boot_guard": true,
        "initial_config_toml": "schema_version = 1\ntimeout_secs = 5\n"
    })
    .to_string();
    assert!(
        run_varlinkctl(&[
            "call",
            &sock_addr,
            "io.deckboot.Helper.Install",
            &install_args,
        ])
        .status
        .success()
    );

    // 3. CreateSnapshot + ListSnapshots
    let created = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.CreateSnapshot",
        "{\"reason\":\"varlink-test\"}",
    ]);
    assert!(
        created.status.success(),
        "CreateSnapshot failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let snap_json: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let snap_id = snap_json["snapshot_id"].as_str().unwrap().to_string();

    let listed = run_varlinkctl(&["call", &sock_addr, "io.deckboot.Helper.ListSnapshots", "{}"]);
    assert!(listed.status.success());
    let list_json: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(list_json["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(list_json["snapshots"][0]["snapshot_id"], snap_id);

    // 4. Hijack BootOrder & delete SteamOS entry -> RunDiagnostics detects both with proper risk
    let _ = fs::remove_file(
        sandbox
            .efivars_dir()
            .join(format!("Boot0001-{EFI_GLOBAL_VARIABLE_GUID_STR}")),
    );
    write_efivar(
        &sandbox.efivars_dir(),
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        &encode_boot_order(&[]),
    );
    let diag = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.RunDiagnostics",
        "{}",
    ]);
    assert!(diag.status.success());
    let diag_json: serde_json::Value = serde_json::from_slice(&diag.stdout).unwrap();
    assert_eq!(diag_json["healthy"], false);

    // 5. The installed guard confirms the target ID that UEFI would arm.
    let target = r"e612f95e-1111-4222-8333-444455556666:\EFI\STEAMOS\STEAMCL.EFI";
    let state_path = sandbox.esp_dir().join("EFI/deckboot/state.bin");
    let pending = boot_config::BootLoopState::idle().arm_for_guarded_auto_boot(target, false);
    fs::write(&state_path, pending.encode()).unwrap();
    write_efivar(
        &sandbox.efivars_dir(),
        boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        boot_config::handoff::DECKBOOT_VAR_TARGET_ID,
        EFI_VARIABLE_VOLATILE_BS_RT,
        &boot_config::boot_option::encode_utf16le_nul(target),
    );
    write_efivar(
        &sandbox.efivars_dir(),
        boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        boot_config::handoff::DECKBOOT_VAR_SOURCE,
        EFI_VARIABLE_VOLATILE_BS_RT,
        &boot_config::boot_option::encode_utf16le_nul("chainload"),
    );
    let bg = run_varlinkctl(&["call", &sock_addr, "io.deckboot.Helper.RunBootGuard", "{}"]);
    assert!(
        bg.status.success(),
        "RunBootGuard failed: {}",
        String::from_utf8_lossy(&bg.stderr)
    );
    let bg_json: serde_json::Value = serde_json::from_slice(&bg.stdout).unwrap();
    assert_eq!(bg_json["executed"], true);
    assert_eq!(bg_json["state_bin_confirmed"], true);
    assert_eq!(
        boot_config::BootLoopState::decode(&fs::read(state_path).unwrap())
            .unwrap()
            .status,
        boot_config::BootLoopStateStatus::Confirmed,
    );
    assert!(bg_json["diagnostics"]["steamos_boot_num"].is_null());

    // 6. RepairSteamOsEntry: unconfirmed fails, confirmed succeeds
    let repair_denied = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.RepairSteamOsEntry",
        "{\"confirmed\":false}",
    ]);
    assert!(!repair_denied.status.success());

    let repair_ok = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.RepairSteamOsEntry",
        "{\"confirmed\":true}",
    ]);
    assert!(
        repair_ok.status.success(),
        "RepairSteamOsEntry failed: {}",
        String::from_utf8_lossy(&repair_ok.stderr)
    );

    // 7. Mutate config then RollbackSnapshot (confirmed=true) restores original config
    assert!(
        run_varlinkctl(&[
            "call",
            &sock_addr,
            "io.deckboot.Helper.WriteConfig",
            "{\"toml_content\":\"schema_version = 1\\ntimeout_secs = 20\\n\"}",
        ])
        .status
        .success()
    );
    let denied = serde_json::json!({ "snapshot_id": snap_id, "confirmed": false }).to_string();
    assert!(
        !run_varlinkctl(&[
            "call",
            &sock_addr,
            "io.deckboot.Helper.RollbackSnapshot",
            &denied
        ])
        .status
        .success()
    );
    let rb_req = serde_json::json!({ "snapshot_id": snap_id, "confirmed": true }).to_string();
    let rb = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.RollbackSnapshot",
        &rb_req,
    ]);
    assert!(
        rb.status.success(),
        "RollbackSnapshot failed: {}",
        String::from_utf8_lossy(&rb.stderr)
    );
    let restored_cfg =
        fs::read_to_string(sandbox.esp_dir().join("EFI/deckboot/deckboot.toml")).unwrap();
    assert!(restored_cfg.contains("timeout_secs = 5"), "{restored_cfg}");

    // 8. ReadAuditLog returns structured audit entries
    let audit = run_varlinkctl(&[
        "call",
        &sock_addr,
        "io.deckboot.Helper.ReadAuditLog",
        "{\"limit\":10}",
    ]);
    assert!(
        audit.status.success(),
        "ReadAuditLog failed: {}",
        String::from_utf8_lossy(&audit.stderr)
    );
    let audit_json: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
    assert!(audit_json["records"].as_array().unwrap().len() >= 5);

    let _ = tx.send(());
    server_thread.join().unwrap();
}
