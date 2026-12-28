//! Zero-dependency, panic-free `no_std + alloc` versioned TOML configuration parser,
//! canonical serializer, and ADR-0006 emergency ASCII fallback contract.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

/// Current supported configuration schema version (ADR-0006).
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Maximum TOML configuration size accepted in UEFI memory (64 KiB).
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;

/// Canonical Host ESP path for DeckBoot's versioned TOML configuration (ADR-0006, ADR-0008).
pub const HOST_ESP_CONFIG_PATH: &str = "/esp/EFI/deckboot/deckboot.toml";

/// Canonical UEFI backslash path for DeckBoot's versioned TOML configuration.
pub const UEFI_CONFIG_PATH: &str = "\\EFI\\deckboot\\deckboot.toml";

/// Configured panel rotation policy in `deckboot.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RotationSetting {
    /// Detect Steam Deck portrait panels via SMBIOS + GOP dimensions; external displays use 0 deg.
    #[default]
    Auto,
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl RotationSetting {
    /// Canonical TOML string representation.
    #[must_use]
    pub const fn as_toml_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Deg0 => "0",
            Self::Deg90 => "90",
            Self::Deg180 => "180",
            Self::Deg270 => "270",
        }
    }

    /// Parses a user-facing rotation string (`auto`, `0`, `90`, `90cw`, `180`, `270`, `270cw`).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else if trimmed.eq_ignore_ascii_case("0") || trimmed.eq_ignore_ascii_case("deg0") {
            Some(Self::Deg0)
        } else if trimmed.eq_ignore_ascii_case("90")
            || trimmed.eq_ignore_ascii_case("90cw")
            || trimmed.eq_ignore_ascii_case("deg90")
            || trimmed.eq_ignore_ascii_case("deg90cw")
        {
            Some(Self::Deg90)
        } else if trimmed.eq_ignore_ascii_case("180") || trimmed.eq_ignore_ascii_case("deg180") {
            Some(Self::Deg180)
        } else if trimmed.eq_ignore_ascii_case("270")
            || trimmed.eq_ignore_ascii_case("270cw")
            || trimmed.eq_ignore_ascii_case("deg270")
            || trimmed.eq_ignore_ascii_case("deg270cw")
        {
            Some(Self::Deg270)
        } else {
            None
        }
    }
}

/// 24-bit RGB theme color serialized as `#RRGGBB` in `deckboot.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl ThemeColor {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parses a strict `#RRGGBB` ASCII hex color string.
    #[must_use]
    pub fn parse_hex(raw: &str) -> Option<Self> {
        let bytes = raw.trim().as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' {
            return None;
        }
        let r = parse_hex_byte(bytes[1], bytes[2])?;
        let g = parse_hex_byte(bytes[3], bytes[4])?;
        let b = parse_hex_byte(bytes[5], bytes[6])?;
        Some(Self { r, g, b })
    }

    /// Formats the color as canonical uppercase `#RRGGBB`.
    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

