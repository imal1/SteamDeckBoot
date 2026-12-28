use std::ffi::CString;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{
    BootGuardReport, DeployedServiceInfo, HelperError, RemovedServiceInfo, STEAMOS_HELPER_SOCKET,
    STEAMOS_OPT_DIR, STEAMOS_SYSTEMD_DIR, UNIT_BOOT_GUARD_SERVICE, UNIT_HELPER_SERVICE,
    UNIT_HELPER_SOCKET,
};
use crate::traits::ServiceBackend;

/// Renders the canonical `deckboot-helper.socket` unit file compliant with SteamOS A/B
/// atomic updates (`/etc/systemd/system/*.socket` is natively preserved by RAUC).
#[must_use]
pub fn render_helper_socket_unit() -> String {
    format!(
        "[Unit]\n\
Description=DeckBoot Privileged Helper Varlink Socket\n\
Documentation=https://github.com/imal1/SteamDeckBoot\n\
\n\
[Socket]\n\
ListenStream={STEAMOS_HELPER_SOCKET}\n\
RuntimeDirectory=deckboot\n\
RuntimeDirectoryMode=0755\n\
SocketUser=root\n\
SocketGroup=root\n\
SocketMode=0666\n\
Accept=no\n\
\n\
[Install]\n\
WantedBy=sockets.target\n"
    )
}

/// Renders the canonical `deckboot-helper.service` unit file running root-owned binary from
/// persistent `/opt/deckboot/deckboot-helper` with idle shutdown.
#[must_use]
pub fn render_helper_service_unit() -> String {
    format!(
        "[Unit]\n\
Description=DeckBoot Privileged Helper Service (Varlink)\n\
Documentation=https://github.com/imal1/SteamDeckBoot\n\
Wants={UNIT_HELPER_SOCKET}\n\
After=local-fs.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={STEAMOS_OPT_DIR}/deckboot-helper serve --idle-timeout-secs 60\n\
User=root\n\
Group=root\n\
PrivateTmp=yes\n\
PrivateNetwork=yes\n\
ProtectHome=yes\n\
NoNewPrivileges=yes\n\
RestrictAddressFamilies=AF_UNIX\n\
CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_OVERRIDE CAP_LINUX_IMMUTABLE CAP_CHOWN CAP_FOWNER\n\
\n\
[Install]\n\
Also={UNIT_HELPER_SOCKET}\n"
    )
}

/// Renders the canonical optional `deckboot-guard.service` Boot Guard oneshot unit file.
#[must_use]
pub fn render_boot_guard_service_unit() -> String {
    format!(
        "[Unit]\n\
Description=DeckBoot Boot Guard (Optional Entry Self-Heal)\n\
Documentation=https://github.com/imal1/SteamDeckBoot\n\
After=local-fs.target esp.mount\n\
\n\
[Service]\n\
Type=oneshot\n\
ExecStart={STEAMOS_OPT_DIR}/deckboot-helper boot-guard\n\
User=root\n\
Group=root\n\
PrivateTmp=yes\n\
PrivateNetwork=yes\n\
ProtectHome=yes\n\
NoNewPrivileges=yes\n\
\n\
[Install]\n\
WantedBy=multi-user.target\n"
    )
}

/// SteamOS systemd & `/opt/deckboot/` deployment backend.
#[derive(Clone, Debug)]
pub struct SteamOsServiceBackend {
    opt_dir: PathBuf,
    systemd_dir: PathBuf,
    manage_live_systemd: bool,
}

impl SteamOsServiceBackend {
    #[must_use]
    pub fn live() -> Self {
        Self {
            opt_dir: PathBuf::from(STEAMOS_OPT_DIR),
            systemd_dir: PathBuf::from(STEAMOS_SYSTEMD_DIR),
            manage_live_systemd: true,
        }
    }

