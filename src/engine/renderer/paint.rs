//! Headless screenshot options and helpers backed by [`thalora_render`].

use anyhow::Result;
use std::collections::HashMap;
use thalora_render::{
    DecodedImage, DisplayList, LayoutTree, RasterOptions, RefAnnotation, Rgba, rasterize,
    rasterize_png,
};
use tiny_skia::Pixmap;

/// Screenshot geometry and overlay options.
#[derive(Debug, Clone, Copy)]
pub struct ScreenshotOptions {
    pub width: u32,
    pub height: u32,
    /// Capture the whole page height instead of just the viewport.
    pub full_page: bool,
    /// Paint Set-of-Mark `[eN]` ref badges on a separate overlay layer without
    /// modifying the DOM.
    pub annotate_refs: bool,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            full_page: false,
            annotate_refs: false,
        }
    }
}

impl From<ScreenshotOptions> for RasterOptions {
    fn from(o: ScreenshotOptions) -> Self {
        Self {
            width: o.width,
            height: o.height,
            full_page: o.full_page,
            background: Rgba::WHITE,
        }
    }
}

/// Render `layout` to PNG bytes (with optional decoded images and SoM ref overlays).
pub fn render_png(
    layout: &LayoutTree,
    images: &HashMap<String, DecodedImage>,
    annotations: &[RefAnnotation],
    options: ScreenshotOptions,
) -> Result<Vec<u8>> {
    let dl = DisplayList::build(layout, annotations);
    rasterize_png(&dl, images, options.into())
}

/// Render `layout` to a `tiny_skia::Pixmap`.
pub fn render(
    layout: &LayoutTree,
    images: &HashMap<String, DecodedImage>,
    annotations: &[RefAnnotation],
    options: ScreenshotOptions,
) -> Result<Pixmap> {
    let dl = DisplayList::build(layout, annotations);
    rasterize(&dl, images, options.into())
}
