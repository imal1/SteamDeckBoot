//! Per-target Boot Method preference persistence seam (Chainload vs BootNext) ready for `#7` TOML config.

use alloc::collections::BTreeMap;
use alloc::string::String;

use crate::boot_exec::backend::BackendError;

/// Per-target preferred boot execution path (ADR-0005).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BootMethod {
    /// Default primary path: direct `LoadImage(FromDevicePath)` + `StartImage`.
    #[default]
    Chainload,
    /// Fallback path: set `BootNext` (existing firmware entry or single ephemeral slot) + warm reset.
    BootNext,
}

impl BootMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chainload => "chainload",
            Self::BootNext => "bootnext",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chainload" => Some(Self::Chainload),
            "bootnext" => Some(Self::BootNext),
            _ => None,
        }
    }
}

/// Persistence seam allowing `#7` TOML configuration (or host tests) to store and retrieve
/// per-target `BootMethod` preferences without coupling `boot_exec` to filesystem writes.
pub trait BootMethodPreferenceStore {
    fn preferred_method(&self, target_id: &str) -> BootMethod;

    fn set_preferred_method(
        &mut self,
        target_id: &str,
        method: BootMethod,
    ) -> Result<(), BackendError>;
}

/// In-memory `no_std` [`BootMethodPreferenceStore`] backed by a `BTreeMap`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryBootMethodPreferences {
    entries: BTreeMap<String, BootMethod>,
}

impl MemoryBootMethodPreferences {
    #[must_use]
    pub fn from_entries<I, K>(iter: I) -> Self
    where
        I: IntoIterator<Item = (K, BootMethod)>,
        K: Into<String>,
    {
        let mut entries = BTreeMap::new();
        for (k, v) in iter {
            if v != BootMethod::Chainload {
                entries.insert(k.into(), v);
            }
        }
        Self { entries }
    }

    /// Iterates non-default per-target boot method overrides for TOML serialization.
    pub fn overrides(&self) -> impl Iterator<Item = (&str, BootMethod)> {
        self.entries.iter().map(|(k, &v)| (k.as_str(), v))
    }
}

impl BootMethodPreferenceStore for MemoryBootMethodPreferences {
    fn preferred_method(&self, target_id: &str) -> BootMethod {
        self.entries
            .get(target_id)
            .copied()
            .unwrap_or(BootMethod::Chainload)
    }

    fn set_preferred_method(
        &mut self,
        target_id: &str,
        method: BootMethod,
    ) -> Result<(), BackendError> {
        if method == BootMethod::Chainload {
            self.entries.remove(target_id);
        } else {
            self.entries.insert(String::from(target_id), method);
        }
        Ok(())
    }
}
