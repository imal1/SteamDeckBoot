use boot_config::{
    BootConfig, CONFIG_SCHEMA_VERSION, ConfigError, HOST_ESP_CONFIG_PATH, LoadedConfig,
    MAX_CONFIG_BYTES, RotationSetting, ThemeColor, ThemeConfig, UEFI_CONFIG_PATH,
};

#[test]
fn canonical_config_paths_match_adr_0008() {
    assert_eq!(HOST_ESP_CONFIG_PATH, "/esp/EFI/deckboot/deckboot.toml");
    assert_eq!(UEFI_CONFIG_PATH, "\\EFI\\deckboot\\deckboot.toml");
    assert_eq!(CONFIG_SCHEMA_VERSION, 1);
}

#[test]
fn default_config_round_trips_through_toml_losslessly() {
    let cfg = BootConfig::default();
    assert_eq!(cfg.schema_version, CONFIG_SCHEMA_VERSION);
    assert_eq!(cfg.default_target, None);
    assert_eq!(cfg.timeout_secs, 5);
    assert!(!cfg.auto_deep_scan);
    assert_eq!(cfg.rotation, RotationSetting::Auto);
    assert!(cfg.boot_guard_targets.is_empty());
    assert!(cfg.bootnext_targets.is_empty());
    assert_eq!(cfg.theme.title, "DeckBoot");

    let serialized = cfg.to_toml();
    assert!(serialized.contains("schema_version = 1"));
    let parsed = BootConfig::from_toml_str(&serialized).expect("default TOML must parse cleanly");
    assert_eq!(parsed, cfg);
}

#[test]
fn full_custom_config_with_escapes_and_theme_round_trips_exactly() {
    let cfg = BootConfig {
        schema_version: CONFIG_SCHEMA_VERSION,
        default_target: Some(String::from(
            "10000000-0000-4000-8000-000000000001:\\EFI\\STEAMOS\\STEAMCL.EFI",
        )),
        timeout_secs: 0,
        auto_deep_scan: true,
        rotation: RotationSetting::Deg270,
        boot_guard_targets: vec![
            String::from("10000000-0000-4000-8000-000000000001:\\EFI\\STEAMOS\\STEAMCL.EFI"),
            String::from(
                "10000000-0000-4000-8000-000000000001:\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI",
            ),
        ],
        bootnext_targets: vec![String::from(
            "20000000-0000-4000-8000-000000000001:\\EFI\\BOOT\\BOOTX64.EFI",
        )],
        theme: ThemeConfig {
            title: String::from("DeckBoot \"Custom\" \\ Theme"),
            subtitle: String::from("OLED Galileo"),
            background_top: ThemeColor::new(0x10, 0x18, 0x28),
            background_bottom: ThemeColor::new(0x20, 0x30, 0x48),
            card_bg: ThemeColor::new(0x1A, 0x22, 0x34),
            card_selected_bg: ThemeColor::new(0x28, 0x44, 0x70),
            accent: ThemeColor::new(0x55, 0xCC, 0xFF),
            text_primary: ThemeColor::new(0xF0, 0xF6, 0xFF),
            text_secondary: ThemeColor::new(0x9A, 0xAE, 0xCC),
            banner_warning: ThemeColor::new(0xF5, 0xB8, 0x41),
            banner_error: ThemeColor::new(0xE0, 0x44, 0x44),
            bundle_dir: Some(String::from("themes/neon")),
        },
    };

    let toml = cfg.to_toml();
    let reparsed = BootConfig::from_toml_str(&toml).expect("serialized custom config must parse");
    assert_eq!(reparsed, cfg);
}

