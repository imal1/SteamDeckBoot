//! Pure `no_std + alloc` Boot-Loop Guard & interruptible auto-countdown decision engine (`#8`).
//!
//! Strictly operates on `\EFI\deckboot\state.bin` on the Host ESP via [`StateFileBackend`]
//! with **zero NVRAM writes** (ADR-0005, ADR-0007).

pub mod engine;
pub mod session;

pub use engine::{
    AutoBootCommitDecision, ManualBootPrepOutcome, StartupGuardDecision, StartupPauseCause,
    StateBackendError, StateFileBackend, StateFileRead, evaluate_startup_guard, prepare_auto_boot,
    prepare_manual_boot, record_sync_boot_failure_best_effort,
};
pub use session::{GuardedMenuStep, LoopGuardSession};