fn parse_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let hi_val = hex_nibble(hi)?;
    let lo_val = hex_nibble(lo)?;
    Some((hi_val << 4) | lo_val)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Visual theme palette and title metadata under `[theme]` in `deckboot.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeConfig {
    pub title: String,
    pub subtitle: String,
    pub background_top: ThemeColor,
    pub background_bottom: ThemeColor,
    pub card_bg: ThemeColor,
    pub card_selected_bg: ThemeColor,
    pub accent: ThemeColor,
    pub text_primary: ThemeColor,
    pub text_secondary: ThemeColor,
    pub banner_warning: ThemeColor,
    pub banner_error: ThemeColor,
    pub bundle_dir: Option<String>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            title: String::from("DeckBoot"),
            subtitle: String::from("Steam Deck UEFI Boot Manager"),
            background_top: ThemeColor::new(14, 19, 32),
            background_bottom: ThemeColor::new(26, 38, 62),
            card_bg: ThemeColor::new(24, 33, 50),
            card_selected_bg: ThemeColor::new(36, 56, 90),
            accent: ThemeColor::new(104, 196, 255),
            text_primary: ThemeColor::new(236, 243, 252),
            text_secondary: ThemeColor::new(148, 168, 198),
            banner_warning: ThemeColor::new(244, 196, 104),
            banner_error: ThemeColor::new(229, 83, 83),
            bundle_dir: None,
        }
    }
}

/// Versioned DeckBoot configuration shared by Boot Manager (`#7`/`#8`/`#13`),
/// Privileged Helper (`#9`/`#11`), and Companion Manager (`#12`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootConfig {
    pub schema_version: u32,
    pub default_target: Option<String>,
    /// Auto-boot countdown in seconds (`0` disables countdown and stays in menu).
    pub timeout_secs: u16,
    /// When `true`, performs UEFI `ConnectController` deep scan automatically at boot.
    pub auto_deep_scan: bool,
    /// Display rotation override (`auto` rotates native Steam Deck portrait panels).
    pub rotation: RotationSetting,
    /// Canonical Boot Target IDs guarded by OS-side Boot Guard (`#8`/`#11`).
    pub boot_guard_targets: Vec<String>,
    /// Canonical Boot Target IDs preferring the BootNext Path (`#6`/`#7`).
    pub bootnext_targets: Vec<String>,
    pub theme: ThemeConfig,
}

impl Default for BootConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            default_target: None,
            timeout_secs: 5,
            auto_deep_scan: false,
            rotation: RotationSetting::Auto,
            boot_guard_targets: Vec::new(),
            bootnext_targets: Vec::new(),
            theme: ThemeConfig::default(),
        }
    }
}

/// Structured error returned when `deckboot.toml` fails validation or parsing.
///
/// Any `ConfigError` in UEFI unconditionally triggers ADR-0006 ASCII emergency fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    FileTooLarge {
        size: usize,
        max: usize,
    },
    InvalidUtf8,
    MissingSchemaVersion,
    UnsupportedSchemaVersion {
        found: u32,
        supported: u32,
    },
    SyntaxError {
        line: usize,
        message: &'static str,
    },
    InvalidValue {
        line: usize,
        key: String,
        message: &'static str,
    },
    DuplicateSection {
        line: usize,
        section: String,
    },
    DuplicateKey {
        line: usize,
        key: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileTooLarge { size, max } => {
                write!(f, "Config too large ({size} bytes > {max} byte limit)")
            }
            Self::InvalidUtf8 => write!(f, "Config is not valid UTF-8"),
            Self::MissingSchemaVersion => write!(f, "Config missing required schema_version"),
            Self::UnsupportedSchemaVersion { found, supported } => write!(
                f,
                "Unsupported config schema_version={found} (expected {supported})"
            ),
            Self::SyntaxError { line, message } => {
                write!(f, "Config TOML syntax error at line {line}: {message}")
            }
            Self::InvalidValue { line, key, message } => {
                write!(
                    f,
                    "Invalid config value for '{key}' at line {line}: {message}"
                )
            }
            Self::DuplicateSection { line, section } => {
                write!(f, "Duplicate config section '[{section}]' at line {line}")
            }
            Self::DuplicateKey { line, key } => {
                write!(f, "Duplicate config key '{key}' at line {line}")
            }
        }
    }
}

/// ADR-0006 configuration load outcome: either validated graphical config or emergency ASCII fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedConfig {
    Graphical(BootConfig),
    EmergencyAscii { reason: String },
}

