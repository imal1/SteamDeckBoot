use deckboot_ui::focus::{FocusEffect, FocusState, InputEvent, InputSource, SemanticAction};

#[test]
fn horizontal_navigation_wraps_within_boot_target_row() {
    let mut state = FocusState::new_poc_default();

    // Starts on first Boot Target (SteamOS, index 0)
    assert_eq!(state.focused_index(), 0);
    assert_eq!(state.focused_item().id, "steamos");

    // Right -> Windows (1) -> UEFI Firmware (2) -> wraps back to SteamOS (0)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveRight,
            "D-Pad Right"
        )),
        FocusEffect::FocusMoved { from: 0, to: 1 }
    );
    assert_eq!(state.focused_item().id, "windows");

    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveRight,
            "D-Pad Right"
        )),
        FocusEffect::FocusMoved { from: 1, to: 2 }
    );
    assert_eq!(state.focused_item().id, "firmware");

    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveRight,
            "D-Pad Right"
        )),
        FocusEffect::FocusMoved { from: 2, to: 0 }
    );
    assert_eq!(state.focused_item().id, "steamos");

    // Left from first card wraps to last card in the same row (firmware, index 2)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Keyboard,
            SemanticAction::MoveLeft,
            "ArrowLeft"
        )),
        FocusEffect::FocusMoved { from: 0, to: 2 }
    );
    assert_eq!(state.focused_item().id, "firmware");
}

#[test]
fn vertical_navigation_clamps_row_bounds_and_ragged_columns() {
    let mut state = FocusState::new_poc_default();

    // MoveUp at top row clamps (no wrap)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveUp,
            "D-Pad Up"
        )),
        FocusEffect::Unchanged
    );
    assert_eq!(state.focused_index(), 0);

    // Move to row 0 col 2 (firmware, index 2), then MoveDown clamps to row 1 col 1 (exit, index 4)
    state.apply(InputEvent::new(
        InputSource::Gamepad,
        SemanticAction::MoveLeft,
        "D-Pad Left",
    ));
    assert_eq!(state.focused_item().id, "firmware");

    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveDown,
            "D-Pad Down"
        )),
        FocusEffect::FocusMoved { from: 2, to: 4 }
    );
    assert_eq!(state.focused_item().id, "exit");

    // MoveDown at bottom row clamps (no wrap)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Keyboard,
            SemanticAction::MoveDown,
            "ArrowDown"
        )),
        FocusEffect::Unchanged
    );
    assert_eq!(state.focused_item().id, "exit");

    // MoveLeft in row 1 wraps between clear-log (3) and exit (4)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveLeft,
            "D-Pad Left"
        )),
        FocusEffect::FocusMoved { from: 4, to: 3 }
    );
    assert_eq!(state.focused_item().id, "clear-log");

    // MoveUp from (row 1, col 0) goes to (row 0, col 0) steamos
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveUp,
            "D-Pad Up"
        )),
        FocusEffect::FocusMoved { from: 3, to: 0 }
    );
    assert_eq!(state.focused_item().id, "steamos");
}

