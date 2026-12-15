#![cfg(any(target_os = "macos", target_os = "ios"))]
//! Metal rendering for GPUI on macOS and iOS.

mod metal_atlas;
mod metal_renderer;
mod shader_quad;

pub use metal_renderer::*;
