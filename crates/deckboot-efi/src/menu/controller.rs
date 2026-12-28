//! Pure `no_std + alloc` interactive Boot Manager menu state machine.
//!
//! Coordinates Boot Target selection, BootNext toggles, on-demand Deep Scan refresh,
//! BIOS setup entry, cancellable auto-boot countdown (`#8`), and unconditional ADR-0006
//! ASCII emergency degradation.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use boot_config::{BootConfig, LoadedConfig, RotationSetting};
use boot_render::{
    AsciiEmergencyEntry, AsciiEmergencyMenu, BannerLevel, BootTargetKind, DEFAULT_ACTION_BAR,
    MenuBanner, MenuEntryView, MenuTheme, MenuView,
};

use crate::discovery::{BootTarget, DiscoveryReport, MediaKind, ScanMode, TargetKind};
use crate::menu::input::MenuInputEvent;

/// Active rendering mode of the Boot Manager UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderMode {
    Graphical,
    AsciiEmergency { reason: String },
}

/// Side-effect requested by [`MenuController`] for the UEFI runtime loop (`#6`/`#7`/`#8`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    None,
    Redraw,
    BootTarget {
        target: Box<BootTarget>,
        use_bootnext: bool,
    },
    RequestDeepScan,
    RequestBiosSetup,
}

/// Pure `no_std` state machine driving the interactive Boot Manager menu.
#[derive(Debug, Clone)]
pub struct MenuController {
    mode: RenderMode,
    config: Option<BootConfig>,
    targets: Vec<BootTarget>,
    selected_index: usize,
    retry_missing: bool,
    bootnext_ids: BTreeSet<String>,
    countdown_secs: Option<u16>,
    banner: Option<MenuBanner>,
    last_scan_mode: ScanMode,
}

impl MenuController {
    /// Initializes the menu controller from a loaded configuration outcome, initial
    /// discovery report, and whether UEFI GOP graphics output is available.
    #[must_use]
    pub fn new(loaded_config: LoadedConfig, report: DiscoveryReport, gop_available: bool) -> Self {
        let mut bootnext_ids = BTreeSet::new();
        let (mode, config, countdown_secs) = match loaded_config {
            LoadedConfig::Graphical(cfg) => {
                for id in &cfg.bootnext_targets {
                    bootnext_ids.insert(id.to_ascii_uppercase());
                }
                if !gop_available {
                    (
                        RenderMode::AsciiEmergency {
                            reason: String::from("UEFI GOP graphics protocol unavailable"),
                        },
                        Some(cfg),
                        None,
                    )
                } else {
                    let countdown = if cfg.timeout_secs > 0 && !report.targets.is_empty() {
                        Some(cfg.timeout_secs)
                    } else {
                        None
                    };
                    (RenderMode::Graphical, Some(cfg), countdown)
                }
            }
            LoadedConfig::EmergencyAscii { reason } => {
                (RenderMode::AsciiEmergency { reason }, None, None)
            }
        };

        let resolved = resolve_default_index(config.as_ref(), &report.targets);
        let selected_index = resolved.unwrap_or_default();
        let countdown_secs = resolved.and(countdown_secs);
        let initial_banner = if report.targets.is_empty() {
            Some(MenuBanner {
                level: BannerLevel::Warning,
                text: String::from("No Boot Targets discovered - press [R] to Deep Scan"),
            })
        } else if resolved.is_none() {
            Some(MenuBanner {
                level: BannerLevel::Warning,
                text: String::from(DEFAULT_UNAVAILABLE),
            })
        } else if let Some(secs) = countdown_secs {
            Some(MenuBanner {
                level: BannerLevel::Info,
                text: format_countdown_banner(&report.targets[selected_index].label, secs),
            })
        } else {
            Some(MenuBanner {
                level: BannerLevel::Info,
                text: format!(
                    "{} scan complete: {} Boot Target(s)",
                    scan_mode_title(report.scan_mode),
                    report.targets.len()
                ),
            })
        };

        Self {
            mode,
            config,
            targets: report.targets,
            selected_index,
            retry_missing: false,
            bootnext_ids,
            countdown_secs,
            banner: initial_banner,
            last_scan_mode: report.scan_mode,
        }
    }

    #[must_use]
    pub const fn mode(&self) -> &RenderMode {
        &self.mode
    }

    #[must_use]
    pub const fn is_emergency_ascii(&self) -> bool {
        matches!(self.mode, RenderMode::AsciiEmergency { .. })
    }

