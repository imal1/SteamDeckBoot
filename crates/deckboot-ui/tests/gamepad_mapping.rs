use std::time::Duration;

use deckboot_ui::focus::SemanticAction;
use deckboot_ui::gamepad::{
    GamepadCommand, MultiStickRepeater, StickAxis, StickRepeater, map_gamepad_button,
};
use gilrs::Button;

#[test]
fn analog_stick_applies_deadzone_hysteresis_and_repeat_timing() {
    let mut repeater = StickRepeater::new();

    // Small drift inside deadzone emits nothing
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.50, Duration::from_millis(0)),
        None
    );

    // Pushing past activation threshold (> 0.65) immediately emits MoveRight
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.80, Duration::from_millis(10)),
        Some(SemanticAction::MoveRight)
    );

    // Holding before initial delay (350ms) does not flood events
    assert_eq!(repeater.poll(Duration::from_millis(200)), None);
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.85, Duration::from_millis(250)),
        None
    );

    // Crossing initial delay (10 + 350 = 360ms) fires first repeat
    assert_eq!(
        repeater.poll(Duration::from_millis(360)),
        Some(SemanticAction::MoveRight)
    );

    // Subsequent repeats fire every 120ms
    assert_eq!(repeater.poll(Duration::from_millis(450)), None);
    assert_eq!(
        repeater.poll(Duration::from_millis(480)),
        Some(SemanticAction::MoveRight)
    );

    // Hysteresis: staying at 0.45 (> release threshold 0.35) keeps direction held
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.45, Duration::from_millis(500)),
        None
    );
    assert_eq!(
        repeater.poll(Duration::from_millis(600)),
        Some(SemanticAction::MoveRight)
    );

    // Dropping below release threshold (< 0.35) clears held state
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.20, Duration::from_millis(620)),
        None
    );
    assert_eq!(repeater.poll(Duration::from_millis(900)), None);

    // Immediate reversal from right -> left emits MoveLeft right away
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.90, Duration::from_millis(1000)),
        Some(SemanticAction::MoveRight)
    );
    assert_eq!(
        repeater.update(StickAxis::Horizontal, -0.90, Duration::from_millis(1050)),
        Some(SemanticAction::MoveLeft)
    );

    // Vertical axis: +Y is Up in gilrs, -Y is Down
    assert_eq!(
        repeater.update(StickAxis::Horizontal, 0.0, Duration::from_millis(1100)),
        None
    );
    assert_eq!(
        repeater.update(StickAxis::Vertical, 0.90, Duration::from_millis(1110)),
        Some(SemanticAction::MoveUp)
    );
    assert_eq!(
        repeater.update(StickAxis::Vertical, -0.90, Duration::from_millis(1120)),
        Some(SemanticAction::MoveDown)
    );
}

#[test]
fn maps_gilrs_buttons_to_semantic_commands() {
    assert_eq!(
        map_gamepad_button(Button::DPadUp),
        Some(GamepadCommand::Action(SemanticAction::MoveUp, "D-Pad Up"))
    );
    assert_eq!(
        map_gamepad_button(Button::DPadDown),
        Some(GamepadCommand::Action(
            SemanticAction::MoveDown,
            "D-Pad Down"
        ))
    );
    assert_eq!(
        map_gamepad_button(Button::DPadLeft),
        Some(GamepadCommand::Action(
            SemanticAction::MoveLeft,
            "D-Pad Left"
        ))
    );
    assert_eq!(
        map_gamepad_button(Button::DPadRight),
        Some(GamepadCommand::Action(
            SemanticAction::MoveRight,
            "D-Pad Right"
        ))
    );
    assert_eq!(
        map_gamepad_button(Button::South),
        Some(GamepadCommand::Action(SemanticAction::Confirm, "South (A)"))
    );
    assert_eq!(
        map_gamepad_button(Button::East),
        Some(GamepadCommand::Action(SemanticAction::Back, "East (B)"))
    );
    assert_eq!(
        map_gamepad_button(Button::Start),
        Some(GamepadCommand::Quit("Start"))
    );
    assert_eq!(map_gamepad_button(Button::North), None);
}

#[test]
fn multi_stick_repeater_prevents_jitter_starvation_and_isolates_gamepads() {
    let mut bank = MultiStickRepeater::new();
    let mut repeats_pad1 = Vec::new();

    // Deflect pad 1 right at t=0 and feed continuous analog jitter every 20ms.
    // Even though an axis event arrives on EVERY tick, hold-to-repeat must still fire.
    assert_eq!(
        bank.update(1u32, StickAxis::Horizontal, 0.82, Duration::from_millis(0)),
        Some(SemanticAction::MoveRight)
    );
    assert!(bank.poll_all(Duration::from_millis(0)).is_empty());

    let jitter_samples = [0.81_f32, 0.84, 0.79, 0.83, 0.80];
    for step in 1..=32u64 {
        let now = Duration::from_millis(step * 20);
        let sample = jitter_samples[(step as usize) % jitter_samples.len()];
        assert_eq!(bank.update(1u32, StickAxis::Horizontal, sample, now), None);
        for (id, action) in bank.poll_all(now) {
            assert_eq!(id, 1u32);
            repeats_pad1.push((now, action));
        }
    }

    assert_eq!(
        repeats_pad1,
        vec![
            (Duration::from_millis(360), SemanticAction::MoveRight),
            (Duration::from_millis(480), SemanticAction::MoveRight),
            (Duration::from_millis(600), SemanticAction::MoveRight),
        ],
        "continuous stick jitter must never starve hold-to-repeat"
    );

    // Multi-gamepad isolation: pad 2 deflecting and releasing must not clobber pad 1.
    assert_eq!(
        bank.update(2u32, StickAxis::Vertical, -0.90, Duration::from_millis(620)),
        Some(SemanticAction::MoveDown)
    );
    assert_eq!(
        bank.update(2u32, StickAxis::Horizontal, 0.0, Duration::from_millis(640)),
        None
    );

    // Pad 1 repeats on schedule at 720ms (600 + 120) while pad 2 has not reached 970ms yet.
    assert_eq!(
        bank.poll_all(Duration::from_millis(720)),
        vec![(1u32, SemanticAction::MoveRight)]
    );

    // At 980ms both pad 1 (due 840ms) and pad 2 (due 970ms) fire independently.
    assert_eq!(
        bank.poll_all(Duration::from_millis(980)),
        vec![
            (1u32, SemanticAction::MoveRight),
            (2u32, SemanticAction::MoveDown),
        ]
    );

    // Removing disconnected pad 1 stops its repeats without disturbing pad 2.
    bank.remove(1u32);
    assert_eq!(
        bank.poll_all(Duration::from_millis(1100)),
        vec![(2u32, SemanticAction::MoveDown)]
    );
}
