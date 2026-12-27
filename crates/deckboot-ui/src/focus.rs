//! Unified semantic focus state machine for the DeckBoot Companion Manager PoC.

use std::collections::VecDeque;

/// Origin of a semantic navigation or activation input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputSource {
    Gamepad,
    Keyboard,
    Pointer,
    Touch,
}

impl InputSource {
    /// Human-readable label shown in the PoC status bar and event log.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gamepad => "Gamepad (gilrs)",
            Self::Keyboard => "Keyboard",
            Self::Pointer => "Pointer",
            Self::Touch => "Touch",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Gamepad => 0,
            Self::Keyboard => 1,
            Self::Pointer => 2,
            Self::Touch => 3,
        }
    }
}

/// High-level semantic action shared across gamepad, keyboard, pointer, and touch inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticAction {
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    Confirm,
    Back,
    SelectIndex(usize),
    ActivateIndex(usize),
}

impl SemanticAction {
    /// Short display label for logs and status summaries.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MoveUp => "MoveUp",
            Self::MoveDown => "MoveDown",
            Self::MoveLeft => "MoveLeft",
            Self::MoveRight => "MoveRight",
            Self::Confirm => "Confirm",
            Self::Back => "Back",
            Self::SelectIndex(_) => "SelectIndex",
            Self::ActivateIndex(_) => "ActivateIndex",
        }
    }
}

/// Incoming semantic input event tagged with its physical or emulated source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    pub source: InputSource,
    pub action: SemanticAction,
    pub detail: String,
}

impl InputEvent {
    #[must_use]
    pub fn new(source: InputSource, action: SemanticAction, detail: impl Into<String>) -> Self {
        Self {
            source,
            action,
            detail: detail.into(),
        }
    }
}

/// Action type for non-target Companion Manager controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlActionKind {
    ClearLog,
    Exit,
}

/// Domain category for a focusable PoC card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusItemKind {
    BootTarget {
        loader: &'static str,
        media: &'static str,
    },
    FirmwareSetup,
    Control(ControlActionKind),
}

/// A single focusable card or button positioned on a 2D semantic navigation grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusItem {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub row: usize,
    pub col: usize,
    pub kind: FocusItemKind,
}

/// Observable transition returned by [`FocusState::apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusEffect {
    FocusMoved { from: usize, to: usize },
    Confirmed { index: usize },
    ConfirmationDismissed { index: usize },
    BackAtRoot,
    LogCleared,
    ExitRequested,
    Unchanged,
}

/// Recorded semantic input event shown in the live PoC diagnostic log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLogEntry {
    pub seq: u64,
    pub source: InputSource,
    pub action: SemanticAction,
    pub detail: String,
    pub summary: String,
}

/// Unified semantic focus model for the Milestone 0 Gamescope PoC.
#[derive(Debug, Clone)]
pub struct FocusState {
    items: Vec<FocusItem>,
    focused_index: usize,
    confirmed_index: Option<usize>,
    last_source: Option<InputSource>,
    last_action: Option<SemanticAction>,
    source_counts: [u64; 4],
    next_seq: u64,
    event_log: VecDeque<EventLogEntry>,
    status_message: String,
}

impl FocusState {
    /// Maximum number of recent input events retained in memory.
    pub const MAX_EVENT_LOG_LEN: usize = 12;