    #[must_use]
    pub const fn config(&self) -> Option<&BootConfig> {
        self.config.as_ref()
    }

    #[must_use]
    pub fn targets(&self) -> &[BootTarget] {
        &self.targets
    }

    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    #[must_use]
    pub fn selected_target(&self) -> Option<&BootTarget> {
        if self.retry_missing {
            return None;
        }
        self.targets.get(self.selected_index)
    }

    /// A retry after an unsuccessful handoff belongs to the exact failed ID.
    /// If it disappeared, require explicit selection before Confirm or B.
    #[must_use]
    pub fn focus_retry(&mut self, id: &str) -> bool {
        self.disable_countdown();
        if let Some(index) = self
            .targets
            .iter()
            .position(|t| t.id.eq_ignore_ascii_case(id))
        {
            self.selected_index = index;
            self.retry_missing = false;
            true
        } else {
            self.retry_missing = true;
            self.set_error_banner("Failed target unavailable - select another system");
            false
        }
    }

    #[must_use]
    pub fn is_bootnext_enabled(&self, target_id: &str) -> bool {
        self.bootnext_ids.contains(&target_id.to_ascii_uppercase())
    }

    #[must_use]
    pub const fn countdown_secs(&self) -> Option<u16> {
        self.countdown_secs
    }

    #[must_use]
    pub const fn banner(&self) -> Option<&MenuBanner> {
        self.banner.as_ref()
    }

    #[must_use]
    pub const fn last_scan_mode(&self) -> ScanMode {
        self.last_scan_mode
    }

    #[must_use]
    pub fn rotation_setting(&self) -> RotationSetting {
        self.config
            .as_ref()
            .map_or(RotationSetting::Auto, |c| c.rotation)
    }

    /// Unconditionally switches to built-in ASCII emergency fallback mode (ADR-0006),
    /// disabling auto-countdown while preserving all discovered Boot Targets.
    pub fn degrade_to_ascii(&mut self, reason: impl Into<String>) {
        self.mode = RenderMode::AsciiEmergency {
            reason: reason.into(),
        };
        self.disable_countdown();
    }

    /// Cancels active auto-boot countdown and displays a warning banner explaining why
    /// auto-boot was paused (used by `#8` Boot-Loop Guard).
    pub fn pause_countdown(&mut self, reason: impl Into<String>) {
        self.countdown_secs = None;
        self.banner = Some(MenuBanner {
            level: BannerLevel::Warning,
            text: reason.into(),
        });
    }

    /// Configures active countdown seconds (refreshes the live countdown banner when active).
    /// Never activates countdown in ASCII emergency mode or with zero targets.
    pub fn set_countdown_secs(&mut self, secs: Option<u16>) {
        if self.is_emergency_ascii()
            || self.targets.is_empty()
            || resolve_default_index(self.config.as_ref(), &self.targets).is_none()
        {
            self.countdown_secs = None;
            return;
        }
        match secs {
            Some(n) if n > 0 => {
                self.countdown_secs = Some(n);
                if let Some(target) = self.selected_target() {
                    self.banner = Some(MenuBanner {
                        level: BannerLevel::Info,
                        text: format_countdown_banner(&target.label, n),
                    });
                }
            }
            _ => {
                self.disable_countdown();
            }
        }
    }

    /// Disables auto-boot countdown without replacing non-countdown banners.
    pub fn disable_countdown(&mut self) {
        let had = self.countdown_secs.take().is_some();
        if had
            && self
                .banner
                .as_ref()
                .is_some_and(|b| b.text.starts_with("Auto-booting "))
        {
            self.banner = Some(MenuBanner {
                level: BannerLevel::Info,
                text: format!(
                    "{} scan complete: {} Boot Target(s)",
                    scan_mode_title(self.last_scan_mode),
                    self.targets.len()
                ),
            });
        }
    }

    /// Displays an error banner (e.g. synchronous Chainload error from `#6`).
    pub fn set_error_banner(&mut self, message: impl Into<String>) {
        self.countdown_secs = None;
        self.banner = Some(MenuBanner {
            level: BannerLevel::Error,
            text: message.into(),
        });
    }

    /// Displays a warning banner without changing rendering mode.
    pub fn set_warning_banner(&mut self, message: impl Into<String>) {
        self.banner = Some(MenuBanner {
            level: BannerLevel::Warning,
            text: message.into(),
        });
    }

