//! `thalora-render`: CSS Cascade 5, Taffy/cosmic-text layout, retained
//! backend-neutral [`DisplayList`] IR, compositor-aware hit-testing, and
//! headless `tiny-skia` rasterization directly over a live
//! [`thalora_dom::Document`].

pub mod color;
pub mod display_list;
pub mod hit_test;
pub mod layout;
pub mod raster;
pub mod style;
pub mod text;

use std::collections::HashMap;

use anyhow::Result;
use thalora_dom::{Document, NodeId};

pub use color::{Rgba, parse_color};
pub use display_list::{DisplayCommand, DisplayList, RefAnnotation};
pub use hit_test::{HitResult, hit_test};
pub use layout::{IntrinsicSize, LayoutBox, LayoutTree, Rect, compute_layout};
pub use raster::{DecodedImage, MAX_FULL_PAGE_HEIGHT, RasterOptions, rasterize, rasterize_png};
pub use style::{
    AlignItems, BoxShadow, BoxSizing, ComputedStyle, Cursor, DimensionValue, Display, Edges,
    FlexDirection, FlexWrap, JustifyContent, MediaContext, Overflow, PointerEvents, Position,
    StyleEngine, TextAlign, Visibility,
};
pub use text::{TextStyle, draw_text, measure_text};

/// High-level render facade combining CSS cascade, layout, display list,
/// hit-testing, and headless rasterization for a live [`Document`].
#[derive(Debug, Default)]
pub struct RenderEngine {
    scroll_offsets: HashMap<NodeId, (f32, f32)>,
    images: HashMap<String, DecodedImage>,
}

