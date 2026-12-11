//! The operation vocabulary + reducer — the spine of the editor.
//!
//! Every document mutation the tools perform is expressed as a serializable [`Op`], applied
//! by the pure [`apply`] reducer. This one vocabulary backs undo (each committed op is a
//! step), the command palette, the MCP tool surface, and WebSocket sync — the same ops the
//! human UI emits are what an LLM emits and what crosses the wire.
//!
//! Ops are **index-addressed document mutations**, deliberately decoupled from selection,
//! history, clipboard and persistence (those are client/`Editor` concerns): an LLM editing
//! headlessly does not care about the human's selection. Ops carry absolute target values
//! (set-semantics) so applying one is deterministic and order-tolerant.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::model::geometry::{distance, normalize};
use crate::model::path::{close_subpath, insert_node_at, parse_path_d, reversed_subpath};
use crate::model::shapes::{ellipse_nodes, line_nodes, polygon_nodes, rect_nodes, star_nodes};
use crate::model::types::{
    Gradient, NodeRef, NodeType, PathElement, PathNode, Point, Subpath, SvgDocument,
};

/// Which control handle of a node an op targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Handle {
    In,
    Out,
}

/// A parametric primitive. One vocabulary for every shape tool + the MCP surface ("make a
/// rect / star here"); the reducer builds the anchor nodes from it, so shapes stay ordinary
/// editable paths.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "camelCase")]
pub enum ShapeSpec {
    Ellipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
    },
    Rect {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        /// Corner radii (0 = sharp). `ry <= 0` mirrors `rx` for even rounding.
        #[serde(default)]
        rx: f64,
        #[serde(default)]
        ry: f64,
    },
    Line {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    Polygon {
        cx: f64,
        cy: f64,
        r: f64,
        sides: u32,
        rotation: f64,
    },
    Star {
        cx: f64,
        cy: f64,
        outer: f64,
        inner: f64,
        points: u32,
        rotation: f64,
    },
}

impl ShapeSpec {
    /// Build the shape's anchor nodes + whether the subpath is closed (lines are open).
    fn build(&self) -> (Vec<PathNode>, bool) {
        match *self {
            ShapeSpec::Ellipse { cx, cy, rx, ry } => (ellipse_nodes(cx, cy, rx, ry), true),
            ShapeSpec::Rect {
                x0,
                y0,
                x1,
                y1,
                rx,
                ry,
            } => (rect_nodes(x0, y0, x1, y1, rx, ry), true),
            ShapeSpec::Line { x0, y0, x1, y1 } => (line_nodes(x0, y0, x1, y1), false),
            ShapeSpec::Polygon {
                cx,
                cy,
                r,
                sides,
                rotation,
            } => (polygon_nodes(cx, cy, r, sides, rotation), true),
            ShapeSpec::Star {
                cx,
                cy,
                outer,
                inner,
                points,
                rotation,
            } => (star_nodes(cx, cy, outer, inner, points, rotation), true),
        }
    }
}

/// A single document mutation. `apply` is total: an op whose target is missing is a no-op.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Op {
    /// Move an anchor, carrying its handles along by the same delta.
    MoveNode { node: NodeRef, to: Point },
    /// Move one control handle. A smooth node keeps the opposite handle collinear (mirrored
    /// direction, its own length preserved).
    MoveHandle {
        node: NodeRef,
        which: Handle,
        to: Point,
    },
    /// Set a node's corner/smooth type.
    SetNodeType {
        node: NodeRef,
        #[serde(rename = "nodeType")]
        node_type: NodeType,
    },
    /// Pen drag: shape the anchor into a smooth node with mirrored handles about `out`.
    SetPenHandles { node: NodeRef, out: Point },

    /// Replace a whole path's geometry (used by transforms).
    SetSubpaths { path: usize, subpaths: Vec<Subpath> },
    /// Translate an entire path (all subpaths' nodes + handles) by a delta.
    MovePathBy { path: usize, dx: f64, dy: f64 },
    /// Rotate a path's geometry `degrees` clockwise about a pivot — default pivot is the path's
    /// bounding-box centre; `cx`/`cy` override it (e.g. a shared centre to rotate a multi-selection
    /// as one rigid group). The semantic rotate the transform box, a numeric field, and the MCP
    /// `rotate` tool all funnel through — so the LLM/programmatic path can rotate, not just the drag.
    RotatePath {
        path: usize,
        degrees: f64,
        #[serde(default)]
        cx: Option<f64>,
        #[serde(default)]
        cy: Option<f64>,
    },
    /// Mirror a path across its bounding-box centre — `horizontal` flips left↔right, else top↕bottom.
    /// `cx`/`cy` override the pivot (e.g. a shared centre to flip a multi-selection as one rigid
    /// group). The semantic flip the Inspector, keyboard, and MCP funnel through.
    FlipPath {
        path: usize,
        horizontal: bool,
        #[serde(default)]
        cx: Option<f64>,
        #[serde(default)]
        cy: Option<f64>,
    },

    /// Set the document's canvas — its `viewBox`. Crops or pads: content outside it is clipped on
    /// export rather than growing the box, because choosing a size is how you crop (see
    /// `SvgDocument::view_box_explicit`). The semantic canvas-size change the inspector and MCP
    /// both funnel through.
    SetViewBox {
        #[serde(rename = "minX")]
        min_x: f64,
        #[serde(rename = "minY")]
        min_y: f64,
        width: f64,
        height: f64,
    },
    /// Set the colour the artwork is meant to be seen against (`SvgDocument::backdrop`), as
    /// `#rgb`/`#rrggbb`; `None` clears it back to the viewer's default.
    SetBackdrop {
        #[serde(default)]
        color: Option<String>,
    },
    /// Scale a path's geometry by `sx`/`sy` about a pivot — default pivot is the path's
    /// bounding-box centre; `cx`/`cy` override it (a shared pivot scales a multi-selection as one).
    /// The semantic resize a numeric field and the MCP `scale` tool funnel through, so growing a
    /// shape is an op like rotating one rather than a wholesale geometry rewrite.
    ScalePath {
        path: usize,
        sx: f64,
        sy: f64,
        #[serde(default)]
        cx: Option<f64>,
        #[serde(default)]
        cy: Option<f64>,
    },
    /// Apply a general 2×3 affine matrix to a path's geometry about a pivot — default pivot is the
    /// path's bounding-box centre, `cx`/`cy` override it (a shared pivot transforms a
    /// multi-selection as one body).
    ///
    /// The six numbers are SVG's own `matrix(a b c d e f)`, so `[1,0,0,1,0,0]` is the identity and
    /// a skew of `kx`/`ky` is `[1, ky, kx, 1, 0, 0]`. This is the primitive the other transforms
    /// are special cases of, and it exists because **skew had no op at all**: the interactive and
    /// numeric skew computed new geometry in the frontend and wrote it as a wholesale
    /// `SetSubpaths`, so the intent never reached the core — which is why MCP could rotate, scale,
    /// move and flip a shape but not shear one.
    ///
    /// It sits *alongside* `RotatePath`/`ScalePath` rather than replacing them: those carry an
    /// intent this can't (rotation accumulates `PathElement::box_angle`, a flip negates it), and a
    /// bare matrix can't say which of the infinitely many decompositions the caller meant. For the
    /// same reason this deliberately leaves `box_angle` alone — a sheared shape has no single tilt,
    /// so the selection box keeps the angle it had and bounds the result rather than hugging it.
    AffinePath {
        path: usize,
        /// SVG `matrix(a b c d e f)`, relative to the pivot.
        m: [f64; 6],
        #[serde(default)]
        cx: Option<f64>,
        #[serde(default)]
        cy: Option<f64>,
    },
    /// Set the orientation of a path's selection box, in radians clockwise (see
    /// `PathElement::box_angle`). The interactive rotate drag writes geometry live and sets this
    /// alongside it; `RotatePath` accumulates it on its own, so numeric rotation and MCP agree
    /// without the caller having to know the field exists.
    SetPathBoxAngle { path: usize, angle: f64 },

    /// Insert a node on the segment leaving `segment` at parameter `t` (shape-preserving).
    InsertNode {
        path: usize,
        subpath: usize,
        segment: usize,
        t: f64,
    },
    /// Delete a node; a subpath left with < 2 nodes is dropped, and a path left with no
    /// subpaths is soft-deleted.
    DeleteNode { node: NodeRef },
    /// Append an anchor to the tail of a subpath (pen drawing).
    AppendNode {
        path: usize,
        subpath: usize,
        point: Point,
    },
    /// Reverse a subpath's direction (its former start becomes the tail).
    ReverseSubpath { path: usize, subpath: usize },
    /// Close a subpath's loop by merging its endpoint onto its start (close-by-snap).
    CloseLoop { path: usize, subpath: usize },
    /// Close a subpath (connect last→first) without moving any node (pen "click the start").
    ClosePath { path: usize, subpath: usize },
    /// Rebuild a subpath from a parametric shape spec (shape tools resize live through this).
    SetShape {
        path: usize,
        subpath: usize,
        spec: ShapeSpec,
    },

    /// Append a new drawn path (pen start, paste). The caller supplies the display `id` (name) and
    /// the resolved style; `uid` is the new node's stable identity — supplied so every client agrees
    /// on it (the creator mints it once), or minted locally when absent (standalone use).
    AddPath {
        id: String,
        subpaths: Vec<Subpath>,
        attributes: IndexMap<String, String>,
        #[serde(default)]
        uid: Option<String>,
    },
    /// Append a new drawn path built from a shape spec (shape tools + MCP). `uid` as in `AddPath`.
    AddShape {
        id: String,
        spec: ShapeSpec,
        attributes: IndexMap<String, String>,
        #[serde(default)]
        uid: Option<String>,
    },
    /// Rename a path (updates its display id and, on export, its `id` attr).
    RenamePath { path: usize, name: String },
    /// Soft-delete a whole path.
    DeletePath { path: usize },
    /// Move a path within the ordered paths list — changes draw order (later = drawn on top).
    ReorderPath { from: usize, to: usize },
    /// Show/hide a single path.
    SetPathHidden { path: usize, hidden: bool },
    /// Lock/unlock a single path — a locked path isn't hit-testable/selectable on the canvas
    /// (editor-only; not written to SVG). Rides the native model so it persists + syncs.
    SetPathLocked { path: usize, locked: bool },
    /// Show/hide any node in the document **tree** by its stable `uid` — a group, an opaque
    /// element, or a shape, at any depth (structural op). Exports as `display="none"`, skipped in
    /// the render. The tree is the structural model; `SetPathHidden` is the per-path sibling.
    SetNodeHidden { uid: String, hidden: bool },
    /// Wrap tree nodes (`uids`, which must share one parent) in a new `<g uid id="name">` at the
    /// first member's slot — the nested-group op on the object tree. `uid` = the new group's
    /// stable id; `name` = its `id` attribute. Re-projects the paths view (order may change).
    GroupNodes {
        uids: Vec<String>,
        uid: String,
        name: String,
    },
    /// Dissolve a group node (`uid`) in the tree, splicing its children into its parent in place.
    /// Each child takes over the group's `transform` and the presentation it inherited, so the
    /// drawing doesn't change.
    UngroupNode { uid: String },
    /// Copy a tree node (`uid`) with everything under it to just above itself, in the same parent,
    /// so a copy of a shape in a scaled, stroked group is drawn and styled like the original. The
    /// copy is `new_uid` (its descendants' uids derive from it) and is named `name`, else the
    /// source's name renamed; every id inside is renamed to stay unique, `-copy` or, when `m`
    /// mirrors, left↔right. `m` (document coordinates) places the copy, such as an offset or a flip:
    /// baked into a shape's geometry, put ahead of anything else's `transform`.
    DuplicateNode {
        uid: String,
        #[serde(rename = "newUid", default)]
        new_uid: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        m: Option<[f64; 6]>,
    },
    /// Delete a tree node and its whole subtree — the one delete that reaches a node with no
    /// editable geometry.
    ///
    /// `DeletePath` addresses a `PathElement` by its index, so it can only remove things that
    /// project as editable shapes; a `<text>`, `<image>` or `<use>` has no index and a `<g>` isn't
    /// a path either, which left them with no way out of the document at all. This addresses the
    /// tree by `uid` instead, so it covers every node kind including a group and everything under
    /// it. Re-projects the paths view, since removing a subtree removes any shapes inside it.
    DeleteTreeNode { uid: String },
    /// Move a tree node one element-slot within its parent — `forward` (later in document order =
    /// higher z) or backward. Re-projects the paths view (z-order changed).
    ReorderNode { uid: String, forward: bool },
    /// Move a tree node to the very front (`front: true`, top of z = last element among its
    /// siblings) or back (bottom) — bring-to-front / send-to-back. Re-projects. No-op (returns
    /// false) when already at that extreme.
    ReorderNodeExtreme { uid: String, front: bool },
    /// Move a tree node relative to `ref_uid` — `position` = "before"/"after" (sibling, reparenting
    /// across levels) or "inside" (into a group). The drag-drop reorder op. Re-projects the paths.
    /// A node moved into or out of a transformed group takes the difference into its own
    /// `transform`, so it stays where it's drawn.
    /// (Distinct from `MoveNode`, which moves an anchor *point*.)
    MoveTreeNode {
        uid: String,
        #[serde(rename = "refUid")]
        ref_uid: String,
        position: String,
    },
    /// Set (`Some`) or clear (`None`) the live-boolean op on a group node (by `uid`) in the tree:
    /// turn a plain `<g>` into a live boolean, change the operation, or flatten it back. The
    /// group's element children are the operands; the tree renders/exports the computed result.
    SetNodeBoolean {
        uid: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        op: Option<String>,
    },
    /// Set (`Some`) or remove (`None`) one attribute on ANY tree node by `uid` — the generic
    /// attribute editor for non-shape elements (text/image/use/…): geometry (x/y/width/height),
    /// a `transform` matrix (drag/scale/rotate), or presentation (fill/font-size/…). Marks the
    /// node edited so it regenerates on emit.
    SetNodeAttr {
        uid: String,
        key: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        value: Option<String>,
    },
    /// Replace a text-bearing element's content (its child text) — editing a `<text>` label.
    SetNodeText { uid: String, text: String },
    /// Convert the `<text>` node `uid` into a `<path>` carrying its outlined glyphs — the words
    /// become editable geometry (node-editable, boolean-able, offsettable) and stop being words.
    /// Destructive and one undo step.
    ///
    /// The geometry travels **in the op**: whoever runs the conversion has the font and shapes it
    /// (`crate::text::outline_d`), so a peer replaying this reproduces the author's exact outlines
    /// without needing that font installed. Re-projects the paths — a new editable path appears.
    TextToPath { uid: String, d: String },
    /// Add a `<text x y ...>text</text>` element at the top of z (the text tool + MCP). `uid` carried
    /// (minted if absent); `attributes` may set font-size/fill (defaults filled in if absent).
    AddText {
        #[serde(default)]
        uid: Option<String>,
        x: f64,
        y: f64,
        text: String,
        #[serde(default)]
        attributes: IndexMap<String, String>,
    },

    /// Create a **component** from `members` (co-siblings): wrap them in a `<g id=name>` placed in
    /// `<defs>` and drop a `<use href="#name">` where they were. `uid`/`use_uid`/`defs_uid` (the new
    /// `<g>`, the `<use>`, and a `<defs>` if one must be created) are carried so every client agrees;
    /// minted if absent. Reprojects the paths (members become editable *definition* paths).
    CreateComponent {
        members: Vec<String>,
        #[serde(default)]
        uid: Option<String>,
        #[serde(rename = "useUid", default)]
        use_uid: Option<String>,
        #[serde(rename = "defsUid", default)]
        defs_uid: Option<String>,
        name: String,
    },
    /// Stamp a new `<use>` instance of a component (referenced by `href`, e.g. `#die`), with
    /// placement `attributes` (typically `x`/`y`). `uid` carried (minted if absent).
    StampInstance {
        href: String,
        #[serde(default)]
        uid: Option<String>,
        #[serde(default)]
        attributes: IndexMap<String, String>,
    },
    /// Rename a component: set its `<g id>` to `name` AND rewrite every instance `<use href>` (which
    /// is id-coupled). One atomic op = one undo step.
    RenameComponent { uid: String, name: String },
    /// Bake one `<use>` instance (`uid`) into independent, editable geometry: replace it with a `<g>`
    /// (`g_uid`) wrapping deep clones of the referenced component's shapes, carrying the instance's
    /// `transform`+`x`/`y`. Descendant uids derive deterministically from `g_uid` (so peers agree
    /// without carrying each); `g_uid` itself is carried, minted if absent. The definition is
    /// untouched — other instances keep tracking it. Reprojects (baked shapes become editable paths).
    DetachInstance {
        uid: String,
        #[serde(rename = "gUid", default)]
        g_uid: Option<String>,
    },
    /// Delete a component: remove its definition `<g uid>` AND cascade-remove every `<use>` instance
    /// that referenced it (id-coupled). One atomic op = one undo step. Reprojects (def shapes drop).
    DeleteComponent { uid: String },

    /// Set (`value: Some`) or clear (`value: None`) one presentation attribute. Added paths
    /// edit their own `attributes`; imported paths accumulate a `style_override`.
    SetStyle {
        path: usize,
        key: String,
        value: Option<String>,
    },

    /// Upsert a gradient paint (matched by id) into the document's defs.
    SetGradient { gradient: Gradient },
    /// Remove a gradient by id.
    RemoveGradient { id: String },

    /// Apply a **drop-shadow** to a path: build/replace a `<filter id>` (an `feDropShadow`) in defs
    /// and set the path's `filter="url(#id)"`. `blur` = stdDeviation; `dx`/`dy` = offset; `color` +
    /// `opacity` the shadow paint. `id` (the filter's) is carried so peers agree; `uid` is the filter
    /// node's tree id (minted if absent). The one authorable effect — realism + UI mockups.
    SetDropShadow {
        path: usize,
        dx: f64,
        dy: f64,
        blur: f64,
        color: String,
        #[serde(default = "one")]
        opacity: f64,
        id: String,
        #[serde(default)]
        uid: Option<String>,
    },

    /// Combine paths with a boolean op ("union"|"intersect"|"subtract"|"exclude"): the inputs
    /// are soft-deleted and replaced by one new path (`id`) built from the result. Curves are
    /// flattened to lines. For "subtract", the lowest-index path is the subject.
    BooleanOp {
        op: String,
        paths: Vec<usize>,
        id: String,
        #[serde(default)]
        uid: Option<String>,
    },
    /// Merge paths into one **compound path** (`id`) holding all their subpaths in draw order —
    /// the inputs are soft-deleted. Unlike `BooleanOp` this keeps the subpaths distinct (no
    /// geometry merge), so a line + a detached dome become one editable element. Inherits the
    /// style + group of the backmost member that actually fills (so a filled shape + a
    /// stroke-only one keeps the fill, not the stroke-only member's `fill="none"`).
    CombinePaths {
        paths: Vec<usize>,
        id: String,
        #[serde(default)]
        uid: Option<String>,
    },
    /// Release a compound path: soft-delete it and add one path per subpath (`ids`, one per
    /// subpath) so each becomes independently styleable. Inherits the source's style + group.
    /// `uids` (optional, one per subpath) are the new nodes' stable ids; minted locally when absent.
    ReleaseCompound {
        path: usize,
        ids: Vec<String>,
        #[serde(default)]
        uids: Vec<String>,
    },
    /// Reduce a path's node count (Ramer–Douglas–Peucker) within `tolerance` document units.
    SimplifyPath { path: usize, tolerance: f64 },
    /// Expand a path's stroke (`width`) into a filled outline: the source is soft-deleted and a
    /// new fill path (`id`) is added, its fill taken from the source's stroke colour.
    OutlineStroke {
        path: usize,
        width: f64,
        id: String,
        #[serde(default)]
        uid: Option<String>,
    },
    /// Offset a path's outline by `distance` (outward if positive, inward if negative), adding
    /// the result as a new path (`id`) that inherits the source's style; the source is kept.
    OffsetPath {
        path: usize,
        distance: f64,
        id: String,
        #[serde(default)]
        uid: Option<String>,
    },
}