impl LoadedConfig {
    /// Converts raw file read bytes (or an I/O error description) into either a validated
    /// `BootConfig` or an explicit `EmergencyAscii` fallback carrying the exact failure reason.
    #[must_use]
    pub fn from_raw_result(raw: Result<Vec<u8>, &str>) -> Self {
        match raw {
            Ok(bytes) => match BootConfig::from_toml_bytes(&bytes) {
                // No external bundle format is supported by this renderer yet.
                Ok(cfg) if cfg.theme.bundle_dir.is_some() => Self::EmergencyAscii {
                    reason: String::from("Theme bundle missing or unsupported"),
                },
                Ok(cfg) => Self::Graphical(cfg),
                Err(err) => Self::EmergencyAscii {
                    reason: err.to_string(),
                },
            },
            Err(io_reason) => Self::EmergencyAscii {
                reason: String::from(io_reason),
            },
        }
    }
}

impl BootConfig {
    /// Returns `true` if `target_id` is registered as protected by OS-side Boot Guard.
    #[must_use]
    pub fn is_boot_guard_target(&self, target_id: &str) -> bool {
        self.boot_guard_targets
            .iter()
            .any(|id| id.eq_ignore_ascii_case(target_id))
    }

    /// Returns `true` if `target_id` prefers the BootNext Path over Chainload Path.
    #[must_use]
    pub fn is_bootnext_target(&self, target_id: &str) -> bool {
        self.bootnext_targets
            .iter()
            .any(|id| id.eq_ignore_ascii_case(target_id))
    }

    /// Enables or disables the per-target BootNext preference without duplicating entries.
    pub fn set_bootnext_target(&mut self, target_id: &str, enabled: bool) {
        self.bootnext_targets
            .retain(|id| !id.eq_ignore_ascii_case(target_id));
        if enabled {
            self.bootnext_targets.push(String::from(target_id));
        }
    }

