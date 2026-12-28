use boot_config::boot_option::EFI_VARIABLE_NON_VOLATILE;
use boot_config::{
    BootConfig, BootLoopState, BootLoopStateStatus, FLAG_AUTO_COUNTDOWN, FLAG_GUARDED_TARGET,
    LoadedConfig, STATE_BIN_SIZE,
};
use deckboot_efi::boot_exec::{
    BackendError, BootExecBackend, BootExecContext, ResetKind, execute_chainload,
};
use deckboot_efi::discovery::{
    BootTarget, DiscoveryReport, MediaKind, PartitionIdentity, ScanMode, TargetKind,
};
use deckboot_efi::loop_guard::{
    AutoBootCommitDecision, GuardedMenuStep, LoopGuardSession, ManualBootPrepOutcome,
    StartupGuardDecision, StartupPauseCause, StateBackendError, StateFileBackend, StateFileRead,
    evaluate_startup_guard, prepare_auto_boot, prepare_manual_boot,
    record_sync_boot_failure_best_effort,
};
use deckboot_efi::menu::{MenuController, MenuInputEvent};

struct MemoryStateBackend {
    bytes: Option<Vec<u8>>,
    read_only: bool,
    fail_read: bool,
    write_count: usize,
    read_count: usize,
}

impl MemoryStateBackend {
    fn missing() -> Self {
        Self {
            bytes: None,
            read_only: false,
            fail_read: false,
            write_count: 0,
            read_count: 0,
        }
    }

    fn with_bytes(bytes: Vec<u8>) -> Self {
        Self {
            bytes: Some(bytes),
            read_only: false,
            fail_read: false,
            write_count: 0,
            read_count: 0,
        }
    }
}

impl StateFileBackend for MemoryStateBackend {
    fn read_state_file(&mut self) -> Result<StateFileRead, StateBackendError> {
        self.read_count += 1;
        if self.fail_read {
            return Err(StateBackendError::Io(String::from(
                "simulated ESP read error",
            )));
        }
        match &self.bytes {
            Some(raw) => Ok(StateFileRead::Present(raw.clone())),
            None => Ok(StateFileRead::Missing),
        }
    }

    fn write_state_file(&mut self, bytes: &[u8; STATE_BIN_SIZE]) -> Result<(), StateBackendError> {
        if self.read_only {
            return Err(StateBackendError::ReadOnly);
        }
        self.write_count += 1;
        self.bytes = Some(bytes.to_vec());
        Ok(())
    }
}

fn make_target(id: &str, label: &str, kind: TargetKind, path: &str) -> BootTarget {
    BootTarget {
        id: String::from(id),
        label: String::from(label),
        detail: None,
        kind,
        media: MediaKind::Internal,
        file_path: String::from(path),
        canonical_path_key: path.to_ascii_uppercase(),
        partition: PartitionIdentity {
            volume_key: String::from("esp"),
            part_uuid: None,
            part_uuid_str: None,
            part_label: Some(String::from("esp")),
            partition_number: Some(1),
            partition_start: Some(2048),
            partition_size: Some(524_288),
            is_gpt: true,
            is_esp: true,
            device_path_bytes: Vec::new(),
            device_path_text: None,
        },
    }
}

fn sample_targets() -> Vec<BootTarget> {
    vec![
        make_target(
            "esp:\\EFI\\STEAMOS\\STEAMCL.EFI",
            "SteamOS",
            TargetKind::SteamOs,
            "\\EFI\\steamos\\steamcl.efi",
        ),
        make_target(
            "esp:\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI",
            "Windows Boot Manager",
            TargetKind::Windows,
            "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
        ),
    ]
}

