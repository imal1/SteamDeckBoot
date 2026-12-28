use std::fs;
use std::future::Future;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use zlink::connection::{PeerInfo, socket::FetchPeerCredentials};
use zlink::tokio::unix::Listener as ZlinkUnixListener;
use zlink::{ReplyError, Server, interface, introspect, varlink_service};

use crate::audit::AuditLogReport;
use crate::auth::{PeerAuthPolicy, PeerCredentials};
use crate::boot_guard::{BootGuardRunReport, RepairSteamOsReport};
use crate::diagnostics::DiagnosticsReport;
use crate::model::{
    BootGuardReport, HelperError, HelperStatus, InstallReport, InstallRequest, PreflightReport,
    UninstallReport, UninstallRequest, WriteConfigReport,
};
use crate::snapshots::{RollbackSnapshotReport, SnapshotListReport, SnapshotSummary};
use crate::traits::HelperDispatch;

/// First file descriptor passed by systemd socket activation (`SD_LISTEN_FDS_START`).
const SD_LISTEN_FDS_START: i32 = 3;

/// Typed Varlink error enum exposed by `io.deckboot.Helper`.
#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "io.deckboot.Helper")]
pub enum VarlinkHelperError {
    SecureBootEnabled {
        detail: String,
    },
    SecureBootUnknown {
        detail: String,
    },
    HostEspInvalid {
        detail: String,
    },
    EspInsufficientSpace {
        available_bytes: u64,
        required_bytes: u64,
    },
    InvalidEfiImage {
        detail: String,
    },
    InvalidConfig {
        detail: String,
    },
    NoNativeBootEntry {
        detail: String,
    },
    NotInstalled {
        detail: String,
    },
    FirmwareIo {
        detail: String,
    },
    StorageIo {
        detail: String,
    },
    ServiceIo {
        detail: String,
    },
    IntegrityMismatch {
        detail: String,
    },
    ConfirmationRequired {
        detail: String,
    },
    SteamosLoaderInvalid {
        detail: String,
    },
    SnapshotNotFound {
        snapshot_id: String,
    },
    SnapshotCorrupted {
        snapshot_id: String,
        detail: String,
    },
    #[zlink(varlink_service)]
    Service(varlink_service::Error<'static>),
}

impl From<HelperError> for VarlinkHelperError {
    fn from(err: HelperError) -> Self {
        match err {
            HelperError::SecureBootEnabled { detail } => Self::SecureBootEnabled { detail },
            HelperError::SecureBootUnknown { detail } => Self::SecureBootUnknown { detail },
            HelperError::HostEspInvalid { detail } => Self::HostEspInvalid { detail },
            HelperError::EspInsufficientSpace {
                available_bytes,
                required_bytes,
            } => Self::EspInsufficientSpace {
                available_bytes,
                required_bytes,
            },
            HelperError::InvalidEfiImage { detail } => Self::InvalidEfiImage { detail },
            HelperError::InvalidConfig { detail } => Self::InvalidConfig { detail },
            HelperError::NoNativeBootEntry { detail } => Self::NoNativeBootEntry { detail },
            HelperError::PermissionDenied { .. } => {
                Self::Service(varlink_service::Error::PermissionDenied)
            }
            HelperError::NotInstalled { detail } => Self::NotInstalled { detail },
            HelperError::FirmwareIo { detail } => Self::FirmwareIo { detail },
            HelperError::StorageIo { detail } => Self::StorageIo { detail },
            HelperError::ServiceIo { detail } => Self::ServiceIo { detail },
            HelperError::IntegrityMismatch { detail } => Self::IntegrityMismatch { detail },
            HelperError::ConfirmationRequired { detail } => Self::ConfirmationRequired { detail },
            HelperError::SteamosLoaderInvalid { detail } => Self::SteamosLoaderInvalid { detail },
            HelperError::SnapshotNotFound { snapshot_id } => Self::SnapshotNotFound { snapshot_id },
            HelperError::SnapshotCorrupted {
                snapshot_id,
                detail,
            } => Self::SnapshotCorrupted {
                snapshot_id,
                detail,
            },
        }
    }
}

/// Shared idle activity tracker updated only by authorized calls.
#[derive(Clone, Debug)]
struct ActivityTracker {
    started: Instant,
    last_touch_ms: Arc<AtomicU64>,
    uninstalled: Arc<tokio::sync::Notify>,
}

impl ActivityTracker {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last_touch_ms: Arc::new(AtomicU64::new(0)),
            uninstalled: Arc::default(),
        }
    }

    fn touch(&self) {
        let elapsed_ms = self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        self.last_touch_ms.store(elapsed_ms, Ordering::Relaxed);
    }

    fn idle_duration(&self) -> Duration {
        let now_ms = self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        let last_ms = self.last_touch_ms.load(Ordering::Relaxed);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }
}

