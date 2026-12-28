//! Concrete Windows native (`windows-rs`) Privileged Helper platform adapters (ADR-0001, ADR-0003).

pub mod esp;
pub mod firmware;
pub mod privilege;
pub mod task_scheduler;
mod task_security;

use crate::fs_esp::FsEspBackend;
use crate::traits::HelperPlatform;

pub use crate::windows::esp::{PARTITION_SYSTEM_GUID, WindowsEspProbe};
pub use crate::windows::firmware::WindowsFirmwareBackend;
pub use crate::windows::privilege::{
    check_elevation_status, enable_system_environment_privilege, is_process_elevated,
    relaunch_elevated_uac,
};
pub use crate::windows::task_scheduler::WindowsTaskSchedulerBackend;

/// Complete Windows native [`HelperPlatform`] built purely on Win32 / Task Scheduler 2.0 COM APIs.
#[derive(Debug)]
pub struct WindowsPlatform {
    firmware: WindowsFirmwareBackend,
    esp: FsEspBackend,
    service: WindowsTaskSchedulerBackend,
    probe: WindowsEspProbe,
}

impl WindowsPlatform {
    /// Production Windows platform targeting live UEFI NVRAM, internal GPT Host ESP via
    /// `\\?\Volume{GUID}\`, `%ProgramData%\DeckBoot\`, and Task Scheduler `\DeckBoot\BootGuard`.
    #[must_use]
    pub fn live() -> Self {
        Self {
            firmware: WindowsFirmwareBackend::new(),
            esp: FsEspBackend::new(),
            service: WindowsTaskSchedulerBackend::live(),
            probe: WindowsEspProbe::new(),
        }
    }
}

impl Default for WindowsPlatform {
    fn default() -> Self {
        Self::live()
    }
}

impl HelperPlatform for WindowsPlatform {
    const GUARD_LOADER_PATH: Option<&'static str> =
        Some(crate::windows_logic::WINDOWS_LOADER_UEFI_PATH);
    type Firmware = WindowsFirmwareBackend;
    type Esp = FsEspBackend;
    type Service = WindowsTaskSchedulerBackend;
    type Probe = WindowsEspProbe;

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
