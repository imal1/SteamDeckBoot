pub mod app;
pub mod focus;
pub mod gamepad;
pub mod runtime;

use boot_config::{VERSION, component_banner};
use boot_render::FrameSurface;

/// Returns the canonical version banner for the Companion Manager host application.
#[must_use]
pub fn banner() -> String {
    component_banner("companion-manager", VERSION)
}

/// Allocates a blank preview surface from the Shared Render Core.
#[must_use]
pub fn blank_preview(width: u32, height: u32) -> Option<FrameSurface> {
    FrameSurface::try_new(width, height)
}
