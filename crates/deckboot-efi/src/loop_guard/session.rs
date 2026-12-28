//! Pure `no_std` session bridge connecting [`MenuController`] with [`StateFileBackend`]
//! and Boot-Loop Guard startup/auto-commit/manual-recovery policies (`#8`).

use alloc::boxed::Box;
use alloc::string::String;

use boot_config::BootLoopState;

use crate::discovery::BootTarget;
use crate::loop_guard::engine::{
    AutoBootCommitDecision, StartupGuardDecision, StartupPauseCause, StateFileBackend,
    evaluate_startup_guard, prepare_auto_boot, prepare_manual_boot,
};
use crate::menu::{MenuAction, MenuController, MenuInputEvent};

/// High-level action produced by [`LoopGuardSession`] for the UEFI runtime event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardedMenuStep {
    None,
    Redraw,
    RequestDeepScan,
    RequestBiosSetup,
    LaunchBootTarget {
        target: Box<BootTarget>,
        use_bootnext: bool,
        triggered_by_countdown: bool,
        armed_state: Option<BootLoopState>,
    },
}

/// Stateful Boot-Loop Guard session coordinator driving a [`MenuController`].
#[derive(Debug, Clone, Default)]
pub struct LoopGuardSession {
    base_state: Option<BootLoopState>,
    state_was_corrupt: bool,
}

impl LoopGuardSession {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            base_state: None,
            state_was_corrupt: false,
        }
    }

    #[must_use]
    pub const fn base_state(&self) -> Option<&BootLoopState> {
        self.base_state.as_ref()
    }

    #[must_use]
    pub const fn state_was_corrupt(&self) -> bool {
        self.state_was_corrupt
    }

    /// Evaluates startup Boot-Loop Guard rules against `backend` and applies the decision
    /// directly onto `controller` (arming countdown or pausing with a clear warning banner).
    pub fn apply_startup<B: StateFileBackend>(
        &mut self,
        backend: &mut B,
        controller: &mut MenuController,
        initial_input_held: bool,
        external_pause_reason: Option<&str>,
    ) -> StartupGuardDecision {
        // Never enable auto-countdown in ADR-0006 ASCII emergency mode.
        let Some(cfg) = controller.config().cloned() else {
            controller.disable_countdown();
            self.base_state = None;
            self.state_was_corrupt = false;
            return StartupGuardDecision::StayInMenu {
                pause_cause: StartupPauseCause::ExternalPauseReason {
                    reason: String::from("ASCII emergency fallback mode"),
                },
                warning_banner: None,
                base_state: None,
            };
        };

        if controller.is_emergency_ascii() {
            controller.disable_countdown();
            self.base_state = None;
            self.state_was_corrupt = false;
            return StartupGuardDecision::StayInMenu {
                pause_cause: StartupPauseCause::ExternalPauseReason {
                    reason: String::from("ASCII emergency fallback mode"),
                },
                warning_banner: None,
                base_state: None,
            };
        }

        let decision = evaluate_startup_guard(
            backend,
            &cfg,
            controller.targets(),
            initial_input_held,
            external_pause_reason,
        );

        self.state_was_corrupt = decision.state_was_corrupt();
        self.base_state = decision.base_state().cloned();

        match &decision {
            StartupGuardDecision::StartCountdown { timeout_secs, .. } => {
                controller.set_countdown_secs(Some(*timeout_secs));
            }
            StartupGuardDecision::StayInMenu { warning_banner, .. } => {
                if let Some(banner) = warning_banner {
                    controller.pause_countdown(banner.clone());
                } else {
                    controller.disable_countdown();
                }
            }
        }

        decision
    }

    /// Handles a single normalized input event through `controller`.
    ///
    /// When the user manually confirms a Boot Target, performs best-effort `state.bin` cleanup
    /// (ignoring read-only/write errors so manual boot is never blocked).
    pub fn on_input<B: StateFileBackend>(
        &mut self,
        backend: &mut B,
        controller: &mut MenuController,
        event: MenuInputEvent,
    ) -> GuardedMenuStep {
        match controller.handle_input(event) {
            MenuAction::None => GuardedMenuStep::None,
            MenuAction::Redraw => GuardedMenuStep::Redraw,
            MenuAction::RequestDeepScan => GuardedMenuStep::RequestDeepScan,
            MenuAction::RequestBiosSetup => GuardedMenuStep::RequestBiosSetup,
            MenuAction::BootTarget {
                target,
                use_bootnext,
            } => {
                let _ = prepare_manual_boot(
                    backend,
                    controller.config(),
                    &target,
                    use_bootnext,
                    self.base_state.as_ref(),
                    self.state_was_corrupt,
                );
                GuardedMenuStep::LaunchBootTarget {
                    target,
                    use_bootnext,
                    triggered_by_countdown: false,
                    armed_state: None,
                }
            }
        }
    }

    /// Advances the auto-boot countdown by 1 real second.
    ///
    /// When the timer expires, commits Boot-Loop Guard state via [`prepare_auto_boot`]:
    /// - Guarded targets write `PendingConfirm` to Host ESP `state.bin` (zero NVRAM writes);
    ///   if writing fails (e.g. read-only ESP), safely pauses countdown and stays in menu.
    /// - Unguarded third-party targets proceed directly with zero ESP/NVRAM writes.
    pub fn on_countdown_tick<B: StateFileBackend>(
        &mut self,
        backend: &mut B,
        controller: &mut MenuController,
    ) -> GuardedMenuStep {
        match controller.tick_countdown_second() {
            MenuAction::None => GuardedMenuStep::None,
            MenuAction::Redraw => GuardedMenuStep::Redraw,
            MenuAction::RequestDeepScan => GuardedMenuStep::RequestDeepScan,
            MenuAction::RequestBiosSetup => GuardedMenuStep::RequestBiosSetup,
            MenuAction::BootTarget {
                target,
                use_bootnext,
            } => {
                let Some(cfg) = controller.config().cloned() else {
                    controller.disable_countdown();
                    return GuardedMenuStep::Redraw;
                };
                match prepare_auto_boot(
                    backend,
                    &cfg,
                    &target,
                    use_bootnext,
                    self.base_state.as_ref(),
                ) {
                    AutoBootCommitDecision::Proceed { armed_state } => {
                        if let Some(ref armed) = armed_state {
                            self.base_state = Some(armed.clone());
                        }
                        GuardedMenuStep::LaunchBootTarget {
                            target,
                            use_bootnext,
                            triggered_by_countdown: true,
                            armed_state,
                        }
                    }
                    AutoBootCommitDecision::PauseAndStayInMenu { reason } => {
                        controller.pause_countdown(reason);
                        GuardedMenuStep::Redraw
                    }
                }
            }
        }
    }
}