/// Strictly whitelisted `io.deckboot.Helper` Varlink interface implementation.
pub struct HelperVarlinkInterface {
    core: Arc<dyn HelperDispatch>,
    auth: PeerAuthPolicy,
    activity: ActivityTracker,
}

impl HelperVarlinkInterface {
    #[must_use]
    pub fn new(core: Arc<dyn HelperDispatch>, auth: PeerAuthPolicy) -> Self {
        Self {
            core,
            auth,
            activity: ActivityTracker::new(),
        }
    }

    async fn authorize_peer<Sock>(
        &self,
        peer: &mut PeerInfo<'_, Sock>,
        selecting_source: bool,
    ) -> Result<(), VarlinkHelperError>
    where
        Sock: zlink::connection::Socket,
        Sock::ReadHalf: FetchPeerCredentials,
    {
        let raw = peer
            .credentials()
            .await
            .map_err(|_| varlink_service::Error::PermissionDenied)?;
        let creds = PeerCredentials {
            uid: raw.unix_user_id().as_raw(),
            gid: raw.unix_primary_group_id().as_raw(),
            supplementary_gids: raw
                .unix_supplementary_group_ids()
                .iter()
                .map(|g| g.as_raw())
                .collect(),
            pid: raw.process_id().map(|p| p.as_raw()),
        };
        if selecting_source {
            // SAFETY: geteuid has no preconditions. Peer UID comes from SO_PEERCRED.
            self.auth
                .authorize_install(&creds, unsafe { libc::geteuid() })?;
        } else {
            self.auth.authorize(&creds)?;
        }
        self.activity.touch();
        Ok(())
    }
}

/// Whitelisted DeckBoot Privileged Helper Varlink interface (`io.deckboot.Helper`).
#[interface("io.deckboot.Helper")]
impl<Sock> HelperVarlinkInterface
where
    Sock: zlink::connection::Socket,
    Sock::ReadHalf: FetchPeerCredentials,
{
    /// Reports helper version, Secure Boot state, Host ESP, install state, BootOrder, and handoff metadata.
    async fn get_status(
        &self,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<HelperStatus, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core.status().map_err(VarlinkHelperError::from)
    }

    /// Runs strict preflight checks (Secure Boot == 0, genuine Host ESP, free space, native boot entries).
    async fn run_preflight(
        &self,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<PreflightReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core.preflight().map_err(VarlinkHelperError::from)
    }

    /// Performs zero-overwrite DeckBoot installation onto the validated Host ESP.
    async fn install(
        &self,
        efi_source_path: String,
        enable_boot_guard: bool,
        initial_config_toml: Option<String>,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<InstallReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, true).await?;
        self.core
            .install(InstallRequest {
                efi_source_path,
                enable_boot_guard,
                initial_config_toml,
            })
            .map_err(VarlinkHelperError::from)
    }

    /// Performs safe uninstall: restores valid native BootOrder before removing DeckBoot entries/files.
    async fn uninstall(
        &self,
        keep_snapshots: bool,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<UninstallReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        let report = self.core.uninstall(UninstallRequest { keep_snapshots })?;
        // run_until checks the signal between calls, after queuing this reply.
        self.activity.uninstalled.notify_one();
        Ok(report)
    }

    /// Enables or disables the optional Boot Guard service without modifying other OS boot entries.
    async fn set_boot_guard(
        &self,
        enabled: bool,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<BootGuardReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .set_boot_guard(enabled)
            .map_err(VarlinkHelperError::from)
    }

    /// Atomically validates and writes `<host_esp>/EFI/deckboot/deckboot.toml`.
    async fn write_config(
        &self,
        toml_content: String,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<WriteConfigReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .write_config(&toml_content)
            .map_err(VarlinkHelperError::from)
    }

    /// Runs read-only EFI Health Diagnostics (3 low-risk auto-healable + 5 high-risk confirmation-required + handoff).
    async fn run_diagnostics(
        &self,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<DiagnosticsReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .run_diagnostics()
            .map_err(VarlinkHelperError::from)
    }

    /// Runs the Silent Boot Guard self-healing engine (confirms state.bin + heals only low-risk own-entry items).
    async fn run_boot_guard(
        &self,
        force: Option<bool>,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<BootGuardRunReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .run_boot_guard(force.unwrap_or(false))
            .map_err(VarlinkHelperError::from)
    }

    /// Confirmed one-click repair restoring the SteamOS `steamcl.efi` Firmware Boot Entry (zero `.efi` overwrite).
    async fn repair_steam_os_entry(
        &self,
        confirmed: bool,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<RepairSteamOsReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .repair_steamos_entry(confirmed)
            .map_err(VarlinkHelperError::from)
    }

    /// Atomically creates a lightweight Boot Snapshot (NVRAM + `deckboot.toml` + `prev.efi` + SHA-256 manifest).
    async fn create_snapshot(
        &self,
        reason: Option<String>,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<SnapshotSummary, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .create_snapshot(reason)
            .map_err(VarlinkHelperError::from)
    }

    /// Lists committed Boot Snapshots (strictly ignoring incomplete `.tmp-*` crash-leftover directories).
    async fn list_snapshots(
        &self,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<SnapshotListReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core.list_snapshots().map_err(VarlinkHelperError::from)
    }

    /// Atomically rolls back `prev.efi`, `deckboot.toml`, and `DeckBoot` NVRAM from a verified Boot Snapshot.
    async fn rollback_snapshot(
        &self,
        snapshot_id: String,
        confirmed: bool,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<RollbackSnapshotReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .rollback_snapshot(&snapshot_id, confirmed)
            .map_err(VarlinkHelperError::from)
    }

    /// Reads structured JSONL audit records from `<state_dir>/audit.jsonl`.
    async fn read_audit_log(
        &self,
        limit: Option<u32>,
        #[zlink(peer_info)] mut peer: PeerInfo<'_, Sock>,
    ) -> Result<AuditLogReport, VarlinkHelperError> {
        self.authorize_peer(&mut peer, false).await?;
        self.core
            .read_audit_log(limit)
            .map_err(VarlinkHelperError::from)
    }
}