/// A fresh in-app-drawn `PathElement` (its `uid`/`index` are filled in by [`add_drawn`]). The
/// standard shape for every added path — pen/shape/paste plus boolean/outline/offset results.
fn drawn_path(
    id: String,
    subpaths: Vec<Subpath>,
    attributes: IndexMap<String, String>,
) -> PathElement {
    PathElement {
        id,
        uid: String::new(),
        index: 0,
        original_d: String::new(),
        subpaths,
        edited: true,
        added: true,
        attributes: Some(attributes),
        style_override: None,
        original_tag: None,
        deleted: false,
        renamed: false,
        hidden: false,
        locked: false,
        box_angle: 0.0,
    }
}

/// The single funnel for adding a drawn path: use the caller-supplied `uid` (so all clients agree
/// on the new node's identity — the creator mints it once) or mint one locally if absent, append a
/// `<path>` node to the tree (top of z-order), and push the flat `PathElement`. Drawn content thus
/// lives in the tree exactly like imported content — one representation, one serializer, unified
/// z-order + panel. Returns the new path's index in `doc.paths`.
fn add_drawn(doc: &mut SvgDocument, mut path: PathElement, uid: Option<String>) -> usize {
    let index = doc.paths.len();
    path.index = index;
    path.added = true;
    // The node's identity: the caller-supplied uid (so all clients agree) else a fresh one. Set on
    // the path unconditionally, and mirrored onto the tree node when there is a tree.
    let uid = uid.unwrap_or_else(crate::model::tree::new_id);
    path.uid = uid.clone();
    if let Some(tree) = doc.tree.as_mut() {
        let attrs = path.attributes.clone().unwrap_or_default();
        let d = crate::model::path::path_to_d_prec(&path.subpaths, 3);
        tree.append_drawn(crate::model::tree::make_path_node(&uid, &attrs, &d));
    }
    doc.paths.push(path);
    index
}

/// Ensure every drawn (`added`) path has a matching tree node — self-heals a document whose flat
/// `paths` carry added paths the tree lacks (a session persisted before drawn content moved into
/// the tree, or a `set_tree` that failed). Appends a `<path>` node per orphaned added path.
pub fn ensure_drawn_in_tree(doc: &mut SvgDocument) {
    let Some(tree) = doc.tree.as_mut() else {
        return;
    };
    let mut known: std::collections::HashSet<String> = tree
        .project_paths()
        .into_iter()
        .filter(|p| !p.uid.is_empty())
        .map(|p| p.uid)
        .collect();
    for p in doc.paths.iter_mut() {
        if !p.added || p.deleted {
            continue;
        }
        if !p.uid.is_empty() && known.contains(&p.uid) {
            continue;
        }
        let uid = tree.fresh_uid();
        p.uid = uid.clone();
        known.insert(uid.clone());
        let attrs = p.attributes.clone().unwrap_or_default();
        let d = crate::model::path::path_to_d_prec(&p.subpaths, 3);
        tree.append_drawn(crate::model::tree::make_path_node(&uid, &attrs, &d));
    }
}

/// Re-project the flat `paths` view from the (structurally-mutated) tree, **preserving edits**:
/// a structural op (group/ungroup/reorder) can change shape document order, so paths are rebuilt
/// from the tree, then each path's geometry/style/rename/hidden/delete/layer is carried over from
/// the old paths by `uid`. Drawn paths now live in the tree too (added via [`add_drawn`]), so they
/// project like imported ones; any stray uid-less path is re-appended defensively. Indices are
/// renumbered to array position. Keeps `doc.paths` consistent with the tree after structure edits
/// without discarding the user's geometry work.
fn reproject_paths(doc: &mut SvgDocument) {
    let Some(tree) = &doc.tree else {
        return;
    };
    let old: std::collections::HashMap<String, PathElement> = doc
        .paths
        .iter()
        .filter(|p| !p.uid.is_empty())
        .map(|p| (p.uid.clone(), p.clone()))
        .collect();
    let added: Vec<PathElement> = doc
        .paths
        .iter()
        .filter(|p| p.uid.is_empty())
        .cloned()
        .collect();
    let mut fresh = tree.project_paths();
    for p in fresh.iter_mut() {
        if let Some(o) = old.get(&p.uid) {
            p.subpaths = o.subpaths.clone();
            p.edited = o.edited;
            // A drawn path's style is the model's; an imported one's is read from its element,
            // which an ungroup may just have given more.
            if o.added {
                p.attributes = o.attributes.clone();
            }
            p.style_override = o.style_override.clone();
            p.id = o.id.clone();
            p.renamed = o.renamed;
            p.deleted = o.deleted;
            p.hidden = o.hidden;
            p.locked = o.locked;
            p.box_angle = o.box_angle;
        }
    }
    fresh.extend(added);
    for (i, p) in fresh.iter_mut().enumerate() {
        p.index = i;
    }
    doc.paths = fresh;
}

/// Set (`Some`) or remove (`None`) a node's `transform`: on its element, and on the path too when
/// it's a drawn one, whose attributes the model owns.
fn set_node_transform(doc: &mut SvgDocument, uid: &str, value: Option<&str>) {
    if let Some(tree) = doc.tree.as_mut() {
        tree.set_node_attr(uid, "transform", value);
    }
    if let Some(p) = doc.paths.iter_mut().find(|p| p.added && p.uid == uid) {
        let attrs = p.attributes.get_or_insert_with(IndexMap::new);
        match value {
            Some(v) => {
                attrs.insert("transform".to_string(), v.to_string());
            }
            None => {
                attrs.shift_remove("transform");
            }
        }
    }
}

/// A mirrored copy's name: `crab-claw-left` → `crab-claw-right`. Falls back to a suffix, because a
/// name that doesn't say a side has no opposite to swap to.
pub fn mirrored_name(id: &str) -> String {
    for (a, b) in [("left", "right"), ("right", "left")] {
        if id.contains(a) {
            return id.replace(a, b);
        }
    }
    if id.is_empty() {
        return "mirrored".into();
    }
    format!("{id}-mirrored")
}

/// [`Op::DuplicateNode`].
fn duplicate_node(
    doc: &mut SvgDocument,
    uid: &str,
    new_uid: Option<&str>,
    name: Option<&str>,
    m: Option<[f64; 6]>,
) -> bool {
    use crate::model::transform as tf;
    let place = m.map(kurbo::Affine::new);
    if place.is_some_and(|t| t.determinant().abs() < 1e-12) {
        return false;
    }
    let mirrored = place.is_some_and(|t| t.determinant() < 0.0);
    let new_uid = new_uid.map_or_else(crate::model::tree::new_id, str::to_string);
    let Some(tree) = doc.tree.as_mut() else {
        return false;
    };
    // Names already in use, as ids in the file or as the names shapes show under.
    let mut taken = tree.ids();
    taken.extend(doc.paths.iter().map(|p| p.id.clone()));
    let mut given: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut rename = |id: &str| -> String {
        if let Some(n) = given.get(id) {
            return n.clone();
        }
        let base = if mirrored {
            mirrored_name(id)
        } else {
            format!("{id}-copy")
        };
        let mut n = base.clone();
        let mut k = 2;
        while taken.contains(&n) {
            n = format!("{base}-{k}");
            k += 1;
        }
        taken.insert(n.clone());
        given.insert(id.to_string(), n.clone());
        n
    };
    let Some(pairs) = tree.duplicate(uid, &new_uid, &mut rename) else {
        return false;
    };
    if let Some(n) = name {
        tree.set_node_attr(&new_uid, "id", Some(n));
    }
    // Each copied shape starts as its source is now, edits not yet written to the tree included.
    let mut copies = Vec::new();
    for (source, copy) in &pairs {
        let Some(p) = doc.paths.iter().find(|p| &p.uid == source) else {
            continue;
        };
        let mut c = p.clone();
        c.uid = copy.clone();
        match name.filter(|_| copy == &new_uid) {
            Some(n) => {
                c.id = n.to_string();
                c.renamed = true;
            }
            None => c.id = rename(&p.id),
        }
        copies.push(c);
    }
    doc.paths.extend(copies);
    reproject_paths(doc);
    let Some(place) = place else {
        return true;
    };
    match doc.paths.iter().position(|p| p.uid == new_uid) {
        // A shape takes the placement into its geometry, which keeps the markup plain.
        Some(i) => {
            let op = Op::AffinePath {
                path: i,
                m: place.as_coeffs(),
                cx: Some(0.0),
                cy: Some(0.0),
            };
            let own = tf::localize(doc, &op).unwrap_or(op);
            let Op::AffinePath { m: o, .. } = own else {
                return true;
            };
            apply_own(
                doc,
                &Op::AffinePath {
                    path: i,
                    m: o,
                    cx: Some(0.0),
                    cy: Some(0.0),
                },
            );
            let p = &mut doc.paths[i];
            p.box_angle = tf::carried_angle(kurbo::Affine::new(o), p.box_angle);
        }
        // Anything else, a group or a label, takes it as a transform, in its parent's coordinates.
        None => {
            let Some(tree) = doc.tree.as_ref() else {
                return true;
            };
            let parent = tf::parent_frame(tree, &new_uid).unwrap_or(kurbo::Affine::IDENTITY);
            if parent.determinant().abs() < 1e-12 {
                return true;
            }
            let existing = tf::transform_attr(tree, &new_uid);
            let t = tf::compose_transform(parent.inverse() * place * parent, existing.as_deref());
            set_node_transform(doc, &new_uid, t.as_deref());
        }
    }
    true
}