    pub fn clear_banner(&mut self) {
        self.banner = None;
    }

    /// Advances the auto-boot countdown by 1 second. Never auto-boots in ASCII emergency mode.
    pub fn tick_countdown_second(&mut self) -> MenuAction {
        if self.is_emergency_ascii() {
            self.countdown_secs = None;
            return MenuAction::None;
        }
        let Some(remaining) = self.countdown_secs else {
            return MenuAction::None;
        };
        if remaining <= 1 {
            self.countdown_secs = None;
            if let Some(target) = self.selected_target().cloned() {
                let use_bootnext = self.is_bootnext_enabled(&target.id);
                return MenuAction::BootTarget {
                    target: Box::new(target),
                    use_bootnext,
                };
            }
            return MenuAction::Redraw;
        }
        let next_secs = remaining - 1;
        self.countdown_secs = Some(next_secs);
        if let Some(target) = self.selected_target() {
            self.banner = Some(MenuBanner {
                level: BannerLevel::Info,
                text: format_countdown_banner(&target.label, next_secs),
            });
        }
        MenuAction::Redraw
    }

    /// Applies one normalized input event and returns the resulting [`MenuAction`].
    ///
    /// While an automatic countdown is running, **any** input event cancels the countdown
    /// immediately without executing an unwanted boot or firmware reboot (`#8`).
    pub fn handle_input(&mut self, event: MenuInputEvent) -> MenuAction {
        let had_countdown = self.countdown_secs.take().is_some();
        if self.retry_missing
            && !self.targets.is_empty()
            && matches!(
                event,
                MenuInputEvent::ToggleBootNext | MenuInputEvent::Confirm
            )
        {
            self.set_warning_banner("Selected target unavailable - select another system");
            return MenuAction::Redraw;
        }
        let reselected = self.retry_missing
            && !self.targets.is_empty()
            && (matches!(event, MenuInputEvent::MoveUp | MenuInputEvent::MoveDown)
                || matches!(event,MenuInputEvent::SelectIndex(i)|MenuInputEvent::ActivateIndex(i) if i<self.targets.len()));
        if reselected {
            self.retry_missing = false;
            if self.banner.as_ref().is_some_and(|b| {
                b.text
                    .ends_with("target unavailable - select another system")
            }) {
                self.clear_banner();
            }
        }

        match event {
            MenuInputEvent::MoveUp => {
                if had_countdown {
                    self.set_countdown_cancelled_banner();
                }
                if self.targets.is_empty() {
                    return if had_countdown {
                        MenuAction::Redraw
                    } else {
                        MenuAction::None
                    };
                }
                if self.selected_index == 0 {
                    self.selected_index = self.targets.len() - 1;
                } else {
                    self.selected_index -= 1;
                }
                MenuAction::Redraw
            }
            MenuInputEvent::MoveDown => {
                if had_countdown {
                    self.set_countdown_cancelled_banner();
                }
                if self.targets.is_empty() {
                    return if had_countdown {
                        MenuAction::Redraw
                    } else {
                        MenuAction::None
                    };
                }
                self.selected_index = (self.selected_index + 1) % self.targets.len();
                MenuAction::Redraw
            }
            MenuInputEvent::SelectIndex(idx) => {
                if had_countdown {
                    self.set_countdown_cancelled_banner();
                }
                if idx < self.targets.len() && (idx != self.selected_index || reselected) {
                    self.selected_index = idx;
                    MenuAction::Redraw
                } else if had_countdown {
                    MenuAction::Redraw
                } else {
                    MenuAction::None
                }
            }
            MenuInputEvent::ActivateIndex(idx) => {
                if had_countdown {
                    if idx < self.targets.len() {
                        self.selected_index = idx;
                    }
                    self.set_countdown_cancelled_banner();
                    return MenuAction::Redraw;
                }
                if idx < self.targets.len() {
                    self.selected_index = idx;
                    self.confirm_selected()
                } else {
                    MenuAction::None
                }
            }
            MenuInputEvent::Confirm => {
                if had_countdown {
                    self.set_countdown_cancelled_banner();
                    return MenuAction::Redraw;
                }
                self.confirm_selected()
            }
            MenuInputEvent::DeepScan => {
                self.banner = Some(MenuBanner {
                    level: BannerLevel::Info,
                    text: String::from("Running Deep Scan (ConnectController)..."),
                });
                MenuAction::RequestDeepScan
            }
            MenuInputEvent::ToggleBootNext => {
                let Some(target) = self.selected_target().cloned() else {
                    self.banner = Some(MenuBanner {
                        level: BannerLevel::Warning,
                        text: String::from("No Boot Target selected to toggle BootNext"),
                    });
                    return MenuAction::Redraw;
                };
                let key = target.id.to_ascii_uppercase();
                let enabled = if self.bootnext_ids.contains(&key) {
                    self.bootnext_ids.remove(&key);
                    false
                } else {
                    self.bootnext_ids.insert(key);
                    true
                };
                if let Some(cfg) = self.config.as_mut() {
                    cfg.set_bootnext_target(&target.id, enabled);
                }
                self.banner = Some(MenuBanner {
                    level: BannerLevel::Info,
                    text: format!(
                        "BootNext {} for {}",
                        if enabled { "ENABLED" } else { "DISABLED" },
                        target.label
                    ),
                });
                MenuAction::Redraw
            }
            MenuInputEvent::EnterBios => {
                if had_countdown {
                    self.set_countdown_cancelled_banner();
                    return MenuAction::Redraw;
                }
                self.banner = Some(MenuBanner {
                    level: BannerLevel::Info,
                    text: String::from("Requesting reboot into UEFI Firmware Setup (BIOS)..."),
                });
                MenuAction::RequestBiosSetup
            }
            MenuInputEvent::CancelCountdown => {
                if had_countdown {
                    self.set_countdown_cancelled_banner();
                    MenuAction::Redraw
                } else {
                    MenuAction::None
                }
            }
        }
    }

