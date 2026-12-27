use std::collections::HashMap;
use std::time::Duration;

use deckboot_ui::runtime::{CliConfig, CliOutcome, DisplayBackend, DisplayDiagnostics};

#[test]
fn parses_cli_smoke_exit_flag_env_fallback_and_errors() {
    // Default (no args, no env)
    assert_eq!(
        CliConfig::parse(["deckboot-ui"], None),
        Ok(CliOutcome::Run(CliConfig {
            smoke_exit: None,
            fullscreen: false,
        }))
    );

    // Env fallback when CLI flag is absent
    assert_eq!(
        CliConfig::parse(["deckboot-ui"], Some("1500")),
        Ok(CliOutcome::Run(CliConfig {
            smoke_exit: Some(Duration::from_millis(1500)),
            fullscreen: false,
        }))
    );

    // CLI flag overrides env var (both split and `=` forms)
    assert_eq!(
        CliConfig::parse(
            ["deckboot-ui", "--smoke-exit-ms", "750", "--fullscreen"],
            Some("1500")
        ),
        Ok(CliOutcome::Run(CliConfig {
            smoke_exit: Some(Duration::from_millis(750)),
            fullscreen: true,
        }))
    );
    assert_eq!(
        CliConfig::parse(["deckboot-ui", "--smoke-exit-ms=250"], None),
        Ok(CliOutcome::Run(CliConfig {
            smoke_exit: Some(Duration::from_millis(250)),
            fullscreen: false,
        }))
    );

    // Help and version exit cleanly without opening a window
    assert_eq!(
        CliConfig::parse(["deckboot-ui", "--help"], None),
        Ok(CliOutcome::ShowHelp)
    );
    assert_eq!(
        CliConfig::parse(["deckboot-ui", "--version"], None),
        Ok(CliOutcome::ShowVersion)
    );

    // Invalid numbers or unknown flags return descriptive errors
    assert!(CliConfig::parse(["deckboot-ui", "--smoke-exit-ms", "abc"], None).is_err());
    assert!(CliConfig::parse(["deckboot-ui", "--smoke-exit-ms"], None).is_err());
    assert!(CliConfig::parse(["deckboot-ui", "--unknown"], None).is_err());
    assert!(CliConfig::parse(["deckboot-ui"], Some("not-a-number")).is_err());
}

#[test]
fn resolves_display_backend_and_gamescope_diagnostics_from_env() {
    // Stock SteamOS Desktop Mode (Wayland preferred over X11 when both present)
    let desktop_env = HashMap::from([
        ("XDG_SESSION_TYPE", "wayland"),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ":0"),
    ]);
    let desktop = DisplayDiagnostics::from_lookup(|k| desktop_env.get(k).map(|v| (*v).to_string()));
    assert_eq!(desktop.expected_backend, DisplayBackend::Wayland);
    assert_eq!(desktop.session_type, "wayland");
    assert!(!desktop.gamescope_detected);

    // Stock SteamOS Game Mode (Gamescope exposes DISPLAY + GAMESCOPE_WAYLAND_DISPLAY, no WAYLAND_DISPLAY)
    let gamemode_env = HashMap::from([
        ("XDG_SESSION_TYPE", "x11"),
        ("DISPLAY", ":1"),
        ("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0"),
        ("ENABLE_GAMESCOPE_WSI", "1"),
        ("SteamDeck", "1"),
        (
            "SDL_GAMECONTROLLERCONFIG",
            "03000000de280000ff11000001000000,Steam Virtual Gamepad",
        ),
    ]);
    let gamemode =
        DisplayDiagnostics::from_lookup(|k| gamemode_env.get(k).map(|v| (*v).to_string()));
    assert_eq!(gamemode.expected_backend, DisplayBackend::X11);
    assert!(gamemode.gamescope_detected);
    assert!(gamemode.steam_deck_env);
    assert!(gamemode.has_sdl_controller_config);
    assert_eq!(
        gamemode.gamescope_wsi_status,
        "enabled (ENABLE_GAMESCOPE_WSI=1)"
    );

    // Forced WSI disable override
    let disabled_wsi_env = HashMap::from([
        ("DISPLAY", ":1"),
        ("ENABLE_GAMESCOPE_WSI", "1"),
        ("DISABLE_GAMESCOPE_WSI", "1"),
    ]);
    let disabled =
        DisplayDiagnostics::from_lookup(|k| disabled_wsi_env.get(k).map(|v| (*v).to_string()));
    assert_eq!(
        disabled.gamescope_wsi_status,
        "disabled (DISABLE_GAMESCOPE_WSI=1)"
    );

    // Forced headless or missing display servers
    let headless_env = HashMap::from([("GPUI_HEADLESS", "1"), ("WAYLAND_DISPLAY", "wayland-1")]);
    let headless =
        DisplayDiagnostics::from_lookup(|k| headless_env.get(k).map(|v| (*v).to_string()));
    assert_eq!(headless.expected_backend, DisplayBackend::Headless);
}
