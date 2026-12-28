//! Pure `no_std` Boot-Loop Guard state machine and `StateFileBackend` abstraction.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use boot_config::{BootConfig, BootLoopState, BootLoopStateStatus, STATE_BIN_SIZE, StateBinError};

use crate::discovery::BootTarget;

/// Error raised while accessing `\EFI\deckboot\state.bin` on the Host ESP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateBackendError {
    /// Host ESP volume or file is write-protected / read-only.
    ReadOnly,
    /// Host ESP volume could not be resolved.
    NoEspVolume,
    /// Underlying filesystem or firmware I/O failure.
    Io(String),
}

impl fmt::Display for StateBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => write!(f, "Host ESP is read-only"),
            Self::NoEspVolume => write!(f, "Host ESP volume unavailable"),
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

/// Result of reading `\EFI\deckboot\state.bin` from the Host ESP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateFileRead {
    Missing,
    Present(Vec<u8>),
}

/// Host-ESP-only storage seam for `\EFI\deckboot\state.bin` (ADR-0007).
///
/// Deliberately contains **zero NVRAM operations** so Boot-Loop Guard never causes
/// motherboard NVRAM flash wear during routine automatic countdowns.
pub trait StateFileBackend {
    fn read_state_file(&mut self) -> Result<StateFileRead, StateBackendError>;
    fn write_state_file(&mut self, bytes: &[u8; STATE_BIN_SIZE]) -> Result<(), StateBackendError>;
}

/// Explains why Boot-Loop Guard stayed in the interactive menu instead of starting countdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupPauseCause {
    /// Caller supplied an explicit pause reason (e.g. synchronous LoadImage/StartImage error).
    ExternalPauseReason {
        reason: String,
    },
    /// Sustained/buffered input was detected immediately on menu entry.
    HeldInputAtStartup,
    /// Configured `timeout_secs == 0` permanently disables automatic countdown.
    TimeoutDisabled,
    /// Zero discoverable Boot Targets available to auto-boot.
    NoTargets,
    DefaultUnavailable,
    /// Previous automatic boot of a Boot-Guard-registered target never confirmed completion.
    PreviousUnconfirmedGuardedBoot {
        target_display: String,
        consecutive_unconfirmed: u32,
    },
    /// Previous boot already paused after a failure and has not yet been cleared.
    PreviouslyPausedAfterFailure {
        target_display: String,
        last_uefi_status: u32,
    },
    /// `\EFI\deckboot\state.bin` failed binary header/version/CRC-32/UTF-8 validation.
    CorruptStateFile {
        error: StateBinError,
    },
    /// Reading `\EFI\deckboot\state.bin` failed at the filesystem layer.
    StateReadError {
        error: StateBackendError,
    },
}

/// Startup decision returned by [`evaluate_startup_guard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupGuardDecision {
    /// Safe to start the interruptible auto-boot countdown.
    StartCountdown {
        timeout_secs: u16,
        base_state: BootLoopState,
    },
    /// Stay in the interactive menu with countdown paused.
    StayInMenu {
        pause_cause: StartupPauseCause,
        warning_banner: Option<String>,
        base_state: Option<BootLoopState>,
    },
}

impl StartupGuardDecision {
    /// Returns `true` when the persisted `state.bin` was corrupt on startup.
    #[must_use]
    pub const fn state_was_corrupt(&self) -> bool {
        matches!(
            self,
            Self::StayInMenu {
                pause_cause: StartupPauseCause::CorruptStateFile { .. },
                ..
            }
        )
    }

    /// Returns the last known valid [`BootLoopState`], if available.
    #[must_use]
    pub const fn base_state(&self) -> Option<&BootLoopState> {
        match self {
            Self::StartCountdown { base_state, .. } => Some(base_state),
            Self::StayInMenu { base_state, .. } => base_state.as_ref(),
        }
    }
}

/// Decision returned by [`prepare_auto_boot`] when countdown hits zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoBootCommitDecision {
    /// Safe to hand off control to the default Boot Target.
    ///
    /// `armed_state` is `Some` when the target is registered in `config.boot_guard_targets`
    /// and `PendingConfirm` was durably written to `\EFI\deckboot\state.bin`, or `None` for
    /// unguarded third-party targets (zero ESP writes).
    Proceed { armed_state: Option<BootLoopState> },
    /// Writing `state.bin` failed for a guarded target (e.g. read-only ESP); refuse blind
    /// auto-looping, pause countdown, and stay interactive for manual selection.
    PauseAndStayInMenu { reason: String },
}