#[test]
fn guarded_target_arms_state_bin_pauses_on_unconfirmed_reboot_and_resumes_after_os_confirm() {
    let targets = sample_targets();
    let cfg = BootConfig {
        default_target: Some(targets[0].id.clone()),
        timeout_secs: 3,
        boot_guard_targets: vec![targets[0].id.clone()],
        ..BootConfig::default()
    };
    let mut backend = MemoryStateBackend::missing();

    // Boot 1: missing state.bin -> clean countdown starts.
    let d1 = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    let base1 = match d1 {
        StartupGuardDecision::StartCountdown {
            timeout_secs,
            base_state,
        } => {
            assert_eq!(timeout_secs, 3);
            assert_eq!(base_state.status, BootLoopStateStatus::Idle);
            base_state
        }
        other => panic!("expected StartCountdown, got {other:?}"),
    };
    assert_eq!(backend.write_count, 0);

    // Countdown hits 0 for guarded SteamOS -> arms state.bin with PendingConfirm.
    let commit = prepare_auto_boot(&mut backend, &cfg, &targets[0], false, Some(&base1));
    let armed = match commit {
        AutoBootCommitDecision::Proceed {
            armed_state: Some(s),
        } => s,
        other => panic!("expected guarded Proceed with armed_state, got {other:?}"),
    };
    assert_eq!(backend.write_count, 1);
    assert_eq!(armed.status, BootLoopStateStatus::PendingConfirm);
    assert_eq!(armed.flags, FLAG_GUARDED_TARGET | FLAG_AUTO_COUNTDOWN);
    assert_eq!(armed.consecutive_unconfirmed, 1);
    let on_disk = BootLoopState::decode(backend.bytes.as_deref().unwrap()).unwrap();
    assert_eq!(on_disk, armed);

    // Boot 2: SteamOS crashed before OS Boot Guard could confirm -> Boot-Loop Guard pauses!
    let d2 = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    match d2 {
        StartupGuardDecision::StayInMenu {
            pause_cause:
                StartupPauseCause::PreviousUnconfirmedGuardedBoot {
                    target_display,
                    consecutive_unconfirmed,
                },
            warning_banner: Some(banner),
            base_state: Some(disarmed),
        } => {
            assert_eq!(target_display, "SteamOS");
            assert_eq!(consecutive_unconfirmed, 1);
            assert!(banner.contains("SteamOS"));
            assert!(boot_render::font::measure_text_width(&banner, 2) <= 1056);
            assert_eq!(disarmed.status, BootLoopStateStatus::PausedAfterFailure);
        }
        other => panic!("expected unconfirmed pause decision, got {other:?}"),
    }
    // Verify state.bin on ESP was disarmed to PausedAfterFailure.
    let disarmed_disk = BootLoopState::decode(backend.bytes.as_deref().unwrap()).unwrap();
    assert_eq!(
        disarmed_disk.status,
        BootLoopStateStatus::PausedAfterFailure
    );

    // Boot 3 (if user powered off without picking a working OS): stays safely paused.
    let d3 = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    assert!(matches!(
        d3,
        StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::PreviouslyPausedAfterFailure { .. },
            warning_banner: Some(_),
            ..
        }
    ));

    // OS Boot Guard (#11) confirms boot -> writes Confirmed state.bin -> next boot resumes countdown!
    let confirmed = armed.confirm_os_boot();
    backend.write_state_file(&confirmed.encode()).unwrap();
    let d4 = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    assert!(matches!(
        d4,
        StartupGuardDecision::StartCountdown {
            timeout_secs: 3,
            ..
        }
    ));
}

