//! Thin facade over [`thalora_render`] for live `thalora_dom::Document`
//! styling, layout, retained `DisplayList`, compositor hit-testing, and
//! headless `tiny-skia` rasterization.

pub mod layout_bridge;
pub mod paint;

pub use layout_bridge::{
    ElementRect, compute_page_layout, compute_page_layout_with_css, css_path_for_node,
    flatten_layout_to_rects,
};
pub use paint::{ScreenshotOptions, render, render_png};
pub use thalora_render::{
    ComputedStyle, Cursor, DecodedImage, DisplayCommand, DisplayList, HitResult, LayoutBox,
    LayoutTree, MediaContext, RasterOptions, Rect, RefAnnotation, RenderEngine, Rgba, StyleEngine,
    hit_test,
};

/// Compatibility aliases preserved for existing external consumers.
pub type CssProcessor = StyleEngine;
pub type LayoutEngine = RenderEngine;
pub type LayoutResult = LayoutTree;