#[test]
fn parses_hand_edited_toml_with_bom_crlf_comments_multiline_arrays_and_unknown_keys() {
    let raw = concat!(
        "\u{FEFF}# DeckBoot user config\r\n",
        "schema_version = 1 # current schema\r\n",
        "default_target = 'esp:\\EFI\\STEAMOS\\STEAMCL.EFI'\r\n",
        "timeout_secs = 12\r\n",
        "auto_deep_scan = true\r\n",
        "rotation = \"90cw\"\r\n",
        "future_optional_flag = true\r\n",
        "boot_guard_targets = [\r\n",
        "  'esp:\\EFI\\STEAMOS\\STEAMCL.EFI', # SteamOS\r\n",
        "  \"esp:\\\\EFI\\\\MICROSOFT\\\\BOOT\\\\BOOTMGFW.EFI\",\r\n",
        "]\r\n",
        "bootnext_targets = []\r\n",
        "\r\n",
        "[theme]\r\n",
        "title = \"DeckBoot OLED\"\r\n",
        "accent = \"#38bdf8\"\r\n",
        "unknown_theme_hint = \"ignored-in-v1\"\r\n",
    );

    let cfg = BootConfig::from_toml_bytes(raw.as_bytes()).expect("hand-edited TOML should parse");
    assert_eq!(cfg.schema_version, 1);
    assert_eq!(
        cfg.default_target.as_deref(),
        Some("esp:\\EFI\\STEAMOS\\STEAMCL.EFI")
    );
    assert_eq!(cfg.timeout_secs, 12);
    assert!(cfg.auto_deep_scan);
    assert_eq!(cfg.rotation, RotationSetting::Deg90);
    assert_eq!(cfg.boot_guard_targets.len(), 2);
    assert!(cfg.bootnext_targets.is_empty());
    assert_eq!(cfg.theme.title, "DeckBoot OLED");
    assert_eq!(cfg.theme.accent, ThemeColor::new(0x38, 0xBD, 0xF8));
}

#[test]
fn rejects_missing_or_unsupported_schema_version() {
    assert_eq!(
        BootConfig::from_toml_str("timeout_secs = 5\n"),
        Err(ConfigError::MissingSchemaVersion)
    );
    assert_eq!(
        BootConfig::from_toml_str("schema_version = 2\ntimeout_secs = 5\n"),
        Err(ConfigError::UnsupportedSchemaVersion {
            found: 2,
            supported: 1
        })
    );
    assert_eq!(
        BootConfig::from_toml_str("schema_version = 0\n"),
        Err(ConfigError::UnsupportedSchemaVersion {
            found: 0,
            supported: 1
        })
    );
}