/// Top-level Varlink service exposing `io.deckboot.Helper` and automatic
/// `org.varlink.service.{GetInfo, GetInterfaceDescription}` introspection.
#[derive(zlink::Service)]
#[zlink(
    vendor = "DeckBoot",
    product = "DeckBoot Privileged Helper",
    version = env!("CARGO_PKG_VERSION"),
    url = "https://github.com/imal1/SteamDeckBoot"
)]
pub struct DeckBootVarlinkService(pub HelperVarlinkInterface);

impl DeckBootVarlinkService {
    #[must_use]
    pub fn new(core: Arc<dyn HelperDispatch>, auth: PeerAuthPolicy) -> Self {
        Self(HelperVarlinkInterface::new(core, auth))
    }

    fn activity(&self) -> ActivityTracker {
        self.0.activity.clone()
    }
}

/// Adopts a systemd socket-activated listening descriptor (`LISTEN_PID` / `LISTEN_FDS` / fd 3).
/// Returns `Ok(None)` when not launched via systemd socket activation.
pub fn adopt_systemd_socket() -> Result<Option<ZlinkUnixListener>, HelperError> {
    let Ok(pid_raw) = std::env::var("LISTEN_PID") else {
        return Ok(None);
    };
    let Ok(fds_raw) = std::env::var("LISTEN_FDS") else {
        return Ok(None);
    };

    let expected_pid = std::process::id();
    let parsed_pid = pid_raw.trim().parse::<u32>().ok();
    let parsed_fds = fds_raw.trim().parse::<u32>().ok();

    // Always consume systemd activation environment variables so child processes do not inherit them.
    // SAFETY: Called during single-threaded helper startup before spawning worker tasks.
    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }

    if parsed_pid != Some(expected_pid) {
        return Ok(None);
    }
    if parsed_fds.unwrap_or(0) < 1 {
        return Err(HelperError::ServiceIo {
            detail: format!("LISTEN_FDS={fds_raw} is invalid for socket activation"),
        });
    }

    // SAFETY: Systemd guarantees fd 3 (`SD_LISTEN_FDS_START`) is open when `LISTEN_PID == getpid()`
    // and `LISTEN_FDS >= 1`. `adopt_listener_from_fd` validates AF_UNIX/SOCK_STREAM before wrapping.
    let fd = unsafe { OwnedFd::from_raw_fd(SD_LISTEN_FDS_START) };
    adopt_listener_from_fd(fd).map(Some)
}

