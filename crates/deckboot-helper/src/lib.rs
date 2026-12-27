use boot_config::{VERSION, component_banner};

/// Returns the canonical version banner for the Privileged Helper host binary.
#[must_use]
pub fn banner() -> String {
    component_banner("privileged-helper", VERSION)
}
