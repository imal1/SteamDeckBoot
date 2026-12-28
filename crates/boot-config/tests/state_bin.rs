use boot_config::state::{
    BootLoopState, BootLoopStateStatus, FLAG_AUTO_COUNTDOWN, FLAG_BOOTNEXT_PATH,
    FLAG_GUARDED_TARGET, FLAG_SYNC_START_FAILED, HOST_ESP_STATE_PATH, STATE_BIN_SIZE, STATE_MAGIC,
    STATE_VERSION, StateBinError, TARGET_ID_PREVIEW_MAX_BYTES, UEFI_STATE_PATH, crc32_ieee,
    hash_target_id,
};

#[test]
fn state_bin_constants_and_ieee_crc32_standard_vectors() {
    assert_eq!(UEFI_STATE_PATH, "\\EFI\\deckboot\\state.bin");
    assert_eq!(HOST_ESP_STATE_PATH, "/esp/EFI/deckboot/state.bin");
    assert_eq!(STATE_BIN_SIZE, 128);
    assert_eq!(&STATE_MAGIC, b"DKBTSTAT");
    assert_eq!(STATE_VERSION, 1);
    assert_eq!(FLAG_GUARDED_TARGET, 0x1);
    assert_eq!(FLAG_AUTO_COUNTDOWN, 0x2);

    // Independent ISO 3309 / IEEE 802.3 CRC-32 reference vectors.
    assert_eq!(crc32_ieee(b""), 0x0000_0000);
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

    // Default idle state encodes to exact 128 bytes with DKBTSTAT magic and round-trips cleanly.
    let idle = BootLoopState::idle();
    assert_eq!(idle.status, BootLoopStateStatus::Idle);
    let raw = idle.encode();
    assert_eq!(raw.len(), STATE_BIN_SIZE);
    assert_eq!(&raw[0..8], b"DKBTSTAT");
    assert_eq!(u16::from_le_bytes([raw[8], raw[9]]), STATE_VERSION);
    let decoded = BootLoopState::decode(&raw).expect("valid idle state must decode");
    assert_eq!(decoded, idle);

    // Corrupting any single bit in the header or payload must trigger ChecksumMismatch.
    let mut flipped = raw;
    flipped[16] ^= 0x01;
    assert!(matches!(
        BootLoopState::decode(&flipped),
        Err(StateBinError::ChecksumMismatch { .. })
    ));
}

#[test]
fn decode_rejects_all_malformed_and_corrupted_variants() {
    assert_eq!(
        BootLoopState::decode(&[0u8; 64]),
        Err(StateBinError::InvalidLength {
            found: 64,
            expected: STATE_BIN_SIZE,
        })
    );
    assert_eq!(
        BootLoopState::decode(&[0u8; 129]),
        Err(StateBinError::InvalidLength {
            found: 129,
            expected: STATE_BIN_SIZE,
        })
    );

    let mut bad_magic = BootLoopState::idle().encode();
    bad_magic[0..8].copy_from_slice(b"BADMAGIC");
    assert_eq!(
        BootLoopState::decode(&bad_magic),
        Err(StateBinError::InvalidMagic)
    );

    let mut bad_ver = BootLoopState::idle().encode();
    bad_ver[8..10].copy_from_slice(&99u16.to_le_bytes());
    let crc = crc32_ieee(&bad_ver[..124]);
    bad_ver[124..128].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        BootLoopState::decode(&bad_ver),
        Err(StateBinError::UnsupportedVersion {
            found: 99,
            supported: STATE_VERSION,
        })
    );

    let mut bad_status = BootLoopState::idle().encode();
    bad_status[10] = 0x7F;
    let crc = crc32_ieee(&bad_status[..124]);
    bad_status[124..128].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        BootLoopState::decode(&bad_status),
        Err(StateBinError::InvalidStatus(0x7F))
    );

    let mut bad_len = BootLoopState::idle().encode();
    bad_len[11] = (TARGET_ID_PREVIEW_MAX_BYTES as u8) + 1;
    let crc = crc32_ieee(&bad_len[..124]);
    bad_len[124..128].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        BootLoopState::decode(&bad_len),
        Err(StateBinError::InvalidPreviewLength(65))
    );

    let mut bad_utf8 = BootLoopState::idle().encode();
    bad_utf8[11] = 2;
    bad_utf8[40] = 0xFF;
    bad_utf8[41] = 0xFE;
    let crc = crc32_ieee(&bad_utf8[..124]);
    bad_utf8[124..128].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        BootLoopState::decode(&bad_utf8),
        Err(StateBinError::InvalidPreviewUtf8)
    );
}