#[test]
fn confirm_back_and_direct_pointer_selection_transitions() {
    let mut state = FocusState::new_poc_default();

    assert_eq!(state.confirmed_index(), None);

    // Direct pointer select moves focus directly to Windows (index 1)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::SelectIndex(1),
            "Mouse Click"
        )),
        FocusEffect::FocusMoved { from: 0, to: 1 }
    );
    assert_eq!(state.focused_item().id, "windows");

    // Out-of-bounds SelectIndex is ignored safely without panicking
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Touch,
            SemanticAction::SelectIndex(99),
            "Invalid Tap"
        )),
        FocusEffect::Unchanged
    );
    assert_eq!(state.focused_index(), 1);

    // Confirm on BootTarget sets confirmed_index and emits Confirmed
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::Confirm,
            "Gamepad South (A)"
        )),
        FocusEffect::Confirmed { index: 1 }
    );
    assert_eq!(state.confirmed_index(), Some(1));
    assert_eq!(state.confirmed_item().map(|i| i.id), Some("windows"));

    // Back dismisses active confirmation first
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::Back,
            "Gamepad East (B)"
        )),
        FocusEffect::ConfirmationDismissed { index: 1 }
    );
    assert_eq!(state.confirmed_index(), None);

    // Back when no confirmation is active signals BackAtRoot (does not panic or exit implicitly)
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Keyboard,
            SemanticAction::Back,
            "Escape"
        )),
        FocusEffect::BackAtRoot
    );

    // Confirm on Exit control returns ExitRequested
    state.apply(InputEvent::new(
        InputSource::Touch,
        SemanticAction::SelectIndex(4),
        "Touch Tap Exit",
    ));
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Touch,
            SemanticAction::Confirm,
            "Touch Tap Exit"
        )),
        FocusEffect::ExitRequested
    );
}

#[test]
fn tracks_simultaneous_multimodal_sources_and_bounded_event_log() {
    let mut state = FocusState::new_poc_default();

    assert_eq!(state.last_source(), None);
    assert_eq!(state.source_count(InputSource::Gamepad), 0);
    assert!(state.event_log().is_empty());

    // Interleave Gamepad, Keyboard, Pointer, and Touch inputs
    state.apply(InputEvent::new(
        InputSource::Gamepad,
        SemanticAction::MoveRight,
        "D-Pad Right",
    ));
    state.apply(InputEvent::new(
        InputSource::Keyboard,
        SemanticAction::Confirm,
        "Enter",
    ));
    state.apply(InputEvent::new(
        InputSource::Pointer,
        SemanticAction::SelectIndex(2),
        "Left Click",
    ));
    state.apply(InputEvent::new(
        InputSource::Touch,
        SemanticAction::Back,
        "Touch Back",
    ));

    assert_eq!(state.last_source(), Some(InputSource::Touch));
    assert_eq!(state.last_action(), Some(SemanticAction::Back));
    assert_eq!(state.source_count(InputSource::Gamepad), 1);
    assert_eq!(state.source_count(InputSource::Keyboard), 1);
    assert_eq!(state.source_count(InputSource::Pointer), 1);
    assert_eq!(state.source_count(InputSource::Touch), 1);
    assert_eq!(state.event_log().len(), 4);
    assert_eq!(state.event_log()[0].seq, 1);
    assert_eq!(state.event_log()[3].seq, 4);
    assert_eq!(state.event_log()[3].source, InputSource::Touch);
    assert!(!state.status_message().is_empty());

    // Flood 20 more events and verify the log stays bounded at MAX_EVENT_LOG_LEN (12)
    for idx in 0..20 {
        state.apply(InputEvent::new(
            InputSource::Gamepad,
            SemanticAction::MoveRight,
            format!("Stick Right #{idx}"),
        ));
    }
    assert_eq!(state.event_log().len(), FocusState::MAX_EVENT_LOG_LEN);
    assert_eq!(state.event_log().back().map(|e| e.seq), Some(24));
    assert_eq!(state.source_count(InputSource::Gamepad), 21);

    // Confirming ClearLog resets counters and clears the log
    state.apply(InputEvent::new(
        InputSource::Keyboard,
        SemanticAction::SelectIndex(3),
        "Select ClearLog",
    ));
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Keyboard,
            SemanticAction::Confirm,
            "Enter ClearLog"
        )),
        FocusEffect::LogCleared
    );
    assert!(state.event_log().is_empty());
    assert_eq!(state.source_count(InputSource::Gamepad), 0);
    assert_eq!(state.source_count(InputSource::Keyboard), 0);
    assert_eq!(state.source_count(InputSource::Pointer), 0);
    assert_eq!(state.source_count(InputSource::Touch), 0);
}