    /// Replaces the Boot Target list after a Fast or Deep discovery pass while preserving
    /// focus on the previously selected target when still present.
    pub fn apply_discovery_report(&mut self, report: DiscoveryReport) {
        self.disable_countdown();
        let previous = self
            .selected_target()
            .map(|t| (t.id.clone(), t.partition.device_path_bytes.clone()));
        self.last_scan_mode = report.scan_mode;
        self.targets = report.targets;

        if self.targets.is_empty() {
            self.retry_missing |= previous.is_some();
            self.selected_index = 0;
            self.banner = Some(MenuBanner {
                level: BannerLevel::Warning,
                text: format!(
                    "{} scan found 0 Boot Targets",
                    scan_mode_title(self.last_scan_mode)
                ),
            });
            return;
        }

        if let Some((prev, path)) = &previous
            && let Some(pos) = self.targets.iter().position(|t| {
                t.id.eq_ignore_ascii_case(prev) && t.partition.device_path_bytes == *path
            })
        {
            self.selected_index = pos;
        } else {
            self.selected_index = self.selected_index.min(self.targets.len() - 1);
            if previous.is_some() || self.retry_missing {
                self.retry_missing = true;
                self.set_error_banner("Selected target unavailable - select another system");
                return;
            }
        }

        self.banner = Some(MenuBanner {
            level: BannerLevel::Info,
            text: format!(
                "{} scan complete: {} Boot Target(s)",
                scan_mode_title(self.last_scan_mode),
                self.targets.len()
            ),
        });
    }

    /// Map logical touch coordinates to a visible entry in the active menu.
    #[must_use]
    pub fn touch_index(&self, w: u32, h: u32, x: u32, y: u32) -> Option<usize> {
        if self.is_emergency_ascii() {
            boot_render::ascii_fallback::ascii_row_hit_index(
                self.targets.len(),
                self.selected_index,
                w,
                h,
                x,
                y,
            )
        } else {
            boot_render::card_hit_index(
                &self.build_graphical_view(boot_config::VERSION, None),
                w,
                h,
                x,
                y,
            )
        }
    }