#[test]
fn unguarded_third_party_target_never_false_pauses_but_respects_held_key_at_startup() {
    let targets = sample_targets();
    let cfg = BootConfig {
        default_target: Some(targets[1].id.clone()), // Windows Boot Manager
        timeout_secs: 4,
        boot_guard_targets: vec![targets[0].id.clone()], // ONLY SteamOS is guarded
        ..BootConfig::default()
    };
    let mut backend = MemoryStateBackend::missing();

    // Boot 1: clean countdown starts for Windows.
    let d1 = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    let base = match d1 {
        StartupGuardDecision::StartCountdown { base_state, .. } => base_state,
        other => panic!("expected StartCountdown, got {other:?}"),
    };

    // Countdown hits 0 for unguarded Windows -> ZERO ESP writes, does NOT arm PendingConfirm.
    let commit = prepare_auto_boot(&mut backend, &cfg, &targets[1], false, Some(&base));
    assert_eq!(
        commit,
        AutoBootCommitDecision::Proceed { armed_state: None }
    );
    assert_eq!(backend.write_count, 0);
    assert!(backend.bytes.is_none());

    // Boot 2: Windows rebooted normally without Boot Guard -> NOT falsely paused!
    let d2 = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    assert!(matches!(
        d2,
        StartupGuardDecision::StartCountdown {
            timeout_secs: 4,
            ..
        }
    ));

    // Boot 3: User holds a key at boot entry -> pauses countdown immediately even for unguarded OS!
    let d3 = evaluate_startup_guard(&mut backend, &cfg, &targets, true, None);
    match d3 {
        StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::HeldInputAtStartup,
            warning_banner: Some(banner),
            ..
        } => {
            assert!(banner.to_ascii_lowercase().contains("held"));
        }
        other => panic!("expected HeldInputAtStartup pause, got {other:?}"),
    }
}

#[test]
fn corrupt_and_read_only_state_bin_safely_pause_auto_boot_without_blocking_manual_boot() {
    let targets = sample_targets();
    let cfg = BootConfig {
        default_target: Some(targets[0].id.clone()),
        timeout_secs: 3,
        boot_guard_targets: vec![targets[0].id.clone()],
        ..BootConfig::default()
    };

    // Case A: Corrupt state.bin bytes -> pauses countdown with warning, manual boot heals it.
    let mut corrupt_backend = MemoryStateBackend::with_bytes(vec![0xDE, 0xAD, 0xBE, 0xEF]);
    let d_corrupt = evaluate_startup_guard(&mut corrupt_backend, &cfg, &targets, false, None);
    assert!(matches!(
        d_corrupt,
        StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::CorruptStateFile { .. },
            warning_banner: Some(_),
            base_state: None,
        }
    ));
    let manual_healed = prepare_manual_boot(
        &mut corrupt_backend,
        Some(&cfg),
        &targets[1],
        false,
        None,
        true,
    );
    assert!(matches!(
        manual_healed,
        ManualBootPrepOutcome::ClearedState(s) if s.status == BootLoopStateStatus::Idle
    ));

    // Case B: Read-only ESP during guarded auto-boot -> refuses blind auto-loop & pauses safely.
    let mut ro_backend = MemoryStateBackend::missing();
    ro_backend.read_only = true;
    let commit_ro = prepare_auto_boot(&mut ro_backend, &cfg, &targets[0], false, None);
    assert!(matches!(
        commit_ro,
        AutoBootCommitDecision::PauseAndStayInMenu { .. }
    ));

    // Case C: Manual boot on read-only ESP with corrupt state still proceeds (ignores write error).
    let mut ro_corrupt = MemoryStateBackend::with_bytes(vec![0x00; 128]);
    ro_corrupt.read_only = true;
    let manual_ro =
        prepare_manual_boot(&mut ro_corrupt, Some(&cfg), &targets[0], false, None, true);
    assert_eq!(
        manual_ro,
        ManualBootPrepOutcome::IgnoredWriteFailure(StateBackendError::ReadOnly)
    );
}

#[test]
fn timeout_zero_stays_in_menu_permanently_without_warning_banner() {
    let targets = sample_targets();
    let cfg = BootConfig {
        default_target: Some(targets[0].id.clone()),
        timeout_secs: 0,
        boot_guard_targets: vec![targets[0].id.clone()],
        ..BootConfig::default()
    };
    let mut backend = MemoryStateBackend::missing();

    let decision = evaluate_startup_guard(&mut backend, &cfg, &targets, false, None);
    assert!(matches!(
        decision,
        StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::TimeoutDisabled,
            warning_banner: None,
            ..
        }
    ));
}