/// Outcome of best-effort state cleanup prior to a manual user-confirmed boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualBootPrepOutcome {
    /// Cleared pending/paused/corrupt state back to `Idle` on the Host ESP.
    ClearedState(BootLoopState),
    /// Existing state was already clean; no ESP write needed.
    NoWriteNeeded,
    /// ESP write failed (e.g. read-only), safely ignored so manual boot is never blocked.
    IgnoredWriteFailure(StateBackendError),
}

/// Evaluates startup Boot-Loop Guard policy before enabling auto-countdown.
///
/// Precedence:
/// 1. Explicit external pause reason (e.g. returned from synchronous `StartImage` failure);
/// 2. Held/buffered input detected at boot entry (`initial_input_held == true`) for ANY target;
/// 3. `timeout_secs == 0` (permanent menu) or empty target list;
/// 4. `\EFI\deckboot\state.bin` inspection (missing/idle/confirmed -> countdown;
///    `PendingConfirm` with `FLAG_GUARDED_TARGET` -> pause + disarm to `PausedAfterFailure`;
///    `PausedAfterFailure` -> remain paused; corrupt/unreadable -> safe pause fallback).
pub fn evaluate_startup_guard<B: StateFileBackend>(
    backend: &mut B,
    config: &BootConfig,
    targets: &[BootTarget],
    initial_input_held: bool,
    external_pause_reason: Option<&str>,
) -> StartupGuardDecision {
    if let Some(reason) = external_pause_reason {
        let base_state = read_clean_state_best_effort(backend);
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::ExternalPauseReason {
                reason: String::from(reason),
            },
            warning_banner: Some(String::from(reason)),
            base_state,
        };
    }

    if initial_input_held {
        let base_state = read_clean_state_best_effort(backend);
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::HeldInputAtStartup,
            warning_banner: Some(String::from(
                "Auto-boot paused: held key/input detected at startup",
            )),
            base_state,
        };
    }

    if config.timeout_secs == 0 {
        let base_state = read_clean_state_best_effort(backend);
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::TimeoutDisabled,
            warning_banner: None,
            base_state,
        };
    }

    if targets.is_empty() {
        let base_state = read_clean_state_best_effort(backend);
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::NoTargets,
            warning_banner: None,
            base_state,
        };
    }

    if crate::menu::controller::resolve_default_index(Some(config), targets).is_none() {
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::DefaultUnavailable,
            warning_banner: Some(String::from(crate::menu::controller::DEFAULT_UNAVAILABLE)),
            base_state: read_clean_state_best_effort(backend),
        };
    }
    let raw_bytes = match backend.read_state_file() {
        Ok(StateFileRead::Missing) => {
            return StartupGuardDecision::StartCountdown {
                timeout_secs: config.timeout_secs,
                base_state: BootLoopState::idle(),
            };
        }
        Ok(StateFileRead::Present(bytes)) => bytes,
        Err(error) => {
            let banner =
                format!("Boot-Loop Guard paused auto-boot: state.bin unreadable ({error})");
            return StartupGuardDecision::StayInMenu {
                pause_cause: StartupPauseCause::StateReadError { error },
                warning_banner: Some(banner),
                base_state: None,
            };
        }
    };

    let state = match BootLoopState::decode(&raw_bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            let banner = format!("Boot-Loop Guard paused auto-boot: state.bin corrupt ({error})");
            return StartupGuardDecision::StayInMenu {
                pause_cause: StartupPauseCause::CorruptStateFile { error },
                warning_banner: Some(banner),
                base_state: None,
            };
        }
    };

    if state.is_pending_guarded_confirm() {
        let target_display = resolve_target_display(&state, targets);
        let consecutive_unconfirmed = state.consecutive_unconfirmed;
        let disarmed = state.disarm_after_pause();
        // Best-effort disarm write to Host ESP; even if read-only, we stay safely paused.
        let _ = backend.write_state_file(&disarmed.encode());
        let banner = format!("Auto-boot paused: {target_display} did not confirm last boot");
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::PreviousUnconfirmedGuardedBoot {
                target_display,
                consecutive_unconfirmed,
            },
            warning_banner: Some(banner),
            base_state: Some(disarmed),
        };
    }

    if matches!(state.status, BootLoopStateStatus::PausedAfterFailure) {
        let target_display = resolve_target_display(&state, targets);
        let last_uefi_status = state.last_uefi_status;
        let banner = if last_uefi_status != 0 {
            format!(
                "Boot-Loop Guard paused auto-boot: previous boot failure on {target_display} (0x{last_uefi_status:08X})"
            )
        } else {
            format!(
                "Boot-Loop Guard paused auto-boot: previous unconfirmed boot on {target_display}"
            )
        };
        return StartupGuardDecision::StayInMenu {
            pause_cause: StartupPauseCause::PreviouslyPausedAfterFailure {
                target_display,
                last_uefi_status,
            },
            warning_banner: Some(banner),
            base_state: Some(state),
        };
    }

    // Idle, Confirmed, or unguarded PendingConfirm -> normal auto-countdown proceeds.
    StartupGuardDecision::StartCountdown {
        timeout_secs: config.timeout_secs,
        base_state: state,
    }
}