/// Every coordinate an op carries is finite (no NaN/±Infinity). The op surface is untrusted —
/// the human UI, but also the MCP/sync clients — and a non-finite coord would serialize into `d`
/// as `"NaN"`/`"inf"` (invalid SVG written back to the user's file) and can destabilize the
/// geometry kernels. Reject the whole op rather than corrupt the document.
/// serde default for `SetDropShadow.opacity` (a fully-opaque shadow unless overridden).
fn one() -> f64 {
    1.0
}
/// A compact coordinate string (2 decimals, trailing zeros trimmed) for a generated attribute.
fn fmt_coord(n: f64) -> String {
    let s = format!("{n:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}
fn point_finite(p: &Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}
fn node_finite(n: &PathNode) -> bool {
    point_finite(&n.point)
        && n.handle_in.as_ref().is_none_or(point_finite)
        && n.handle_out.as_ref().is_none_or(point_finite)
}
fn subpaths_finite(sps: &[Subpath]) -> bool {
    sps.iter().all(|sp| sp.nodes.iter().all(node_finite))
}
fn spec_finite(spec: &ShapeSpec) -> bool {
    match *spec {
        ShapeSpec::Ellipse { cx, cy, rx, ry } => [cx, cy, rx, ry].iter().all(|v| v.is_finite()),
        ShapeSpec::Rect {
            x0,
            y0,
            x1,
            y1,
            rx,
            ry,
        } => [x0, y0, x1, y1, rx, ry].iter().all(|v| v.is_finite()),
        ShapeSpec::Line { x0, y0, x1, y1 } => [x0, y0, x1, y1].iter().all(|v| v.is_finite()),
        ShapeSpec::Polygon {
            cx,
            cy,
            r,
            rotation,
            ..
        } => [cx, cy, r, rotation].iter().all(|v| v.is_finite()),
        ShapeSpec::Star {
            cx,
            cy,
            outer,
            inner,
            rotation,
            ..
        } => [cx, cy, outer, inner, rotation]
            .iter()
            .all(|v| v.is_finite()),
    }
}
/// Whether every coordinate/scalar an op carries is finite. Ops with no geometry are always OK.
fn op_is_finite(op: &Op) -> bool {
    match op {
        Op::MoveNode { to, .. } | Op::MoveHandle { to, .. } | Op::SetPenHandles { out: to, .. } => {
            point_finite(to)
        }
        Op::SetSubpaths { subpaths, .. } | Op::AddPath { subpaths, .. } => {
            subpaths_finite(subpaths)
        }
        Op::MovePathBy { dx, dy, .. } => dx.is_finite() && dy.is_finite(),
        Op::RotatePath {
            degrees, cx, cy, ..
        } => degrees.is_finite() && cx.is_none_or(f64::is_finite) && cy.is_none_or(f64::is_finite),
        Op::FlipPath { cx, cy, .. } => {
            cx.is_none_or(f64::is_finite) && cy.is_none_or(f64::is_finite)
        }
        Op::SetPathBoxAngle { angle, .. } => angle.is_finite(),
        Op::SetViewBox {
            min_x,
            min_y,
            width,
            height,
        } => min_x.is_finite() && min_y.is_finite() && width.is_finite() && height.is_finite(),
        Op::ScalePath { sx, sy, cx, cy, .. } => {
            sx.is_finite()
                && sy.is_finite()
                && cx.is_none_or(f64::is_finite)
                && cy.is_none_or(f64::is_finite)
        }
        Op::AffinePath { m, cx, cy, .. } => {
            m.iter().all(|v| v.is_finite())
                && cx.is_none_or(f64::is_finite)
                && cy.is_none_or(f64::is_finite)
        }
        Op::SetDropShadow {
            dx,
            dy,
            blur,
            opacity,
            ..
        } => [dx, dy, blur, opacity].iter().all(|v| v.is_finite()) && *blur >= 0.0,
        Op::InsertNode { t, .. } => t.is_finite(),
        Op::DuplicateNode { m, .. } => m.is_none_or(|m| m.iter().all(|v| v.is_finite())),
        Op::AppendNode { point, .. } => point_finite(point),
        Op::SetShape { spec, .. } | Op::AddShape { spec, .. } => spec_finite(spec),
        Op::AddText { x, y, .. } => x.is_finite() && y.is_finite(),
        Op::OutlineStroke { width, .. } => width.is_finite(),
        Op::OffsetPath { distance, .. } => distance.is_finite(),
        Op::SimplifyPath { tolerance, .. } => tolerance.is_finite(),
        _ => true,
    }
}

/// `#rgb` or `#rrggbb`.
fn is_hex_colour(c: &str) -> bool {
    c.strip_prefix('#')
        .is_some_and(|h| (h.len() == 3 || h.len() == 6) && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Apply an op to the document in place. Returns `true` if it found its target and mutated,
/// `false` if it was a no-op (missing target / invalid / non-finite input) — leaving the
/// document untouched.
///
/// Coordinates in an op are the document's; one aimed at a shape inside a transformed group is
/// first carried into that shape's own coordinates (see [`crate::model::transform`]).
pub fn apply(doc: &mut SvgDocument, op: &Op) -> bool {
    // The op surface is untrusted (UI + MCP/sync); reject non-finite geometry up front so it can
    // never reach the model, the serializer (invalid `d`), or the geometry kernels.
    if !op_is_finite(op) {
        return false;
    }
    match crate::model::transform::localize(doc, op) {
        Some(own) => apply_own(doc, &own),
        None => apply_own(doc, op),
    }
}

/// [`apply`], with the op's coordinates already in its target shape's own.
fn apply_own(doc: &mut SvgDocument, op: &Op) -> bool {
    match op {
        Op::MoveNode { node, to } => {
            let Some(n) = node_mut(doc, *node) else {
                return false;
            };
            let dx = to.x - n.point.x;
            let dy = to.y - n.point.y;
            n.point = *to;
            offset_handles(n, dx, dy);
            mark_edited(doc, node.path_index);
            true
        }
        Op::MoveHandle { node, which, to } => {
            let Some(n) = node_mut(doc, *node) else {
                return false;
            };
            set_handle(n, *which, Some(*to));
            if n.node_type == NodeType::Smooth {
                let opposite = handle(n, which.opposite());
                if let Some(opp) = opposite {
                    let len = distance(n.point, opp);
                    let dir = normalize(Point::new(n.point.x - to.x, n.point.y - to.y));
                    let mirrored = Point::new(n.point.x + dir.x * len, n.point.y + dir.y * len);
                    set_handle(n, which.opposite(), Some(mirrored));
                }
            }
            mark_edited(doc, node.path_index);
            true
        }
        Op::SetNodeType { node, node_type } => {
            let Some(sp) = subpath_mut(doc, node.path_index, node.subpath_index) else {
                return false;
            };
            let ni = node.node_index;
            let count = sp.nodes.len();
            if ni >= count {
                return false;
            }
            sp.nodes[ni].node_type = *node_type;
            // Converting a handle-less node to smooth synthesizes a tangent from its neighbours
            // (Catmull-Rom style: direction = prev→next, each handle ~1/3 the neighbour gap) —
            // so it gains draggable control handles instead of staying a hard corner.
            let bare = sp.nodes[ni].handle_in.is_none() && sp.nodes[ni].handle_out.is_none();
            if *node_type == NodeType::Smooth && bare {
                let p = sp.nodes[ni].point;
                let prev = if ni > 0 {
                    Some(sp.nodes[ni - 1].point)
                } else if sp.closed {
                    Some(sp.nodes[count - 1].point)
                } else {
                    None
                };
                let next = if ni + 1 < count {
                    Some(sp.nodes[ni + 1].point)
                } else if sp.closed {
                    Some(sp.nodes[0].point)
                } else {
                    None
                };
                let dir = match (prev, next) {
                    (Some(a), Some(b)) => normalize(Point::new(b.x - a.x, b.y - a.y)),
                    (None, Some(b)) => normalize(Point::new(b.x - p.x, b.y - p.y)),
                    (Some(a), None) => normalize(Point::new(p.x - a.x, p.y - a.y)),
                    (None, None) => Point::new(0.0, 0.0),
                };
                let out_len = next.or(prev).map(|q| distance(p, q) / 3.0).unwrap_or(0.0);
                let in_len = prev.or(next).map(|q| distance(p, q) / 3.0).unwrap_or(0.0);
                sp.nodes[ni].handle_in =
                    Some(Point::new(p.x - dir.x * in_len, p.y - dir.y * in_len));
                sp.nodes[ni].handle_out =
                    Some(Point::new(p.x + dir.x * out_len, p.y + dir.y * out_len));
            } else if *node_type == NodeType::Corner {
                // A corner is a hard point: drop its tangents so the adjacent segments straighten
                // (the Pixelmator-style smooth→sharp toggle). A cusp — a corner with independent
                // handles — is still reachable afterwards by dragging a handle back out.
                sp.nodes[ni].handle_in = None;
                sp.nodes[ni].handle_out = None;
            }
            mark_edited(doc, node.path_index);
            true
        }
        Op::SetPenHandles { node, out } => {
            let Some(n) = node_mut(doc, *node) else {
                return false;
            };
            n.handle_out = Some(*out);
            n.handle_in = Some(Point::new(2.0 * n.point.x - out.x, 2.0 * n.point.y - out.y));
            n.node_type = NodeType::Smooth;
            mark_edited(doc, node.path_index);
            true
        }
        Op::SetSubpaths { path, subpaths } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            p.subpaths = subpaths.clone();
            p.edited = true;
            true
        }
        Op::MovePathBy { path, dx, dy } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            for sp in &mut p.subpaths {
                for n in &mut sp.nodes {
                    n.point.x += dx;
                    n.point.y += dy;
                    offset_handles(n, *dx, *dy);
                }
            }
            p.edited = true;
            true
        }
        Op::RotatePath {
            path,
            degrees,
            cx,
            cy,
        } => {
            let rot = {
                let Some(p) = doc.paths.get(*path) else {
                    return false;
                };
                if p.deleted {
                    return false;
                }
                let (px, py) = match (cx, cy) {
                    (Some(x), Some(y)) => (*x, *y),
                    _ => match crate::model::geometry::subpaths_bounds(&p.subpaths) {
                        Some(b) => ((b.min_x + b.max_x) / 2.0, (b.min_y + b.max_y) / 2.0),
                        None => return false,
                    },
                };
                crate::model::geometry::rotate_subpaths(&p.subpaths, px, py, degrees.to_radians())
            };
            doc.paths[*path].subpaths = rot;
            // The box turns with the shape, so a resize afterwards still pulls along its own axes.
            doc.paths[*path].box_angle += degrees.to_radians();
            doc.paths[*path].edited = true;
            true
        }
        Op::SetViewBox {
            min_x,
            min_y,
            width,
            height,
        } => {
            // A canvas with no area isn't a canvas — and every renderer treats it as "draw
            // nothing", which looks exactly like nib having lost the document.
            if *width <= 0.0 || *height <= 0.0 {
                return false;
            }
            let next = crate::model::types::ViewBox {
                min_x: *min_x,
                min_y: *min_y,
                width: *width,
                height: *height,
            };
            if doc.view_box == next && doc.view_box_explicit {
                return false;
            }
            doc.view_box = next;
            doc.view_box_explicit = true;
            true
        }
        Op::SetBackdrop { color } => {
            // Hex only. Every client paints this as a CSS background, and a free-form value from a
            // peer or the MCP surface — `url(…)` — would have every viewer fetch whatever it names.
            let next = match color.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(c) if is_hex_colour(c) => Some(c.to_ascii_lowercase()),
                Some(_) => return false,
            };
            if doc.backdrop == next {
                return false;
            }
            doc.backdrop = next;
            true
        }
        Op::ScalePath {
            path,
            sx,
            sy,
            cx,
            cy,
        } => {
            // A zero factor collapses the shape to a line or a point, which no undo-less caller
            // means and no drag can produce; refuse it rather than destroy the geometry.
            if *sx == 0.0 || *sy == 0.0 {
                return false;
            }
            let scaled = {
                let Some(p) = doc.paths.get(*path) else {
                    return false;
                };
                if p.deleted {
                    return false;
                }
                let (px, py) = match (cx, cy) {
                    (Some(x), Some(y)) => (*x, *y),
                    _ => match crate::model::geometry::subpaths_bounds(&p.subpaths) {
                        Some(b) => ((b.min_x + b.max_x) / 2.0, (b.min_y + b.max_y) / 2.0),
                        None => return false,
                    },
                };
                crate::model::geometry::scale_subpaths(&p.subpaths, px, py, *sx, *sy)
            };
            doc.paths[*path].subpaths = scaled;
            doc.paths[*path].edited = true;
            true
        }
        Op::AffinePath { path, m, cx, cy } => {
            // A singular matrix collapses the shape onto a line or a point — the affine twin of
            // ScalePath's zero factor, and just as unrecoverable. Refuse it rather than flatten
            // geometry a caller can't get back.
            let det = m[0] * m[3] - m[1] * m[2];
            if det == 0.0 {
                return false;
            }
            let mapped = {
                let Some(p) = doc.paths.get(*path) else {
                    return false;
                };
                if p.deleted {
                    return false;
                }
                let (px, py) = match (cx, cy) {
                    (Some(x), Some(y)) => (*x, *y),
                    _ => match crate::model::geometry::subpaths_bounds(&p.subpaths) {
                        Some(b) => ((b.min_x + b.max_x) / 2.0, (b.min_y + b.max_y) / 2.0),
                        None => return false,
                    },
                };
                crate::model::geometry::affine_subpaths(&p.subpaths, px, py, *m)
            };
            doc.paths[*path].subpaths = mapped;
            doc.paths[*path].edited = true;
            true
        }
        Op::FlipPath {
            path,
            horizontal,
            cx,
            cy,
        } => {
            let flipped = {
                let Some(p) = doc.paths.get(*path) else {
                    return false;
                };
                if p.deleted {
                    return false;
                }
                let (px, py) = match (cx, cy) {
                    (Some(x), Some(y)) => (*x, *y),
                    _ => match crate::model::geometry::subpaths_bounds(&p.subpaths) {
                        Some(b) => ((b.min_x + b.max_x) / 2.0, (b.min_y + b.max_y) / 2.0),
                        None => return false,
                    },
                };
                crate::model::geometry::flip_subpaths(&p.subpaths, px, py, *horizontal)
            };
            doc.paths[*path].subpaths = flipped;
            // A mirrored shape's box mirrors too: the same tilt the other way.
            doc.paths[*path].box_angle = -doc.paths[*path].box_angle;
            doc.paths[*path].edited = true;
            true
        }
        Op::InsertNode {
            path,
            subpath,
            segment,
            t,
        } => {
            let Some(sp) = subpath_mut(doc, *path, *subpath) else {
                return false;
            };
            // Bounds-check the segment (empty subpath → `% 0` panic; out-of-range → OOB index).
            if sp.nodes.is_empty() || *segment >= sp.nodes.len() {
                return false;
            }
            insert_node_at(sp, *segment, t.clamp(0.0, 1.0));
            mark_edited(doc, *path);
            true
        }
        Op::DeleteNode { node } => {
            let Some(path) = doc.paths.get_mut(node.path_index) else {
                return false;
            };
            let Some(sp) = path.subpaths.get_mut(node.subpath_index) else {
                return false;
            };
            if node.node_index >= sp.nodes.len() {
                return false;
            }
            sp.nodes.remove(node.node_index);
            let too_short = sp.nodes.len() < 2;
            if too_short {
                path.subpaths.remove(node.subpath_index);
            }
            if path.subpaths.is_empty() {
                path.deleted = true;
            }
            path.edited = true;
            true
        }
        Op::AppendNode {
            path,
            subpath,
            point,
        } => {
            let Some(sp) = subpath_mut(doc, *path, *subpath) else {
                return false;
            };
            sp.nodes.push(PathNode::corner(*point));
            mark_edited(doc, *path);
            true
        }
        Op::ReverseSubpath { path, subpath } => {
            let Some(sp) = subpath_mut(doc, *path, *subpath) else {
                return false;
            };
            *sp = reversed_subpath(sp);
            mark_edited(doc, *path);
            true
        }
        Op::CloseLoop { path, subpath } => {
            let Some(sp) = subpath_mut(doc, *path, *subpath) else {
                return false;
            };
            if sp.closed || sp.nodes.len() < 2 {
                return false;
            }
            let first = sp.nodes[0].point;
            if let Some(last) = sp.nodes.last_mut() {
                last.point = first;
            }
            close_subpath(sp);
            mark_edited(doc, *path);
            true
        }
        Op::ClosePath { path, subpath } => {
            let Some(sp) = subpath_mut(doc, *path, *subpath) else {
                return false;
            };
            if sp.closed || sp.nodes.len() < 2 {
                return false;
            }
            close_subpath(sp);
            mark_edited(doc, *path);
            true
        }
        Op::SetShape {
            path,
            subpath,
            spec,
        } => {
            let Some(sp) = subpath_mut(doc, *path, *subpath) else {
                return false;
            };
            let (nodes, closed) = spec.build();
            sp.nodes = nodes;
            sp.closed = closed;
            mark_edited(doc, *path);
            true
        }
        Op::AddPath {
            id,
            subpaths,
            attributes,
            uid,
        } => {
            add_drawn(
                doc,
                drawn_path(id.clone(), subpaths.clone(), attributes.clone()),
                uid.clone(),
            );
            true
        }
        Op::AddShape {
            id,
            spec,
            attributes,
            uid,
        } => {
            let (nodes, closed) = spec.build();
            add_drawn(
                doc,
                drawn_path(
                    id.clone(),
                    vec![Subpath { nodes, closed }],
                    attributes.clone(),
                ),
                uid.clone(),
            );
            true
        }
        Op::RenamePath { path, name } => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return false;
            }
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            p.id = trimmed.to_string();
            p.renamed = true;
            true
        }
        Op::DeletePath { path } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            p.deleted = true;
            true
        }
        Op::ReorderPath { from, to } => {
            if *from >= doc.paths.len() {
                return false;
            }
            let to = (*to).min(doc.paths.len() - 1);
            if *from == to {
                return false;
            }
            let p = doc.paths.remove(*from);
            doc.paths.insert(to, p);
            true
        }
        Op::SetPathHidden { path, hidden } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            if p.hidden == *hidden {
                return false;
            }
            p.hidden = *hidden;
            true
        }
        Op::SetPathBoxAngle { path, angle } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            if p.deleted || p.box_angle == *angle {
                return false;
            }
            p.box_angle = *angle;
            true
        }
        Op::SetPathLocked { path, locked } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            if p.locked == *locked {
                return false;
            }
            p.locked = *locked;
            true
        }
        Op::SetNodeHidden { uid, hidden } => doc
            .tree
            .as_mut()
            .map(|t| t.set_hidden(uid, *hidden))
            .unwrap_or(false),
        Op::GroupNodes { uids, uid, name } => {
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.group(uids, uid, name))
                .unwrap_or(false);
            if ok {
                reproject_paths(doc); // wrapping may reorder shapes → refresh the paths view
            }
            ok
        }
        Op::UngroupNode { uid } => {
            let Some(gone) = doc.tree.as_mut().and_then(|t| t.ungroup(uid)) else {
                return false;
            };
            // A drawn path's style lives on the path, so it takes the group's there too.
            for p in doc
                .paths
                .iter_mut()
                .filter(|p| p.added && gone.children.contains(&p.uid))
            {
                let mut attrs: Vec<(String, String)> = p
                    .attributes
                    .take()
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                crate::model::tree::push_down(&mut attrs, &gone.attrs);
                p.attributes = Some(attrs.into_iter().collect());
            }
            reproject_paths(doc);
            true
        }
        Op::DuplicateNode {
            uid,
            new_uid,
            name,
            m,
        } => duplicate_node(doc, uid, new_uid.as_deref(), name.as_deref(), *m),
        Op::DeleteTreeNode { uid } => {
            let ok = doc.tree.as_mut().map(|t| t.remove(uid)).unwrap_or(false);
            if ok {
                reproject_paths(doc);
            }
            ok
        }
        Op::ReorderNode { uid, forward } => {
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.reorder(uid, *forward))
                .unwrap_or(false);
            if ok {
                reproject_paths(doc);
            }
            ok
        }
        Op::ReorderNodeExtreme { uid, front } => {
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.reorder_extreme(uid, *front))
                .unwrap_or(false);
            if ok {
                reproject_paths(doc);
            }
            ok
        }
        Op::MoveTreeNode {
            uid,
            ref_uid,
            position,
        } => {
            use crate::model::transform::{compose_transform, parent_frame, same_place};
            let was = doc.tree.as_ref().and_then(|t| parent_frame(t, uid));
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.move_node(uid, ref_uid, position))
                .unwrap_or(false);
            if !ok {
                return false;
            }
            let now = doc.tree.as_ref().and_then(|t| parent_frame(t, uid));
            if let (Some(was), Some(now)) = (was, now)
                && !same_place(was, now)
                && now.determinant().abs() > 1e-12
            {
                let existing = doc
                    .tree
                    .as_ref()
                    .and_then(|t| crate::model::transform::transform_attr(t, uid));
                let t = compose_transform(now.inverse() * was, existing.as_deref());
                set_node_transform(doc, uid, t.as_deref());
            }
            reproject_paths(doc);
            true
        }
        Op::SetNodeBoolean { uid, op } => doc
            .tree
            .as_mut()
            .map(|t| t.set_boolean(uid, op.clone()))
            .unwrap_or(false),
        Op::SetNodeAttr { uid, key, value } => doc
            .tree
            .as_mut()
            .map(|t| t.set_node_attr(uid, key, value.as_deref()))
            .unwrap_or(false),
        Op::SetNodeText { uid, text } => doc
            .tree
            .as_mut()
            .map(|t| t.set_node_text(uid, text))
            .unwrap_or(false),
        Op::TextToPath { uid, d } => {
            // The geometry arrives from outside (another client, MCP), so it earns the same
            // scrutiny as any other op payload: markup that yields no path is refused rather than
            // written in as a `<path>` nothing can render or edit.
            if parse_path_d(d).is_empty() {
                return false;
            }
            let converted = doc
                .tree
                .as_mut()
                .map(|t| t.text_to_path(uid, d))
                .unwrap_or(false);
            if converted {
                reproject_paths(doc); // the label became an editable path
            }
            converted
        }
        Op::AddText {
            uid,
            x,
            y,
            text,
            attributes,
        } => {
            let u = uid.clone().unwrap_or_else(crate::model::tree::new_id);
            let mut attrs = IndexMap::new();
            attrs.insert("x".to_string(), fmt_coord(*x));
            attrs.insert("y".to_string(), fmt_coord(*y));
            for (k, v) in attributes {
                attrs.insert(k.clone(), v.clone());
            }
            attrs
                .entry("font-size".to_string())
                .or_insert_with(|| "16".to_string());
            attrs
                .entry("fill".to_string())
                .or_insert_with(|| "#000000".to_string());
            doc.tree
                .as_mut()
                .map(|t| {
                    t.append_text(&u, &attrs, text);
                    true
                })
                .unwrap_or(false)
        }
        Op::CreateComponent {
            members,
            uid,
            use_uid,
            defs_uid,
            name,
        } => {
            let cu = uid.clone().unwrap_or_else(crate::model::tree::new_id);
            let uu = use_uid.clone().unwrap_or_else(crate::model::tree::new_id);
            let du = defs_uid.clone().unwrap_or_else(crate::model::tree::new_id);
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.make_component(members, &cu, &uu, &du, name))
                .unwrap_or(false);
            if ok {
                reproject_paths(doc); // members became definition paths; a <use> appeared
            }
            ok
        }
        Op::StampInstance {
            href,
            uid,
            attributes,
        } => {
            let u = uid.clone().unwrap_or_else(crate::model::tree::new_id);
            let mut attrs = attributes.clone();
            attrs.shift_remove("href"); // href is authoritative from the op field
            attrs.insert("href".to_string(), href.clone());
            doc.tree
                .as_mut()
                .map(|t| {
                    t.append_instance(&u, &attrs);
                    true
                })
                .unwrap_or(false)
        }
        Op::RenameComponent { uid, name } => doc
            .tree
            .as_mut()
            .map(|t| t.rename_component(uid, name))
            .unwrap_or(false),
        Op::DetachInstance { uid, g_uid } => {
            let gu = g_uid.clone().unwrap_or_else(crate::model::tree::new_id);
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.detach_instance(uid, &gu))
                .unwrap_or(false);
            if ok {
                reproject_paths(doc); // the baked clones become editable paths
            }
            ok
        }
        Op::DeleteComponent { uid } => {
            let ok = doc
                .tree
                .as_mut()
                .map(|t| t.delete_component(uid))
                .unwrap_or(false);
            if ok {
                reproject_paths(doc); // the definition's shapes stop projecting
            }
            ok
        }
        Op::SetStyle { path, key, value } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            let map = if p.added {
                p.attributes.get_or_insert_with(IndexMap::new)
            } else {
                p.style_override.get_or_insert_with(IndexMap::new)
            };
            match value {
                Some(v) => {
                    map.insert(key.clone(), v.clone());
                }
                None => {
                    map.shift_remove(key);
                }
            }
            true
        }

        Op::SetGradient { gradient } => {
            if let Some(g) = doc.gradients.iter_mut().find(|g| g.id == gradient.id) {
                if g == gradient {
                    return false;
                }
                *g = gradient.clone();
            } else {
                doc.gradients.push(gradient.clone());
            }
            true
        }
        Op::RemoveGradient { id } => {
            let before = doc.gradients.len();
            doc.gradients.retain(|g| &g.id != id);
            doc.gradients.len() != before
        }
        Op::SetDropShadow {
            path,
            dx,
            dy,
            blur,
            color,
            opacity,
            id,
            uid,
        } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            if p.deleted {
                return false;
            }
            // Point the path at the filter (added paths edit `attributes`; imported accumulate a
            // `style_override`, merged over the source tag on export).
            let map = if p.added {
                p.attributes.get_or_insert_with(IndexMap::new)
            } else {
                p.style_override.get_or_insert_with(IndexMap::new)
            };
            map.insert("filter".to_string(), format!("url(#{id})"));
            p.edited = true;
            // Build/replace the <filter> (feDropShadow) def in the tree.
            let fu = uid.clone().unwrap_or_else(crate::model::tree::new_id);
            if let Some(tree) = doc.tree.as_mut() {
                tree.set_drop_shadow_filter(id, &fu, *dx, *dy, *blur, color, *opacity);
            }
            true
        }
        Op::BooleanOp { op, paths, id, uid } => {
            let mut idxs: Vec<usize> = paths
                .iter()
                .copied()
                .filter(|&i| doc.paths.get(i).is_some_and(|p| !p.deleted))
                .collect();
            idxs.sort_unstable();
            idxs.dedup();
            if idxs.len() < 2 {
                return false;
            }
            let subpaths = {
                let refs: Vec<&PathElement> = idxs.iter().map(|&i| &doc.paths[i]).collect();
                match crate::model::booleans::boolean(op, &refs) {
                    Some(s) => s,
                    None => return false,
                }
            };
            // The result inherits the subject's (lowest-index) effective style.
            let first = &doc.paths[idxs[0]];
            let mut attributes = first.attributes.clone().unwrap_or_default();
            if let Some(so) = &first.style_override {
                for (k, v) in so {
                    attributes.insert(k.clone(), v.clone());
                }
            }
            for &i in &idxs {
                doc.paths[i].deleted = true;
            }
            add_drawn(
                doc,
                drawn_path(id.clone(), subpaths, attributes),
                uid.clone(),
            );
            true
        }
        Op::CombinePaths { paths, id, uid } => {
            let mut idxs: Vec<usize> = paths
                .iter()
                .copied()
                .filter(|&i| doc.paths.get(i).is_some_and(|p| !p.deleted))
                .collect();
            idxs.sort_unstable();
            idxs.dedup();
            if idxs.len() < 2 {
                return false;
            }
            let mut subpaths = Vec::new();
            for &i in &idxs {
                subpaths.extend(doc.paths[i].subpaths.iter().cloned());
            }
            if subpaths.is_empty() {
                return false;
            }
            // Base the compound's paint on the backmost member that actually fills — so
            // combining a filled shape with a stroke-only one (fill="none") keeps the fill
            // instead of inheriting the stroke-only member's no-fill. Falls back to backmost.
            let base = idxs
                .iter()
                .copied()
                .find(|&i| {
                    let p = &doc.paths[i];
                    let fill = p
                        .style_override
                        .as_ref()
                        .and_then(|s| s.get("fill"))
                        .or_else(|| p.attributes.as_ref().and_then(|a| a.get("fill")));
                    match fill {
                        Some(f) => f.as_str() != "none",
                        None => true, // no fill attr → SVG default is filled
                    }
                })
                .unwrap_or(idxs[0]);
            let first = &doc.paths[base];
            let mut attributes = first.attributes.clone().unwrap_or_default();
            if let Some(so) = &first.style_override {
                for (k, v) in so {
                    attributes.insert(k.clone(), v.clone());
                }
            }
            for &i in &idxs {
                doc.paths[i].deleted = true;
            }
            add_drawn(
                doc,
                drawn_path(id.clone(), subpaths, attributes),
                uid.clone(),
            );
            true
        }
        Op::ReleaseCompound { path, ids, uids } => {
            let Some(p) = doc.paths.get(*path) else {
                return false;
            };
            if p.deleted || p.subpaths.len() < 2 {
                return false;
            }
            // Effective style flattens attributes ← styleOverride, so each released path
            // paints exactly as the compound did (they become `added` — no source slot).
            let mut attributes = p.attributes.clone().unwrap_or_default();
            if let Some(so) = &p.style_override {
                for (k, v) in so {
                    attributes.insert(k.clone(), v.clone());
                }
            }
            let base_id = p.id.clone();
            let subpaths = p.subpaths.clone();
            doc.paths[*path].deleted = true;
            for (k, sp) in subpaths.into_iter().enumerate() {
                let id = ids
                    .get(k)
                    .cloned()
                    .unwrap_or_else(|| format!("{}-{}", base_id, k + 1));
                add_drawn(
                    doc,
                    drawn_path(id, vec![sp], attributes.clone()),
                    uids.get(k).cloned(),
                );
            }
            true
        }
        Op::SimplifyPath { path, tolerance } => {
            let Some(p) = doc.paths.get_mut(*path) else {
                return false;
            };
            let before: usize = p.subpaths.iter().map(|sp| sp.nodes.len()).sum();
            let simplified = crate::model::path::simplify_subpaths(&p.subpaths, *tolerance);
            let after: usize = simplified.iter().map(|sp| sp.nodes.len()).sum();
            if after >= before {
                return false;
            }
            p.subpaths = simplified;
            p.edited = true;
            true
        }
        Op::OutlineStroke {
            path,
            width,
            id,
            uid,
        } => {
            let (subpaths, attributes) = {
                let Some(p) = doc.paths.get(*path) else {
                    return false;
                };
                if p.deleted {
                    return false;
                }
                let subpaths = crate::model::path::outline_stroke(&p.subpaths, *width, 0.25);
                if subpaths.is_empty() {
                    return false;
                }
                let mut m = p.attributes.clone().unwrap_or_default();
                if let Some(so) = &p.style_override {
                    for (k, v) in so {
                        m.insert(k.clone(), v.clone());
                    }
                }
                let stroke_color = m
                    .get("stroke")
                    .cloned()
                    .unwrap_or_else(|| "#000000".to_string());
                m.insert("fill".to_string(), stroke_color);
                m.insert("stroke".to_string(), "none".to_string());
                m.shift_remove("stroke-width");
                (subpaths, m)
            };
            doc.paths[*path].deleted = true;
            add_drawn(
                doc,
                drawn_path(id.clone(), subpaths, attributes),
                uid.clone(),
            );
            true
        }
        Op::OffsetPath {
            path,
            distance,
            id,
            uid,
        } => {
            let (subpaths, attributes) = {
                let Some(p) = doc.paths.get(*path) else {
                    return false;
                };
                if p.deleted {
                    return false;
                }
                let subpaths = match crate::model::booleans::offset_path(&p.subpaths, *distance) {
                    Some(s) => s,
                    None => return false,
                };
                let mut m = p.attributes.clone().unwrap_or_default();
                if let Some(so) = &p.style_override {
                    for (k, v) in so {
                        m.insert(k.clone(), v.clone());
                    }
                }
                (subpaths, m)
            };
            add_drawn(
                doc,
                drawn_path(id.clone(), subpaths, attributes),
                uid.clone(),
            );
            true
        }
    }
}