fn sample_report() -> DiscoveryReport {
    DiscoveryReport {
        scan_mode: ScanMode::Fast,
        connect_controller_invoked: false,
        connected_controller_count: 0,
        volumes_inspected: 1,
        volumes_excluded_ab_slot: 2,
        targets: sample_targets(),
        warnings: Vec::new(),
    }
}

#[test]
fn live_countdown_updates_banner_and_any_input_cancels_without_unwanted_boot() {
    let targets = sample_targets();
    let cfg = BootConfig {
        default_target: Some(targets[0].id.clone()),
        timeout_secs: 3,
        boot_guard_targets: vec![targets[0].id.clone()],
        ..BootConfig::default()
    };

    // Any input (even Confirm, ActivateIndex, EnterBios, MoveDown, CancelCountdown) cancels
    // active countdown immediately without executing an unwanted boot!
    for interrupting_event in [
        MenuInputEvent::CancelCountdown,
        MenuInputEvent::MoveDown,
        MenuInputEvent::MoveUp,
        MenuInputEvent::Confirm,
        MenuInputEvent::ActivateIndex(0),
        MenuInputEvent::EnterBios,
        MenuInputEvent::ToggleBootNext,
    ] {
        let mut backend = MemoryStateBackend::missing();
        let mut ctrl =
            MenuController::new(LoadedConfig::Graphical(cfg.clone()), sample_report(), true);
        let mut session = LoopGuardSession::new();
        let startup = session.apply_startup(&mut backend, &mut ctrl, false, None);
        assert!(matches!(
            startup,
            StartupGuardDecision::StartCountdown {
                timeout_secs: 3,
                ..
            }
        ));
        assert_eq!(ctrl.countdown_secs(), Some(3));
        assert!(
            ctrl.banner()
                .unwrap()
                .text
                .contains("Auto-booting SteamOS in 3s")
        );

        // Tick once: 3s -> 2s, live banner updates.
        assert_eq!(
            session.on_countdown_tick(&mut backend, &mut ctrl),
            GuardedMenuStep::Redraw
        );
        assert_eq!(ctrl.countdown_secs(), Some(2));
        assert!(
            ctrl.banner()
                .unwrap()
                .text
                .contains("Auto-booting SteamOS in 2s")
        );

        // Interrupting input cancels countdown without launching any boot target!
        let step = session.on_input(&mut backend, &mut ctrl, interrupting_event);
        assert!(
            !matches!(
                step,
                GuardedMenuStep::LaunchBootTarget { .. } | GuardedMenuStep::RequestBiosSetup
            ),
            "event {interrupting_event:?} must cancel countdown without launching boot/BIOS, got {step:?}"
        );
        assert_eq!(ctrl.countdown_secs(), None);
        assert_eq!(backend.write_count, 0);
        // Subsequent ticks do nothing.
        assert_eq!(
            session.on_countdown_tick(&mut backend, &mut ctrl),
            GuardedMenuStep::None
        );
    }
}