/// Commits Boot-Loop Guard state immediately before an automatic countdown launch.
///
/// - Registered Boot Guard target (`config.is_boot_guard_target(&target.id)`): writes
///   128-byte `PendingConfirm` (`FLAG_GUARDED_TARGET | FLAG_AUTO_COUNTDOWN`) to Host ESP
///   `state.bin` (zero NVRAM writes). If writing fails (e.g. read-only ESP), pauses
///   countdown safely rather than risking an unguarded auto-boot loop.
/// - Unguarded third-party target: performs **zero ESP writes** and **zero NVRAM writes**,
///   preventing false pause traps on next boot (ADR-0007).
pub fn prepare_auto_boot<B: StateFileBackend>(
    backend: &mut B,
    config: &BootConfig,
    target: &BootTarget,
    use_bootnext: bool,
    base_state: Option<&BootLoopState>,
) -> AutoBootCommitDecision {
    if !config.is_boot_guard_target(&target.id) {
        return AutoBootCommitDecision::Proceed { armed_state: None };
    }

    let armed = base_state
        .cloned()
        .unwrap_or_default()
        .arm_for_guarded_auto_boot(&target.id, use_bootnext);
    let encoded = armed.encode();
    match backend.write_state_file(&encoded) {
        Ok(()) => AutoBootCommitDecision::Proceed {
            armed_state: Some(armed),
        },
        Err(err) => AutoBootCommitDecision::PauseAndStayInMenu {
            reason: format!(
                "Auto-boot paused: failed to write state.bin ({err}) - choose OS manually"
            ),
        },
    }
}

/// Performs best-effort state cleanup prior to a manual user-selected boot.
///
/// Clears any `PendingConfirm`, `PausedAfterFailure`, or corrupt `state.bin` back to `Idle`
/// when writable, and safely ignores write failures so manual booting is NEVER blocked.
pub fn prepare_manual_boot<B: StateFileBackend>(
    backend: &mut B,
    config: Option<&BootConfig>,
    target: &BootTarget,
    use_bootnext: bool,
    base_state: Option<&BootLoopState>,
    state_was_corrupt: bool,
) -> ManualBootPrepOutcome {
    let needs_clear = state_was_corrupt
        || base_state.is_some_and(|s| {
            matches!(
                s.status,
                BootLoopStateStatus::PendingConfirm | BootLoopStateStatus::PausedAfterFailure
            )
        });
    if !needs_clear {
        return ManualBootPrepOutcome::NoWriteNeeded;
    }

    let guarded = config.is_some_and(|c| c.is_boot_guard_target(&target.id));
    let cleared = base_state
        .cloned()
        .unwrap_or_default()
        .clear_for_manual_boot(&target.id, guarded, use_bootnext);
    match backend.write_state_file(&cleared.encode()) {
        Ok(()) => ManualBootPrepOutcome::ClearedState(cleared),
        Err(err) => ManualBootPrepOutcome::IgnoredWriteFailure(err),
    }
}

/// Best-effort records a synchronous UEFI launch failure (`LoadImage`/`StartImage`) when a
/// guarded target had just armed `PendingConfirm`, without trapping unguarded third-party OSes.
pub fn record_sync_boot_failure_best_effort<B: StateFileBackend>(
    backend: &mut B,
    target: &BootTarget,
    uefi_status_low32: u32,
    armed_state: Option<&BootLoopState>,
) -> Option<BootLoopState> {
    let prev = armed_state?;
    if !prev.is_guarded_target() {
        return None;
    }
    let failed = prev.record_sync_boot_failure(&target.id, uefi_status_low32);
    let _ = backend.write_state_file(&failed.encode());
    Some(failed)
}

fn read_clean_state_best_effort<B: StateFileBackend>(backend: &mut B) -> Option<BootLoopState> {
    match backend.read_state_file() {
        Ok(StateFileRead::Missing) => Some(BootLoopState::idle()),
        Ok(StateFileRead::Present(bytes)) => BootLoopState::decode(&bytes).ok(),
        Err(_) => None,
    }
}

fn resolve_target_display(state: &BootLoopState, targets: &[BootTarget]) -> String {
    if let Some(matched) = targets.iter().find(|t| state.matches_target_id(&t.id)) {
        return matched.label.clone();
    }
    let preview = state.target_id_preview();
    if !preview.is_empty() {
        return String::from(preview);
    }
    String::from("previous target")
}