impl Handle {
    fn opposite(self) -> Handle {
        match self {
            Handle::In => Handle::Out,
            Handle::Out => Handle::In,
        }
    }
}

fn handle(n: &PathNode, which: Handle) -> Option<Point> {
    match which {
        Handle::In => n.handle_in,
        Handle::Out => n.handle_out,
    }
}

fn set_handle(n: &mut PathNode, which: Handle, value: Option<Point>) {
    match which {
        Handle::In => n.handle_in = value,
        Handle::Out => n.handle_out = value,
    }
}

fn offset_handles(n: &mut PathNode, dx: f64, dy: f64) {
    if let Some(h) = n.handle_in.as_mut() {
        h.x += dx;
        h.y += dy;
    }
    if let Some(h) = n.handle_out.as_mut() {
        h.x += dx;
        h.y += dy;
    }
}

fn node_mut(doc: &mut SvgDocument, r: NodeRef) -> Option<&mut PathNode> {
    doc.paths
        .get_mut(r.path_index)?
        .subpaths
        .get_mut(r.subpath_index)?
        .nodes
        .get_mut(r.node_index)
}

fn subpath_mut(doc: &mut SvgDocument, path: usize, subpath: usize) -> Option<&mut Subpath> {
    doc.paths.get_mut(path)?.subpaths.get_mut(subpath)
}