impl RenderEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a decoded image by its `src` attribute key so layout uses its
    /// intrinsic dimensions and rasterization draws its real pixels.
    pub fn insert_image(&mut self, src: impl Into<String>, image: DecodedImage) {
        self.images.insert(src.into(), image);
    }

    /// Returns all currently cached decoded images.
    pub fn images(&self) -> &HashMap<String, DecodedImage> {
        &self.images
    }

    /// Sets the scroll offset `(x, y)` of a scrollable container node.
    pub fn set_scroll_offset(&mut self, node: NodeId, x: f32, y: f32) {
        self.scroll_offsets.insert(node, (x.max(0.0), y.max(0.0)));
    }

    /// Returns the scroll offset of `node`, defaulting to `(0.0, 0.0)`.
    pub fn scroll_offset(&self, node: NodeId) -> (f32, f32) {
        self.scroll_offsets
            .get(&node)
            .copied()
            .unwrap_or((0.0, 0.0))
    }

    /// Computes a full [`LayoutTree`] directly over `doc` without re-parsing HTML.
    pub fn layout(
        &self,
        doc: &Document,
        external_stylesheets: &[String],
        media: MediaContext,
    ) -> LayoutTree {
        let sizes: HashMap<String, IntrinsicSize> = self
            .images
            .iter()
            .map(|(k, img)| {
                (
                    k.clone(),
                    IntrinsicSize {
                        width: img.width,
                        height: img.height,
                    },
                )
            })
            .collect();
        compute_layout(
            doc,
            external_stylesheets,
            media,
            &self.scroll_offsets,
            &sizes,
        )
    }

    /// Builds a retained [`DisplayList`] with optional Set-of-Mark ref badges.
    pub fn display_list(
        &self,
        doc: &Document,
        external_stylesheets: &[String],
        media: MediaContext,
        annotations: &[RefAnnotation],
    ) -> (LayoutTree, DisplayList) {
        let tree = self.layout(doc, external_stylesheets, media);
        let dl = DisplayList::build(&tree, annotations);
        (tree, dl)
    }

    /// Rasterizes `doc` directly into PNG bytes, optionally painting Set-of-Mark
    /// `[eN]` ref annotations without mutating `doc`.
    pub fn screenshot_png(
        &self,
        doc: &Document,
        external_stylesheets: &[String],
        options: RasterOptions,
        dark_mode: bool,
        annotations: &[RefAnnotation],
    ) -> Result<Vec<u8>> {
        let media = MediaContext {
            viewport_width: options.width as f32,
            viewport_height: options.height as f32,
            dark_mode,
            device_pixel_ratio: 1.0,
        };
        let (_, dl) = self.display_list(doc, external_stylesheets, media, annotations);
        rasterize_png(&dl, &self.images, options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thalora_dom::ElementState;

    #[test]
    fn cascade_layers_specificity_important_and_custom_properties() {
        let html = r#"<!DOCTYPE html><html><head><style>
            @layer base, theme;
            :root { --accent: #ff0000; --pad: 12px; }
            @layer theme {
                .btn { color: #00ff00; padding: var(--pad); }
            }
            @layer base {
                #cta.btn { color: #0000ff; background-color: var(--missing, #112233); }
            }
            .btn { border-radius: 6px; }
            .btn:hover { background-color: var(--accent); }
        </style></head><body><button id="cta" class="btn">Go</button></body></html>"#;

        let mut doc = Document::parse_html(html);
        let btn = doc.get_element_by_id("cta").unwrap();
        let engine = StyleEngine::from_document(&doc, &[], MediaContext::default());
        let styles = engine.compute_styles(&doc);
        let s = &styles[&btn];

        // @layer theme beats @layer base even though #cta.btn has higher specificity!
        assert_eq!(s.color, Rgba::new(0, 255, 0, 255));
        assert_eq!(s.padding.top, 12.0);
        assert_eq!(s.background_color, Rgba::new(0x11, 0x22, 0x33, 255));
        assert_eq!(s.border_radius[0], 6.0);

        // Live ElementState :hover matches directly on thalora-dom without re-parsing
        doc.set_element_state(btn, ElementState::HOVER).unwrap();
        let hovered = engine.compute_styles(&doc);
        assert_eq!(hovered[&btn].background_color, Rgba::new(255, 0, 0, 255));
    }

    #[test]
    fn media_queries_and_container_queries_evaluate() {
        let html = r#"<!DOCTYPE html><html><head><style>
            .card { width: 100px; container-type: inline-size; }
            .box { height: 20px; }
            @media (max-width: 600px) { .box { height: 40px; } }
            @media (prefers-color-scheme: dark) { body { background-color: #101010; } }
            @container (min-width: 200px) { .inner { width: 180px; } }
        </style></head><body>
            <div class="box" id="b"></div>
            <div class="card" style="width: 300px"><div class="inner" id="i"></div></div>
        </body></html>"#;

        let doc = Document::parse_html(html);
        let mobile_dark = MediaContext {
            viewport_width: 400.0,
            viewport_height: 800.0,
            dark_mode: true,
            device_pixel_ratio: 2.0,
        };
        let engine = StyleEngine::from_document(&doc, &[], mobile_dark);
        let styles = engine.compute_styles(&doc);
        assert_eq!(
            styles[&doc.get_element_by_id("b").unwrap()].height,
            DimensionValue::Px(40.0)
        );
        assert_eq!(
            styles[&doc.body().unwrap()].background_color,
            Rgba::new(0x10, 0x10, 0x10, 255)
        );
        assert_eq!(
            styles[&doc.get_element_by_id("i").unwrap()].width,
            DimensionValue::Px(180.0)
        );
    }

    #[test]
    fn flex_grid_layout_and_hit_testing_with_z_index_and_pointer_events() {
        let html = r#"<!DOCTYPE html><html><head><style>
            body { margin: 0; }
            #wrap { position: relative; width: 400px; height: 200px; }
            #back { position: absolute; left: 10px; top: 10px; width: 100px; height: 100px; z-index: 1; }
            #front { position: absolute; left: 10px; top: 10px; width: 100px; height: 100px; z-index: 5; }
            #ghost { position: absolute; left: 10px; top: 10px; width: 100px; height: 100px; z-index: 10; pointer-events: none; }
        </style></head><body>
            <div id="wrap">
                <button id="back">Back</button>
                <a id="front" href="/go">Front</a>
                <div id="ghost">Overlay</div>
            </div>
        </body></html>"#;

        let doc = Document::parse_html(html);
        let renderer = RenderEngine::new();
        let tree = renderer.layout(&doc, &[], MediaContext::default());
        let hit = hit_test(&tree, 50.0, 50.0).expect("should hit #front");
        assert_eq!(hit.node, doc.get_element_by_id("front").unwrap());
        assert_eq!(hit.cursor, Cursor::Pointer);
        assert_eq!(hit.href.as_deref(), Some("/go"));
    }

    #[test]
    fn rasterizer_draws_real_decoded_image_and_som_overlay_badges() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <img id="pic" src="https://example.test/red.png" width="20" height="20">
            <button id="btn" style="width:80px;height:30px">Buy</button>
        </body></html>"#;
        let doc = Document::parse_html(html);

        // Create a solid blue 4x4 decoded image (distinct from the red SoM badge)
        let blue_pixels = [0u8, 0, 255, 255].repeat(16);
        let mut renderer = RenderEngine::new();
        renderer.insert_image(
            "https://example.test/red.png",
            DecodedImage {
                width: 4,
                height: 4,
                rgba: blue_pixels,
            },
        );

        let tree = renderer.layout(&doc, &[], MediaContext::default());
        let btn_rect = tree.rect_of(doc.get_element_by_id("btn").unwrap()).unwrap();
        let annotations = vec![RefAnnotation {
            label: "e1".to_string(),
            rect: btn_rect,
        }];
        let dl = DisplayList::build(&tree, &annotations);
        let pixmap = rasterize(
            &dl,
            renderer.images(),
            RasterOptions {
                width: 200,
                height: 100,
                full_page: false,
                background: Rgba::WHITE,
            },
        )
        .unwrap();

        // Check that pixel (2, 2) inside the <img> is pure blue from our decoded image
        let px = pixmap.pixel(2, 2).unwrap();
        assert!(
            px.blue() > 240 && px.red() < 10 && px.green() < 10,
            "{px:?}"
        );
        // Check that the red Set-of-Mark [e1] pill badge also rendered above the button
        let badge_px = pixmap.pixel(5, 10).unwrap();
        assert!(badge_px.red() > 200, "{badge_px:?}");

        // Check PNG encodes cleanly
        let png = rasterize_png(&dl, renderer.images(), RasterOptions::default()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