#[test]
fn loop_guard_session_handles_read_only_esp_fallback_and_manual_recovery() {
    let targets = sample_targets();
    let cfg = BootConfig {
        default_target: Some(targets[0].id.clone()),
        timeout_secs: 1,
        boot_guard_targets: vec![targets[0].id.clone()],
        ..BootConfig::default()
    };

    // Read-only ESP: countdown reaches 0 -> refuses blind auto-boot, pauses with warning banner.
    let mut ro_backend = MemoryStateBackend::missing();
    ro_backend.read_only = true;
    let mut ctrl = MenuController::new(LoadedConfig::Graphical(cfg.clone()), sample_report(), true);
    let mut session = LoopGuardSession::new();
    let startup = session.apply_startup(&mut ro_backend, &mut ctrl, false, None);
    assert!(matches!(
        startup,
        StartupGuardDecision::StartCountdown {
            timeout_secs: 1,
            ..
        }
    ));

    let step = session.on_countdown_tick(&mut ro_backend, &mut ctrl);
    assert_eq!(step, GuardedMenuStep::Redraw);
    assert_eq!(ctrl.countdown_secs(), None);
    assert!(ctrl.banner().unwrap().text.contains("state.bin"));

    // User manually confirms boot on the same read-only ESP -> allowed immediately!
    let manual = session.on_input(&mut ro_backend, &mut ctrl, MenuInputEvent::Confirm);
    match manual {
        GuardedMenuStep::LaunchBootTarget {
            target,
            triggered_by_countdown,
            armed_state,
            ..
        } => {
            assert_eq!(target.label, "SteamOS");
            assert!(!triggered_by_countdown);
            assert!(armed_state.is_none());
        }
        other => panic!("expected manual LaunchBootTarget on read-only ESP, got {other:?}"),
    }
}

#[test]
fn guarded_sync_boot_failure_records_status_while_unguarded_sync_failure_does_not_trap_next_boot() {
    let targets = sample_targets();
    let mut backend = MemoryStateBackend::missing();

    // Guarded armed state -> sync StartImage failure records PausedAfterFailure + status code.
    let armed = BootLoopState::idle().arm_for_guarded_auto_boot(&targets[0].id, false);
    let recorded =
        record_sync_boot_failure_best_effort(&mut backend, &targets[0], 0x0000_000E, Some(&armed));
    let failed = recorded.expect("guarded sync failure should record state");
    assert_eq!(failed.status, BootLoopStateStatus::PausedAfterFailure);
    assert_eq!(failed.last_uefi_status, 0x0000_000E);
    assert_eq!(backend.write_count, 1);

    // Unguarded boot (armed_state = None) -> zero state.bin writes so next boot is not trapped.
    let mut unguarded_backend = MemoryStateBackend::missing();
    let none_rec = record_sync_boot_failure_best_effort(
        &mut unguarded_backend,
        &targets[1],
        0x0000_000E,
        None,
    );
    assert!(none_rec.is_none());
    assert_eq!(unguarded_backend.write_count, 0);
}

#[derive(Default)]
struct RecordingNoNvramExecBackend {
    nvram_write_count: usize,
    volatile_write_count: usize,
    started_images: usize,
}

impl BootExecBackend for RecordingNoNvramExecBackend {
    type ImageHandle = u32;

    fn current_time_usec(&mut self) -> u64 {
        42_000
    }

    fn loader_device_part_uuid(&self) -> Option<String> {
        Some(String::from("10000000-0000-4000-8000-000000000001"))
    }

