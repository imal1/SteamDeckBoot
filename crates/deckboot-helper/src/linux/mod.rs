pub mod efivarfs;
pub mod esp;
pub mod systemd;
pub mod varlink;

use std::fs;
use std::path::{Path, PathBuf};

use crate::fs_esp::FsEspBackend;
use crate::model::HelperError;
use crate::traits::HelperPlatform;

pub use crate::linux::efivarfs::{DEFAULT_EFIVARS_DIR, EfivarfsBackend};
pub use crate::linux::esp::SteamOsHostProbe;
pub use crate::linux::systemd::{
    SteamOsServiceBackend, render_boot_guard_service_unit, render_helper_service_unit,
    render_helper_socket_unit,
};
pub use crate::linux::varlink::{
    DeckBootVarlinkService, HelperVarlinkInterface, VarlinkHelperError, adopt_listener_from_fd,
    adopt_systemd_socket, bind_unix_listener, serve_varlink_until_signal,
    serve_varlink_with_shutdown,
};

/// Isolated directory layout for unprivileged testing and smoke verification (`--sandbox-root`).
#[derive(Clone, Debug)]
pub struct SandboxConfig {
    root: PathBuf,
}

impl SandboxConfig {
    #[must_use]
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn efivars_dir(&self) -> PathBuf {
        self.root.join("efivars")
    }

    #[must_use]
    pub fn esp_dir(&self) -> PathBuf {
        self.root.join("esp")
    }

    #[must_use]
    pub fn opt_dir(&self) -> PathBuf {
        self.root.join("opt/deckboot")
    }

    #[must_use]
    pub fn systemd_dir(&self) -> PathBuf {
        self.root.join("etc/systemd/system")
    }

    /// Creates the base sandbox directories (`efivars`, `esp`, `opt/deckboot`, `etc/systemd/system`).
    pub fn ensure_base_dirs(&self) -> Result<(), HelperError> {
        for dir in [
            self.efivars_dir(),
            self.esp_dir(),
            self.opt_dir(),
            self.systemd_dir(),
        ] {
            fs::create_dir_all(&dir).map_err(|e| HelperError::StorageIo {
                detail: format!("failed to create sandbox dir {}: {e}", dir.display()),
            })?;
        }
        Ok(())
    }
}

/// Complete SteamOS Linux [`HelperPlatform`] implementation (live or sandboxed).
#[derive(Clone, Debug)]
pub struct SteamOsPlatform {
    firmware: EfivarfsBackend,
    esp: FsEspBackend,
    service: SteamOsServiceBackend,
    probe: SteamOsHostProbe,
}

impl SteamOsPlatform {
    /// Production SteamOS platform targeting real `/sys/firmware/efi/efivars`, `/esp`,
    /// `/opt/deckboot`, and `/etc/systemd/system`.
    #[must_use]
    pub fn live() -> Self {
        Self {
            firmware: EfivarfsBackend::system_default(),
            esp: FsEspBackend::new(),
            service: SteamOsServiceBackend::live(),
            probe: SteamOsHostProbe::live(),
        }
    }

    /// Fully isolated sandbox platform for unprivileged tests and `varlinkctl` smoke checks.
    #[must_use]
    pub fn sandbox(sandbox: SandboxConfig) -> Self {
        Self {
            firmware: EfivarfsBackend::new(sandbox.efivars_dir()),
            esp: FsEspBackend::new(),
            service: SteamOsServiceBackend::sandbox(sandbox.opt_dir(), sandbox.systemd_dir()),
            probe: SteamOsHostProbe::sandbox(sandbox.root()),
        }
    }
}

impl HelperPlatform for SteamOsPlatform {
    const GUARD_LOADER_PATH: Option<&'static str> = Some(crate::STEAMOS_LOADER_UEFI_PATH);
    type Firmware = EfivarfsBackend;
    type Esp = FsEspBackend;
    type Service = SteamOsServiceBackend;
    type Probe = SteamOsHostProbe;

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
