//! Native gamepad input via `gilrs` with analog stick deadzone/repeat debouncing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gilrs::{Axis, Button, EventType, Gilrs};

use crate::focus::SemanticAction;

/// Semantic command produced by a gamepad button press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadCommand {
    Action(SemanticAction, &'static str),
    Quit(&'static str),
}

/// Maps a `gilrs` button press to a DeckBoot semantic command.
#[must_use]
pub const fn map_gamepad_button(button: Button) -> Option<GamepadCommand> {
    match button {
        Button::DPadUp => Some(GamepadCommand::Action(SemanticAction::MoveUp, "D-Pad Up")),
        Button::DPadDown => Some(GamepadCommand::Action(
            SemanticAction::MoveDown,
            "D-Pad Down",
        )),
        Button::DPadLeft => Some(GamepadCommand::Action(
            SemanticAction::MoveLeft,
            "D-Pad Left",
        )),
        Button::DPadRight => Some(GamepadCommand::Action(
            SemanticAction::MoveRight,
            "D-Pad Right",
        )),
        Button::South => Some(GamepadCommand::Action(SemanticAction::Confirm, "South (A)")),
        Button::East => Some(GamepadCommand::Action(SemanticAction::Back, "East (B)")),
        Button::Start => Some(GamepadCommand::Quit("Start")),
        _ => None,
    }
}

/// Analog stick axis handled by [`StickRepeater`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StickAxis {
    Horizontal,
    Vertical,
}

/// Converts analog stick deflections into debounced discrete semantic navigation events.
///
/// Uses deadzone + hysteresis (activate at `|v| > 0.65`, release below `0.35`)
/// with an initial hold delay of 350ms and subsequent repeat cadence of 120ms.
#[derive(Debug, Clone)]
pub struct StickRepeater {
    x: f32,
    y: f32,
    active: Option<SemanticAction>,
    next_repeat_at: Option<Duration>,
}

impl Default for StickRepeater {
    fn default() -> Self {
        Self::new()
    }
}

impl StickRepeater {
    pub const ACTIVATE_THRESHOLD: f32 = 0.65;
    pub const RELEASE_THRESHOLD: f32 = 0.35;
    pub const INITIAL_REPEAT_DELAY: Duration = Duration::from_millis(350);
    pub const REPEAT_INTERVAL: Duration = Duration::from_millis(120);

    #[must_use]
    pub const fn new() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            active: None,
            next_repeat_at: None,
        }
    }

    /// Updates one analog axis at monotonic timestamp `now` and returns an immediate
    /// navigation action if the stick just entered a new direction.
    pub fn update(&mut self, axis: StickAxis, value: f32, now: Duration) -> Option<SemanticAction> {
        match axis {
            StickAxis::Horizontal => self.x = value,
            StickAxis::Vertical => self.y = value,
        }

        let candidate = self.dominant_direction();
        if candidate != self.active {
            self.active = candidate;
            self.next_repeat_at = candidate.map(|_| now + Self::INITIAL_REPEAT_DELAY);
            return candidate;
        }
        None
    }

    /// Polls whether a currently held stick direction is due for a repeat event at `now`.
    pub fn poll(&mut self, now: Duration) -> Option<SemanticAction> {
        let action = self.active?;
        let due = self.next_repeat_at?;
        if now >= due {
            self.next_repeat_at = Some(now + Self::REPEAT_INTERVAL);
            Some(action)
        } else {
            None
        }
    }

    fn dominant_direction(&self) -> Option<SemanticAction> {
        let ax = self.x.abs();
        let ay = self.y.abs();

        // Check hysteresis when a direction is already active.
        if let Some(current) = self.active {
            let current_val = match current {
                SemanticAction::MoveRight => self.x,
                SemanticAction::MoveLeft => -self.x,
                SemanticAction::MoveUp => self.y,
                SemanticAction::MoveDown => -self.y,
                _ => 0.0,
            };
            let opposite_or_other_exceeds_activate = match current {
                SemanticAction::MoveLeft | SemanticAction::MoveRight => {
                    ay > Self::ACTIVATE_THRESHOLD && ay > ax
                }
                SemanticAction::MoveUp | SemanticAction::MoveDown => {
                    ax > Self::ACTIVATE_THRESHOLD && ax > ay
                }
                _ => false,
            };
            if current_val >= Self::RELEASE_THRESHOLD && !opposite_or_other_exceeds_activate {
                return Some(current);
            }
        }

        if ax < Self::ACTIVATE_THRESHOLD && ay < Self::ACTIVATE_THRESHOLD {
            return None;
        }
        if ax >= ay {
            if self.x > 0.0 {
                Some(SemanticAction::MoveRight)
            } else {
                Some(SemanticAction::MoveLeft)
            }
        } else if self.y > 0.0 {
            Some(SemanticAction::MoveUp)
        } else {
            Some(SemanticAction::MoveDown)
        }
    }
}

/// Tracks independent [`StickRepeater`] state per connected gamepad identifier so
/// multiple gamepads never clobber each other's held stick state.
#[derive(Debug, Clone)]
pub struct MultiStickRepeater<K> {
    repeaters: Vec<(K, StickRepeater)>,
}

impl<K> Default for MultiStickRepeater<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> MultiStickRepeater<K> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            repeaters: Vec::new(),
        }
    }
}

impl<K: Copy + Eq> MultiStickRepeater<K> {
    /// Updates one analog axis for gamepad `id` at monotonic timestamp `now`.
    pub fn update(
        &mut self,
        id: K,
        axis: StickAxis,
        value: f32,
        now: Duration,
    ) -> Option<SemanticAction> {
        if let Some((_, repeater)) = self.repeaters.iter_mut().find(|(k, _)| *k == id) {
            return repeater.update(axis, value, now);
        }
        let mut repeater = StickRepeater::new();
        let action = repeater.update(axis, value, now);
        self.repeaters.push((id, repeater));
        action
    }