    /// Change only the effective BootNext array in an existing, valid config.
    /// Preserve comments outside the value, unknown settings, sections and BOM.
    pub fn with_bootnext_preference(
        bytes: &[u8],
        target_id: &str,
        enabled: bool,
    ) -> Result<String, ConfigError> {
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::FileTooLarge {
                size: bytes.len(),
                max: MAX_CONFIG_BYTES,
            });
        }
        let input = core::str::from_utf8(bytes).map_err(|_| ConfigError::InvalidUtf8)?;
        let stripped = input.strip_prefix('\u{FEFF}').unwrap_or(input);
        let offset = input.len() - stripped.len();
        let mut parser = TomlParser::new(stripped);
        let mut cfg = parser.parse_boot_config()?;
        cfg.set_bootnext_target(target_id, enabled);
        let array = format_toml_string_array(&cfg.bootnext_targets);
        let mut edited = String::from(input);
        if let Some(range) = parser.bootnext_value {
            edited.replace_range(offset + range.start..offset + range.end, &array);
        } else {
            edited.insert_str(offset, &format!("bootnext_targets = {array}\n"));
        }
        Self::from_toml_bytes(edited.as_bytes())?;
        Ok(edited)
    }

    /// Parses and validates a versioned TOML configuration from raw bytes (enforcing size cap,
    /// UTF-8 validity, and optional UTF-8 BOM stripping).
    pub fn from_toml_bytes(bytes: &[u8]) -> Result<Self, ConfigError> {
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::FileTooLarge {
                size: bytes.len(),
                max: MAX_CONFIG_BYTES,
            });
        }
        let text = core::str::from_utf8(bytes).map_err(|_| ConfigError::InvalidUtf8)?;
        Self::from_toml_str(text)
    }

    /// Parses and validates a versioned TOML configuration string.
    pub fn from_toml_str(input: &str) -> Result<Self, ConfigError> {
        let stripped = input.strip_prefix('\u{FEFF}').unwrap_or(input);
        let mut parser = TomlParser::new(stripped);
        parser.parse_boot_config()
    }

    /// Serializes this configuration into canonical, deterministic TOML (`schema_version = 1`).
    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        out.push_str("# DeckBoot Boot Manager Configuration\n");
        out.push_str(&format!("schema_version = {}\n", self.schema_version));
        if let Some(default_target) = &self.default_target {
            out.push_str(&format!(
                "default_target = {}\n",
                format_toml_string(default_target)
            ));
        }
        out.push_str(&format!("timeout_secs = {}\n", self.timeout_secs));
        out.push_str(&format!("auto_deep_scan = {}\n", self.auto_deep_scan));
        out.push_str(&format!(
            "rotation = {}\n",
            format_toml_string(self.rotation.as_toml_str())
        ));
        out.push_str(&format!(
            "boot_guard_targets = {}\n",
            format_toml_string_array(&self.boot_guard_targets)
        ));
        out.push_str(&format!(
            "bootnext_targets = {}\n",
            format_toml_string_array(&self.bootnext_targets)
        ));

        out.push_str("\n[theme]\n");
        out.push_str(&format!(
            "title = {}\n",
            format_toml_string(&self.theme.title)
        ));
        out.push_str(&format!(
            "subtitle = {}\n",
            format_toml_string(&self.theme.subtitle)
        ));
        out.push_str(&format!(
            "background_top = {}\n",
            format_toml_string(&self.theme.background_top.to_hex())
        ));
        out.push_str(&format!(
            "background_bottom = {}\n",
            format_toml_string(&self.theme.background_bottom.to_hex())
        ));
        out.push_str(&format!(
            "card_bg = {}\n",
            format_toml_string(&self.theme.card_bg.to_hex())
        ));
        out.push_str(&format!(
            "card_selected_bg = {}\n",
            format_toml_string(&self.theme.card_selected_bg.to_hex())
        ));
        out.push_str(&format!(
            "accent = {}\n",
            format_toml_string(&self.theme.accent.to_hex())
        ));
        out.push_str(&format!(
            "text_primary = {}\n",
            format_toml_string(&self.theme.text_primary.to_hex())
        ));
        out.push_str(&format!(
            "text_secondary = {}\n",
            format_toml_string(&self.theme.text_secondary.to_hex())
        ));
        out.push_str(&format!(
            "banner_warning = {}\n",
            format_toml_string(&self.theme.banner_warning.to_hex())
        ));
        out.push_str(&format!(
            "banner_error = {}\n",
            format_toml_string(&self.theme.banner_error.to_hex())
        ));
        if let Some(bundle_dir) = &self.theme.bundle_dir {
            out.push_str(&format!(
                "bundle_dir = {}\n",
                format_toml_string(bundle_dir)
            ));
        }

        out
    }
}

fn format_toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_toml_string_array(items: &[String]) -> String {
    if items.is_empty() {
        return String::from("[]");
    }
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&format_toml_string(item));
    }
    out.push(']');
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlValue {
    String(String),
    Int(i64),
    Bool(bool),
    Array(Vec<TomlValue>),
}

struct TomlParser<'a> {
    src: &'a str,
    bootnext_value: Option<core::ops::Range<usize>>,
    pos: usize,
    line: usize,
}

