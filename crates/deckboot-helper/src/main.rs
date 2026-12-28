use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn run_cli() -> Result<(), String> {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use deckboot_helper::linux::{
        DeckBootVarlinkService, SandboxConfig, SteamOsPlatform, adopt_systemd_socket,
        bind_unix_listener, serve_varlink_until_signal,
    };
    use deckboot_helper::{
        HelperCore, InstallRequest, PeerAuthPolicy, STEAMOS_HELPER_SOCKET, UninstallRequest,
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "--version" | "-V" | "version") {
        println!("{}", deckboot_helper::banner());
        return Ok(());
    }
    if matches!(args[0].as_str(), "--help" | "-h" | "help") {
        print_usage();
        return Ok(());
    }

    let subcommand = args[0].as_str();
    let (snapshot_action, rest) = if subcommand == "snapshot" {
        let action = args
            .get(1)
            .map(String::as_str)
            .ok_or_else(|| "snapshot requires an action: create, list, or rollback".to_string())?;
        (Some(action), &args[2..])
    } else {
        (None, &args[1..])
    };

    let mut socket_path: Option<PathBuf> = None;
    let mut sandbox_root: Option<PathBuf> = None;
    let mut idle_timeout_secs: Option<u64> = None;
    let mut allowed_uids: Vec<u32> = Vec::new();
    let mut efi_source: Option<String> = None;
    let mut enable_boot_guard = false;
    let mut keep_snapshots = false;
    let mut force_flag = false;
    let mut confirm_flag = false;
    let mut reason: Option<String> = None;
    let mut snapshot_id: Option<String> = None;
    let mut limit: Option<u32> = None;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--socket" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--socket requires a path".to_string())?;
                socket_path = Some(PathBuf::from(val));
            }
            "--sandbox-root" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--sandbox-root requires a directory".to_string())?;
                sandbox_root = Some(PathBuf::from(val));
            }
            "--idle-timeout-secs" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--idle-timeout-secs requires a number".to_string())?;
                let secs = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --idle-timeout-secs value: {val}"))?;
                idle_timeout_secs = if secs == 0 { None } else { Some(secs) };
            }
            "--allow-uid" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--allow-uid requires a numeric uid".to_string())?;
                let uid = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --allow-uid value: {val}"))?;
                allowed_uids.push(uid);
            }
            "--efi" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--efi requires a file path".to_string())?;
                efi_source = Some(val.clone());
            }
            "--enable-boot-guard" => enable_boot_guard = true,
            "--keep-snapshots" => keep_snapshots = true,
            "--force" => force_flag = true,
            "--confirm" => confirm_flag = true,
            "--reason" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--reason requires a description".to_string())?;
                reason = Some(val.clone());
            }
            "--id" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--id requires a snapshot_id".to_string())?;
                snapshot_id = Some(val.clone());
            }
            "--limit" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--limit requires a number".to_string())?;
                let parsed = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --limit value: {val}"))?;
                limit = Some(parsed);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    let platform = match &sandbox_root {
        Some(root) => {
            let sandbox = SandboxConfig::from_root(root);
            sandbox.ensure_base_dirs().map_err(|e| e.to_string())?;
            SteamOsPlatform::sandbox(sandbox)
        }
        None => SteamOsPlatform::live(),
    };
    let core = HelperCore::new(platform);

    match subcommand {
        "serve" => {
            let auth = if !allowed_uids.is_empty() {
                PeerAuthPolicy::new(allowed_uids, [])
            } else if sandbox_root.is_some() {
                // SAFETY: `geteuid` has no preconditions.
                let uid = unsafe { libc::geteuid() };
                PeerAuthPolicy::new([uid], [])
            } else {
                PeerAuthPolicy::steamos_default()
            };

            let service = DeckBootVarlinkService::new(Arc::new(core), auth);
            let idle = idle_timeout_secs.map(Duration::from_secs);

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("failed to build tokio runtime: {e}"))?;

            rt.block_on(async move {
                let listener = if let Some(ref sock) = socket_path {
                    bind_unix_listener(sock).map_err(|e| e.to_string())?
                } else if let Some(adopted) = adopt_systemd_socket().map_err(|e| e.to_string())? {
                    adopted
                } else {
                    bind_unix_listener(&PathBuf::from(STEAMOS_HELPER_SOCKET))
                        .map_err(|e| e.to_string())?
                };
                serve_varlink_until_signal(listener, service, idle)
                    .await
                    .map_err(|e| e.to_string())
            })?;
            Ok(())
        }
        "preflight" => {
            let report = core.preflight().map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            if !report.ok {
                return Err("preflight check failed".to_string());
            }
            Ok(())
        }
        "status" => {
            let status = core.status().map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "install" => {
            let efi_source_path =
                efi_source.ok_or_else(|| "install requires --efi <path>".to_string())?;
            let report = core
                .install(InstallRequest {
                    efi_source_path,
                    enable_boot_guard,
                    initial_config_toml: None,
                })
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "uninstall" => {
            let report = core
                .uninstall(UninstallRequest { keep_snapshots })
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "boot-guard" => {
            let report = core.run_boot_guard(force_flag).map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "diagnose" => {
            let report = core.run_diagnostics().map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "repair-steamos" => {
            let report = core
                .repair_steamos_entry(confirm_flag)
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "snapshot" => match snapshot_action.unwrap_or_default() {
            "create" => {
                let report = core.create_snapshot(reason).map_err(|e| e.to_string())?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
                Ok(())
            }
            "list" => {
                let report = core.list_snapshots().map_err(|e| e.to_string())?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
                Ok(())
            }
            "rollback" => {
                let id = snapshot_id
                    .ok_or_else(|| "snapshot rollback requires --id <snapshot_id>".to_string())?;
                let report = core
                    .rollback_snapshot(&id, confirm_flag)
                    .map_err(|e| e.to_string())?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
                Ok(())
            }
            other => Err(format!(
                "unknown snapshot action '{other}' (expected create, list, or rollback)"
            )),
        },
        "audit-log" => {
            let report = core.read_audit_log(limit).map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        other => Err(format!("unknown subcommand: {other}")),
    }
}

#[cfg(target_os = "linux")]
fn print_usage() {
    println!(
        "{}\n\n\
Usage:\n  \
deckboot-helper serve [--socket <path>] [--sandbox-root <dir>] [--idle-timeout-secs <n>] [--allow-uid <uid>]\n  \
deckboot-helper preflight [--sandbox-root <dir>]\n  \
deckboot-helper status [--sandbox-root <dir>]\n  \
deckboot-helper install --efi <path> [--enable-boot-guard] [--sandbox-root <dir>]\n  \
deckboot-helper uninstall [--keep-snapshots] [--sandbox-root <dir>]\n  \
deckboot-helper boot-guard [--force] [--sandbox-root <dir>]\n  \
deckboot-helper diagnose [--sandbox-root <dir>]\n  \
deckboot-helper repair-steamos --confirm [--sandbox-root <dir>]\n  \
deckboot-helper snapshot (create [--reason <text>] | list | rollback --id <id> --confirm) [--sandbox-root <dir>]\n  \
deckboot-helper audit-log [--limit <n>] [--sandbox-root <dir>]",
        deckboot_helper::banner()
    );
}

#[cfg(windows)]
fn run_cli() -> Result<(), String> {
    use std::fs;

    use deckboot_helper::windows::{WindowsPlatform, is_process_elevated, relaunch_elevated_uac};
    use deckboot_helper::windows_logic::{
        WindowsCliAction, WindowsCliCommand, build_uac_elevation_plan, parse_windows_cli_args,
    };
    use deckboot_helper::{HelperCore, InstallRequest, UninstallRequest};

    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_windows_cli_args(&args)? {
        WindowsCliAction::Version => {
            println!("{}", deckboot_helper::banner());
            Ok(())
        }
        WindowsCliAction::Help => {
            print_windows_usage();
            Ok(())
        }
        WindowsCliAction::Run {
            command,
            elevate_if_needed,
        } => {
            let elevated = is_process_elevated().map_err(|e| e.to_string())?;
            if !elevated {
                if elevate_if_needed {
                    let current_exe = std::env::current_exe()
                        .map_err(|e| format!("failed to locate current helper executable: {e}"))?;
                    let plan = build_uac_elevation_plan(&current_exe.to_string_lossy(), &command)
                        .map_err(|e| e.to_string())?;
                    let exit_code = relaunch_elevated_uac(&plan).map_err(|e| e.to_string())?;
                    if exit_code == 0 {
                        return Ok(());
                    }
                    return Err(format!(
                        "elevated helper process exited with code {exit_code}"
                    ));
                }
                return Err(
                    "Administrator elevation is required for UEFI NVRAM, Host ESP, and Task Scheduler operations; re-run as Administrator or pass --elevate".to_string(),
                );
            }

            let core = HelperCore::new(WindowsPlatform::live());
            match command {
                WindowsCliCommand::Preflight => {
                    let report = core.preflight().map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                    if !report.ok {
                        return Err("preflight check failed".to_string());
                    }
                }
                WindowsCliCommand::Status => {
                    let status = core.status().map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::Install {
                    efi_source_path,
                    enable_boot_guard,
                    config_path,
                } => {
                    let initial_config_toml = match config_path {
                        Some(path) => Some(
                            fs::read_to_string(&path)
                                .map_err(|e| format!("failed to read config file '{path}': {e}"))?,
                        ),
                        None => None,
                    };
                    let report = core
                        .install(InstallRequest {
                            efi_source_path,
                            enable_boot_guard,
                            initial_config_toml,
                        })
                        .map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::Uninstall { keep_snapshots } => {
                    let report = core
                        .uninstall(UninstallRequest { keep_snapshots })
                        .map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::SetBootGuard { enabled } => {
                    let report = core.set_boot_guard(enabled).map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::WriteConfig { config_path } => {
                    let toml_content = fs::read_to_string(&config_path)
                        .map_err(|e| format!("failed to read config file '{config_path}': {e}"))?;
                    let report = core
                        .write_config(&toml_content)
                        .map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::BootGuard { force } => {
                    let report = core.run_boot_guard(force).map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::Diagnose => {
                    let report = core.run_diagnostics().map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::RepairSteamOs { confirmed } => {
                    let report = core
                        .repair_steamos_entry(confirmed)
                        .map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::SnapshotCreate { reason } => {
                    let report = core.create_snapshot(reason).map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::SnapshotList => {
                    let report = core.list_snapshots().map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::SnapshotRollback {
                    snapshot_id,
                    confirmed,
                } => {
                    let report = core
                        .rollback_snapshot(&snapshot_id, confirmed)
                        .map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
                WindowsCliCommand::ReadAuditLog { limit } => {
                    let report = core.read_audit_log(limit).map_err(|e| e.to_string())?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                    );
                }
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
fn print_windows_usage() {
    println!(
        "{}\n\n\
Usage:\n  \
deckboot-helper preflight [--elevate]\n  \
deckboot-helper status [--elevate]\n  \
deckboot-helper install --efi <path> [--enable-boot-guard] [--config <path>] [--elevate]\n  \
deckboot-helper uninstall [--keep-snapshots] [--elevate]\n  \
deckboot-helper set-boot-guard (--enable | --disable) [--elevate]\n  \
deckboot-helper write-config --config <path> [--elevate]\n  \
deckboot-helper boot-guard [--force] [--elevate]\n  \
deckboot-helper diagnose [--elevate]\n  \
deckboot-helper repair-steamos --confirm [--elevate]\n  \
deckboot-helper snapshot (create [--reason <text>] | list | rollback --id <id> --confirm) [--elevate]\n  \
deckboot-helper audit-log [--limit <n>] [--elevate]",
        deckboot_helper::banner()
    );
}

#[cfg(not(any(target_os = "linux", windows)))]
fn run_cli() -> Result<(), String> {
    println!("{}", deckboot_helper::banner());
    Ok(())
}

fn main() -> ExitCode {
    match run_cli() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("deckboot-helper: {err}");
            ExitCode::FAILURE
        }
    }
}