    #[must_use]
    pub fn sandbox(opt_dir: PathBuf, systemd_dir: PathBuf) -> Self {
        Self {
            opt_dir,
            systemd_dir,
            manage_live_systemd: false,
        }
    }

    fn guard_wants_link(&self) -> PathBuf {
        self.systemd_dir
            .join("multi-user.target.wants")
            .join(UNIT_BOOT_GUARD_SERVICE)
    }

    fn socket_wants_link(&self) -> PathBuf {
        self.systemd_dir
            .join("sockets.target.wants")
            .join(UNIT_HELPER_SOCKET)
    }

    fn run_systemctl(&self, args: &[&str]) -> Result<(), HelperError> {
        if !self.manage_live_systemd {
            return Ok(());
        }
        let status =
            Command::new("systemctl")
                .args(args)
                .status()
                .map_err(|e| HelperError::ServiceIo {
                    detail: format!("failed to run systemctl {}: {e}", args.join(" ")),
                })?;
        if !status.success() {
            return Err(HelperError::ServiceIo {
                detail: format!("systemctl {} exited with status {}", args.join(" "), status),
            });
        }
        Ok(())
    }
}

impl ServiceBackend for SteamOsServiceBackend {
    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError> {
        // 1. Deploy /opt/deckboot/ (0755 root:root) with 0700 state/ and snapshots/
        fs::create_dir_all(&self.opt_dir).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to create {}: {e}", self.opt_dir.display()),
        })?;
        set_mode_and_root_owner(&self.opt_dir, 0o755)?;

        let state_dir = self.opt_dir.join("state");
        let snapshots_dir = self.opt_dir.join("snapshots");
        fs::create_dir_all(&state_dir).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to create {}: {e}", state_dir.display()),
        })?;
        set_mode_and_root_owner(&state_dir, 0o700)?;
        fs::create_dir_all(&snapshots_dir).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to create {}: {e}", snapshots_dir.display()),
        })?;
        set_mode_and_root_owner(&snapshots_dir, 0o700)?;

        // Copy current executable into /opt/deckboot/deckboot-helper (skip if already identical path)
        let target_bin = self.opt_dir.join("deckboot-helper");
        let current_exe = std::env::current_exe().map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to locate current helper binary: {e}"),
        })?;
        let same_path = fs::canonicalize(&current_exe)
            .ok()
            .zip(fs::canonicalize(&target_bin).ok())
            .is_some_and(|(a, b)| a == b);
        if !same_path {
            let tmp_bin = self
                .opt_dir
                .join(format!(".deckboot-helper.tmp.{}", std::process::id()));
            fs::copy(&current_exe, &tmp_bin).map_err(|e| HelperError::ServiceIo {
                detail: format!(
                    "failed to copy helper binary {} -> {}: {e}",
                    current_exe.display(),
                    tmp_bin.display()
                ),
            })?;
            set_mode_and_root_owner(&tmp_bin, 0o755)?;
            fs::rename(&tmp_bin, &target_bin).map_err(|e| HelperError::ServiceIo {
                detail: format!("failed to install {}: {e}", target_bin.display()),
            })?;
        }
        set_mode_and_root_owner(&target_bin, 0o755)?;

        // 2. Write systemd unit files in /etc/systemd/system/ (preserved by SteamOS RAUC)
        fs::create_dir_all(&self.systemd_dir).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to create {}: {e}", self.systemd_dir.display()),
        })?;

        let socket_path = self.systemd_dir.join(UNIT_HELPER_SOCKET);
        let service_path = self.systemd_dir.join(UNIT_HELPER_SERVICE);
        let guard_path = self.systemd_dir.join(UNIT_BOOT_GUARD_SERVICE);

        write_unit_file(&socket_path, &render_helper_socket_unit())?;
        write_unit_file(&service_path, &render_helper_service_unit())?;
        write_unit_file(&guard_path, &render_boot_guard_service_unit())?;

        // 3. Enable socket unit via sockets.target.wants symlink
        ensure_wants_symlink(&self.socket_wants_link(), &socket_path)?;

        // 4. Enable/disable optional boot guard unit
        if enable_boot_guard {
            ensure_wants_symlink(&self.guard_wants_link(), &guard_path)?;
        } else {
            remove_if_exists(&self.guard_wants_link())?;
        }

        if self.manage_live_systemd {
            self.run_systemctl(&["daemon-reload"])?;
            self.run_systemctl(&["enable", "--now", UNIT_HELPER_SOCKET])?;
            if enable_boot_guard {
                self.run_systemctl(&["enable", UNIT_BOOT_GUARD_SERVICE])?;
            } else {
                self.run_systemctl(&["disable", "--now", UNIT_BOOT_GUARD_SERVICE])?;
            }
        }

        Ok(DeployedServiceInfo {
            helper_dir: self.opt_dir.to_string_lossy().into_owned(),
            units: vec![
                UNIT_HELPER_SOCKET.to_string(),
                UNIT_HELPER_SERVICE.to_string(),
                UNIT_BOOT_GUARD_SERVICE.to_string(),
            ],
            boot_guard_enabled: enable_boot_guard,
        })
    }

    fn set_boot_guard_enabled(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        let guard_path = self.systemd_dir.join(UNIT_BOOT_GUARD_SERVICE);
        if enabled {
            if !guard_path.exists() {
                fs::create_dir_all(&self.systemd_dir).map_err(|e| HelperError::ServiceIo {
                    detail: format!("failed to create {}: {e}", self.systemd_dir.display()),
                })?;
                write_unit_file(&guard_path, &render_boot_guard_service_unit())?;
            }
            ensure_wants_symlink(&self.guard_wants_link(), &guard_path)?;
            if self.manage_live_systemd {
                self.run_systemctl(&["daemon-reload"])?;
                self.run_systemctl(&["enable", UNIT_BOOT_GUARD_SERVICE])?;
            }
        } else {
            if self.manage_live_systemd
                && guard_path
                    .try_exists()
                    .map_err(|e| HelperError::ServiceIo {
                        detail: format!("cannot inspect {}: {e}", guard_path.display()),
                    })?
            {
                self.run_systemctl(&["disable", "--now", UNIT_BOOT_GUARD_SERVICE])?;
            }
            remove_if_exists(&self.guard_wants_link())?;
        }

        Ok(BootGuardReport {
            config_synced: false,
            warning: None,
            enabled,
            unit_name: UNIT_BOOT_GUARD_SERVICE.to_string(),
        })
    }

    fn is_boot_guard_enabled(&self) -> Result<bool, HelperError> {
        match self.guard_wants_link().symlink_metadata() {
            Ok(metadata) => Ok(metadata.file_type().is_symlink()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(HelperError::ServiceIo {
                detail: format!("cannot check Boot Guard status: {err}"),
            }),
        }
    }

    fn remove_service_and_helper(
        &self,
        keep_snapshots: bool,
    ) -> Result<RemovedServiceInfo, HelperError> {
        if self.manage_live_systemd {
            // With Wants= the socket can be disabled without terminating our
            // current Varlink call. The serving process exits after flushing its reply.
            for unit in [UNIT_BOOT_GUARD_SERVICE, UNIT_HELPER_SOCKET] {
                if self
                    .systemd_dir
                    .join(unit)
                    .try_exists()
                    .map_err(|e| HelperError::ServiceIo {
                        detail: format!("cannot inspect {unit}: {e}"),
                    })?
                {
                    self.run_systemctl(&["disable", "--now", unit])?;
                }
            }
        }

        remove_if_exists(&self.guard_wants_link())?;
        remove_if_exists(&self.socket_wants_link())?;

        let mut removed_units = Vec::new();
        for unit in [
            UNIT_BOOT_GUARD_SERVICE,
            UNIT_HELPER_SOCKET,
            UNIT_HELPER_SERVICE,
        ] {
            let path = self.systemd_dir.join(unit);
            if remove_if_exists(&path)? {
                removed_units.push(unit.to_string());
            }
        }

        if self.manage_live_systemd {
            self.run_systemctl(&["daemon-reload"])?;
        }

        let snapshots_dir = self.opt_dir.join("snapshots");
        let (removed_helper_dir, snapshots_preserved) = if keep_snapshots && snapshots_dir.exists()
        {
            remove_if_exists(&self.opt_dir.join("deckboot-helper"))?;
            let state_dir = self.opt_dir.join("state");
            if state_dir.exists() {
                fs::remove_dir_all(&state_dir).map_err(|e| HelperError::ServiceIo {
                    detail: format!("failed to remove {}: {e}", state_dir.display()),
                })?;
            }
            (false, true)
        } else if self.opt_dir.exists() {
            fs::remove_dir_all(&self.opt_dir).map_err(|e| HelperError::ServiceIo {
                detail: format!("failed to remove {}: {e}", self.opt_dir.display()),
            })?;
            (true, false)
        } else {
            (false, false)
        };

        Ok(RemovedServiceInfo {
            cleanup_pending_reboot: false,
            removed_units,
            removed_helper_dir,
            snapshots_preserved,
        })
    }

    fn state_dir(&self) -> Option<PathBuf> {
        Some(self.opt_dir.join("state"))
    }

    fn audit_dir(&self) -> Option<PathBuf> {
        if self.manage_live_systemd {
            Some(PathBuf::from("/var/log/deckboot"))
        } else {
            Some(self.opt_dir.with_file_name("deckboot-audit"))
        }
    }

    fn snapshots_dir(&self) -> Option<PathBuf> {
        Some(self.opt_dir.join("snapshots"))
    }
}