fn mark_edited(doc: &mut SvgDocument, path: usize) {
    if let Some(p) = doc.paths.get_mut(path) {
        p.edited = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::path::parse_path_d;
    use crate::model::types::ViewBox;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    fn nref(path: usize, subpath: usize, node: usize) -> NodeRef {
        NodeRef {
            path_index: path,
            subpath_index: subpath,
            node_index: node,
        }
    }

    /// A one-path document from a `d` string, `added` flag controlling style routing.
    fn doc_from(d: &str, added: bool) -> SvgDocument {
        SvgDocument {
            source: String::new(),
            view_box: ViewBox {
                min_x: 0.0,
                min_y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            view_box_explicit: false,
            backdrop: None,
            paths: vec![PathElement {
                id: "p0".into(),
                uid: String::new(),
                index: 0,
                original_d: d.to_string(),
                subpaths: parse_path_d(d),
                edited: false,
                added,
                attributes: Some(IndexMap::new()),
                style_override: None,
                original_tag: None,
                deleted: false,
                renamed: false,
                hidden: false,
                locked: false,
                box_angle: 0.0,
            }],
            gradients: Vec::new(),
            tree: None,
        }
    }

    #[test]
    fn rotate_path_turns_geometry_about_a_pivot() {
        // A 2×2 square from (0,0). Rotating 90° clockwise about its centre (1,1) maps it onto
        // itself, sending node 0 (0,0) → (2,0).
        let mut doc = doc_from("M 0 0 L 2 0 L 2 2 L 0 2 Z", true);
        assert!(apply(
            &mut doc,
            &Op::RotatePath {
                path: 0,
                degrees: 90.0,
                cx: None,
                cy: None
            }
        ));
        let n0 = doc.paths[0].subpaths[0].nodes[0].point;
        assert!(
            (n0.x - 2.0).abs() < 1e-6 && n0.y.abs() < 1e-6,
            "node0 → (2,0): {n0:?}"
        );
        assert!(doc.paths[0].edited);

        // Explicit pivot: 180° about the origin sends node 1 (2,0) → (-2,0).
        let mut doc2 = doc_from("M 0 0 L 2 0 L 2 2 L 0 2 Z", true);
        assert!(apply(
            &mut doc2,
            &Op::RotatePath {
                path: 0,
                degrees: 180.0,
                cx: Some(0.0),
                cy: Some(0.0)
            }
        ));
        let n1 = doc2.paths[0].subpaths[0].nodes[1].point;
        assert!(
            (n1.x + 2.0).abs() < 1e-6 && n1.y.abs() < 1e-6,
            "node1 → (-2,0): {n1:?}"
        );

        // Non-finite degrees is a no-op (the op surface is untrusted).
        let mut doc3 = doc_from("M 0 0 L 2 0", true);
        let before = doc3.paths[0].subpaths[0].nodes[1].point;
        assert!(!apply(
            &mut doc3,
            &Op::RotatePath {
                path: 0,
                degrees: f64::NAN,
                cx: None,
                cy: None
            }
        ));
        assert_eq!(doc3.paths[0].subpaths[0].nodes[1].point, before);
    }

    #[test]
    fn a_backdrop_is_a_hex_colour_that_never_reaches_the_svg() {
        use crate::model::document::{parse_svg, serialize_canonical};
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="5" height="5"/></svg>"##,
        )
        .unwrap();
        let set = |c: Option<&str>| Op::SetBackdrop {
            color: c.map(str::to_string),
        };
        assert!(apply(&mut doc, &set(Some("#14161A"))));
        assert_eq!(doc.backdrop.as_deref(), Some("#14161a"));
        assert!(
            !apply(&mut doc, &set(Some("#14161a"))),
            "unchanged is a no-op"
        );
        // Painted as a CSS background by every viewer, so nothing but a colour gets in.
        for bad in ["url(https://x.example/p.png)", "red", "#12", "#1234567"] {
            assert!(!apply(&mut doc, &set(Some(bad))), "{bad}");
        }
        assert_eq!(doc.backdrop.as_deref(), Some("#14161a"));
        let svg = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(!svg.contains("14161a"), "{svg}");
        assert!(apply(&mut doc, &set(None)));
        assert_eq!(doc.backdrop, None);
    }

    #[test]
    fn setting_the_canvas_crops_instead_of_growing_back() {
        use crate::model::document::{parse_svg, serialize_canonical};
        // A shape that pokes out past the declared canvas — the case the grow-on-export net exists
        // for, and the case a deliberate crop has to override.
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="80" y="10" width="60" height="20"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();

        // Untouched, export grows the box so the overhang isn't clipped elsewhere.
        let grown = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(grown.contains("viewBox=\"0 0 140 100\""), "grown: {grown}");

        // Choosing a size turns that off: the canvas is what was asked for, and the overhang
        // crops — which is the only way "canvas size" can mean anything.
        assert!(apply(
            &mut doc,
            &Op::SetViewBox {
                min_x: 0.0,
                min_y: 0.0,
                width: 100.0,
                height: 100.0
            }
        ));
        assert!(doc.view_box_explicit);
        let cropped = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(
            cropped.contains("viewBox=\"0 0 100 100\""),
            "cropped: {cropped}"
        );

        // Padding works the same way, and an offset origin rides along.
        assert!(apply(
            &mut doc,
            &Op::SetViewBox {
                min_x: -10.0,
                min_y: -10.0,
                width: 200.0,
                height: 150.0
            }
        ));
        let padded = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(
            padded.contains("viewBox=\"-10 -10 200 150\""),
            "padded: {padded}"
        );

        // A canvas with no area is refused — every renderer draws nothing, which reads as nib
        // having lost the document.
        for (w, h) in [(0.0, 50.0), (50.0, -1.0), (f64::NAN, 50.0)] {
            assert!(!apply(
                &mut doc,
                &Op::SetViewBox {
                    min_x: 0.0,
                    min_y: 0.0,
                    width: w,
                    height: h
                }
            ));
        }
        // ...and re-setting the same size is a no-op, so it can't stack undo entries.
        assert!(!apply(
            &mut doc,
            &Op::SetViewBox {
                min_x: -10.0,
                min_y: -10.0,
                width: 200.0,
                height: 150.0
            }
        ));
    }

    #[test]
    fn scale_resizes_about_a_pivot_and_refuses_to_collapse() {
        let mut doc = doc_from("M 0 0 L 2 0 L 2 1", true);
        let bounds = |d: &crate::model::types::SvgDocument| {
            crate::model::geometry::subpaths_bounds(&d.paths[0].subpaths).unwrap()
        };

        // About an explicit pivot: the pivot stays put and everything else moves away from it.
        assert!(apply(
            &mut doc,
            &Op::ScalePath {
                path: 0,
                sx: 2.0,
                sy: 3.0,
                cx: Some(0.0),
                cy: Some(0.0),
            }
        ));
        let b = bounds(&doc);
        assert!(b.min_x.abs() < 1e-9 && b.min_y.abs() < 1e-9, "pivot held");
        assert!((b.max_x - 4.0).abs() < 1e-9, "x doubled: {}", b.max_x);
        assert!((b.max_y - 3.0).abs() < 1e-9, "y tripled: {}", b.max_y);

        // Default pivot is the shape's own centre, so it grows in place.
        let before = bounds(&doc);
        let centre = (
            (before.min_x + before.max_x) / 2.0,
            (before.min_y + before.max_y) / 2.0,
        );
        assert!(apply(
            &mut doc,
            &Op::ScalePath {
                path: 0,
                sx: 2.0,
                sy: 2.0,
                cx: None,
                cy: None,
            }
        ));
        let after = bounds(&doc);
        assert!(
            (((after.min_x + after.max_x) / 2.0) - centre.0).abs() < 1e-9
                && (((after.min_y + after.max_y) / 2.0) - centre.1).abs() < 1e-9,
            "centre held"
        );
        assert!((after.max_x - after.min_x - 2.0 * (before.max_x - before.min_x)).abs() < 1e-9);

        // A negative factor mirrors (same box, reflected); zero and non-finite are refused.
        let flipped = bounds(&doc);
        assert!(apply(
            &mut doc,
            &Op::ScalePath {
                path: 0,
                sx: -1.0,
                sy: 1.0,
                cx: None,
                cy: None,
            }
        ));
        let m = bounds(&doc);
        assert!((m.max_x - m.min_x - (flipped.max_x - flipped.min_x)).abs() < 1e-9);
        for (sx, sy) in [(0.0, 1.0), (1.0, f64::NAN)] {
            assert!(!apply(
                &mut doc,
                &Op::ScalePath {
                    path: 0,
                    sx,
                    sy,
                    cx: None,
                    cy: None
                }
            ));
        }
    }

    #[test]
    fn an_affine_matrix_shears_exactly_and_takes_the_handles_with_it() {
        // A curve, because handles are the point: an affine map sends a cubic to a cubic, so
        // mapping anchors AND handles IS the transform — no subdivision, no tolerance. This is
        // the property that makes a tilt cheap where true perspective isn't.
        let mut doc = doc_from("M 0 0 C 0 2 2 2 2 0", true);
        let bounds = |d: &crate::model::types::SvgDocument| {
            crate::model::geometry::subpaths_bounds(&d.paths[0].subpaths).unwrap()
        };
        let before = bounds(&doc);

        // skewX by kx about the origin: x' = x + kx·y, y unchanged. The baseline (y=0) is pinned
        // and everything below it slides right — a shape tipping over.
        let kx = 0.5;
        // Built from the wire form MCP and sync actually send, so the `m` array's shape is pinned
        // here rather than discovered by a peer failing to replay the op.
        let op: Op = serde_json::from_value(serde_json::json!({
            "type": "affinePath", "path": 0, "m": [1.0, 0.0, kx, 1.0, 0.0, 0.0], "cx": 0.0, "cy": 0.0
        }))
        .expect("affinePath deserializes from the op JSON");
        assert_eq!(
            op,
            Op::AffinePath {
                path: 0,
                m: [1.0, 0.0, kx, 1.0, 0.0, 0.0],
                cx: Some(0.0),
                cy: Some(0.0),
            }
        );
        assert!(apply(&mut doc, &op));
        let sp = &doc.paths[0].subpaths[0];
        assert!(
            sp.nodes[0].point.x.abs() < 1e-9 && sp.nodes[0].point.y.abs() < 1e-9,
            "a node on the pivot line doesn't move: {:?}",
            sp.nodes[0].point
        );
        // The handle at (0,2) must land at (0 + 0.5·2, 2) = (1,2). An implementation that moved
        // only the anchors would leave it at (0,2) and silently reshape the curve.
        let h = sp.nodes[0].handle_out.expect("curve keeps its handle");
        assert!(
            (h.x - 1.0).abs() < 1e-9 && (h.y - 2.0).abs() < 1e-9,
            "handle sheared with its anchor: {h:?}"
        );
        // Height is untouched by a pure skewX; the box widens by kx·height.
        let after = bounds(&doc);
        assert!((after.max_y - after.min_y - (before.max_y - before.min_y)).abs() < 1e-9);
        assert!(
            (after.max_x - after.min_x - ((before.max_x - before.min_x) + kx * 2.0)).abs() < 1e-9,
            "sheared width: {:?}",
            after
        );

        // The default pivot is the shape's own centre, so it distorts in place rather than
        // sliding away — same rule as ScalePath and RotatePath.
        let c0 = {
            let b = bounds(&doc);
            ((b.min_x + b.max_x) / 2.0, (b.min_y + b.max_y) / 2.0)
        };
        assert!(apply(
            &mut doc,
            &Op::AffinePath {
                path: 0,
                m: [1.0, 0.3, 0.0, 1.0, 0.0, 0.0],
                cx: None,
                cy: None,
            }
        ));
        let b = bounds(&doc);
        assert!(
            (((b.min_x + b.max_x) / 2.0) - c0.0).abs() < 1e-9,
            "x centre held"
        );

        // A singular matrix would flatten the shape onto a line with no way back — refused, like
        // ScalePath's zero factor. Non-finite likewise.
        for m in [
            [1.0, 2.0, 2.0, 4.0, 0.0, 0.0],      // det 0
            [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],      // total collapse
            [1.0, 0.0, 0.0, f64::NAN, 0.0, 0.0], // not finite
            [1.0, 0.0, 0.0, 1.0, f64::INFINITY, 0.0],
        ] {
            assert!(
                !apply(
                    &mut doc,
                    &Op::AffinePath {
                        path: 0,
                        m,
                        cx: None,
                        cy: None
                    }
                ),
                "refused: {m:?}"
            );
        }
    }

    #[test]
    fn isometric_needs_scale_before_skew_not_after() {
        // The recipe the MCP `skew` tool now spells out, pinned. An isometric side face maps the
        // square's horizontal edge onto (cos30, sin30) — so a unit edge must land at exactly
        // (0.866…, 0.5). Composed the other way round it lands at (0.866…, 0.577…): a 33.7° face
        // instead of a 30° one, which looks nearly right on its own and does NOT meet the
        // neighbouring face of the same cube. That near-miss is why it's worth a test.
        let half_root3 = 3f64.sqrt() / 2.0;
        let tan30 = (30f64).to_radians().tan();

        let edge_end = |ops: &[Op]| {
            let mut doc = doc_from("M 0 0 L 1 0 L 1 1 L 0 1 Z", true);
            for op in ops {
                assert!(apply(&mut doc, op), "{op:?}");
            }
            doc.paths[0].subpaths[0].nodes[1].point
        };
        let scale = Op::ScalePath {
            path: 0,
            sx: half_root3,
            sy: 1.0,
            cx: Some(0.0),
            cy: Some(0.0),
        };
        let skew = Op::AffinePath {
            path: 0,
            m: [1.0, tan30, 0.0, 1.0, 0.0, 0.0],
            cx: Some(0.0),
            cy: Some(0.0),
        };

        // Scale, then skew: (√3/2)·tan30 = 1/2, exactly.
        let right = edge_end(&[scale.clone(), skew.clone()]);
        assert!((right.x - half_root3).abs() < 1e-12);
        assert!((right.y - 0.5).abs() < 1e-12, "isometric edge: {right:?}");

        // Skew, then scale: the shear runs at full strength and the scale only narrows it.
        let wrong = edge_end(&[skew, scale]);
        assert!((wrong.x - half_root3).abs() < 1e-12);
        assert!((wrong.y - tan30).abs() < 1e-12, "not isometric: {wrong:?}");
        assert!(
            wrong.y > right.y + 0.07,
            "and the two are visibly different"
        );
    }

    #[test]
    fn an_affine_keeps_a_smooth_node_smooth_and_leaves_the_box_angle_alone() {
        let mut doc = doc_from("M 0 0 C 0 2 2 2 2 0", true);
        doc.paths[0].subpaths[0].nodes[0].node_type = crate::model::types::NodeType::Smooth;
        doc.paths[0].box_angle = 0.75;

        assert!(apply(
            &mut doc,
            &Op::AffinePath {
                path: 0,
                m: [1.0, 0.0, 0.6, 1.0, 0.0, 0.0],
                cx: None,
                cy: None,
            }
        ));
        // An affine map preserves collinearity, so a smooth node is still smooth afterwards —
        // which is why node_type rides along untouched instead of being recomputed.
        assert_eq!(
            doc.paths[0].subpaths[0].nodes[0].node_type,
            crate::model::types::NodeType::Smooth
        );
        // ...and the box angle is deliberately NOT touched: a sheared shape has no single tilt,
        // so inventing one would draw a box that hugs nothing. It keeps what it had.
        assert_eq!(doc.paths[0].box_angle, 0.75);
    }

    #[test]
    fn rotation_accumulates_the_box_angle_and_export_never_carries_it() {
        use crate::model::document::{parse_svg, serialize_canonical};
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><path d="M 0 0 L 2 0 L 2 1"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        assert_eq!(doc.paths[0].box_angle, 0.0);

        // Two rotations compose, so the box keeps up with a shape turned in stages.
        for _ in 0..2 {
            assert!(apply(
                &mut doc,
                &Op::RotatePath {
                    path: 0,
                    degrees: 30.0,
                    cx: None,
                    cy: None
                }
            ));
        }
        assert!(
            (doc.paths[0].box_angle - 60.0_f64.to_radians()).abs() < 1e-9,
            "60°: {}",
            doc.paths[0].box_angle
        );

        // A mirror tilts the box the other way, like the shape it describes.
        assert!(apply(
            &mut doc,
            &Op::FlipPath {
                path: 0,
                horizontal: true,
                cx: None,
                cy: None
            }
        ));
        assert!((doc.paths[0].box_angle + 60.0_f64.to_radians()).abs() < 1e-9);

        // Set directly (the interactive drag's route), and a no-change set is a no-op.
        assert!(apply(
            &mut doc,
            &Op::SetPathBoxAngle {
                path: 0,
                angle: 0.5
            }
        ));
        assert_eq!(doc.paths[0].box_angle, 0.5);
        assert!(!apply(
            &mut doc,
            &Op::SetPathBoxAngle {
                path: 0,
                angle: 0.5
            }
        ));
        assert!(!apply(
            &mut doc,
            &Op::SetPathBoxAngle {
                path: 0,
                angle: f64::NAN
            }
        ));

        // It's an editor annotation, like `locked`: SVG has no place for it, so export must not
        // invent one — a file that carried it would be nib-specific markup.
        let out = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(
            !out.contains("boxAngle") && !out.contains("box-angle"),
            "no nib annotation in the export: {out}"
        );
    }

    #[test]
    fn drop_shadow_injects_a_filter_def_and_references_it() {
        use crate::model::document::{parse_svg, serialize_canonical};
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="10" y="10" width="20" height="20"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        assert!(apply(
            &mut doc,
            &Op::SetDropShadow {
                path: 0,
                dx: 2.0,
                dy: 2.0,
                blur: 1.5,
                color: "#000000".into(),
                opacity: 0.5,
                id: "shadow-1".into(),
                uid: Some("fx1".into()),
            }
        ));
        let out = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(out.contains("<filter"), "filter def emitted: {out}");
        assert!(
            out.contains("feDropShadow"),
            "feDropShadow primitive: {out}"
        );
        assert!(
            out.contains(r##"filter="url(#shadow-1)""##),
            "path references the filter: {out}"
        );
        // Re-applying with the same id REPLACES the def (no pile-up).
        assert!(apply(
            &mut doc,
            &Op::SetDropShadow {
                path: 0,
                dx: 3.0,
                dy: 3.0,
                blur: 2.0,
                color: "#000000".into(),
                opacity: 0.5,
                id: "shadow-1".into(),
                uid: Some("fx1".into()),
            }
        ));
        let out2 = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert_eq!(
            out2.matches("<filter").count(),
            1,
            "re-apply replaces the def: {out2}"
        );
        // The filter def is inert — it must NOT project as an editable path.
        assert_eq!(
            doc.paths.iter().filter(|p| !p.deleted).count(),
            1,
            "still just the rect projects"
        );
    }

    #[test]
    fn add_text_appends_a_text_element() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc =
            parse_svg(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"></svg>"#)
                .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        assert!(apply(
            &mut doc,
            &Op::AddText {
                uid: Some("t1".into()),
                x: 10.0,
                y: 20.0,
                text: "Hello".into(),
                attributes: Default::default(),
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(out.contains("<text"), "text element emitted: {out}");
        assert!(out.contains(">Hello</text>"), "content present: {out}");
        assert!(
            out.contains(r#"x="10""#) && out.contains(r#"y="20""#),
            "position: {out}"
        );
        assert!(
            out.contains(r#"font-size="16""#),
            "default font-size: {out}"
        );
    }

    #[test]
    fn text_to_path_turns_a_label_into_an_editable_shape() {
        use crate::model::document::{parse_svg, serialize_canonical};
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><text id="label" x="10" y="20" font-size="12" fill="#f60" transform="translate(4 4)">Hi</text></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        assert!(doc.paths.is_empty(), "a label projects no editable path");
        let uid = text_uid(&doc);

        assert!(apply(
            &mut doc,
            &Op::TextToPath {
                uid: uid.clone(),
                d: "M 0 0 L 10 0 L 10 10 Z".into(),
            }
        ));
        assert_eq!(doc.paths.len(), 1, "the label is now an editable path");

        let out = serialize_canonical(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(!out.contains("<text"), "no label left: {out}");
        assert!(out.contains("<path"), "emitted as a path: {out}");
        // Presentation rides along; type-setting attributes don't.
        assert!(out.contains(r##"fill="#f60""##), "fill kept: {out}");
        assert!(out.contains(r#"id="label""#), "name kept: {out}");
        assert!(out.contains("translate(4 4)"), "transform kept: {out}");
        assert!(!out.contains("font-size"), "font-size dropped: {out}");
        assert!(!out.contains(r#"x="10""#), "text position dropped: {out}");
    }

    #[test]
    fn text_to_path_refuses_junk_geometry_and_non_text_nodes() {
        use crate::model::document::parse_svg;
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><text x="1" y="2">Hi</text><rect x="0" y="0" width="4" height="4"/></svg>"#,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let uid = text_uid(&doc);
        assert!(
            !apply(
                &mut doc,
                &Op::TextToPath {
                    uid: uid.clone(),
                    d: "not a path".into()
                }
            ),
            "unparseable geometry is refused"
        );
        let rect_uid = doc.paths[0].uid.clone();
        assert!(
            !apply(
                &mut doc,
                &Op::TextToPath {
                    uid: rect_uid,
                    d: "M 0 0 L 1 1 Z".into()
                }
            ),
            "only a <text> converts"
        );
    }

    /// The uid of the first `<text>` element in the document's tree.
    fn text_uid(doc: &SvgDocument) -> String {
        fn walk(node: &crate::model::tree::Node) -> Option<String> {
            let crate::model::tree::Node::Element {
                uid, tag, children, ..
            } = node
            else {
                return None;
            };
            if tag == "text" {
                return Some(uid.clone());
            }
            children.iter().find_map(walk)
        }
        walk(&doc.tree.as_ref().unwrap().root).expect("a <text> in the fixture")
    }

    #[test]
    fn rect_shape_supports_rounded_corners() {
        let mut doc = doc_from("M 0 0", true);
        // Sharp rect (rx 0) → the classic 4 corner nodes.
        assert!(apply(
            &mut doc,
            &Op::SetShape {
                path: 0,
                subpath: 0,
                spec: ShapeSpec::Rect {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 20.0,
                    y1: 10.0,
                    rx: 0.0,
                    ry: 0.0,
                },
            }
        ));
        assert_eq!(doc.paths[0].subpaths[0].nodes.len(), 4);
        // Rounded rect → 8 smooth nodes; the first sits on the top edge, inset rx from the corner.
        assert!(apply(
            &mut doc,
            &Op::SetShape {
                path: 0,
                subpath: 0,
                spec: ShapeSpec::Rect {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 20.0,
                    y1: 10.0,
                    rx: 4.0,
                    ry: 0.0,
                },
            }
        ));
        let nodes = &doc.paths[0].subpaths[0].nodes;
        assert_eq!(nodes.len(), 8, "rounded rect has 8 nodes");
        assert!(
            nodes
                .iter()
                .all(|n| n.node_type == crate::model::types::NodeType::Smooth),
            "all corners smooth"
        );
        assert!(
            (nodes[0].point.x - 4.0).abs() < 1e-6 && nodes[0].point.y.abs() < 1e-6,
            "top edge starts inset by rx: {:?}",
            nodes[0].point
        );
    }

    #[test]
    fn flip_path_mirrors_geometry_about_its_centre() {
        // A triangle from (0,0)-(4,0)-(0,4). Its bbox centre is (2,2). A horizontal flip mirrors x
        // about 2: (0,0)→(4,0), (4,0)→(0,0), (0,4)→(4,4).
        let mut doc = doc_from("M 0 0 L 4 0 L 0 4 Z", true);
        assert!(apply(
            &mut doc,
            &Op::FlipPath {
                path: 0,
                horizontal: true,
                cx: None,
                cy: None,
            }
        ));
        let n = &doc.paths[0].subpaths[0].nodes;
        assert!((n[0].point.x - 4.0).abs() < 1e-6 && n[0].point.y.abs() < 1e-6);
        assert!((n[1].point.x - 0.0).abs() < 1e-6 && n[1].point.y.abs() < 1e-6);
        assert!(doc.paths[0].edited);

        // A vertical flip about an explicit pivot y=0 sends node 2 (0,4) → (0,-4).
        let mut doc2 = doc_from("M 0 0 L 4 0 L 0 4 Z", true);
        assert!(apply(
            &mut doc2,
            &Op::FlipPath {
                path: 0,
                horizontal: false,
                cx: Some(0.0),
                cy: Some(0.0),
            }
        ));
        let n2 = doc2.paths[0].subpaths[0].nodes[2].point;
        assert!((n2.x).abs() < 1e-6 && (n2.y + 4.0).abs() < 1e-6, "{n2:?}");
    }

    #[test]
    fn move_node_carries_handles_and_marks_edited() {
        let mut doc = doc_from("M 0 0 C 0 10 10 10 10 0", true);
        assert!(apply(
            &mut doc,
            &Op::MoveNode {
                node: nref(0, 0, 0),
                to: Point::new(5.0, 5.0),
            }
        ));
        let n = &doc.paths[0].subpaths[0].nodes[0];
        assert_eq!(n.point, Point::new(5.0, 5.0));
        assert_eq!(n.handle_out, Some(Point::new(5.0, 15.0)));
        assert!(doc.paths[0].edited);
    }

    #[test]
    fn move_handle_mirrors_the_opposite_on_a_smooth_node() {
        let mut doc = doc_from("M 0 0 L 20 0", true);
        // hand-craft a smooth node with both handles.
        doc.paths[0].subpaths[0].nodes[0] = PathNode {
            point: Point::new(5.0, 5.0),
            handle_in: Some(Point::new(5.0, 10.0)),
            handle_out: Some(Point::new(5.0, 0.0)),
            node_type: NodeType::Smooth,
        };
        assert!(apply(
            &mut doc,
            &Op::MoveHandle {
                node: nref(0, 0, 0),
                which: Handle::Out,
                to: Point::new(7.0, 5.0),
            }
        ));
        let n = &doc.paths[0].subpaths[0].nodes[0];
        assert_eq!(n.handle_out, Some(Point::new(7.0, 5.0)));
        let hi = n.handle_in.unwrap();
        assert!(
            close(hi.x, 0.0) && close(hi.y, 5.0),
            "mirrored handle: {hi:?}"
        );
    }

    #[test]
    fn move_path_by_translates_everything() {
        let mut doc = doc_from("M 0 0 C 0 10 10 10 10 0", true);
        assert!(apply(
            &mut doc,
            &Op::MovePathBy {
                path: 0,
                dx: 3.0,
                dy: -2.0
            }
        ));
        let sp = &doc.paths[0].subpaths[0];
        assert_eq!(sp.nodes[0].point, Point::new(3.0, -2.0));
        assert_eq!(sp.nodes[0].handle_out, Some(Point::new(3.0, 8.0)));
        assert_eq!(sp.nodes[1].point, Point::new(13.0, -2.0));
    }

    #[test]
    fn insert_and_delete_node() {
        let mut doc = doc_from("M 0 0 L 10 0 L 10 10", true);
        assert!(apply(
            &mut doc,
            &Op::InsertNode {
                path: 0,
                subpath: 0,
                segment: 0,
                t: 0.5,
            }
        ));
        assert_eq!(doc.paths[0].subpaths[0].nodes.len(), 4);
        assert!(apply(
            &mut doc,
            &Op::DeleteNode {
                node: nref(0, 0, 1)
            }
        ));
        assert_eq!(doc.paths[0].subpaths[0].nodes.len(), 3);
    }

    #[test]
    fn delete_node_soft_deletes_an_emptied_path() {
        // two nodes: deleting one leaves < 2, dropping the subpath → path emptied → deleted.
        let mut doc = doc_from("M 0 0 L 10 0", true);
        assert!(apply(
            &mut doc,
            &Op::DeleteNode {
                node: nref(0, 0, 0)
            }
        ));
        assert!(doc.paths[0].subpaths.is_empty());
        assert!(doc.paths[0].deleted);
    }

    #[test]
    fn set_style_routes_to_attributes_for_added_paths() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        apply(
            &mut doc,
            &Op::SetStyle {
                path: 0,
                key: "fill".into(),
                value: Some("red".into()),
            },
        );
        assert_eq!(
            doc.paths[0]
                .attributes
                .as_ref()
                .unwrap()
                .get("fill")
                .map(String::as_str),
            Some("red")
        );
        assert!(doc.paths[0].style_override.is_none());
        // clearing removes the key
        apply(
            &mut doc,
            &Op::SetStyle {
                path: 0,
                key: "fill".into(),
                value: None,
            },
        );
        assert!(
            !doc.paths[0]
                .attributes
                .as_ref()
                .unwrap()
                .contains_key("fill")
        );
    }

    #[test]
    fn set_style_routes_to_override_for_imported_paths() {
        let mut doc = doc_from("M 0 0 L 10 0", false);
        apply(
            &mut doc,
            &Op::SetStyle {
                path: 0,
                key: "stroke".into(),
                value: Some("blue".into()),
            },
        );
        assert_eq!(
            doc.paths[0]
                .style_override
                .as_ref()
                .unwrap()
                .get("stroke")
                .map(String::as_str),
            Some("blue")
        );
    }

    #[test]
    fn add_path_appends_a_drawn_path() {
        let mut doc = doc_from("M 0 0 L 10 0", false);
        let mut attrs = IndexMap::new();
        attrs.insert("fill".to_string(), "none".to_string());
        assert!(apply(
            &mut doc,
            &Op::AddPath {
                id: "drawn-1".into(),
                uid: None,
                subpaths: parse_path_d("M 1 1 L 2 2"),
                attributes: attrs,
            }
        ));
        assert_eq!(doc.paths.len(), 2);
        let p = &doc.paths[1];
        assert_eq!(p.id, "drawn-1");
        assert_eq!(p.index, 1);
        assert!(p.added && p.edited);
    }

    #[test]
    fn add_path_honors_a_caller_supplied_uid() {
        // The creator mints the node's uid once + carries it in the op; the reducer must use it
        // verbatim (not mint its own) so a peer replaying the op agrees on the identity.
        let mut doc = doc_from("M 0 0 L 10 0", false);
        assert!(apply(
            &mut doc,
            &Op::AddPath {
                id: "drawn".into(),
                uid: Some("shared-uid-123".into()),
                subpaths: parse_path_d("M 1 1 L 2 2"),
                attributes: IndexMap::new(),
            }
        ));
        assert_eq!(doc.paths.last().unwrap().uid, "shared-uid-123");
    }

    #[test]
    fn reorder_path_moves_within_the_draw_order() {
        let mut doc = doc_from("M 0 0 L 1 1", true);
        apply(
            &mut doc,
            &Op::AddPath {
                id: "b".into(),
                uid: None,
                subpaths: parse_path_d("M 0 0 L 2 2"),
                attributes: IndexMap::new(),
            },
        );
        apply(
            &mut doc,
            &Op::AddPath {
                id: "c".into(),
                uid: None,
                subpaths: parse_path_d("M 0 0 L 3 3"),
                attributes: IndexMap::new(),
            },
        );
        // p0, b, c → move c (index 2) to the front
        assert!(apply(&mut doc, &Op::ReorderPath { from: 2, to: 0 }));
        let ids: Vec<&str> = doc.paths.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["c", "p0", "b"]);
        // a no-op move returns false
        assert!(!apply(&mut doc, &Op::ReorderPath { from: 1, to: 1 }));
    }

    #[test]
    fn group_nodes_wraps_siblings_then_ungroup_dissolves() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="0" y="0" width="10" height="10"/><rect x="20" y="0" width="10" height="10"/></svg>"#,
        )
        .unwrap();
        // Mimic the Editor's load: the projected paths (incl. primitives) are the working model.
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let (u0, u1) = (doc.paths[0].uid.clone(), doc.paths[1].uid.clone());
        assert!(!u0.is_empty());

        // Group the two rects into <g id="grp">.
        assert!(apply(
            &mut doc,
            &Op::GroupNodes {
                uids: vec![u0.clone(), u1.clone()],
                uid: "grp-uid".into(),
                name: "grp".into(),
            }
        ));
        let tree = doc.tree.as_ref().unwrap();
        let out = serialize_via_tree(&doc, tree, 2);
        assert!(out.contains("<g id=\"grp\">"), "grouped: {out}");
        assert!(out.matches("<rect").count() == 2, "both rects kept: {out}");
        // paths view still has both, addressable by the same uids
        assert_eq!(doc.paths.len(), 2);
        assert!(doc.paths.iter().any(|p| p.uid == u0) && doc.paths.iter().any(|p| p.uid == u1));

        // Ungroup dissolves the <g>, rects back at top level.
        assert!(apply(
            &mut doc,
            &Op::UngroupNode {
                uid: "grp-uid".into()
            }
        ));
        let out2 = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(!out2.contains("<g id=\"grp\""), "ungrouped: {out2}");
        assert!(
            out2.matches("<rect").count() == 2,
            "rects still there: {out2}"
        );
    }

    #[test]
    fn delete_tree_node_removes_what_delete_path_cannot_reach() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><text id="label" x="5" y="5">hi</text><g id="grp"><rect x="0" y="0" width="10" height="10"/></g><rect id="keep" x="20" y="0" width="10" height="10"/></svg>"#,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();

        // A label projects no PathElement at all, so `DeletePath` has no index to address it with
        // — which is exactly why a text layer had no way out of the document.
        assert_eq!(
            doc.paths.len(),
            2,
            "only the two rects project: {:?}",
            doc.paths.len()
        );
        let label_uid = doc
            .tree
            .as_ref()
            .unwrap()
            .render_children()
            .iter()
            .find_map(|n| match n {
                crate::model::tree::RenderNode::Element { tag, uid, .. } if tag == "text" => {
                    Some(uid.clone())
                }
                _ => None,
            })
            .expect("the label is in the tree");

        assert!(apply(&mut doc, &Op::DeleteTreeNode { uid: label_uid }));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(!out.contains("<text"), "label gone: {out}");

        // A group goes with its whole subtree, and the paths view re-projects — the surviving rect
        // keeps its uid but its index moves, which is why callers must reselect by uid.
        let keep_uid = doc
            .paths
            .iter()
            .find(|p| p.id == "keep")
            .expect("the kept rect")
            .uid
            .clone();
        let grp_uid = doc
            .tree
            .as_ref()
            .unwrap()
            .render_children()
            .iter()
            .find_map(|n| match n {
                crate::model::tree::RenderNode::Element { tag, uid, .. } if tag == "g" => {
                    Some(uid.clone())
                }
                _ => None,
            })
            .expect("the group is in the tree");
        assert!(apply(&mut doc, &Op::DeleteTreeNode { uid: grp_uid }));
        let out2 = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(!out2.contains("<g id=\"grp\""), "group gone: {out2}");
        assert_eq!(
            out2.matches("<rect").count(),
            1,
            "its rect went too: {out2}"
        );
        assert_eq!(doc.paths.len(), 1);
        assert_eq!(doc.paths[0].uid, keep_uid);

        // A uid that isn't there is a no-op, not a panic.
        assert!(!apply(
            &mut doc,
            &Op::DeleteTreeNode {
                uid: "no-such-uid".into()
            }
        ));
    }

    #[test]
    fn reorder_node_changes_document_z_order() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect id="a" x="0" y="0" width="10" height="10"/><rect id="b" x="20" y="0" width="10" height="10"/></svg>"#,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let ua = doc.paths[0].uid.clone(); // rect "a", first (lowest z)
        assert!(apply(
            &mut doc,
            &Op::ReorderNode {
                uid: ua,
                forward: true
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        let ia = out.find("id=\"a\"").unwrap();
        let ib = out.find("id=\"b\"").unwrap();
        assert!(ib < ia, "after bring-forward, b precedes a: {out}");
    }

    #[test]
    fn reorder_extreme_moves_a_node_to_front_or_back() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect id="a" x="0" y="0" width="10" height="10"/><rect id="b" x="20" y="0" width="10" height="10"/><rect id="c" x="40" y="0" width="10" height="10"/></svg>"#,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let ua = doc.paths[0].uid.clone(); // "a", bottom of z (first)
        // Bring "a" to the front → it becomes the last element (drawn on top).
        assert!(apply(
            &mut doc,
            &Op::ReorderNodeExtreme {
                uid: ua.clone(),
                front: true
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        let (ia, ib, ic) = (
            out.find("id=\"a\"").unwrap(),
            out.find("id=\"b\"").unwrap(),
            out.find("id=\"c\"").unwrap(),
        );
        assert!(ib < ic && ic < ia, "a moved to the front (last): {out}");
        // Already at the front → no-op (returns false).
        assert!(!apply(
            &mut doc,
            &Op::ReorderNodeExtreme {
                uid: ua.clone(),
                front: true
            }
        ));
        // Send "a" to the back → first element again.
        assert!(apply(
            &mut doc,
            &Op::ReorderNodeExtreme {
                uid: ua,
                front: false
            }
        ));
        let out2 = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(
            out2.find("id=\"a\"").unwrap() < out2.find("id=\"b\"").unwrap(),
            "a back to the bottom (first): {out2}"
        );
    }

    #[test]
    fn large_document_projects_edits_and_serializes_at_scale() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        // 800 rects — a stress size for the linear-time invariants (project/reconcile/serialize).
        let mut svg =
            String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1000 1000\">");
        for i in 0..800 {
            svg.push_str(&format!(
                "<rect x=\"{}\" y=\"{}\" width=\"4\" height=\"4\"/>",
                (i % 50) * 6,
                (i / 50) * 6
            ));
        }
        svg.push_str("</svg>");
        let mut doc = parse_svg(&svg).unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        assert_eq!(doc.paths.len(), 800, "every rect projects");
        // A full sweep of edits (each mutation is O(path), so the sweep is O(n), not O(n²)).
        for i in 0..800 {
            assert!(apply(
                &mut doc,
                &Op::MovePathBy {
                    path: i,
                    dx: 1.0,
                    dy: 1.0
                }
            ));
        }
        // Serialize (reconcile onto a tree clone + emit) stays correct at scale.
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert_eq!(
            out.matches("<rect").count(),
            800,
            "moved rects re-fit as <rect>: {}",
            out.len()
        );
    }

    #[test]
    fn move_node_reorders_across_siblings_and_into_groups() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect id="a" x="0" y="0" width="10" height="10"/><rect id="b" x="20" y="0" width="10" height="10"/><g id="grp"><rect id="c" x="40" y="0" width="10" height="10"/></g></svg>"#,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        fn uid_of(tree: &crate::model::tree::Tree, id: &str) -> String {
            fn walk<'a>(n: &'a crate::model::tree::Node, id: &str) -> Option<&'a str> {
                if let crate::model::tree::Node::Element {
                    attrs,
                    uid,
                    children,
                    ..
                } = n
                {
                    if attrs.iter().any(|(k, v)| k == "id" && v == id) {
                        return Some(uid);
                    }
                    for c in children {
                        if let Some(u) = walk(c, id) {
                            return Some(u);
                        }
                    }
                }
                None
            }
            walk(&tree.root, id).unwrap().to_string()
        }
        let t = doc.tree.as_ref().unwrap();
        let (ua, ub, ugrp, uc) = (
            uid_of(t, "a"),
            uid_of(t, "b"),
            uid_of(t, "grp"),
            uid_of(t, "c"),
        );
        // Move `a` after `b` (reorder siblings) → document order b, a, <g>.
        assert!(apply(
            &mut doc,
            &Op::MoveTreeNode {
                uid: ua.clone(),
                ref_uid: ub,
                position: "after".into()
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(
            out.find("id=\"b\"").unwrap() < out.find("id=\"a\"").unwrap(),
            "b before a: {out}"
        );
        // Move `a` INTO the group → it becomes a child of <g id="grp"> (reparent).
        assert!(apply(
            &mut doc,
            &Op::MoveTreeNode {
                uid: ua,
                ref_uid: ugrp.clone(),
                position: "inside".into()
            }
        ));
        let out2 = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        // `a` now sits inside the group.
        let g = out2.find("id=\"grp\"").unwrap();
        let close = out2[g..].find("</g>").unwrap() + g;
        let a = out2.find("id=\"a\"").unwrap();
        assert!(a > g && a < close, "a moved inside the group: {out2}");
        // Cycle guard: moving the group inside its own child is a no-op.
        assert!(!apply(
            &mut doc,
            &Op::MoveTreeNode {
                uid: ugrp,
                ref_uid: uc,
                position: "inside".into()
            }
        ));
    }

    #[test]
    fn drawn_path_lives_in_the_tree_and_serializes_via_it() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect id="a" x="0" y="0" width="10" height="10"/></svg>"#,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let mut style = IndexMap::new();
        style.insert("fill".to_string(), "#f00".to_string());
        assert!(apply(
            &mut doc,
            &Op::AddPath {
                id: "drawn".into(),
                uid: None,
                subpaths: parse_path_d("M 20 20 L 40 20 L 40 40 Z"),
                attributes: style,
            }
        ));
        // The drawn path got a tree uid + node (not a uid-less orphan).
        let last = doc.paths.last().unwrap();
        assert!(
            last.added && !last.uid.is_empty(),
            "drawn path is in the tree"
        );
        // Serializing via the tree emits it (no separate append step) + keeps the rect verbatim.
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(out.contains("M 20 20"), "drawn geometry emitted: {out}");
        assert!(out.contains("fill=\"#f00\""), "drawn style emitted: {out}");
        assert!(
            out.contains("<rect id=\"a\""),
            "imported rect preserved: {out}"
        );
    }

    #[test]
    fn live_boolean_group_in_tree_bakes_and_computes_result() {
        use crate::model::document::{parse_svg, serialize_via_tree, tree_boolean_results};
        let mut doc =
            parse_svg(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"></svg>"#)
                .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let rect = |x: f64| {
            let mut m = IndexMap::new();
            m.insert("fill".to_string(), "#00f".to_string());
            (
                parse_path_d(&format!(
                    "M {x} 0 L {} 0 L {} 20 L {x} 20 Z",
                    x + 30.0,
                    x + 30.0
                )),
                m,
            )
        };
        let (s0, a0) = rect(0.0);
        let (s1, a1) = rect(20.0);
        apply(
            &mut doc,
            &Op::AddPath {
                id: "r0".into(),
                uid: None,
                subpaths: s0,
                attributes: a0,
            },
        );
        apply(
            &mut doc,
            &Op::AddPath {
                id: "r1".into(),
                uid: None,
                subpaths: s1,
                attributes: a1,
            },
        );
        let (u0, u1) = (doc.paths[0].uid.clone(), doc.paths[1].uid.clone());
        assert!(apply(
            &mut doc,
            &Op::GroupNodes {
                uids: vec![u0, u1],
                uid: "grp".into(),
                name: "bool".into(),
            }
        ));
        assert!(apply(
            &mut doc,
            &Op::SetNodeBoolean {
                uid: "grp".into(),
                op: Some("subtract".into()),
            }
        ));
        // The live result is computed from the operands' geometry, keyed by the group uid.
        let results = tree_boolean_results(&doc);
        assert_eq!(results.len(), 1, "one live-boolean result");
        assert_eq!(results[0].uid, "grp");
        assert!(
            !results[0].subpaths.is_empty(),
            "non-empty subtract geometry"
        );
        assert_eq!(results[0].operand_uids.len(), 2, "two operands recorded");
        // Export bakes the group to ONE computed path (operands not emitted separately).
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert_eq!(
            out.matches("<path").count(),
            1,
            "boolean group bakes to one path: {out}"
        );
    }

    #[test]
    fn set_path_hidden_toggles() {
        let mut doc = doc_from("M 0 0 L 1 1", true);
        assert!(apply(
            &mut doc,
            &Op::SetPathHidden {
                path: 0,
                hidden: true
            }
        ));
        assert!(doc.paths[0].hidden);
        assert!(!apply(
            &mut doc,
            &Op::SetPathHidden {
                path: 0,
                hidden: true
            }
        ));
    }

    #[test]
    fn corner_to_smooth_synthesizes_a_tangent() {
        // 3 corners; converting the middle to smooth gains it collinear handles.
        let mut doc = doc_from("M 0 0 L 10 0 L 10 10", true);
        assert!(doc.paths[0].subpaths[0].nodes[1].handle_in.is_none());
        assert!(apply(
            &mut doc,
            &Op::SetNodeType {
                node: nref(0, 0, 1),
                node_type: NodeType::Smooth,
            }
        ));
        let n = &doc.paths[0].subpaths[0].nodes[1];
        assert_eq!(n.node_type, NodeType::Smooth);
        let hin = n.handle_in.expect("handle in");
        let hout = n.handle_out.expect("handle out");
        // out-handle and in-handle point opposite ways through the anchor (a smooth tangent).
        let cross =
            (hout.x - n.point.x) * (n.point.y - hin.y) - (hout.y - n.point.y) * (n.point.x - hin.x);
        assert!(cross.abs() < 1e-6, "handles should be collinear: {cross}");

        // …and back to a corner strips the tangents (the smooth↔sharp toggle straightens it).
        assert!(apply(
            &mut doc,
            &Op::SetNodeType {
                node: nref(0, 0, 1),
                node_type: NodeType::Corner,
            }
        ));
        let n = &doc.paths[0].subpaths[0].nodes[1];
        assert_eq!(n.node_type, NodeType::Corner);
        assert!(
            n.handle_in.is_none() && n.handle_out.is_none(),
            "corner drops its handles"
        );
    }

    #[test]
    fn combine_merges_subpaths_into_a_compound_path() {
        let mut doc = doc_from("M 0 0 L 10 0", false); // line
        apply(
            &mut doc,
            &Op::AddPath {
                id: "dome".into(),
                uid: None,
                subpaths: parse_path_d("M 3 -2 Q 5 -6 7 -2"),
                attributes: IndexMap::new(),
            },
        );
        assert!(apply(
            &mut doc,
            &Op::CombinePaths {
                paths: vec![0, 1],
                id: "compound".into(),
                uid: None,
            }
        ));
        assert!(doc.paths[0].deleted && doc.paths[1].deleted);
        let compound = doc.paths.last().unwrap();
        assert_eq!(compound.id, "compound");
        assert_eq!(compound.subpaths.len(), 2); // line + dome, kept distinct
        assert!(compound.added && !compound.deleted);
    }

    #[test]
    fn combine_inherits_fill_from_a_filled_member_not_a_stroke_only_one() {
        let mut doc = doc_from("M 0 0 L 10 0", false);
        let mut rim_attrs = IndexMap::new();
        rim_attrs.insert("fill".to_string(), "none".to_string()); // stroke-only (backmost)
        rim_attrs.insert("stroke".to_string(), "#000".to_string());
        apply(
            &mut doc,
            &Op::AddPath {
                id: "rim".into(),
                uid: None,
                subpaths: parse_path_d("M 0 5 Q 5 8 10 5"),
                attributes: rim_attrs,
            },
        );
        let mut dome_attrs = IndexMap::new();
        dome_attrs.insert("fill".to_string(), "#808000".to_string()); // filled (front)
        apply(
            &mut doc,
            &Op::AddPath {
                id: "dome".into(),
                uid: None,
                subpaths: parse_path_d("M 0 0 L 10 0 L 10 10 Z"),
                attributes: dome_attrs,
            },
        );
        // rim (index 1) is backmost but fill="none"; dome (index 2) fills → compound keeps the fill.
        assert!(apply(
            &mut doc,
            &Op::CombinePaths {
                paths: vec![1, 2],
                id: "compound".into(),
                uid: None,
            }
        ));
        let compound = doc.paths.last().unwrap();
        assert_eq!(
            compound
                .attributes
                .as_ref()
                .and_then(|a| a.get("fill"))
                .map(|s| s.as_str()),
            Some("#808000"),
        );
    }

    #[test]
    fn release_splits_a_compound_into_independent_paths() {
        let mut doc = doc_from("M 0 0 L 10 0", false);
        apply(
            &mut doc,
            &Op::AddPath {
                id: "dome".into(),
                uid: None,
                subpaths: parse_path_d("M 3 -2 Q 5 -6 7 -2"),
                attributes: IndexMap::new(),
            },
        );
        apply(
            &mut doc,
            &Op::CombinePaths {
                paths: vec![0, 1],
                id: "compound".into(),
                uid: None,
            },
        );
        let compound_idx = doc.paths.len() - 1;
        assert!(apply(
            &mut doc,
            &Op::ReleaseCompound {
                path: compound_idx,
                ids: vec!["piece-a".into(), "piece-b".into()],
                uids: vec![],
            }
        ));
        assert!(doc.paths[compound_idx].deleted); // source compound gone
        let live: Vec<&PathElement> = doc.paths.iter().filter(|p| !p.deleted).collect();
        assert_eq!(live.len(), 2); // one path per subpath
        assert!(live.iter().all(|p| p.subpaths.len() == 1 && p.added));
        let ids: Vec<&str> = live.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["piece-a", "piece-b"]);
        // releasing a single-subpath path is a no-op
        let last = doc.paths.len() - 1;
        assert!(!apply(
            &mut doc,
            &Op::ReleaseCompound {
                path: last,
                ids: vec!["x".into()],
                uids: vec![],
            }
        ));
    }

    #[test]
    fn create_component_wraps_selection_in_a_defs_group_and_places_a_use() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="0" y="0" width="9" height="9"/><rect x="20" y="0" width="9" height="9"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let (u0, u1) = (doc.paths[0].uid.clone(), doc.paths[1].uid.clone());

        assert!(apply(
            &mut doc,
            &Op::CreateComponent {
                members: vec![u0, u1],
                uid: Some("g-die".into()),
                use_uid: Some("u-1".into()),
                defs_uid: Some("d-1".into()),
                name: "die".into(),
            }
        ));
        // The two rects now live in <defs><g id="die"> (as editable definition paths); a <use>
        // instance sits where they were.
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(out.contains("<defs"), "defs created: {out}");
        assert!(out.contains(r##"<g id="die""##), "component group: {out}");
        assert!(
            out.contains(r##"<use href="#die""##),
            "instance placed: {out}"
        );
        assert_eq!(
            out.matches("<rect").count(),
            2,
            "both rects inside the def: {out}"
        );
        assert_eq!(
            doc.paths.len(),
            2,
            "the def's 2 shapes project as editable paths"
        );

        // Stamp a second instance → two <use href="#die">.
        assert!(apply(
            &mut doc,
            &Op::StampInstance {
                href: "#die".into(),
                uid: Some("u-2".into()),
                attributes: [("x".to_string(), "40".to_string())].into_iter().collect(),
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert_eq!(
            out.matches(r##"href="#die""##).count(),
            2,
            "two instances: {out}"
        );

        // Editing a definition part propagates: restyle def-path #0 (a rect inside the component's
        // <g>) → the definition updates, so every <use> instance renders the new fill natively.
        assert!(apply(
            &mut doc,
            &Op::SetStyle {
                path: 0,
                key: "fill".into(),
                value: Some("#00ff00".into()),
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(
            out.contains("#00ff00"),
            "def part restyle lands in the definition: {out}"
        );

        // Rename → the <g id> AND every <use href> update (no dangling #die).
        assert!(apply(
            &mut doc,
            &Op::RenameComponent {
                uid: "g-die".into(),
                name: "cube".into(),
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(out.contains(r##"<g id="cube""##), "renamed group: {out}");
        assert_eq!(
            out.matches(r##"href="#cube""##).count(),
            2,
            "instances re-point: {out}"
        );
        assert!(!out.contains("#die"), "no dangling old ref: {out}");
    }

    #[test]
    fn create_component_rejects_a_name_that_collides_with_an_existing_id() {
        use crate::model::document::parse_svg;
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect id="taken" x="0" y="0" width="9" height="9"/><rect x="20" y="0" width="9" height="9"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        let (u0, u1) = (doc.paths[0].uid.clone(), doc.paths[1].uid.clone());
        assert!(!apply(
            &mut doc,
            &Op::CreateComponent {
                members: vec![u0, u1],
                uid: None,
                use_uid: None,
                defs_uid: None,
                name: "taken".into(), // collides with the existing id
            }
        ));
    }

    #[test]
    fn detach_instance_bakes_one_use_into_editable_shapes_leaving_the_def() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        // A die component + two instances (one plain, one at x=40 y=10).
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><g id="die"><rect x="0" y="0" width="9" height="9"/><circle cx="2" cy="2" r="1"/></g></defs><use href="#die"/><use href="#die" x="40" y="10"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        // The two def shapes project; the two <use> don't.
        assert_eq!(doc.paths.len(), 2, "def shapes project, uses don't");

        // Detach the SECOND instance (the placed one). Find its uid in the tree.
        let use_uid = find_use_uid(doc.tree.as_ref().unwrap(), Some("40")).expect("placed use");
        assert!(apply(
            &mut doc,
            &Op::DetachInstance {
                uid: use_uid,
                g_uid: Some("baked".into()),
            }
        ));
        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        // The definition is untouched: <g id="die"> + the OTHER <use> still there.
        assert!(out.contains(r##"<g id="die""##), "definition kept: {out}");
        assert_eq!(
            out.matches(r##"href="#die""##).count(),
            1,
            "only the un-detached instance remains a <use>: {out}"
        );
        // The baked copy is a plain <g> carrying the composed placement transform + its own shapes.
        assert!(
            out.contains("translate(40 10)"),
            "instance placement composed onto the bake: {out}"
        );
        // Its shapes are now independent editable paths (def's 2 + baked 2 = 4).
        assert_eq!(
            doc.paths.len(),
            4,
            "def shapes (2) + baked copies (2) project: {}",
            doc.paths.len()
        );
        // Baked descendant uids derive deterministically from the carried g_uid.
        assert!(
            doc.paths.iter().any(|p| p.uid.starts_with("baked-")),
            "baked shapes carry derived uids"
        );

        // Detaching a non-<use> uid, or a dangling href, fails cleanly.
        assert!(!apply(
            &mut doc,
            &Op::DetachInstance {
                uid: "die".into(), // that's the def <g>, not a <use>
                g_uid: None,
            }
        ));
    }

    #[test]
    fn delete_component_removes_the_def_and_cascades_to_every_instance() {
        use crate::model::document::{parse_svg, serialize_via_tree};
        let mut doc = parse_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><g id="die"><rect x="0" y="0" width="9" height="9"/></g></defs><use href="#die"/><use href="#die" x="40"/><rect id="keep" x="80" y="80" width="5" height="5"/></svg>"##,
        )
        .unwrap();
        doc.paths = doc.tree.as_ref().unwrap().project_paths();
        // The die's rect + the standalone "keep" rect project (2); the two <use> don't.
        assert_eq!(doc.paths.len(), 2);

        // Find the component <g uid> and delete it.
        let g_uid = find_component_uid(doc.tree.as_ref().unwrap(), "die").expect("component g uid");
        assert!(apply(&mut doc, &Op::DeleteComponent { uid: g_uid }));

        let out = serialize_via_tree(&doc, doc.tree.as_ref().unwrap(), 2);
        assert!(!out.contains(r##"id="die""##), "definition gone: {out}");
        assert!(!out.contains("<use"), "all instances cascaded away: {out}");
        assert!(
            out.contains(r##"id="keep""##),
            "unrelated shape kept: {out}"
        );
        // Only the standalone rect still projects.
        let live = doc.paths.iter().filter(|p| !p.deleted).count();
        assert_eq!(live, 1, "only the standalone rect remains editable");
    }

    /// The uid of the first `<use>` whose `x` matches (or the first `<use>` at all when `x` is None).
    fn find_use_uid(tree: &crate::model::tree::Tree, x: Option<&str>) -> Option<String> {
        fn walk(n: &crate::model::tree::Node, x: Option<&str>, out: &mut Option<String>) {
            if out.is_some() {
                return;
            }
            if let crate::model::tree::Node::Element {
                tag,
                attrs,
                children,
                uid,
                ..
            } = n
            {
                if tag == "use" {
                    let ax = attrs
                        .iter()
                        .find(|(k, _)| k == "x")
                        .map(|(_, v)| v.as_str());
                    if x.is_none() || ax == x {
                        *out = Some(uid.clone());
                        return;
                    }
                }
                for c in children {
                    walk(c, x, out);
                }
            }
        }
        let mut out = None;
        walk(&tree.root, x, &mut out);
        out
    }

    /// The uid of the component `<g id=name>`.
    fn find_component_uid(tree: &crate::model::tree::Tree, name: &str) -> Option<String> {
        fn walk(n: &crate::model::tree::Node, name: &str, out: &mut Option<String>) {
            if out.is_some() {
                return;
            }
            if let crate::model::tree::Node::Element {
                tag,
                attrs,
                children,
                uid,
                ..
            } = n
            {
                if tag == "g" && attrs.iter().any(|(k, v)| k == "id" && v == name) {
                    *out = Some(uid.clone());
                    return;
                }
                for c in children {
                    walk(c, name, out);
                }
            }
        }
        let mut out = None;
        walk(&tree.root, name, &mut out);
        out
    }

    #[test]
    fn rename_path_requires_a_non_blank_name() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        assert!(!apply(
            &mut doc,
            &Op::RenamePath {
                path: 0,
                name: "  ".into()
            }
        ));
        assert!(!doc.paths[0].renamed);
        assert!(apply(
            &mut doc,
            &Op::RenamePath {
                path: 0,
                name: " star ".into()
            }
        ));
        assert_eq!(doc.paths[0].id, "star");
        assert!(doc.paths[0].renamed);
    }

    #[test]
    fn close_path_and_close_loop() {
        let mut doc = doc_from("M 0 0 L 10 0 L 10 10", true);
        assert!(apply(
            &mut doc,
            &Op::ClosePath {
                path: 0,
                subpath: 0
            }
        ));
        assert!(doc.paths[0].subpaths[0].closed);

        let mut doc2 = doc_from("M 0 0 L 10 0 L 10 10", true);
        assert!(apply(
            &mut doc2,
            &Op::CloseLoop {
                path: 0,
                subpath: 0
            }
        ));
        assert!(doc2.paths[0].subpaths[0].closed);
    }

    #[test]
    fn set_shape_rebuilds_an_ellipse() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        assert!(apply(
            &mut doc,
            &Op::SetShape {
                path: 0,
                subpath: 0,
                spec: ShapeSpec::Ellipse {
                    cx: 50.0,
                    cy: 50.0,
                    rx: 10.0,
                    ry: 20.0,
                },
            }
        ));
        let sp = &doc.paths[0].subpaths[0];
        assert_eq!(sp.nodes.len(), 4);
        assert!(sp.closed);
        assert_eq!(sp.nodes[0].point, Point::new(60.0, 50.0));
    }

    #[test]
    fn set_shape_builds_a_rect_and_a_line() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        apply(
            &mut doc,
            &Op::SetShape {
                path: 0,
                subpath: 0,
                spec: ShapeSpec::Rect {
                    x0: 10.0,
                    y0: 20.0,
                    x1: 30.0,
                    y1: 40.0,
                    rx: 0.0,
                    ry: 0.0,
                },
            },
        );
        assert_eq!(doc.paths[0].subpaths[0].nodes.len(), 4);
        assert!(doc.paths[0].subpaths[0].closed);

        apply(
            &mut doc,
            &Op::SetShape {
                path: 0,
                subpath: 0,
                spec: ShapeSpec::Line {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 5.0,
                    y1: 5.0,
                },
            },
        );
        assert_eq!(doc.paths[0].subpaths[0].nodes.len(), 2);
        assert!(!doc.paths[0].subpaths[0].closed); // lines are open
    }

    #[test]
    fn add_shape_appends_a_polygon_path() {
        let mut doc = doc_from("M 0 0 L 10 0", false);
        assert!(apply(
            &mut doc,
            &Op::AddShape {
                id: "poly".into(),
                uid: None,
                spec: ShapeSpec::Polygon {
                    cx: 0.0,
                    cy: 0.0,
                    r: 10.0,
                    sides: 6,
                    rotation: 0.0,
                },
                attributes: IndexMap::new(),
            }
        ));
        assert_eq!(doc.paths.len(), 2);
        assert_eq!(doc.paths[1].subpaths[0].nodes.len(), 6);
        assert!(doc.paths[1].added);
    }

    #[test]
    fn set_pen_handles_makes_a_smooth_mirror() {
        let mut doc = doc_from("M 5 5 L 10 10", true);
        assert!(apply(
            &mut doc,
            &Op::SetPenHandles {
                node: nref(0, 0, 0),
                out: Point::new(8.0, 5.0),
            }
        ));
        let n = &doc.paths[0].subpaths[0].nodes[0];
        assert_eq!(n.handle_out, Some(Point::new(8.0, 5.0)));
        assert_eq!(n.handle_in, Some(Point::new(2.0, 5.0))); // 2*point - out
        assert_eq!(n.node_type, NodeType::Smooth);
    }

    #[test]
    fn missing_target_is_a_no_op() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        let before = doc.clone();
        assert!(!apply(
            &mut doc,
            &Op::MoveNode {
                node: nref(9, 0, 0),
                to: Point::new(1.0, 1.0),
            }
        ));
        assert_eq!(doc, before);
    }

    #[test]
    fn insert_node_rejects_out_of_range_segment() {
        let mut doc = doc_from("M 0 0 L 10 0 L 10 10", true); // 3 nodes, 2 real segments
        let before = doc.clone();
        // A segment index past the end must be a no-op, not an out-of-bounds panic.
        assert!(!apply(
            &mut doc,
            &Op::InsertNode {
                path: 0,
                subpath: 0,
                segment: 99,
                t: 0.5,
            }
        ));
        assert_eq!(doc, before);
    }

    #[test]
    fn insert_node_rejects_an_empty_subpath() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        doc.paths[0].subpaths[0].nodes.clear(); // would `% 0` panic in insert_node_at
        assert!(!apply(
            &mut doc,
            &Op::InsertNode {
                path: 0,
                subpath: 0,
                segment: 0,
                t: 0.5,
            }
        ));
    }

    #[test]
    fn non_finite_coordinates_are_rejected_untouched() {
        let mut doc = doc_from("M 0 0 L 10 0", true);
        let before = doc.clone();
        assert!(!apply(
            &mut doc,
            &Op::MoveNode {
                node: nref(0, 0, 0),
                to: Point::new(f64::INFINITY, 0.0),
            }
        ));
        assert!(!apply(
            &mut doc,
            &Op::MoveNode {
                node: nref(0, 0, 0),
                to: Point::new(0.0, f64::NAN),
            }
        ));
        assert!(!apply(
            &mut doc,
            &Op::MovePathBy {
                path: 0,
                dx: f64::NAN,
                dy: 0.0
            }
        ));
        assert_eq!(doc, before, "non-finite ops leave the document untouched");
    }

    #[test]
    fn absurd_shape_count_is_clamped_not_ooming() {
        let mut doc = doc_from("M 0 0 L 10 0", false);
        assert!(apply(
            &mut doc,
            &Op::AddShape {
                id: "poly".into(),
                uid: None,
                spec: ShapeSpec::Polygon {
                    cx: 0.0,
                    cy: 0.0,
                    r: 10.0,
                    sides: 1_000_000_000,
                    rotation: 0.0,
                },
                attributes: IndexMap::new(),
            }
        ));
        // Clamped to the cap — not a multi-gigabyte node Vec.
        assert!(doc.paths[1].subpaths[0].nodes.len() <= 1024);
    }
}
