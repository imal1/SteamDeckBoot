//! Native Windows Task Scheduler 2.0 COM [`ServiceBackend`] managing `\DeckBoot\BootGuard`
//! and `%ProgramData%\DeckBoot\` deployment (zero external task utilities or shells).

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, RPC_E_CHANGED_MODE,
    VARIANT_BOOL,
};
use windows::Win32::Storage::FileSystem::{
    MOVE_FILE_FLAGS, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateGuid, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IBootTrigger, IExecAction, ILogonTrigger, ITaskFolder, ITaskService, TASK_ACTION_EXEC,
    TASK_CREATE_OR_UPDATE, TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_SERVICE_ACCOUNT,
    TASK_RUNLEVEL_HIGHEST, TASK_TRIGGER_BOOT, TASK_TRIGGER_LOGON, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::{BSTR, Error as WinError, Interface, PCWSTR};

use super::task_security;
use crate::model::{
    BootGuardReport, DeployedServiceInfo, HelperError, RemovedServiceInfo, WINDOWS_TASK_FOLDER,
    WINDOWS_TASK_FULL_PATH, WINDOWS_TASK_NAME,
};
use crate::traits::ServiceBackend;
use crate::windows_logic::{
    BootGuardTaskSpec, BootGuardTaskTrigger, TaskLifecycleOp, TaskState, WindowsInstallPaths,
    plan_task_install, plan_task_toggle, plan_task_uninstall, resolve_program_data_paths,
    to_wide_nul, validate_boot_guard_task_spec,
};

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, HelperError> {
        // SAFETY: Initializing COM multithreaded apartment for Task Scheduler 2.0 COM interfaces.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in another apartment (e.g., GUI thread); usable without uninit.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(HelperError::ServiceIo {
                detail: format!("CoInitializeEx(COINIT_MULTITHREADED) failed: {hr:?}"),
            })
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with a successful `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Native Windows Task Scheduler 2.0 & `%ProgramData%\DeckBoot` [`ServiceBackend`].
#[derive(Clone, Debug)]
pub struct WindowsTaskSchedulerBackend {
    program_data_root: Option<String>,
}

impl WindowsTaskSchedulerBackend {
    /// Live installations use the system ProgramData known folder, independent of caller environment.
    #[must_use]
    pub fn live() -> Self {
        Self {
            program_data_root: None,
        }
    }

    #[must_use]
    pub fn with_program_data_root(program_data_root: impl Into<String>) -> Self {
        Self {
            program_data_root: Some(program_data_root.into()),
        }
    }

    /// Returns the validated `%ProgramData%\DeckBoot` install, state, and snapshot paths.
    pub fn install_paths(&self) -> Result<WindowsInstallPaths, HelperError> {
        let paths = self.paths()?;
        for dir in [&paths.base_dir, &paths.state_dir, &paths.snapshots_dir] {
            task_security::verify(Path::new(dir), true, false)?;
        }
        task_security::verify(Path::new(&paths.helper_exe), false, false)?;
        Ok(paths)
    }

    fn paths(&self) -> Result<WindowsInstallPaths, HelperError> {
        match &self.program_data_root {
            Some(root) => resolve_program_data_paths(root),
            None => resolve_program_data_paths(&task_security::program_data()?),
        }
    }
}

impl ServiceBackend for WindowsTaskSchedulerBackend {
    fn prepare_mutation_storage(&self, audit_dir: &Path, action: &str) -> Result<(), HelperError> {
        task_security::secure_directory(audit_dir)?;
        if action != "set_boot_guard" {
            let paths = self.install_paths()?;
            if action == "create_snapshot" {
                task_security::secure_directory(Path::new(&paths.base_dir))?;
                task_security::secure_directory(Path::new(&paths.snapshots_dir))?;
            }
        }
        Ok(())
    }

    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError> {
        let paths = self.install_paths()?;
        deploy_helper_binary_and_dirs(&paths)?;

        let (ops, _) = plan_task_install(&paths.helper_exe, enable_boot_guard)?;
        execute_task_ops(&ops)?;

        Ok(DeployedServiceInfo {
            helper_dir: paths.base_dir,
            units: vec![WINDOWS_TASK_FULL_PATH.to_string()],
            boot_guard_enabled: enable_boot_guard,
        })
    }

    fn set_boot_guard_enabled(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        let helper = if enabled {
            let paths = self.install_paths()?;
            task_security::verify(Path::new(&paths.helper_exe), false, true)?;
            paths.helper_exe
        } else {
            // Disabling only touches the fixed task, even if installation storage is damaged.
            String::new()
        };
        let current = query_boot_guard_task_state()?;
        let (ops, _) = plan_task_toggle(current, &helper, enabled)?;
        execute_task_ops(&ops)?;

        Ok(BootGuardReport {
            config_synced: false,
            warning: None,
            enabled,
            unit_name: WINDOWS_TASK_FULL_PATH.to_string(),
        })
    }

    fn is_boot_guard_enabled(&self) -> Result<bool, HelperError> {
        Ok(matches!(
            query_boot_guard_task_state()?,
            TaskState::Registered { enabled: true }
        ))
    }

    fn remove_service_and_helper(
        &self,
        keep_snapshots: bool,
    ) -> Result<RemovedServiceInfo, HelperError> {
        let paths = self.install_paths()?;
        let current = query_boot_guard_task_state()?;
        let had_task = matches!(current, TaskState::Registered { .. });
        let (ops, _) = plan_task_uninstall(current);
        execute_task_ops(&ops)?;

        let (removed_helper_dir, snapshots_preserved, cleanup_pending_reboot) =
            cleanup_helper_files(
                &paths,
                keep_snapshots,
                |path| fs::remove_file(path),
                schedule_delete_on_reboot,
            )
            .map_err(|err| HelperError::ServiceIo {
                detail: format!(
                    "Boot Guard task removed={had_task}, cleanup incomplete at '{}': {err}",
                    paths.base_dir
                ),
            })?;

        Ok(RemovedServiceInfo {
            removed_units: if had_task {
                vec![WINDOWS_TASK_FULL_PATH.to_string()]
            } else {
                Vec::new()
            },
            removed_helper_dir,
            snapshots_preserved,
            cleanup_pending_reboot,
        })
    }

    fn state_dir(&self) -> Option<PathBuf> {
        self.install_paths()
            .ok()
            .map(|paths| PathBuf::from(paths.state_dir))
    }

    fn audit_dir(&self) -> Option<PathBuf> {
        self.paths()
            .ok()
            .map(|paths| PathBuf::from(paths.base_dir).with_file_name("DeckBootAudit"))
    }

    fn snapshots_dir(&self) -> Option<PathBuf> {
        self.install_paths()
            .ok()
            .map(|paths| PathBuf::from(paths.snapshots_dir))
    }
}

fn deploy_helper_binary_and_dirs(paths: &WindowsInstallPaths) -> Result<(), HelperError> {
    for dir in [&paths.base_dir, &paths.state_dir, &paths.snapshots_dir] {
        task_security::secure_directory(Path::new(dir))?;
    }

    let target_exe = Path::new(&paths.helper_exe);
    let current_exe = std::env::current_exe().map_err(|e| HelperError::ServiceIo {
        detail: format!("failed to locate current helper executable: {e}"),
    })?;
    let same_path = fs::canonicalize(&current_exe)
        .ok()
        .zip(fs::canonicalize(target_exe).ok())
        .is_some_and(|(a, b)| a == b);

    if !same_path {
        let tmp_exe = Path::new(&paths.base_dir)
            .join(format!(".deckboot-helper.tmp.{}.exe", std::process::id()));
        crate::audit::check_private_path(&current_exe)?;
        let mut source = fs::File::open(&current_exe).map_err(|e| HelperError::ServiceIo {
            detail: format!("cannot open active helper '{}': {e}", current_exe.display()),
        })?;
        let mut staged = task_security::new_executable(&tmp_exe)?;
        let copy_result = std::io::copy(&mut source, &mut staged).and_then(|_| staged.sync_all());
        drop(staged);
        if let Err(e) = copy_result {
            let _ = fs::remove_file(&tmp_exe);
            return Err(HelperError::ServiceIo {
                detail: format!("failed to stage helper binary '{}': {e}", tmp_exe.display()),
            });
        }
        task_security::verify(&tmp_exe, false, true)?;
        fs::rename(&tmp_exe, target_exe).map_err(|e| {
            let _ = fs::remove_file(&tmp_exe);
            HelperError::ServiceIo {
                detail: format!("failed to deploy {}: {e}", target_exe.display()),
            }
        })?;
    }
    task_security::verify(target_exe, false, true)
}

fn cleanup_helper_files(
    paths: &WindowsInstallPaths,
    keep_snapshots: bool,
    remove_helper: impl FnOnce(&Path) -> std::io::Result<()>,
    mut schedule: impl FnMut(&Path) -> Result<(), HelperError>,
) -> Result<(bool, bool, bool), HelperError> {
    let base_dir = Path::new(&paths.base_dir);
    let helper_exe = Path::new(&paths.helper_exe);
    let snapshots_dir = Path::new(&paths.snapshots_dir);
    let inspect_error = |err| HelperError::ServiceIo {
        detail: format!("failed to inspect '{}': {err}", base_dir.display()),
    };
    if !base_dir.try_exists().map_err(inspect_error)? {
        return Ok((false, false, false));
    }
    let preserve = keep_snapshots && snapshots_dir.try_exists().map_err(inspect_error)?;
    for dir in [Path::new(&paths.state_dir), snapshots_dir] {
        if preserve && dir == snapshots_dir {
            continue;
        }
        if let Err(err) = fs::remove_dir_all(dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(HelperError::ServiceIo {
                detail: format!("failed to remove '{}': {err}", dir.display()),
            });
        }
    }
    let locked =
        remove_helper(helper_exe).is_err_and(|err| err.kind() != std::io::ErrorKind::NotFound);
    if !preserve {
        if !locked {
            match fs::remove_dir(base_dir) {
                Ok(()) => return Ok((true, false, false)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok((false, false, false));
                }
                Err(_) => {}
            }
        }
        // A directory scheduled for reboot deletion must have no unscheduled children.
        for entry in fs::read_dir(base_dir).map_err(inspect_error)? {
            let path = entry.map_err(inspect_error)?.path();
            if !locked || path != helper_exe {
                return Err(HelperError::ServiceIo {
                    detail: format!("unscheduled leftover '{}' after cleanup", path.display()),
                });
            }
        }
    }

    // Windows replays the queue by path. Never queue a name a later installation can reuse.
    let mut pending_file = locked.then(|| isolate_for_reboot(helper_exe)).transpose()?;
    let pending_dir = if preserve {
        None
    } else {
        let retired = isolate_for_reboot(base_dir).map_err(|err| HelperError::ServiceIo {
            detail: format!("{err}, remaining helper: {pending_file:?}"),
        })?;
        if let Some(path) = &mut pending_file {
            *path = retired.join(path.file_name().ok_or_else(|| HelperError::ServiceIo {
                detail: format!("missing pending helper name under '{}'", retired.display()),
            })?);
        }
        Some(retired)
    };
    if let Some(path) = &pending_file {
        schedule(path)?;
    }
    if let Some(dir) = pending_dir {
        schedule(&dir).map_err(|err| HelperError::ServiceIo {
            detail: format!(
                "directory '{}' remains, helper pending reboot={locked}: {err}",
                dir.display()
            ),
        })?;
    }
    Ok((false, preserve, locked || !preserve))
}

fn isolate_for_reboot(path: &Path) -> Result<PathBuf, HelperError> {
    // SAFETY: CoCreateGuid has no preconditions. This move stays on the same protected volume.
    let id = unsafe { CoCreateGuid() }.map_err(|e| HelperError::ServiceIo {
        detail: format!(
            "cannot allocate a pending name for '{}': {e}",
            path.display()
        ),
    })?;
    let retired = path.with_file_name(format!(".deckboot-uninstall-{id:?}"));
    move_exclusive(path, &retired)?;
    Ok(retired)
}

fn move_exclusive(path: &Path, retired: &Path) -> Result<(), HelperError> {
    let from = to_wide_nul(&path.to_string_lossy())?;
    let to = to_wide_nul(&retired.to_string_lossy())?;
    // SAFETY: Both names live through the call. No replacement or cross-volume copy is permitted.
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| HelperError::ServiceIo {
        detail: format!(
            "cannot isolate '{}' for reboot cleanup: {e}",
            path.display()
        ),
    })
}

fn schedule_delete_on_reboot(path: &Path) -> Result<(), HelperError> {
    let wide = to_wide_nul(&path.to_string_lossy())?;
    // SAFETY: `MoveFileExW(path, None, MOVEFILE_DELAY_UNTIL_REBOOT)` is the standard Win32 API
    // for deleting a locked self-uninstalling executable on next reboot.
    unsafe {
        MoveFileExW(
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    }
    .map_err(|e| HelperError::ServiceIo {
        detail: format!(
            "failed to remove or schedule reboot cleanup for '{}': {e}",
            path.display()
        ),
    })
}

fn connect_task_service() -> Result<(ComGuard, ITaskService), HelperError> {
    let guard = ComGuard::init()?;
    // SAFETY: COM is initialized on this thread; `TaskScheduler` is a standard Windows COM CLSID.
    let service: ITaskService = unsafe {
        CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
    }
    .map_err(|e| HelperError::ServiceIo {
        detail: format!("CoCreateInstance(TaskScheduler) failed: {e}"),
    })?;

    let empty = VARIANT::default();
    // SAFETY: Connecting to local Task Scheduler service with empty server/user/domain/password variants.
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }.map_err(|e| {
        HelperError::ServiceIo {
            detail: format!("ITaskService::Connect failed: {e}"),
        }
    })?;

    Ok((guard, service))
}

fn is_win_not_found(err: &WinError) -> bool {
    let hr = err.code();
    hr == ERROR_FILE_NOT_FOUND.to_hresult() || hr == ERROR_PATH_NOT_FOUND.to_hresult()
}

fn query_boot_guard_task_state() -> Result<TaskState, HelperError> {
    let (_com, service) = connect_task_service()?;
    let folder = match unsafe { service.GetFolder(&BSTR::from(WINDOWS_TASK_FOLDER)) } {
        Ok(f) => f,
        Err(e) if is_win_not_found(&e) => return Ok(TaskState::Absent),
        Err(e) => {
            return Err(HelperError::ServiceIo {
                detail: format!("ITaskService::GetFolder({WINDOWS_TASK_FOLDER}) failed: {e}"),
            });
        }
    };

    let task = match unsafe { folder.GetTask(&BSTR::from(WINDOWS_TASK_NAME)) } {
        Ok(t) => t,
        Err(e) if is_win_not_found(&e) => return Ok(TaskState::Absent),
        Err(e) => {
            return Err(HelperError::ServiceIo {
                detail: format!("ITaskFolder::GetTask({WINDOWS_TASK_NAME}) failed: {e}"),
            });
        }
    };

    // SAFETY: `task` is a valid `IRegisteredTask` COM interface pointer.
    let enabled = unsafe { task.Enabled() }.map_err(|e| HelperError::ServiceIo {
        detail: format!("IRegisteredTask::Enabled failed: {e}"),
    })?;
    Ok(TaskState::Registered {
        enabled: enabled.as_bool(),
    })
}

fn execute_task_ops(ops: &[TaskLifecycleOp]) -> Result<(), HelperError> {
    if ops.is_empty() {
        return Ok(());
    }
    let (_com, service) = connect_task_service()?;

    for op in ops {
        match op {
            TaskLifecycleOp::EnsureFolder(folder_path) => {
                let _ = ensure_task_folder(&service, folder_path)?;
            }
            TaskLifecycleOp::RegisterTask(spec) => {
                let folder = ensure_task_folder(&service, &spec.folder_path)?;
                register_boot_guard_task(&service, &folder, spec)?;
            }
            TaskLifecycleOp::SetEnabled(enabled) => {
                // SAFETY: `service` is connected.
                let folder = unsafe { service.GetFolder(&BSTR::from(WINDOWS_TASK_FOLDER)) }
                    .map_err(|e| HelperError::ServiceIo {
                        detail: format!(
                            "ITaskService::GetFolder({WINDOWS_TASK_FOLDER}) failed: {e}"
                        ),
                    })?;
                // SAFETY: `folder` is valid.
                let task =
                    unsafe { folder.GetTask(&BSTR::from(WINDOWS_TASK_NAME)) }.map_err(|e| {
                        HelperError::ServiceIo {
                            detail: format!(
                                "ITaskFolder::GetTask({WINDOWS_TASK_NAME}) failed: {e}"
                            ),
                        }
                    })?;
                // SAFETY: `task` is valid; updating `Enabled` flag via COM `put_Enabled`.
                unsafe { task.SetEnabled(VARIANT_BOOL::from(*enabled)) }.map_err(|e| {
                    HelperError::ServiceIo {
                        detail: format!("IRegisteredTask::SetEnabled({enabled}) failed: {e}"),
                    }
                })?;
            }
            TaskLifecycleOp::DeleteTask {
                folder_path,
                task_name,
            } => {
                let folder = match unsafe { service.GetFolder(&BSTR::from(folder_path.as_str())) } {
                    Ok(f) => f,
                    Err(e) if is_win_not_found(&e) => continue,
                    Err(e) => {
                        return Err(HelperError::ServiceIo {
                            detail: format!("ITaskService::GetFolder({folder_path}) failed: {e}"),
                        });
                    }
                };
                if let Err(e) = unsafe { folder.DeleteTask(&BSTR::from(task_name.as_str()), 0) }
                    && !is_win_not_found(&e)
                {
                    return Err(HelperError::ServiceIo {
                        detail: format!("ITaskFolder::DeleteTask({task_name}) failed: {e}"),
                    });
                }
            }
            TaskLifecycleOp::DeleteFolderIfEmpty(folder_path) => {
                let root = unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|e| {
                    HelperError::ServiceIo {
                        detail: format!("ITaskService::GetFolder(\"\\\") failed: {e}"),
                    }
                })?;
                let rel_name = folder_path.trim_start_matches('\\');
                if !rel_name.is_empty()
                    && let Err(e) = unsafe { root.DeleteFolder(&BSTR::from(rel_name), 0) }
                    && !is_win_not_found(&e)
                {
                    // Preserve nonempty task folders that contain user-added tasks.
                    if e.code() != ERROR_DIR_NOT_EMPTY.to_hresult() {
                        return Err(HelperError::ServiceIo {
                            detail: format!("ITaskFolder::DeleteFolder({folder_path}) failed: {e}"),
                        });
                    }
                }
            }
        }
    }

    Ok(())
}

fn ensure_task_folder(
    service: &ITaskService,
    folder_path: &str,
) -> Result<ITaskFolder, HelperError> {
    // SAFETY: `service` is connected.
    match unsafe { service.GetFolder(&BSTR::from(folder_path)) } {
        Ok(existing) => Ok(existing),
        Err(e) if is_win_not_found(&e) => {
            // SAFETY: Root folder `\` always exists on Task Scheduler 2.0.
            let root = unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|err| {
                HelperError::ServiceIo {
                    detail: format!("ITaskService::GetFolder(\"\\\") failed: {err}"),
                }
            })?;
            let rel_name = folder_path.trim_start_matches('\\');
            // SAFETY: Creating `\DeckBoot` subfolder with default inherited security descriptor.
            unsafe { root.CreateFolder(&BSTR::from(rel_name), &VARIANT::default()) }.map_err(
                |err| HelperError::ServiceIo {
                    detail: format!("ITaskFolder::CreateFolder({folder_path}) failed: {err}"),
                },
            )
        }
        Err(e) => Err(HelperError::ServiceIo {
            detail: format!("ITaskService::GetFolder({folder_path}) failed: {e}"),
        }),
    }
}

fn register_boot_guard_task(
    service: &ITaskService,
    folder: &ITaskFolder,
    spec: &BootGuardTaskSpec,
) -> Result<(), HelperError> {
    validate_boot_guard_task_spec(spec)?;

    // SAFETY: `service` is a valid connected `ITaskService`.
    let task_def = unsafe { service.NewTask(0) }.map_err(|e| HelperError::ServiceIo {
        detail: format!("ITaskService::NewTask failed: {e}"),
    })?;

    // 1. RegistrationInfo
    // SAFETY: `task_def` is valid.
    let reg_info = unsafe { task_def.RegistrationInfo() }.map_err(|e| HelperError::ServiceIo {
        detail: format!("ITaskDefinition::RegistrationInfo failed: {e}"),
    })?;
    unsafe {
        reg_info
            .SetAuthor(&BSTR::from(spec.author.as_str()))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IRegistrationInfo::SetAuthor failed: {e}"),
            })?;
        reg_info
            .SetDescription(&BSTR::from(spec.description.as_str()))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IRegistrationInfo::SetDescription failed: {e}"),
            })?;
    }

    // 2. Principal: NT AUTHORITY\SYSTEM, SERVICE_ACCOUNT, HIGHEST privileges (zero UAC at boot!)
    let principal = unsafe { task_def.Principal() }.map_err(|e| HelperError::ServiceIo {
        detail: format!("ITaskDefinition::Principal failed: {e}"),
    })?;
    unsafe {
        principal
            .SetUserId(&BSTR::from(spec.principal_user_id.as_str()))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IPrincipal::SetUserId failed: {e}"),
            })?;
        principal
            .SetLogonType(TASK_LOGON_SERVICE_ACCOUNT)
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IPrincipal::SetLogonType failed: {e}"),
            })?;
        principal
            .SetRunLevel(TASK_RUNLEVEL_HIGHEST)
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IPrincipal::SetRunLevel failed: {e}"),
            })?;
    }

    // 3. Settings: CRITICAL battery-friendly configuration for Steam Deck handheld!
    let settings = unsafe { task_def.Settings() }.map_err(|e| HelperError::ServiceIo {
        detail: format!("ITaskDefinition::Settings failed: {e}"),
    })?;
    unsafe {
        settings
            .SetEnabled(VARIANT_BOOL::from(spec.enabled))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("ITaskSettings::SetEnabled failed: {e}"),
            })?;
        settings
            .SetDisallowStartIfOnBatteries(VARIANT_BOOL::from(spec.disallow_start_if_on_batteries))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("ITaskSettings::SetDisallowStartIfOnBatteries failed: {e}"),
            })?;
        settings
            .SetStopIfGoingOnBatteries(VARIANT_BOOL::from(spec.stop_if_going_on_batteries))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("ITaskSettings::SetStopIfGoingOnBatteries failed: {e}"),
            })?;
        settings
            .SetStartWhenAvailable(VARIANT_BOOL::from(spec.start_when_available))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("ITaskSettings::SetStartWhenAvailable failed: {e}"),
            })?;
        settings
            .SetAllowHardTerminate(VARIANT_BOOL::from(spec.allow_hard_terminate))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("ITaskSettings::SetAllowHardTerminate failed: {e}"),
            })?;
        if spec.multiple_instances_ignore_new {
            settings
                .SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)
                .map_err(|e| HelperError::ServiceIo {
                    detail: format!("ITaskSettings::SetMultipleInstances failed: {e}"),
                })?;
        }
    }

    // 4. Triggers: TASK_TRIGGER_BOOT (+ optional logon fallback)
    let triggers = unsafe { task_def.Triggers() }.map_err(|e| HelperError::ServiceIo {
        detail: format!("ITaskDefinition::Triggers failed: {e}"),
    })?;
    for trigger_kind in &spec.triggers {
        match trigger_kind {
            BootGuardTaskTrigger::Boot => {
                let trigger = unsafe { triggers.Create(TASK_TRIGGER_BOOT) }.map_err(|e| {
                    HelperError::ServiceIo {
                        detail: format!("ITriggerCollection::Create(BOOT) failed: {e}"),
                    }
                })?;
                let boot_trigger: IBootTrigger =
                    trigger.cast().map_err(|e| HelperError::ServiceIo {
                        detail: format!("failed to cast ITrigger to IBootTrigger: {e}"),
                    })?;
                unsafe {
                    boot_trigger
                        .SetId(&BSTR::from("DeckBootBootTrigger"))
                        .map_err(|e| HelperError::ServiceIo {
                            detail: format!("IBootTrigger::SetId failed: {e}"),
                        })?;
                    boot_trigger
                        .SetEnabled(VARIANT_BOOL::from(true))
                        .map_err(|e| HelperError::ServiceIo {
                            detail: format!("IBootTrigger::SetEnabled failed: {e}"),
                        })?;
                }
            }
            BootGuardTaskTrigger::LogonFallback => {
                let trigger = unsafe { triggers.Create(TASK_TRIGGER_LOGON) }.map_err(|e| {
                    HelperError::ServiceIo {
                        detail: format!("ITriggerCollection::Create(LOGON) failed: {e}"),
                    }
                })?;
                let logon_trigger: ILogonTrigger =
                    trigger.cast().map_err(|e| HelperError::ServiceIo {
                        detail: format!("failed to cast ITrigger to ILogonTrigger: {e}"),
                    })?;
                unsafe {
                    logon_trigger
                        .SetId(&BSTR::from("DeckBootLogonFallbackTrigger"))
                        .map_err(|e| HelperError::ServiceIo {
                            detail: format!("ILogonTrigger::SetId failed: {e}"),
                        })?;
                    logon_trigger
                        .SetEnabled(VARIANT_BOOL::from(true))
                        .map_err(|e| HelperError::ServiceIo {
                            detail: format!("ILogonTrigger::SetEnabled failed: {e}"),
                        })?;
                }
            }
        }
    }

    // 5. Action: IExecAction running `%ProgramData%\DeckBoot\deckboot-helper.exe boot-guard`
    let actions = unsafe { task_def.Actions() }.map_err(|e| HelperError::ServiceIo {
        detail: format!("ITaskDefinition::Actions failed: {e}"),
    })?;
    let action =
        unsafe { actions.Create(TASK_ACTION_EXEC) }.map_err(|e| HelperError::ServiceIo {
            detail: format!("IActionCollection::Create(EXEC) failed: {e}"),
        })?;
    let exec_action: IExecAction = action.cast().map_err(|e| HelperError::ServiceIo {
        detail: format!("failed to cast IAction to IExecAction: {e}"),
    })?;
    unsafe {
        exec_action
            .SetPath(&BSTR::from(spec.exec_path.as_str()))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IExecAction::SetPath failed: {e}"),
            })?;
        exec_action
            .SetArguments(&BSTR::from(spec.exec_arguments.as_str()))
            .map_err(|e| HelperError::ServiceIo {
                detail: format!("IExecAction::SetArguments failed: {e}"),
            })?;
    }

    // 6. Register into `\DeckBoot\BootGuard` with TASK_CREATE_OR_UPDATE
    let empty = VARIANT::default();
    let system_user = VARIANT::from(BSTR::from(spec.principal_user_id.as_str()));
    let task_acl = VARIANT::from(BSTR::from("D:P(A;;GA;;;SY)(A;;GA;;;BA)"));
    unsafe {
        folder.RegisterTaskDefinition(
            &BSTR::from(spec.task_name.as_str()),
            &task_def,
            TASK_CREATE_OR_UPDATE.0,
            &system_user,
            &empty,
            TASK_LOGON_SERVICE_ACCOUNT,
            &task_acl,
        )
    }
    .map_err(|e| HelperError::ServiceIo {
        detail: format!(
            "ITaskFolder::RegisterTaskDefinition({}) failed: {e}",
            spec.full_path
        ),
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reboot_cleanup_never_overwrites_an_occupied_temporary_name() {
        let tmp = tempfile::TempDir::new().unwrap();
        let helper = tmp.path().join("deckboot-helper.exe");
        let other = tmp.path().join("occupied");
        fs::write(&helper, b"helper").unwrap();
        fs::write(&other, b"foreign").unwrap();
        assert!(move_exclusive(&helper, &other).is_err());
        assert_eq!(fs::read(helper).unwrap(), b"helper");
        assert_eq!(fs::read(other).unwrap(), b"foreign");
    }

    #[test]
    fn delayed_cleanup_never_removes_a_reinstalled_helper() {
        for keep_snapshots in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let paths = resolve_program_data_paths(tmp.path().to_str().unwrap()).unwrap();
            fs::create_dir_all(&paths.snapshots_dir).unwrap();
            fs::write(&paths.helper_exe, b"old").unwrap();
            let mut scheduled = Vec::new();
            let report = cleanup_helper_files(
                &paths,
                keep_snapshots,
                |_| Err(std::io::ErrorKind::PermissionDenied.into()),
                |path| {
                    scheduled.push(path.to_owned());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(report, (false, keep_snapshots, true));
            fs::create_dir_all(&paths.base_dir).unwrap();
            fs::write(&paths.helper_exe, b"new").unwrap();
            for path in &scheduled {
                if path.is_file() {
                    fs::remove_file(path).unwrap();
                } else {
                    let _ = fs::remove_dir(path);
                }
            }
            assert_eq!(fs::read(&paths.helper_exe).unwrap(), b"new");
            assert!(!scheduled.iter().any(|path| path.exists()));
            assert!(!scheduled.contains(&PathBuf::from(&paths.base_dir)));
            assert!(!scheduled.contains(&PathBuf::from(&paths.helper_exe)));
        }
    }

    #[test]
    fn cleanup_reports_delayed_files_and_directory_scheduling_failures() {
        for fault in ["none", "exe", "dir", "leftover", "preserve", "immediate"] {
            let tmp = tempfile::TempDir::new().unwrap();
            let paths = resolve_program_data_paths(tmp.path().to_str().unwrap()).unwrap();
            fs::create_dir_all(&paths.state_dir).unwrap();
            fs::create_dir_all(&paths.snapshots_dir).unwrap();
            fs::write(&paths.helper_exe, b"test").unwrap();
            let extra = Path::new(&paths.base_dir).join("unexpected");
            if fault == "leftover" {
                fs::write(&extra, b"in use").unwrap();
            }
            let mut scheduled = Vec::new();
            let result = cleanup_helper_files(
                &paths,
                fault == "preserve",
                |path| {
                    if fault == "immediate" {
                        fs::remove_file(path)
                    } else {
                        Err(std::io::ErrorKind::PermissionDenied.into())
                    }
                },
                |path| {
                    scheduled.push(path.to_path_buf());
                    if (fault == "exe" && path.is_file()) || (fault == "dir" && path.is_dir()) {
                        return Err(HelperError::ServiceIo {
                            detail: format!("cannot queue '{}'", path.display()),
                        });
                    }
                    Ok(())
                },
            );
            match fault {
                "exe" | "dir" => {
                    let leftover = scheduled.last().unwrap();
                    assert!(leftover.exists());
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains(leftover.to_str().unwrap())
                    );
                }
                "leftover" => {
                    assert!(result.unwrap_err().to_string().contains("unexpected"));
                    assert!(extra.exists());
                    assert!(scheduled.is_empty());
                }
                "preserve" => {
                    assert_eq!(result.unwrap(), (false, true, true));
                    assert_eq!(scheduled.len(), 1);
                    assert!(Path::new(&paths.snapshots_dir).exists());
                }
                "immediate" => {
                    assert_eq!(result.unwrap(), (true, false, false));
                    assert!(scheduled.is_empty());
                    assert!(!Path::new(&paths.base_dir).exists());
                }
                _ => {
                    assert_eq!(result.unwrap(), (false, false, true));
                    assert_eq!(scheduled.len(), 2);
                    assert_eq!(fs::read(&scheduled[0]).unwrap(), b"test");
                    assert_eq!(scheduled[0].parent(), Some(scheduled[1].as_path()));
                    assert_ne!(scheduled[1], PathBuf::from(&paths.base_dir));
                }
            }
        }
    }
}