impl<'a> TomlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bootnext_value: None,
            pos: 0,
            line: 1,
        }
    }

    fn remaining(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn peek_byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn advance_byte(&mut self) -> Option<u8> {
        let b = self.peek_byte()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn skip_horizontal_ws(&mut self) {
        while matches!(self.peek_byte(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn skip_comment_to_eol(&mut self) {
        if self.peek_byte() == Some(b'#') {
            while let Some(b) = self.peek_byte() {
                if b == b'\n' || b == b'\r' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    fn skip_ws_and_comments_multiline(&mut self) {
        loop {
            while let Some(b) = self.peek_byte() {
                match b {
                    b' ' | b'\t' | b'\r' => self.pos += 1,
                    b'\n' => {
                        self.pos += 1;
                        self.line += 1;
                    }
                    _ => break,
                }
            }
            if self.peek_byte() == Some(b'#') {
                self.skip_comment_to_eol();
                continue;
            }
            break;
        }
    }

    fn expect_eol_or_eof(&mut self) -> Result<(), ConfigError> {
        self.skip_horizontal_ws();
        self.skip_comment_to_eol();
        match self.peek_byte() {
            None => Ok(()),
            Some(b'\n') => {
                self.advance_byte();
                Ok(())
            }
            Some(b'\r') => {
                self.pos += 1;
                if self.peek_byte() == Some(b'\n') {
                    self.advance_byte();
                } else {
                    self.line += 1;
                }
                Ok(())
            }
            Some(_) => Err(ConfigError::SyntaxError {
                line: self.line,
                message: "unexpected trailing tokens",
            }),
        }
    }

    fn parse_bare_key(&mut self) -> Result<String, ConfigError> {
        let start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(ConfigError::SyntaxError {
                line: self.line,
                message: "expected key identifier",
            });
        }
        Ok(String::from(&self.src[start..self.pos]))
    }

    fn parse_section_header(&mut self) -> Result<String, ConfigError> {
        let header_line = self.line;
        if self.advance_byte() != Some(b'[') {
            return Err(ConfigError::SyntaxError {
                line: header_line,
                message: "expected '['",
            });
        }
        self.skip_horizontal_ws();
        let name = self.parse_bare_key()?;
        self.skip_horizontal_ws();
        if self.advance_byte() != Some(b']') {
            return Err(ConfigError::SyntaxError {
                line: header_line,
                message: "unclosed section header ']'",
            });
        }
        self.expect_eol_or_eof()?;
        Ok(name)
    }

    fn parse_value(&mut self, depth: usize) -> Result<TomlValue, ConfigError> {
        if depth > 4 {
            return Err(ConfigError::SyntaxError {
                line: self.line,
                message: "nesting depth exceeded",
            });
        }
        self.skip_horizontal_ws();
        let Some(b) = self.peek_byte() else {
            return Err(ConfigError::SyntaxError {
                line: self.line,
                message: "expected value",
            });
        };
        match b {
            b'"' => self.parse_basic_string().map(TomlValue::String),
            b'\'' => self.parse_literal_string().map(TomlValue::String),
            b'[' => self.parse_array(depth + 1),
            b't' | b'f' => self.parse_bool(),
            b'-' | b'+' | b'0'..=b'9' => self.parse_int(),
            _ => Err(ConfigError::SyntaxError {
                line: self.line,
                message: "unexpected value token",
            }),
        }
    }

    fn parse_basic_string(&mut self) -> Result<String, ConfigError> {
        let start_line = self.line;
        self.pos += 1; // opening '"'
        let mut out = String::new();
        while let Some(ch) = self.remaining().chars().next() {
            self.pos += ch.len_utf8();
            match ch {
                '"' => return Ok(out),
                '\n' | '\r' => {
                    return Err(ConfigError::SyntaxError {
                        line: start_line,
                        message: "unclosed basic string before newline",
                    });
                }
                '\\' => {
                    let Some(esc) = self.remaining().chars().next() else {
                        return Err(ConfigError::SyntaxError {
                            line: start_line,
                            message: "unterminated escape sequence",
                        });
                    };
                    self.pos += esc.len_utf8();
                    match esc {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hex =
                                self.remaining().get(0..4).ok_or(ConfigError::SyntaxError {
                                    line: start_line,
                                    message: "truncated \\uXXXX escape",
                                })?;
                            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                                return Err(ConfigError::SyntaxError {
                                    line: start_line,
                                    message: "invalid hex in \\uXXXX escape",
                                });
                            }
                            let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                ConfigError::SyntaxError {
                                    line: start_line,
                                    message: "invalid \\uXXXX codepoint",
                                }
                            })?;
                            let decoded = char::from_u32(code).ok_or(ConfigError::SyntaxError {
                                line: start_line,
                                message: "invalid Unicode scalar value",
                            })?;
                            self.pos += 4;
                            out.push(decoded);
                        }
                        _ => {
                            return Err(ConfigError::SyntaxError {
                                line: start_line,
                                message: "unsupported escape sequence",
                            });
                        }
                    }
                }
                c => out.push(c),
            }
        }
        Err(ConfigError::SyntaxError {
            line: start_line,
            message: "unclosed basic string",
        })
    }

    fn parse_literal_string(&mut self) -> Result<String, ConfigError> {
        let start_line = self.line;
        self.pos += 1; // opening '\''
        let start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b == b'\'' {
                let s = String::from(&self.src[start..self.pos]);
                self.pos += 1;
                return Ok(s);
            }
            if b == b'\n' || b == b'\r' {
                return Err(ConfigError::SyntaxError {
                    line: start_line,
                    message: "unclosed literal string before newline",
                });
            }
            self.pos += 1;
        }
        Err(ConfigError::SyntaxError {
            line: start_line,
            message: "unclosed literal string",
        })
    }

    fn parse_bool(&mut self) -> Result<TomlValue, ConfigError> {
        let rem = self.remaining();
        if rem.starts_with("true") && is_value_delimiter(rem.as_bytes().get(4).copied()) {
            self.pos += 4;
            Ok(TomlValue::Bool(true))
        } else if rem.starts_with("false") && is_value_delimiter(rem.as_bytes().get(5).copied()) {
            self.pos += 5;
            Ok(TomlValue::Bool(false))
        } else {
            Err(ConfigError::SyntaxError {
                line: self.line,
                message: "invalid boolean literal",
            })
        }
    }

    fn parse_int(&mut self) -> Result<TomlValue, ConfigError> {
        let start_line = self.line;
        let start = self.pos;
        if matches!(self.peek_byte(), Some(b'-' | b'+')) {
            self.pos += 1;
        }
        let mut clean = String::new();
        if self.src.as_bytes()[start] == b'-' {
            clean.push('-');
        }
        let mut saw_digit = false;
        let mut prev_underscore = false;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_digit() {
                saw_digit = true;
                prev_underscore = false;
                clean.push(char::from(b));
                self.pos += 1;
            } else if b == b'_' {
                if !saw_digit || prev_underscore {
                    return Err(ConfigError::SyntaxError {
                        line: start_line,
                        message: "invalid underscore placement in integer",
                    });
                }
                prev_underscore = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if !saw_digit || prev_underscore || !is_value_delimiter(self.peek_byte()) {
            return Err(ConfigError::SyntaxError {
                line: start_line,
                message: "invalid integer literal",
            });
        }
        let digits = clean.trim_start_matches('-');
        if digits.len() > 1 && digits.starts_with('0') {
            return Err(ConfigError::SyntaxError {
                line: start_line,
                message: "leading zero in decimal integer",
            });
        }
        let val = clean.parse::<i64>().map_err(|_| ConfigError::SyntaxError {
            line: start_line,
            message: "integer literal out of range",
        })?;
        Ok(TomlValue::Int(val))
    }

    fn parse_array(&mut self, depth: usize) -> Result<TomlValue, ConfigError> {
        let start_line = self.line;
        self.pos += 1; // opening '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments_multiline();
            match self.peek_byte() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(TomlValue::Array(items));
                }
                None => {
                    return Err(ConfigError::SyntaxError {
                        line: start_line,
                        message: "unclosed array ']'",
                    });
                }
                Some(_) => {
                    let val = self.parse_value(depth)?;
                    items.push(val);
                    self.skip_ws_and_comments_multiline();
                    match self.peek_byte() {
                        Some(b',') => {
                            self.pos += 1;
                        }
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(TomlValue::Array(items));
                        }
                        _ => {
                            return Err(ConfigError::SyntaxError {
                                line: self.line,
                                message: "expected ',' or ']' in array",
                            });
                        }
                    }
                }
            }
        }
    }

    fn parse_boot_config(&mut self) -> Result<BootConfig, ConfigError> {
        let mut cfg = BootConfig::default();
        let mut saw_schema_version: Option<u32> = None;
        let mut current_section: Option<String> = None;
        let mut seen_sections: BTreeSet<String> = BTreeSet::new();
        let mut seen_keys: BTreeSet<String> = BTreeSet::new();

        loop {
            self.skip_ws_and_comments_multiline();
            let Some(b) = self.peek_byte() else {
                break;
            };
            if b == b'[' {
                let section_line = self.line;
                let section = self.parse_section_header()?;
                if !seen_sections.insert(section.clone()) {
                    return Err(ConfigError::DuplicateSection {
                        line: section_line,
                        section,
                    });
                }
                current_section = Some(section);
                continue;
            }

            let entry_line = self.line;
            let key = self.parse_bare_key()?;
            self.skip_horizontal_ws();
            if self.advance_byte() != Some(b'=') {
                return Err(ConfigError::SyntaxError {
                    line: entry_line,
                    message: "expected '=' after key",
                });
            }
            self.skip_horizontal_ws();
            let value_start = self.pos;
            let value = self.parse_value(0)?;
            if key == "bootnext_targets"
                && matches!(current_section.as_deref(), None | Some("general"))
            {
                self.bootnext_value = Some(value_start..self.pos);
            }
            self.expect_eol_or_eof()?;

            let scoped_key = match &current_section {
                Some(sec) => format!("{sec}.{key}"),
                None => key.clone(),
            };
            if !seen_keys.insert(scoped_key.clone()) {
                return Err(ConfigError::DuplicateKey {
                    line: entry_line,
                    key: scoped_key,
                });
            }

            apply_kv(
                &mut cfg,
                &mut saw_schema_version,
                current_section.as_deref(),
                &key,
                value,
                entry_line,
            )?;
        }

        let Some(version) = saw_schema_version else {
            return Err(ConfigError::MissingSchemaVersion);
        };
        if version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::UnsupportedSchemaVersion {
                found: version,
                supported: CONFIG_SCHEMA_VERSION,
            });
        }
        cfg.schema_version = version;
        Ok(cfg)
    }
}

