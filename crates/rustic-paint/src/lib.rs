//! M3 paint reference: immutable display lists in paint order, with colors
//! resolved to 8-bit sRGB. `rustic-raster` interprets them into pixels.
//!
//! It paints what the block layout reference produces, in CSS 2.2 Appendix E
//! order with stacking contexts and `z-index`: the canvas background (with
//! root and HTML `body` propagation), block background colors and `url()`
//! background images clipped to their `background-clip` box, solid/dashed/
//! dotted/double/groove/ridge/inset/outset borders and outlines, styled text
//! decorations, overflow clips, rounded clips, text, images, shadows, filters,
//! and opacity groups. No platform graphics API, GPU or system font is used.

#![warn(missing_docs)]

mod background;
mod client_rects;
mod clip;
mod color;
pub mod color_management;
mod colr;
mod controls;
mod decorations;
mod display;
mod gradient;
mod matrix;
mod rounded;
mod svg;
mod svg_refs;

pub use client_rects::{ClientRects, client_rects};
pub use color::{Srgba, srgba};
pub use display::{
    BoxShadow, ClipNode, DisplayCommand, DisplayItem, DisplayList, FilterOp, Fonts, Hit, Image,
    ItemRole, PaintError, PaintLimits, PaintResources, Path, PathPoint, Resources, Shape,
    TransformNode, UnsupportedPaint,
};
pub use matrix::Homography;
pub use rounded::{Corner, RoundedRect};
/// Blend modes of [`DisplayCommand::BeginGroup`], from `rustic-css`.
pub use rustic_css::BlendMode;