    /// Builds the default Milestone 0 PoC grid:
    /// - Row 0: 3 Boot Target / Firmware cards (`steamos`, `windows`, `firmware`)
    /// - Row 1: 2 PoC control buttons (`clear-log`, `exit`)
    #[must_use]
    pub fn new_poc_default() -> Self {
        Self {
            items: vec![
                FocusItem {
                    id: "steamos",
                    title: "SteamOS",
                    subtitle: "Stage-1 OS Loader: steamcl.efi (Host ESP)",
                    row: 0,
                    col: 0,
                    kind: FocusItemKind::BootTarget {
                        loader: "steamcl.efi",
                        media: "Internal NVMe (Host ESP)",
                    },
                },
                FocusItem {
                    id: "windows",
                    title: "Windows 11",
                    subtitle: "Stage-1 OS Loader: bootmgfw.efi (Host ESP)",
                    row: 0,
                    col: 1,
                    kind: FocusItemKind::BootTarget {
                        loader: "bootmgfw.efi",
                        media: "Internal NVMe (Host ESP)",
                    },
                },
                FocusItem {
                    id: "firmware",
                    title: "UEFI Firmware",
                    subtitle: "Reboot into BIOS / UEFI Setup (read-only PoC)",
                    row: 0,
                    col: 2,
                    kind: FocusItemKind::FirmwareSetup,
                },
                FocusItem {
                    id: "clear-log",
                    title: "Clear Event Log",
                    subtitle: "Reset recorded input events & counters",
                    row: 1,
                    col: 0,
                    kind: FocusItemKind::Control(ControlActionKind::ClearLog),
                },
                FocusItem {
                    id: "exit",
                    title: "Exit PoC",
                    subtitle: "Close DeckBoot window cleanly",
                    row: 1,
                    col: 1,
                    kind: FocusItemKind::Control(ControlActionKind::Exit),
                },
            ],
            focused_index: 0,
            confirmed_index: None,
            last_source: None,
            last_action: None,
            source_counts: [0; 4],
            next_seq: 1,
            event_log: VecDeque::with_capacity(Self::MAX_EVENT_LOG_LEN),
            status_message: "Ready — read-only PoC (no NVRAM or ESP writes)".to_string(),
        }
    }

    #[must_use]
    pub fn items(&self) -> &[FocusItem] {
        &self.items
    }

    #[must_use]
    pub fn focused_index(&self) -> usize {
        self.focused_index
    }

    #[must_use]
    pub fn focused_item(&self) -> &FocusItem {
        &self.items[self.focused_index]
    }

    #[must_use]
    pub fn confirmed_index(&self) -> Option<usize> {
        self.confirmed_index
    }

    #[must_use]
    pub fn confirmed_item(&self) -> Option<&FocusItem> {
        self.confirmed_index.and_then(|idx| self.items.get(idx))
    }

    #[must_use]
    pub fn last_source(&self) -> Option<InputSource> {
        self.last_source
    }

    #[must_use]
    pub fn last_action(&self) -> Option<SemanticAction> {
        self.last_action
    }

    #[must_use]
    pub fn source_count(&self, source: InputSource) -> u64 {
        self.source_counts[source.index()]
    }

    #[must_use]
    pub fn event_log(&self) -> &VecDeque<EventLogEntry> {
        &self.event_log
    }

    #[must_use]
    pub fn status_message(&self) -> &str {
        &self.status_message
    }

    pub fn apply(&mut self, event: InputEvent) -> FocusEffect {
        let from = self.focused_index;
        let effect = match event.action {
            SemanticAction::MoveUp => self.move_vertical(-1, from),
            SemanticAction::MoveDown => self.move_vertical(1, from),
            SemanticAction::MoveLeft => self.move_horizontal(-1, from),
            SemanticAction::MoveRight => self.move_horizontal(1, from),
            SemanticAction::SelectIndex(target) => {
                if target >= self.items.len() || target == from {
                    FocusEffect::Unchanged
                } else {
                    self.focused_index = target;
                    FocusEffect::FocusMoved { from, to: target }
                }
            }
            SemanticAction::ActivateIndex(target) => {
                if target >= self.items.len() {
                    FocusEffect::Unchanged
                } else {
                    self.focused_index = target;
                    if let Some(early) = self.activate_focused(event.source, event.action) {
                        return early;
                    }
                    self.confirm_effect_for_focused()
                }
            }
            SemanticAction::Confirm => {
                if let Some(early) = self.activate_focused(event.source, event.action) {
                    return early;
                }
                self.confirm_effect_for_focused()
            }
            SemanticAction::Back => {
                if let Some(index) = self.confirmed_index.take() {
                    FocusEffect::ConfirmationDismissed { index }
                } else {
                    FocusEffect::BackAtRoot
                }
            }
        };

        let summary = self.describe_effect(effect);
        self.last_source = Some(event.source);
        self.last_action = Some(event.action);
        self.source_counts[event.source.index()] += 1;
        self.status_message = format!(
            "[{}] {} ({}) -> {}",
            event.source.label(),
            event.action.label(),
            event.detail,
            summary
        );

        let entry = EventLogEntry {
            seq: self.next_seq,
            source: event.source,
            action: event.action,
            detail: event.detail,
            summary,
        };
        self.next_seq += 1;
        if self.event_log.len() == Self::MAX_EVENT_LOG_LEN {
            self.event_log.pop_front();
        }
        self.event_log.push_back(entry);

        effect
    }

