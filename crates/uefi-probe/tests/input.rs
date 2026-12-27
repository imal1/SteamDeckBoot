use uefi_probe::input::{
    EventRing, KeyCode, ProbeInputEvent, SCAN_CODE_DOWN, SCAN_CODE_ESCAPE, SCAN_CODE_UP,
    SCAN_CODE_VOLUME_DOWN, SCAN_CODE_VOLUME_UP, format_input_event, is_exit_event,
    normalize_axis_percent,
};

#[test]
fn detects_escape_and_q_as_clean_exit_keys_across_input_and_input_ex() {
    let esc = ProbeInputEvent::SimpleTextInput {
        handle_index: 0,
        is_con_in: true,
        key: KeyCode::Special(SCAN_CODE_ESCAPE),
    };
    let lower_q = ProbeInputEvent::SimpleTextInput {
        handle_index: 0,
        is_con_in: true,
        key: KeyCode::Printable(u16::from(b'q')),
    };
    let upper_q_ex = ProbeInputEvent::SimpleTextInputEx {
        handle_index: 1,
        is_con_in: false,
        key: KeyCode::Printable(u16::from(b'Q')),
        shift_state: Some(0x8000_0002),
        toggle_state: None,
    };
    let up = ProbeInputEvent::SimpleTextInput {
        handle_index: 0,
        is_con_in: true,
        key: KeyCode::Special(SCAN_CODE_UP),
    };
    let touch = ProbeInputEvent::AbsolutePointer {
        handle_index: 0,
        x: 400,
        y: 640,
        z: 0,
        min_x: 0,
        max_x: 800,
        min_y: 0,
        max_y: 1280,
        active_buttons: 1,
    };

    assert!(is_exit_event(&esc));
    assert!(is_exit_event(&lower_q));
    assert!(is_exit_event(&upper_q_ex));
    assert!(!is_exit_event(&up));
    assert!(!is_exit_event(&touch));
}

#[test]
fn formats_all_four_uefi_input_protocols_with_human_readable_details() {
    let key_ev = ProbeInputEvent::SimpleTextInput {
        handle_index: 0,
        is_con_in: true,
        key: KeyCode::Special(SCAN_CODE_VOLUME_UP),
    };
    let key_line = format_input_event(&key_ev);
    assert!(key_line.contains("Input"), "got: {key_line}");
    assert!(key_line.contains("VOL_UP"), "got: {key_line}");
    assert!(key_line.contains("0x0080"), "got: {key_line}");

    let key_ex_ev = ProbeInputEvent::SimpleTextInputEx {
        handle_index: 2,
        is_con_in: false,
        key: KeyCode::Special(SCAN_CODE_DOWN),
        shift_state: Some(0x8000_0002),
        toggle_state: Some(0x80),
    };
    let key_ex_line = format_input_event(&key_ex_ev);
    assert!(key_ex_line.contains("InputEx"), "got: {key_ex_line}");
    assert!(key_ex_line.contains("DOWN"), "got: {key_ex_line}");
    assert!(key_ex_line.contains("shift="), "got: {key_ex_line}");

    let ptr_ev = ProbeInputEvent::SimplePointer {
        handle_index: 1,
        dx: -12,
        dy: 5,
        dz: 0,
        left: true,
        right: false,
    };
    let ptr_line = format_input_event(&ptr_ev);
    assert!(ptr_line.contains("Pointer"), "got: {ptr_line}");
    assert!(ptr_line.contains("dx=-12"), "got: {ptr_line}");
    assert!(ptr_line.contains("dy=5"), "got: {ptr_line}");
    assert!(ptr_line.contains("L=1"), "got: {ptr_line}");

    let abs_ev = ProbeInputEvent::AbsolutePointer {
        handle_index: 0,
        x: 400,
        y: 640,
        z: 0,
        min_x: 0,
        max_x: 800,
        min_y: 0,
        max_y: 1280,
        active_buttons: 1,
    };
    let abs_line = format_input_event(&abs_ev);
    assert!(abs_line.contains("AbsPointer"), "got: {abs_line}");
    assert!(abs_line.contains("400"), "got: {abs_line}");
    assert!(abs_line.contains("640"), "got: {abs_line}");
    assert!(abs_line.contains("50%"), "got: {abs_line}");
    assert!(abs_line.contains("btn=0x1"), "got: {abs_line}");

    // Ensure volume down scan code constant is mapped too.
    let vol_down = format_input_event(&ProbeInputEvent::SimpleTextInput {
        handle_index: 0,
        is_con_in: false,
        key: KeyCode::Special(SCAN_CODE_VOLUME_DOWN),
    });
    assert!(vol_down.contains("VOL_DOWN"), "got: {vol_down}");
}

#[test]
fn normalizes_absolute_pointer_axes_safely_and_evicts_old_ring_entries() {
    assert_eq!(normalize_axis_percent(0, 0, 1000), Some(0));
    assert_eq!(normalize_axis_percent(500, 0, 1000), Some(50));
    assert_eq!(normalize_axis_percent(1000, 0, 1000), Some(100));
    assert_eq!(normalize_axis_percent(1500, 0, 1000), Some(100));
    assert_eq!(normalize_axis_percent(5, 10, 10), None);

    let mut ring = EventRing::new(3);
    ring.push(String::from("e1"));
    ring.push(String::from("e2"));
    ring.push(String::from("e3"));
    ring.push(String::from("e4"));
    assert_eq!(
        ring.lines(),
        &[String::from("e2"), String::from("e3"), String::from("e4")]
    );
}