    /// Polls every tracked gamepad unconditionally and returns all due repeat actions.
    pub fn poll_all(&mut self, now: Duration) -> Vec<(K, SemanticAction)> {
        let mut due = Vec::new();
        for (id, repeater) in &mut self.repeaters {
            if let Some(action) = repeater.poll(now) {
                due.push((*id, action));
            }
        }
        due
    }

    /// Removes state for a disconnected gamepad so it cannot emit stale repeats.
    pub fn remove(&mut self, id: K) {
        self.repeaters.retain(|(k, _)| *k != id);
    }
}

/// Asynchronous messages pushed from the background `gilrs` thread into the GPUI view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamepadMessage {
    DevicesUpdated(Vec<String>),
    Action {
        action: SemanticAction,
        detail: String,
    },
    QuitRequested {
        detail: String,
    },
    InitError(String),
}

/// Handle owning the background `gilrs` polling thread. Dropping stops it cleanly.
pub struct GamepadListener {
    stop: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl Drop for GamepadListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Spawns a non-blocking background thread that owns `gilrs::Gilrs` and forwards
/// semantic gamepad events and connected device snapshots over `async-channel`.
#[must_use]
pub fn spawn_gamepad_listener() -> (GamepadListener, async_channel::Receiver<GamepadMessage>) {
    let (tx, rx) = async_channel::unbounded();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);

    let join_handle = std::thread::Builder::new()
        .name("deckboot-gamepad".to_string())
        .spawn(move || {
            let mut gilrs = match Gilrs::new() {
                Ok(g) => g,
                Err(err) => {
                    let _ = tx.send_blocking(GamepadMessage::InitError(err.to_string()));
                    return;
                }
            };

            let _ = tx.send_blocking(GamepadMessage::DevicesUpdated(connected_names(&gilrs)));

            let start = Instant::now();
            let mut repeaters = MultiStickRepeater::<gilrs::GamepadId>::new();

            while !stop_thread.load(Ordering::Relaxed) {
                if let Some(ev) = gilrs.next_event_blocking(Some(Duration::from_millis(25))) {
                    if !dispatch_gilrs_event(&gilrs, &ev, &mut repeaters, start.elapsed(), &tx) {
                        break;
                    }
                    // Drain any immediately queued events before polling repeat timers.
                    while let Some(next_ev) = gilrs.next_event() {
                        if !dispatch_gilrs_event(
                            &gilrs,
                            &next_ev,
                            &mut repeaters,
                            start.elapsed(),
                            &tx,
                        ) {
                            return;
                        }
                    }
                }

                // Poll active stick repeaters unconditionally on every tick so continuous
                // analog jitter events can never starve hold-to-repeat.
                for (pad_id, action) in repeaters.poll_all(start.elapsed()) {
                    let pad = gilrs.gamepad(pad_id);
                    let pad_name = pad.name();
                    let detail = format!("Left Stick Repeat ({}) [{pad_name}]", action.label());
                    if tx
                        .send_blocking(GamepadMessage::Action { action, detail })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
        .ok();

    (GamepadListener { stop, join_handle }, rx)
}

fn connected_names(gilrs: &Gilrs) -> Vec<String> {
    gilrs
        .gamepads()
        .filter(|(_, pad)| pad.is_connected())
        .map(|(_, pad)| pad.name().to_string())
        .collect()
}

fn dispatch_gilrs_event(
    gilrs: &Gilrs,
    ev: &gilrs::Event,
    repeaters: &mut MultiStickRepeater<gilrs::GamepadId>,
    elapsed: Duration,
    tx: &async_channel::Sender<GamepadMessage>,
) -> bool {
    let pad = gilrs.gamepad(ev.id);
    let pad_name = pad.name();
    match ev.event {
        EventType::Connected => tx
            .send_blocking(GamepadMessage::DevicesUpdated(connected_names(gilrs)))
            .is_ok(),
        EventType::Disconnected => {
            repeaters.remove(ev.id);
            tx.send_blocking(GamepadMessage::DevicesUpdated(connected_names(gilrs)))
                .is_ok()
        }
        EventType::ButtonPressed(button, _) => match map_gamepad_button(button) {
            Some(GamepadCommand::Action(action, label)) => tx
                .send_blocking(GamepadMessage::Action {
                    action,
                    detail: format!("{label} [{pad_name}]"),
                })
                .is_ok(),
            Some(GamepadCommand::Quit(label)) => tx
                .send_blocking(GamepadMessage::QuitRequested {
                    detail: format!("{label} [{pad_name}]"),
                })
                .is_ok(),
            None => true,
        },
        EventType::AxisChanged(Axis::LeftStickX, value, _) => {
            if let Some(action) = repeaters.update(ev.id, StickAxis::Horizontal, value, elapsed) {
                tx.send_blocking(GamepadMessage::Action {
                    action,
                    detail: format!("Left Stick X={value:.2} [{pad_name}]"),
                })
                .is_ok()
            } else {
                true
            }
        }
        EventType::AxisChanged(Axis::LeftStickY, value, _) => {
            if let Some(action) = repeaters.update(ev.id, StickAxis::Vertical, value, elapsed) {
                tx.send_blocking(GamepadMessage::Action {
                    action,
                    detail: format!("Left Stick Y={value:.2} [{pad_name}]"),
                })
                .is_ok()
            } else {
                true
            }
        }
        _ => true,
    }
}