#[test]
fn rejects_corrupt_syntax_invalid_values_duplicates_and_oversized_inputs() {
    // Syntax errors
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\nrotation = \"unclosed\n"),
        Err(ConfigError::SyntaxError { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\nbootnext_targets = [\"a\", \"b\"\n"),
        Err(ConfigError::SyntaxError { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\ngarbage_without_equals\n"),
        Err(ConfigError::SyntaxError { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\n[theme\ntitle = \"x\"\n"),
        Err(ConfigError::SyntaxError { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\ntimeout_secs = 5 trailing_junk\n"),
        Err(ConfigError::SyntaxError { .. })
    ));

    // Invalid values
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\nrotation = \"45\"\n"),
        Err(ConfigError::InvalidValue { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\ntimeout_secs = 70000\n"),
        Err(ConfigError::InvalidValue { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\nauto_deep_scan = \"true\"\n"),
        Err(ConfigError::InvalidValue { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\n[theme]\naccent = \"#12345\"\n"),
        Err(ConfigError::InvalidValue { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\n[theme]\naccent = \"#GG0011\"\n"),
        Err(ConfigError::InvalidValue { .. })
    ));

    // Duplicates
    assert!(matches!(
        BootConfig::from_toml_str("schema_version = 1\ntimeout_secs = 3\ntimeout_secs = 5\n"),
        Err(ConfigError::DuplicateKey { .. })
    ));
    assert!(matches!(
        BootConfig::from_toml_str(
            "schema_version = 1\n[theme]\ntitle = \"A\"\n[theme]\ntitle = \"B\"\n"
        ),
        Err(ConfigError::DuplicateSection { .. })
    ));

    // Oversized & invalid UTF-8
    let huge = vec![b'a'; MAX_CONFIG_BYTES + 1];
    assert_eq!(
        BootConfig::from_toml_bytes(&huge),
        Err(ConfigError::FileTooLarge {
            size: MAX_CONFIG_BYTES + 1,
            max: MAX_CONFIG_BYTES
        })
    );
    assert_eq!(
        BootConfig::from_toml_bytes(&[0xFF, 0xFE, 0x00]),
        Err(ConfigError::InvalidUtf8)
    );
}

#[test]
fn never_panics_on_hostile_or_truncated_byte_sequences() {
    let hostile_inputs: &[&[u8]] = &[
        b"",
        b"\0\0\0\0",
        b"schema_version = 1\n\"\\u12\"",
        b"schema_version = 1\ntitle = \"\\x\"",
        b"schema_version = 1\nbootnext_targets = [[[[[[[[[[[[[[[[",
        b"======================================",
        b"[][][][][][]",
        b"schema_version = 99999999999999999999999999999999999999",
        b"schema_version = -1",
        b"schema_version = 1\n[theme]\ntitle = \"abc\\",
    ];
    for bytes in hostile_inputs {
        let _ = BootConfig::from_toml_bytes(bytes);
    }
}

#[test]
fn loaded_config_seam_triggers_emergency_ascii_on_missing_or_corrupt_input() {
    let valid = BootConfig::default().to_toml().into_bytes();
    assert!(matches!(
        LoadedConfig::from_raw_result(Ok(valid)),
        LoadedConfig::Graphical(_)
    ));

    let missing = LoadedConfig::from_raw_result(Err("Config file not found"));
    match missing {
        LoadedConfig::EmergencyAscii { reason } => {
            assert!(reason.contains("Config file not found"));
        }
        LoadedConfig::Graphical(_) => panic!("missing config must fall back to EmergencyAscii"),
    }

    let corrupt = LoadedConfig::from_raw_result(Ok(b"schema_version = 99\n".to_vec()));
    match corrupt {
        LoadedConfig::EmergencyAscii { reason } => {
            assert!(reason.contains("99"));
        }
        LoadedConfig::Graphical(_) => {
            panic!("unsupported schema version must fall back to EmergencyAscii")
        }
    }
}

#[test]
fn bootnext_and_boot_guard_target_helpers_toggle_without_duplicates() {
    let mut cfg = BootConfig::default();
    let id = "esp:\\EFI\\BOOT\\BOOTX64.EFI";
    assert!(!cfg.is_bootnext_target(id));
    assert!(!cfg.is_boot_guard_target(id));

    cfg.set_bootnext_target(id, true);
    cfg.set_bootnext_target(id, true);
    assert!(cfg.is_bootnext_target(id));
    assert_eq!(cfg.bootnext_targets.len(), 1);

    cfg.set_bootnext_target(id, false);
    assert!(!cfg.is_bootnext_target(id));
    assert!(cfg.bootnext_targets.is_empty());

    cfg.boot_guard_targets.push(String::from(id));
    assert!(cfg.is_boot_guard_target(id));
}

#[test]
fn firmware_bootnext_edit_roundtrips_unknown_keys_comments_and_multiline_general() {
    let raw=b"\xef\xbb\xbfschema_version = 1\nfuture = ['keep']\n[general]\nbootnext_targets = [\n  'USB',\n] # comment\n[theme]\ntitle = 'Mine'\n";
    let target = r"esp:\EFI\Microsoft\Boot\bootmgfw.efi";
    let changed = BootConfig::with_bootnext_preference(raw, target, true).unwrap();
    assert!(changed.starts_with("\u{feff}schema_version = 1\nfuture = ['keep']\n[general]\n"));
    assert!(changed.ends_with(" # comment\n[theme]\ntitle = 'Mine'\n"));
    let loaded = BootConfig::from_toml_str(&changed).unwrap();
    assert!(loaded.is_bootnext_target("USB") && loaded.is_bootnext_target(target));
    let reverted = BootConfig::with_bootnext_preference(changed.as_bytes(), target, false).unwrap();
    assert_eq!(
        BootConfig::from_toml_str(&reverted).unwrap(),
        BootConfig::from_toml_bytes(raw).unwrap()
    );
    let inserted = BootConfig::with_bootnext_preference(
        b"schema_version = 1\n[theme]\ntitle = 'Mine'\n",
        target,
        true,
    )
    .unwrap();
    assert!(
        BootConfig::from_toml_str(&inserted)
            .unwrap()
            .is_bootnext_target(target)
    );
    assert!(BootConfig::with_bootnext_preference(b"schema_version = 2", target, true).is_err());
}