/// Validates that `fd` is an open `AF_UNIX` `SOCK_STREAM` socket, sets `FD_CLOEXEC`,
/// and converts it into a [`ZlinkUnixListener`].
pub fn adopt_listener_from_fd(fd: OwnedFd) -> Result<ZlinkUnixListener, HelperError> {
    let raw = fd.as_raw_fd();

    let mut domain: libc::c_int = 0;
    let mut domain_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `getsockopt` writes a `c_int` into `domain`.
    let rc_dom = unsafe {
        libc::getsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_DOMAIN,
            (&raw mut domain).cast::<libc::c_void>(),
            &raw mut domain_len,
        )
    };
    if rc_dom != 0 || domain != libc::AF_UNIX {
        return Err(HelperError::ServiceIo {
            detail: format!(
                "adopted fd {raw} is not an AF_UNIX socket (rc={rc_dom}, domain={domain})"
            ),
        });
    }

    let mut sock_type: libc::c_int = 0;
    let mut type_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `getsockopt` writes a `c_int` into `sock_type`.
    let rc_type = unsafe {
        libc::getsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut sock_type).cast::<libc::c_void>(),
            &raw mut type_len,
        )
    };
    if rc_type != 0 || sock_type != libc::SOCK_STREAM {
        return Err(HelperError::ServiceIo {
            detail: format!(
                "adopted fd {raw} is not a SOCK_STREAM socket (rc={rc_type}, type={sock_type})"
            ),
        });
    }

    // SAFETY: Setting FD_CLOEXEC on an owned descriptor is safe.
    let rc_cloexec = unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) };
    if rc_cloexec != 0 {
        let err = io::Error::last_os_error();
        return Err(HelperError::ServiceIo {
            detail: format!("failed to set FD_CLOEXEC on adopted fd {raw}: {err}"),
        });
    }

    ZlinkUnixListener::try_from(fd).map_err(|e| HelperError::ServiceIo {
        detail: format!("failed to wrap socket-activated listener: {e}"),
    })
}

/// Binds a new Unix stream Varlink listener at `socket_path` (creating parent dir and removing
/// any stale socket file first).
pub fn bind_unix_listener(socket_path: &Path) -> Result<ZlinkUnixListener, HelperError> {
    if let Some(parent) = socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to create socket dir {}: {e}", parent.display()),
        })?;
    }
    if socket_path.symlink_metadata().is_ok() {
        fs::remove_file(socket_path).map_err(|e| HelperError::ServiceIo {
            detail: format!(
                "failed to remove stale socket {}: {e}",
                socket_path.display()
            ),
        })?;
    }

    let std_listener = StdUnixListener::bind(socket_path).map_err(|e| HelperError::ServiceIo {
        detail: format!("failed to bind unix socket {}: {e}", socket_path.display()),
    })?;
    adopt_listener_from_fd(std_listener.into())
}

/// Runs the Varlink server until either `external_stop` resolves or `idle_timeout` elapses with
/// no method activity.
///
/// NOTE: `zlink::Server::run_until` is `!Send` (rustc#100013); run it directly on the current
/// thread via `block_on` / `LocalSet`, never `tokio::spawn`.
pub async fn serve_varlink_with_shutdown<F>(
    listener: ZlinkUnixListener,
    service: DeckBootVarlinkService,
    idle_timeout: Option<Duration>,
    external_stop: F,
) -> Result<(), HelperError>
where
    F: Future<Output = ()>,
{
    let activity = service.activity();
    let uninstalled = activity.uninstalled.clone();
    let server = Server::new(listener, service);

    let stop = async move {
        let idle_fut = async move {
            match idle_timeout {
                Some(limit) => {
                    let poll = (limit / 4).clamp(Duration::from_millis(20), Duration::from_secs(1));
                    loop {
                        tokio::time::sleep(poll).await;
                        if activity.idle_duration() >= limit {
                            break;
                        }
                    }
                }
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = uninstalled.notified() => {}
            _ = external_stop => {}
            _ = idle_fut => {}
        }
    };

    let stopped = server
        .run_until(stop)
        .await
        .map_err(|e| HelperError::ServiceIo {
            detail: format!("varlink server terminated with error: {e}"),
        })?;
    drop(stopped.listener);
    // zlink returns connections with potentially buffered replies. Flush them
    // concurrently so a non-reading client cannot starve the uninstall response.
    let mut flushes = tokio::task::JoinSet::new();
    for mut connection in stopped.connections {
        flushes.spawn(async move { connection.flush().await });
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while flushes.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

/// Runs the Varlink server until `SIGTERM`, `SIGINT`, or optional `idle_timeout`.
pub async fn serve_varlink_until_signal(
    listener: ZlinkUnixListener,
    service: DeckBootVarlinkService,
    idle_timeout: Option<Duration>,
) -> Result<(), HelperError> {
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to install SIGTERM handler: {e}"),
        })?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|e| HelperError::ServiceIo {
            detail: format!("failed to install SIGINT handler: {e}"),
        })?;

    let signal_stop = async move {
        tokio::select! {
            _ = sigterm.recv() => {}
            _ = sigint.recv() => {}
        }
    };

    serve_varlink_with_shutdown(listener, service, idle_timeout, signal_stop).await
}