const fn is_value_delimiter(b: Option<u8>) -> bool {
    matches!(
        b,
        None | Some(b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'#')
    )
}

fn apply_kv(
    cfg: &mut BootConfig,
    saw_schema_version: &mut Option<u32>,
    section: Option<&str>,
    key: &str,
    value: TomlValue,
    line: usize,
) -> Result<(), ConfigError> {
    match (section, key) {
        (None, "schema_version") => {
            let v = expect_u32(value, line, key)?;
            *saw_schema_version = Some(v);
        }
        (None | Some("general"), "default_target") => {
            let s = expect_string(value, line, key)?;
            cfg.default_target = if s.is_empty() { None } else { Some(s) };
        }
        (None | Some("general"), "timeout_secs") => {
            cfg.timeout_secs = expect_u16(value, line, key)?;
        }
        (None | Some("general"), "auto_deep_scan") => {
            cfg.auto_deep_scan = expect_bool(value, line, key)?;
        }
        (None | Some("general" | "display"), "rotation") => {
            let s = expect_string(value, line, key)?;
            cfg.rotation =
                RotationSetting::parse_str(&s).ok_or_else(|| ConfigError::InvalidValue {
                    line,
                    key: String::from(key),
                    message: "expected one of auto, 0, 90, 180, 270",
                })?;
        }
        (None | Some("boot_guard"), "boot_guard_targets") => {
            cfg.boot_guard_targets = expect_string_array(value, line, key)?;
        }
        (None | Some("general"), "bootnext_targets") => {
            cfg.bootnext_targets = expect_string_array(value, line, key)?;
        }
        (Some("theme"), "title") => {
            cfg.theme.title = expect_string(value, line, "theme.title")?;
        }
        (Some("theme"), "subtitle") => {
            cfg.theme.subtitle = expect_string(value, line, "theme.subtitle")?;
        }
        (Some("theme"), "background_top") => {
            cfg.theme.background_top = expect_color(value, line, "theme.background_top")?;
        }
        (Some("theme"), "background_bottom") => {
            cfg.theme.background_bottom = expect_color(value, line, "theme.background_bottom")?;
        }
        (Some("theme"), "card_bg") => {
            cfg.theme.card_bg = expect_color(value, line, "theme.card_bg")?;
        }
        (Some("theme"), "card_selected_bg") => {
            cfg.theme.card_selected_bg = expect_color(value, line, "theme.card_selected_bg")?;
        }
        (Some("theme"), "accent") => {
            cfg.theme.accent = expect_color(value, line, "theme.accent")?;
        }
        (Some("theme"), "text_primary") => {
            cfg.theme.text_primary = expect_color(value, line, "theme.text_primary")?;
        }
        (Some("theme"), "text_secondary") => {
            cfg.theme.text_secondary = expect_color(value, line, "theme.text_secondary")?;
        }
        (Some("theme"), "banner_warning") => {
            cfg.theme.banner_warning = expect_color(value, line, "theme.banner_warning")?;
        }
        (Some("theme"), "banner_error") => {
            cfg.theme.banner_error = expect_color(value, line, "theme.banner_error")?;
        }
        (Some("theme"), "bundle_dir") => {
            let s = expect_string(value, line, "theme.bundle_dir")?;
            cfg.theme.bundle_dir = if s.is_empty() { None } else { Some(s) };
        }
        _ => {
            // Forward-compatible unknown-key tolerance within schema_version = 1:
            // syntax was already strictly validated above.
        }
    }
    Ok(())
}

