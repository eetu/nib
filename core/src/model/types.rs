//! Core data types — ported from `model/types.ts`. Serde field renames keep the JSON shape
//! identical to the TS model so the same values cross the WASM boundary unchanged.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// A 2D point in document coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Point { x, y }
    }
}

/// A smooth node keeps its two handles collinear (mirror on drag); a corner node moves
/// them independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeType {
    Corner,
    Smooth,
}

/// An anchor point plus its optional bezier control handles, in absolute document
/// coordinates. A segment between two adjacent nodes is a straight line iff the outgoing
/// handle of the first and the incoming handle of the second are both absent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PathNode {
    pub point: Point,
    #[serde(rename = "handleIn", skip_serializing_if = "Option::is_none", default)]
    pub handle_in: Option<Point>,
    #[serde(rename = "handleOut", skip_serializing_if = "Option::is_none", default)]
    pub handle_out: Option<Point>,
    #[serde(rename = "type")]
    pub node_type: NodeType,
}

impl PathNode {
    /// A corner node with no handles (a straight-segment anchor).
    pub fn corner(point: Point) -> Self {
        PathNode {
            point,
            handle_in: None,
            handle_out: None,
            node_type: NodeType::Corner,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subpath {
    pub nodes: Vec<PathNode>,
    pub closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewBox {
    #[serde(rename = "minX")]
    pub min_x: f64,
    #[serde(rename = "minY")]
    pub min_y: f64,
    pub width: f64,
    pub height: f64,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn zero() -> f64 {
    0.0
}
fn one() -> f64 {
    1.0
}
fn half() -> f64 {
    0.5
}

/// One colour stop of a gradient (offset in 0..1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradientStop {
    pub offset: f64,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub opacity: Option<f64>,
}

/// A gradient paint, referenced by `fill`/`stroke` as `url(#id)` and injected into a `<defs>`
/// on export. Coordinates are objectBoundingBox fractions (0..1). `kind` is "linear" or
/// "radial"; linear uses the x1/y1→x2/y2 vector, radial uses cx/cy + r. A flat struct (rather
/// than a tagged enum) keeps the WASM/JSON boundary simple.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gradient {
    pub id: String,
    pub kind: String,
    pub stops: Vec<GradientStop>,
    #[serde(default = "zero")]
    pub x1: f64,
    #[serde(default = "zero")]
    pub y1: f64,
    #[serde(default = "one")]
    pub x2: f64,
    #[serde(default = "zero")]
    pub y2: f64,
    #[serde(default = "half")]
    pub cx: f64,
    #[serde(default = "half")]
    pub cy: f64,
    #[serde(default = "half")]
    pub r: f64,
}

/// A single `<path>` element: its editable model plus what we need to write the edit back
/// into the original SVG source without disturbing anything else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PathElement {
    /// Stable id for selection — the element's `id` attr, else `path-<index>`.
    pub id: String,
    /// Stable in-memory handle linking this path back to its source tree node, so serialization
    /// reconciles edits onto the right node regardless of reorder/grouping. Empty for in-app
    /// drawn paths (they have no source node; exported by appending). Not written to SVG.
    #[serde(default)]
    pub uid: String,
    /// 0-based position among editable shape elements in document order.
    pub index: usize,
    /// The `d` attribute exactly as it appeared in the source.
    #[serde(rename = "originalD")]
    pub original_d: String,
    pub subpaths: Vec<Subpath>,
    /// Set once the user changes the geometry — only edited paths get their `d`
    /// re-serialized on export; everything else is preserved verbatim.
    pub edited: bool,
    /// True for paths drawn in-app: not present in the source, so they're appended on
    /// export and rendered from the model.
    #[serde(skip_serializing_if = "is_false", default)]
    pub added: bool,
    /// Presentation attributes. For added paths this is the whole style; for imported paths
    /// it's the style parsed from source (display + reset).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub attributes: Option<IndexMap<String, String>>,
    /// Style edits to an imported path — merged over `attributes` and spliced into the
    /// source tag on export.
    #[serde(
        rename = "styleOverride",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub style_override: Option<IndexMap<String, String>>,
    /// The imported path's opening `<path …>` tag exactly as in the source — the anchor for
    /// surgical d/style rewrites on export.
    #[serde(
        rename = "originalTag",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub original_tag: Option<String>,
    /// Soft-deleted: kept so indices stay stable + undo restores it, but omitted from
    /// render, hit-testing, and export.
    #[serde(skip_serializing_if = "is_false", default)]
    pub deleted: bool,
    /// The user renamed this path — write its `id` into the exported markup.
    #[serde(skip_serializing_if = "is_false", default)]
    pub renamed: bool,
    /// Per-path visibility toggle (hidden = omitted from render + `display="none"` on export).
    #[serde(skip_serializing_if = "is_false", default)]
    pub hidden: bool,
    /// Editor-only lock: a locked path isn't hit-testable / selectable on the canvas (the layers
    /// row still toggles it). Rides the native model (persists + syncs) but has no SVG form, so it's
    /// never written to export — a nib annotation, unlike `hidden` (which is real `display:none`).
    #[serde(skip_serializing_if = "is_false", default)]
    pub locked: bool,
    /// The orientation of this path's **selection box**, in radians clockwise — accumulated by
    /// every rotation applied to it.
    ///
    /// Geometry here is baked in document space: rotating a path rewrites its anchors and keeps no
    /// angle, which is what makes hit-testing, snapping and the boolean/offset ops simple. But it
    /// also means nothing remembers which way the shape was *turned*, so its box could only ever
    /// be the axis-aligned bounds of the result — and you cannot resize a turned shape along its
    /// own axes from a box that doesn't know where they are.
    ///
    /// So the angle is remembered, and only the angle: bounds are measured in the frame it names
    /// (`oriented_bounds`), which is enough to draw the box turned, put the handles on the shape's
    /// own edges, and scale along them. Another nib annotation like `locked` — it rides the native
    /// model (persists + syncs) and is **never written to SVG**, so a round-trip through a file
    /// loses it and the box comes back upright. Storing it as a real element `transform` instead
    /// would survive that, at the cost of every document-space consumer having to compose it.
    #[serde(rename = "boxAngle", skip_serializing_if = "is_zero_f64", default)]
    pub box_angle: f64,
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SvgDocument {
    /// Original SVG text, kept so unedited markup exports byte-for-byte.
    pub source: String,
    #[serde(rename = "viewBox")]
    pub view_box: ViewBox,
    pub paths: Vec<PathElement>,
    /// The canvas size was set deliberately (`SetViewBox`), rather than read from the source.
    ///
    /// Export normally *grows* the viewBox to cover content drawn outside it, so a shape placed
    /// past the edge isn't clipped when the file is reopened somewhere else. That safety net is
    /// right for content that wandered out, and wrong for a size someone chose: cropping is the
    /// whole point of setting a smaller canvas, and a net that grows it back makes the control a
    /// no-op. So a chosen size is exported verbatim.
    #[serde(rename = "viewBoxExplicit", skip_serializing_if = "is_false", default)]
    pub view_box_explicit: bool,
    /// The colour the artwork is meant to be seen against — a dark-theme logo on dark — as
    /// `#rrggbb`: behind it on the canvas, under it in `render_document`. A nib annotation like
    /// `locked`: it rides the model and is never written to SVG, which has no notion of a
    /// backdrop. `None` = transparent (the canvas shows its checker).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop: Option<String>,
    /// Gradient paints, injected into a `<defs>` on export (empty = none).
    #[serde(default)]
    pub gradients: Vec<Gradient>,
    /// The full-document node tree (Phase E): the **mutable structural model** — nesting, order,
    /// groups, and every element (editable shapes reference `paths` by `uid`). Serialization +
    /// the canvas render tree derive from it; structural ops mutate it. In-memory only for now
    /// (`skip`): it stays off the per-frame `state()` payload, and rebuilds from `source` on load
    /// — fine until structural ops make it diverge from the source (then it needs real
    /// persistence). Held live through the undo Snapshot regardless.
    #[serde(skip)]
    pub tree: Option<crate::model::tree::Tree>,
}

/// Addresses one anchor node inside the document — the unit of selection and the identity a
/// drag operates on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRef {
    #[serde(rename = "pathIndex")]
    pub path_index: usize,
    #[serde(rename = "subpathIndex")]
    pub subpath_index: usize,
    #[serde(rename = "nodeIndex")]
    pub node_index: usize,
}

/// Nullable-aware node-ref equality (mirrors `nodeRefEquals`): two `None`s are equal, a
/// `None` and a `Some` are not.
pub fn node_ref_equals(a: Option<NodeRef>, b: Option<NodeRef>) -> bool {
    a == b
}