fn write_unit_file(path: &Path, content: &str) -> Result<(), HelperError> {
    fs::write(path, content).map_err(|e| HelperError::ServiceIo {
        detail: format!("failed to write unit {}: {e}", path.display()),
    })?;
    set_mode_and_root_owner(path, 0o644)
}

fn ensure_wants_symlink(link_path: &Path, target: &Path) -> Result<(), HelperError> {
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to create {}: {e}", parent.display()),
        })?;
    }
    if link_path.symlink_metadata().is_ok() {
        fs::remove_file(link_path).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to replace symlink {}: {e}", link_path.display()),
        })?;
    }
    symlink(target, link_path).map_err(|e| HelperError::ServiceIo {
        detail: format!(
            "failed to create symlink {} -> {}: {e}",
            link_path.display(),
            target.display()
        ),
    })?;
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<bool, HelperError> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            fs::remove_file(path).map_err(|e| HelperError::ServiceIo {
                detail: format!("failed to remove {}: {e}", path.display()),
            })?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(HelperError::ServiceIo {
            detail: format!("failed to inspect {}: {e}", path.display()),
        }),
    }
}

fn set_mode_and_root_owner(path: &Path, mode: u32) -> Result<(), HelperError> {
    fs::set_permissions(path, Permissions::from_mode(mode)).map_err(|e| {
        HelperError::ServiceIo {
            detail: format!("failed to chmod {:04o} on {}: {e}", mode, path.display()),
        }
    })?;
    // SAFETY: `geteuid` has no preconditions and never fails.
    if unsafe { libc::geteuid() } == 0 {
        let c_path =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| HelperError::ServiceIo {
                detail: format!("interior NUL in path: {}", path.display()),
            })?;
        // SAFETY: `c_path` is a valid NUL-terminated path and uid/gid 0:0 is root:root.
        let rc = unsafe { libc::chown(c_path.as_ptr(), 0, 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(HelperError::ServiceIo {
                detail: format!("chown root:root on {} failed: {err}", path.display()),
            });
        }
    }
    Ok(())
}