fn expect_string(value: TomlValue, line: usize, key: &str) -> Result<String, ConfigError> {
    match value {
        TomlValue::String(s) => Ok(s),
        _ => Err(ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected string",
        }),
    }
}

fn expect_bool(value: TomlValue, line: usize, key: &str) -> Result<bool, ConfigError> {
    match value {
        TomlValue::Bool(b) => Ok(b),
        _ => Err(ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected boolean",
        }),
    }
}

fn expect_u16(value: TomlValue, line: usize, key: &str) -> Result<u16, ConfigError> {
    match value {
        TomlValue::Int(n) => u16::try_from(n).map_err(|_| ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected integer in 0..=65535",
        }),
        _ => Err(ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected unsigned integer",
        }),
    }
}

fn expect_u32(value: TomlValue, line: usize, key: &str) -> Result<u32, ConfigError> {
    match value {
        TomlValue::Int(n) => u32::try_from(n).map_err(|_| ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected non-negative 32-bit integer",
        }),
        _ => Err(ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected unsigned integer",
        }),
    }
}

fn expect_color(value: TomlValue, line: usize, key: &str) -> Result<ThemeColor, ConfigError> {
    let raw = expect_string(value, line, key)?;
    ThemeColor::parse_hex(&raw).ok_or_else(|| ConfigError::InvalidValue {
        line,
        key: String::from(key),
        message: "expected #RRGGBB hex color",
    })
}

fn expect_string_array(
    value: TomlValue,
    line: usize,
    key: &str,
) -> Result<Vec<String>, ConfigError> {
    match value {
        TomlValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    TomlValue::String(s) => out.push(s),
                    _ => {
                        return Err(ConfigError::InvalidValue {
                            line,
                            key: String::from(key),
                            message: "expected array of strings",
                        });
                    }
                }
            }
            Ok(out)
        }
        _ => Err(ConfigError::InvalidValue {
            line,
            key: String::from(key),
            message: "expected array of strings",
        }),
    }
}