    fn disable_watchdog(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    fn build_target_device_path(
        &mut self,
        partition_device_path: &[u8],
        uefi_file_path: &str,
    ) -> Result<Vec<u8>, BackendError> {
        let mut out = partition_device_path.to_vec();
        out.extend_from_slice(uefi_file_path.as_bytes());
        Ok(out)
    }

    fn get_variable(
        &mut self,
        _vendor_guid: [u8; 16],
        _name: &str,
    ) -> Result<Option<(Vec<u8>, u32)>, BackendError> {
        Ok(None)
    }

    fn set_variable(
        &mut self,
        _vendor_guid: [u8; 16],
        _name: &str,
        attributes: u32,
        _data: &[u8],
    ) -> Result<(), BackendError> {
        if (attributes & EFI_VARIABLE_NON_VOLATILE) != 0 {
            self.nvram_write_count += 1;
        } else {
            self.volatile_write_count += 1;
        }
        Ok(())
    }

    fn delete_variable(&mut self, _vendor_guid: [u8; 16], _name: &str) -> Result<(), BackendError> {
        self.nvram_write_count += 1;
        Ok(())
    }

    fn list_variable_names(&mut self, _vendor_guid: [u8; 16]) -> Result<Vec<String>, BackendError> {
        Ok(Vec::new())
    }

    fn load_image_from_device_path(&mut self, _device_path: &[u8]) -> Result<u32, BackendError> {
        Ok(7)
    }

    fn start_image(&mut self, _handle: u32) -> Result<(), BackendError> {
        self.started_images += 1;
        Ok(())
    }

    fn unload_image(&mut self, _handle: u32) -> Result<(), BackendError> {
        Ok(())
    }

    fn reset_system(&mut self, _kind: ResetKind) -> Result<(), BackendError> {
        Ok(())
    }
}

#[test]
fn auto_countdown_guarded_launch_writes_esp_state_bin_only_with_zero_nvram_writes() {
    let mut report = sample_report();
    report.targets[0].partition.device_path_bytes =
        vec![0x04, 0x01, 0x2A, 0x00, 0x7F, 0xFF, 0x04, 0x00];
    let cfg = BootConfig {
        default_target: Some(report.targets[0].id.clone()),
        timeout_secs: 1,
        boot_guard_targets: vec![report.targets[0].id.clone()],
        ..BootConfig::default()
    };

    let mut state_backend = MemoryStateBackend::missing();
    let mut exec_backend = RecordingNoNvramExecBackend::default();
    let mut ctrl = MenuController::new(LoadedConfig::Graphical(cfg), report, true);
    let mut session = LoopGuardSession::new();
    let startup = session.apply_startup(&mut state_backend, &mut ctrl, false, None);
    assert!(matches!(
        startup,
        StartupGuardDecision::StartCountdown {
            timeout_secs: 1,
            ..
        }
    ));

    match session.on_countdown_tick(&mut state_backend, &mut ctrl) {
        GuardedMenuStep::LaunchBootTarget {
            target,
            use_bootnext,
            triggered_by_countdown,
            armed_state,
        } => {
            assert!(!use_bootnext);
            assert!(triggered_by_countdown);
            assert_eq!(
                armed_state.as_ref().map(|s| s.status),
                Some(BootLoopStateStatus::PendingConfirm)
            );
            assert_eq!(state_backend.write_count, 1);

            let ctx = BootExecContext::new("0.1.0", 1_000);
            execute_chainload(&mut exec_backend, &target, &ctx)
                .expect("guarded auto-boot chainload must succeed");
        }
        other => panic!("expected LaunchBootTarget at 0s, got {other:?}"),
    }

    // Hard ADR-0007 invariant: ZERO non-volatile NVRAM writes during auto-countdown boot!
    assert_eq!(exec_backend.nvram_write_count, 0);
    assert!(exec_backend.volatile_write_count > 0);
    assert_eq!(exec_backend.started_images, 1);
}

#[test]
fn startup_guard_keeps_missing_or_ambiguous_default_manual() {
    for key in ["absent", "Duplicate"] {
        let mut report = sample_report();
        for t in &mut report.targets {
            t.label = "Duplicate".into();
        }
        let cfg = BootConfig {
            default_target: Some(key.into()),
            timeout_secs: 1,
            ..Default::default()
        };
        let mut controller = MenuController::new(LoadedConfig::Graphical(cfg), report, true);
        let mut session = LoopGuardSession::new();
        let mut backend = MemoryStateBackend::missing();
        assert!(matches!(
            session.apply_startup(&mut backend, &mut controller, false, None),
            StartupGuardDecision::StayInMenu {
                warning_banner: Some(_),
                ..
            }
        ));
        assert_eq!(
            session.on_countdown_tick(&mut backend, &mut controller),
            GuardedMenuStep::None
        );
        assert!(matches!(
            session.on_input(&mut backend, &mut controller, MenuInputEvent::Confirm),
            GuardedMenuStep::LaunchBootTarget {
                triggered_by_countdown: false,
                ..
            }
        ));
    }
}