    /// Builds a [`MenuView`] for the locked `tiny-skia` Shared Render Core graphical menu.
    #[must_use]
    pub fn build_graphical_view(&self, version: &str, panel_hint: Option<String>) -> MenuView {
        let theme_cfg = self.config.as_ref().map(|c| &c.theme);
        let default_id = self
            .config
            .as_ref()
            .and_then(|c| c.default_target.as_deref());

        let entries = self
            .targets
            .iter()
            .map(|target| {
                let is_default = default_id.is_some_and(|def| {
                    target.id.eq_ignore_ascii_case(def) || target.label.eq_ignore_ascii_case(def)
                });
                let subtitle = match &target.detail {
                    Some(detail) => format!("{}  ({})", target.file_path, detail),
                    None => target.file_path.clone(),
                };
                MenuEntryView {
                    kind: map_target_kind(target.kind),
                    label: target.label.clone(),
                    subtitle,
                    media_badge: String::from(media_badge(target.media)),
                    bootnext_enabled: self.is_bootnext_enabled(&target.id),
                    is_default,
                }
            })
            .collect();

        MenuView {
            title: theme_cfg.map_or_else(|| String::from("DeckBoot"), |t| t.title.clone()),
            subtitle: theme_cfg.map_or_else(
                || String::from("Steam Deck UEFI Boot Manager"),
                |t| t.subtitle.clone(),
            ),
            version: String::from(version),
            entries,
            selected_index: self.selected_index,
            countdown_secs: self.countdown_secs,
            banner: self.banner.clone(),
            status_hint: panel_hint,
            action_bar: String::from(DEFAULT_ACTION_BAR),
            theme: theme_cfg.map_or_else(MenuTheme::default, MenuTheme::from_config),
        }
    }

    /// Builds the zero-external-dependency [`AsciiEmergencyMenu`] view model.
    #[must_use]
    pub fn build_ascii_view(&self, version: &str) -> AsciiEmergencyMenu {
        let fallback_reason = match &self.mode {
            RenderMode::AsciiEmergency { reason } => reason.clone(),
            RenderMode::Graphical => String::from("Manual ASCII view"),
        };
        let entries = self
            .targets
            .iter()
            .map(|target| AsciiEmergencyEntry {
                label: target.label.clone(),
                media_tag: String::from(media_badge(target.media)),
                file_path: target.file_path.clone(),
                bootnext_enabled: self.is_bootnext_enabled(&target.id),
            })
            .collect();

        AsciiEmergencyMenu {
            version: String::from(version),
            fallback_reason,
            entries,
            selected_index: self.selected_index,
            status_line: self.banner.as_ref().map(|b| b.text.clone()),
        }
    }

    fn set_countdown_cancelled_banner(&mut self) {
        self.banner = Some(MenuBanner {
            level: BannerLevel::Info,
            text: String::from("Auto-boot countdown cancelled"),
        });
    }

    fn confirm_selected(&mut self) -> MenuAction {
        let Some(target) = self.selected_target().cloned() else {
            self.banner = Some(MenuBanner {
                level: BannerLevel::Warning,
                text: String::from("No Boot Target available; press [R] to run Deep Scan"),
            });
            return MenuAction::Redraw;
        };
        let use_bootnext = self.is_bootnext_enabled(&target.id);
        MenuAction::BootTarget {
            target: Box::new(target),
            use_bootnext,
        }
    }
}

fn format_countdown_banner(target_label: &str, secs: u16) -> String {
    format!("Auto-booting {target_label} in {secs}s - press any key to cancel")
}

pub(crate) const DEFAULT_UNAVAILABLE: &str = "Default missing or ambiguous - choose a system";

pub(crate) fn resolve_default_index(
    config: Option<&BootConfig>,
    targets: &[BootTarget],
) -> Option<usize> {
    let Some(key) = config.and_then(|c| c.default_target.as_deref()) else {
        return targets
            .first()
            .filter(|t| !t.partition.has_cloned_guid())
            .map(|_| 0);
    };
    let mut matches = targets.iter().enumerate().filter(|(_, t)| {
        t.id.eq_ignore_ascii_case(key) || (!key.contains(':') && t.label.eq_ignore_ascii_case(key))
    });
    let (index, target) = matches.next()?;
    (matches.next().is_none() && !target.partition.has_cloned_guid()).then_some(index)
}

const fn map_target_kind(kind: TargetKind) -> BootTargetKind {
    match kind {
        TargetKind::SteamOs => BootTargetKind::SteamOs,
        TargetKind::Windows => BootTargetKind::Windows,
        TargetKind::LinuxDistro | TargetKind::UapiUki | TargetKind::Fallback => {
            BootTargetKind::LinuxUki
        }
    }
}

const fn media_badge(media: MediaKind) -> &'static str {
    match media {
        MediaKind::Internal => "INT",
        MediaKind::SdCard => "SD",
        MediaKind::External => "EXT",
        MediaKind::Unknown => "DISK",
    }
}

const fn scan_mode_title(mode: ScanMode) -> &'static str {
    match mode {
        ScanMode::Fast => "Fast",
        ScanMode::Deep => "Deep",
    }
}