#[test]
fn state_transitions_and_utf8_preview_truncation_roundtrip() {
    let target_id = "gpt:10000000-0000-4000-8000-000000000001:\\EFI\\steamos\\steamcl.efi";
    let target_id_upper = "GPT:10000000-0000-4000-8000-000000000001:\\EFI\\STEAMOS\\STEAMCL.EFI";
    assert_eq!(hash_target_id(target_id), hash_target_id(target_id_upper));
    assert_ne!(
        hash_target_id(target_id),
        hash_target_id("esp:\\EFI\\Microsoft\\Boot\\bootmgfw.efi")
    );

    // 1. Arm for guarded auto-boot.
    let armed = BootLoopState::idle().arm_for_guarded_auto_boot(target_id, false);
    assert_eq!(armed.status, BootLoopStateStatus::PendingConfirm);
    assert_eq!(armed.flags, FLAG_GUARDED_TARGET | FLAG_AUTO_COUNTDOWN);
    assert_eq!(armed.consecutive_unconfirmed, 1);
    assert_eq!(armed.boot_sequence, 1);
    assert!(armed.is_pending_guarded_confirm());
    assert!(armed.needs_os_confirm());
    assert!(armed.matches_target_id(target_id_upper));
    assert_eq!(armed.target_id_preview().len(), 64); // 66-byte ASCII id truncated cleanly to 64 bytes
    assert_eq!(armed.target_id_preview(), &target_id[..64]);

    let decoded_armed = BootLoopState::decode(&armed.encode()).expect("armed state decodes");
    assert_eq!(decoded_armed, armed);

    // 2. OS Boot Guard (#11) confirms healthy boot.
    let confirmed = decoded_armed.confirm_os_boot();
    assert_eq!(confirmed.status, BootLoopStateStatus::Confirmed);
    assert_eq!(confirmed.flags, FLAG_GUARDED_TARGET);
    assert_eq!(confirmed.consecutive_unconfirmed, 0);
    assert_eq!(confirmed.boot_sequence, 2);
    assert!(!confirmed.is_pending_guarded_confirm());
    assert!(!confirmed.needs_os_confirm());
    assert!(confirmed.matches_target_id(target_id));
    assert_eq!(
        BootLoopState::decode(&confirmed.encode()).expect("confirmed decodes"),
        confirmed
    );

    // 3. Armed guarded boot with BootNext -> interrupted before OS confirm -> disarm_after_pause.
    let armed2 = confirmed.arm_for_guarded_auto_boot(target_id, true);
    assert_eq!(
        armed2.flags,
        FLAG_GUARDED_TARGET | FLAG_AUTO_COUNTDOWN | FLAG_BOOTNEXT_PATH
    );
    assert_eq!(armed2.consecutive_unconfirmed, 1);
    assert_eq!(armed2.boot_sequence, 3);

    let paused = armed2.disarm_after_pause();
    assert_eq!(paused.status, BootLoopStateStatus::PausedAfterFailure);
    assert_eq!(paused.flags & FLAG_AUTO_COUNTDOWN, 0);
    assert_ne!(paused.flags & FLAG_GUARDED_TARGET, 0);
    assert_eq!(paused.consecutive_unconfirmed, 1);
    assert_eq!(paused.boot_sequence, 4);
    assert_eq!(
        BootLoopState::decode(&paused.encode()).expect("paused decodes"),
        paused
    );

    // 4. Synchronous StartImage error records status code.
    let sync_err = paused.record_sync_boot_failure(target_id, 0x0000_000E);
    assert_eq!(sync_err.status, BootLoopStateStatus::PausedAfterFailure);
    assert_ne!(sync_err.flags & FLAG_SYNC_START_FAILED, 0);
    assert_eq!(sync_err.last_uefi_status, 0x0000_000E);
    assert_eq!(sync_err.boot_sequence, 5);
    assert_eq!(
        BootLoopState::decode(&sync_err.encode()).expect("sync_err decodes"),
        sync_err
    );

    // 5. Manual boot clears pending/paused failure state cleanly.
    let manual =
        sync_err.clear_for_manual_boot("esp:\\EFI\\Microsoft\\Boot\\bootmgfw.efi", false, false);
    assert_eq!(manual.status, BootLoopStateStatus::Idle);
    assert_eq!(manual.consecutive_unconfirmed, 0);
    assert_eq!(manual.last_uefi_status, 0);
    assert_eq!(manual.flags, 0);
    assert_eq!(manual.boot_sequence, 6);
    assert_eq!(
        BootLoopState::decode(&manual.encode()).expect("manual decodes"),
        manual
    );

    // 6. Multi-byte UTF-8 preview truncation never splits a character boundary.
    let utf8_long = "引导目标-".repeat(20); // each char is 3 bytes
    let utf8_state = BootLoopState::idle().arm_for_guarded_auto_boot(&utf8_long, false);
    assert!(utf8_state.target_id_preview().len() <= TARGET_ID_PREVIEW_MAX_BYTES);
    assert!(utf8_state.target_id_preview().len() >= TARGET_ID_PREVIEW_MAX_BYTES - 3);
    assert_eq!(
        BootLoopState::decode(&utf8_state.encode()).expect("utf8 state decodes"),
        utf8_state
    );
}