    fn activate_focused(
        &mut self,
        source: InputSource,
        action: SemanticAction,
    ) -> Option<FocusEffect> {
        if matches!(
            self.items[self.focused_index].kind,
            FocusItemKind::Control(ControlActionKind::ClearLog)
        ) {
            self.confirmed_index = None;
            self.source_counts = [0; 4];
            self.event_log.clear();
            self.last_source = Some(source);
            self.last_action = Some(action);
            self.status_message = "Event log and input counters cleared".to_string();
            return Some(FocusEffect::LogCleared);
        }
        None
    }

    fn confirm_effect_for_focused(&mut self) -> FocusEffect {
        let index = self.focused_index;
        match self.items[index].kind {
            FocusItemKind::BootTarget { .. } | FocusItemKind::FirmwareSetup => {
                self.confirmed_index = Some(index);
                FocusEffect::Confirmed { index }
            }
            FocusItemKind::Control(ControlActionKind::Exit) => FocusEffect::ExitRequested,
            FocusItemKind::Control(ControlActionKind::ClearLog) => FocusEffect::LogCleared,
        }
    }

    fn describe_effect(&self, effect: FocusEffect) -> String {
        match effect {
            FocusEffect::FocusMoved { to, .. } => {
                format!("Focus -> {}", self.items[to].title)
            }
            FocusEffect::Confirmed { index } => {
                format!("Confirmed {} (read-only PoC)", self.items[index].title)
            }
            FocusEffect::ConfirmationDismissed { index } => {
                format!("Dismissed {}", self.items[index].title)
            }
            FocusEffect::BackAtRoot => {
                "Back at root (press Esc/Q/Start or confirm Exit PoC to quit)".to_string()
            }
            FocusEffect::LogCleared => "Cleared log".to_string(),
            FocusEffect::ExitRequested => "Exit requested".to_string(),
            FocusEffect::Unchanged => {
                format!("Focus stays on {}", self.items[self.focused_index].title)
            }
        }
    }

    fn move_vertical(&mut self, delta: isize, from: usize) -> FocusEffect {
        let current = &self.items[from];
        let Some(target_row) = current.row.checked_add_signed(delta) else {
            return FocusEffect::Unchanged;
        };
        let row_indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| (item.row == target_row).then_some(idx))
            .collect();
        if row_indices.is_empty() {
            return FocusEffect::Unchanged;
        }
        let target_col = current.col.min(row_indices.len() - 1);
        let to = row_indices
            .iter()
            .copied()
            .find(|&idx| self.items[idx].col == target_col)
            .unwrap_or(row_indices[target_col]);
        self.focused_index = to;
        FocusEffect::FocusMoved { from, to }
    }

    fn move_horizontal(&mut self, delta: isize, from: usize) -> FocusEffect {
        let current_row = self.items[from].row;
        let row_indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| (item.row == current_row).then_some(idx))
            .collect();
        if row_indices.len() <= 1 {
            return FocusEffect::Unchanged;
        }
        let pos = row_indices.iter().position(|&idx| idx == from).unwrap_or(0);
        let len = row_indices.len() as isize;
        let next_pos = (pos as isize + delta).rem_euclid(len) as usize;
        let to = row_indices[next_pos];
        self.focused_index = to;
        FocusEffect::FocusMoved { from, to }
    }
}

/// High-level command decoded from a GPUI keystroke name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCommand {
    Action(SemanticAction),
    Quit,
}

/// Maps a GPUI keystroke name (`Keystroke::key`) into a semantic navigation/exit command.
#[must_use]
pub fn map_key_to_command(key: &str) -> Option<KeyCommand> {
    match key.to_ascii_lowercase().as_str() {
        "up" | "w" => Some(KeyCommand::Action(SemanticAction::MoveUp)),
        "down" | "s" => Some(KeyCommand::Action(SemanticAction::MoveDown)),
        "left" | "a" => Some(KeyCommand::Action(SemanticAction::MoveLeft)),
        "right" | "d" => Some(KeyCommand::Action(SemanticAction::MoveRight)),
        "enter" | "space" => Some(KeyCommand::Action(SemanticAction::Confirm)),
        "escape" | "backspace" => Some(KeyCommand::Action(SemanticAction::Back)),
        "q" => Some(KeyCommand::Quit),
        _ => None,
    }
}
