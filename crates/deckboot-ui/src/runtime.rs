//! CLI options and display/Gamescope runtime diagnostics for the DeckBoot PoC.

use std::env;
use std::time::Duration;

/// Runtime options parsed from command-line flags and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliConfig {
    /// If set, renders the window and exits cleanly after the specified duration.
    pub smoke_exit: Option<Duration>,
    /// Requests an explicit fullscreen window instead of centered 1280×800 windowed mode.
    pub fullscreen: bool,
}

/// Top-level outcome of CLI argument parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliOutcome {
    Run(CliConfig),
    ShowHelp,
    ShowVersion,
}

impl CliConfig {
    /// Usage help string printed for `-h` / `--help`.
    pub const USAGE: &'static str = "\
DeckBoot Companion Manager — Milestone 0 Gamescope PoC

USAGE:
  deckboot-ui [OPTIONS]

OPTIONS:
  --smoke-exit-ms <MS>   Open window, render frames, print diagnostics, and exit cleanly after <MS> ms
                         (also read from DECKBOOT_SMOKE_EXIT_MS)
  --fullscreen           Open the window in fullscreen mode (default: centered 1280x800)
  -V, --version          Print version banner and exit
  -h, --help             Print this help message and exit";

    /// Parses process arguments and `DECKBOOT_SMOKE_EXIT_MS` from the current environment.
    pub fn from_env() -> Result<CliOutcome, String> {
        let env_smoke = env::var("DECKBOOT_SMOKE_EXIT_MS").ok();
        Self::parse(env::args(), env_smoke.as_deref())
    }

    /// Parses CLI arguments with an optional `DECKBOOT_SMOKE_EXIT_MS` fallback.
    pub fn parse<I, S>(args: I, env_smoke_ms: Option<&str>) -> Result<CliOutcome, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut smoke_exit = match env_smoke_ms {
            Some(raw) if !raw.trim().is_empty() => Some(parse_ms(raw, "DECKBOOT_SMOKE_EXIT_MS")?),
            _ => None,
        };
        let mut fullscreen = false;

        let mut iter = args.into_iter().skip(1);
        while let Some(arg) = iter.next() {
            let arg = arg.as_ref();
            match arg {
                "-h" | "--help" => return Ok(CliOutcome::ShowHelp),
                "-V" | "--version" => return Ok(CliOutcome::ShowVersion),
                "--fullscreen" => fullscreen = true,
                "--smoke-exit-ms" => {
                    let Some(val) = iter.next() else {
                        return Err("--smoke-exit-ms requires a millisecond value".to_string());
                    };
                    smoke_exit = Some(parse_ms(val.as_ref(), "--smoke-exit-ms")?);
                }
                _ if arg.starts_with("--smoke-exit-ms=") => {
                    let raw = &arg["--smoke-exit-ms=".len()..];
                    smoke_exit = Some(parse_ms(raw, "--smoke-exit-ms")?);
                }
                unknown => {
                    return Err(format!("unknown argument: {unknown}\n\n{}", Self::USAGE));
                }
            }
        }

        Ok(CliOutcome::Run(Self {
            smoke_exit,
            fullscreen,
        }))
    }
}

fn parse_ms(raw: &str, source: &str) -> Result<Duration, String> {
    let trimmed = raw.trim();
    let ms: u64 = trimmed
        .parse()
        .map_err(|_| format!("invalid millisecond value for {source}: '{trimmed}'"))?;
    Ok(Duration::from_millis(ms))
}

/// Display backend expected to be chosen by `gpui-fast` on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayBackend {
    Wayland,
    X11,
    Headless,
    Native,
}

impl DisplayBackend {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Wayland => "Wayland",
            Self::X11 => "X11 (XWayland)",
            Self::Headless => "Headless",
            Self::Native => "Native OS",
        }
    }
}

/// Environment snapshot capturing display server, Gamescope, and Steam Input state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayDiagnostics {
    pub expected_backend: DisplayBackend,
    pub session_type: String,
    pub wayland_display: Option<String>,
    pub x11_display: Option<String>,
    pub gamescope_wayland_display: Option<String>,
    pub gamescope_detected: bool,
    pub gamescope_wsi_status: String,
    pub steam_deck_env: bool,
    pub has_sdl_controller_config: bool,
}

impl DisplayDiagnostics {
    /// Captures diagnostics from the current process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Captures diagnostics from a caller-provided environment lookup closure for
    /// the current target OS.
    #[must_use]
    pub fn from_lookup<F>(get: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        Self::from_lookup_for_unix_desktop(
            get,
            cfg!(any(target_os = "linux", target_os = "freebsd")),
        )
    }

    /// Captures diagnostics from a caller-provided environment lookup closure with
    /// an explicit Unix-desktop (`Wayland`/`X11`) vs native OS backend toggle so
    /// tests verify both Linux and Windows behavior deterministically on any host.
    #[must_use]
    pub fn from_lookup_for_unix_desktop<F>(mut get: F, is_unix_desktop: bool) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let non_empty = |val: Option<String>| val.filter(|s| !s.is_empty());

        let wayland_display = non_empty(get("WAYLAND_DISPLAY"));
        let x11_display = non_empty(get("DISPLAY"));
        let gamescope_wayland_display = non_empty(get("GAMESCOPE_WAYLAND_DISPLAY"));
        let gpui_headless = non_empty(get("GPUI_HEADLESS")).is_some();
        let session_type = non_empty(get("XDG_SESSION_TYPE")).unwrap_or_else(|| "unset".into());
        let enable_wsi = non_empty(get("ENABLE_GAMESCOPE_WSI"));
        let disable_wsi = non_empty(get("DISABLE_GAMESCOPE_WSI"));
        let steam_deck_env = non_empty(get("SteamDeck")).as_deref() == Some("1");
        let has_sdl_controller_config = non_empty(get("SDL_GAMECONTROLLERCONFIG")).is_some();

        let expected_backend = if gpui_headless {
            DisplayBackend::Headless
        } else if is_unix_desktop {
            if wayland_display.is_some() {
                DisplayBackend::Wayland
            } else if x11_display.is_some() {
                DisplayBackend::X11
            } else {
                DisplayBackend::Headless
            }
        } else {
            DisplayBackend::Native
        };

        let gamescope_detected = gamescope_wayland_display.is_some()
            || enable_wsi.as_deref() == Some("1")
            || session_type == "gamescope";

        let gamescope_wsi_status = if disable_wsi.as_deref() == Some("1") {
            "disabled (DISABLE_GAMESCOPE_WSI=1)".to_string()
        } else if enable_wsi.as_deref() == Some("1") {
            "enabled (ENABLE_GAMESCOPE_WSI=1)".to_string()
        } else {
            "default (unset)".to_string()
        };

        Self {
            expected_backend,
            session_type,
            wayland_display,
            x11_display,
            gamescope_wayland_display,
            gamescope_detected,
            gamescope_wsi_status,
            steam_deck_env,
            has_sdl_controller_config,
        }
    }
}