#[test]
fn maps_keyboard_navigation_confirm_back_and_quit_keys() {
    use deckboot_ui::focus::{KeyCommand, map_key_to_command};

    assert_eq!(
        map_key_to_command("up"),
        Some(KeyCommand::Action(SemanticAction::MoveUp))
    );
    assert_eq!(
        map_key_to_command("w"),
        Some(KeyCommand::Action(SemanticAction::MoveUp))
    );
    assert_eq!(
        map_key_to_command("down"),
        Some(KeyCommand::Action(SemanticAction::MoveDown))
    );
    assert_eq!(
        map_key_to_command("s"),
        Some(KeyCommand::Action(SemanticAction::MoveDown))
    );
    assert_eq!(
        map_key_to_command("left"),
        Some(KeyCommand::Action(SemanticAction::MoveLeft))
    );
    assert_eq!(
        map_key_to_command("a"),
        Some(KeyCommand::Action(SemanticAction::MoveLeft))
    );
    assert_eq!(
        map_key_to_command("right"),
        Some(KeyCommand::Action(SemanticAction::MoveRight))
    );
    assert_eq!(
        map_key_to_command("d"),
        Some(KeyCommand::Action(SemanticAction::MoveRight))
    );
    assert_eq!(
        map_key_to_command("enter"),
        Some(KeyCommand::Action(SemanticAction::Confirm))
    );
    assert_eq!(
        map_key_to_command("space"),
        Some(KeyCommand::Action(SemanticAction::Confirm))
    );
    assert_eq!(
        map_key_to_command("escape"),
        Some(KeyCommand::Action(SemanticAction::Back))
    );
    assert_eq!(
        map_key_to_command("backspace"),
        Some(KeyCommand::Action(SemanticAction::Back))
    );
    assert_eq!(map_key_to_command("q"), Some(KeyCommand::Quit));
    assert_eq!(map_key_to_command("Q"), Some(KeyCommand::Quit));
    assert_eq!(map_key_to_command("tab"), None);
}

#[test]
fn activate_index_focuses_and_confirms_in_one_event_without_double_counting() {
    let mut state = FocusState::new_poc_default();

    // Clicking an unfocused Boot Target card focuses and confirms in a single event (+1 count).
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::ActivateIndex(1),
            "Tap/Click Windows 11"
        )),
        FocusEffect::Confirmed { index: 1 }
    );
    assert_eq!(state.focused_index(), 1);
    assert_eq!(state.confirmed_index(), Some(1));
    assert_eq!(state.source_count(InputSource::Pointer), 1);
    assert_eq!(state.event_log().len(), 1);
    assert_eq!(
        state.event_log().back().map(|e| e.action),
        Some(SemanticAction::ActivateIndex(1))
    );

    // Clicking the already-focused card again emits one clean confirmation event (count -> 2).
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::ActivateIndex(1),
            "Tap/Click Windows 11"
        )),
        FocusEffect::Confirmed { index: 1 }
    );
    assert_eq!(state.source_count(InputSource::Pointer), 2);
    assert_eq!(state.event_log().len(), 2);

    // Out-of-bounds ActivateIndex is safely ignored.
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::ActivateIndex(99),
            "Out of bounds"
        )),
        FocusEffect::Unchanged
    );
    assert_eq!(state.focused_index(), 1);

    // ActivateIndex on ClearLog focuses and clears cleanly in one event.
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::ActivateIndex(3),
            "Tap/Click Clear Event Log"
        )),
        FocusEffect::LogCleared
    );
    assert_eq!(state.focused_index(), 3);
    assert_eq!(state.source_count(InputSource::Pointer), 0);
    assert!(state.event_log().is_empty());

    // ActivateIndex on Exit focuses and requests exit cleanly in one event.
    assert_eq!(
        state.apply(InputEvent::new(
            InputSource::Pointer,
            SemanticAction::ActivateIndex(4),
            "Tap/Click Exit PoC"
        )),
        FocusEffect::ExitRequested
    );
    assert_eq!(state.focused_index(), 4);
    assert_eq!(state.source_count(InputSource::Pointer), 1);
}
