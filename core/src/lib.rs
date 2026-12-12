//! nib-core — the document / geometry / operation engine.
//!
//! This crate is the single source of truth for nib's editing logic. It compiles to:
//!   * **WASM** (`wasm-pack build core --target web`) — the browser editor drives it
//!     locally for 60fps, offline-capable editing.
//!   * **native** (`cargo build` / `cargo test`, and later the rust-axum backend) — the
//!     authority for persistence + realtime sync + the MCP tool surface.
//!
//! The [`Editor`] owns the document, the current selection, and the undo history. The JS
//! side holds one `Editor` handle and drives it with ops (mutations) and queries (render
//! state). Editing logic is deliberately split so it is testable natively: each JS-facing
//! `#[wasm_bindgen]` method is a thin serde wrapper over a plain-Rust core method.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

pub mod history;
pub mod model;
pub mod ops;
pub mod snap;
pub mod text;

use history::History;
use model::document::{parse_svg, serialize_canonical, serialize_svg, tree_boolean_results};
use model::tree::{TextInfo, Tree, parse_tree};
use model::types::{Gradient, NodeRef, PathElement, Subpath, SvgDocument, ViewBox};
use ops::Op;

const BLANK_SVG: &str =
    "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">\n</svg>";

/// The native document-model format version — bump when the persisted JSON shape changes so a
/// loader can migrate older blobs.
pub const SCHEMA_VERSION: u32 = 1;

/// The native document model — nib's **single source of truth**, persisted + transmitted as JSON.
/// It carries the `SvgDocument` (paths, gradients, source) **plus** its structural `tree` (which is
/// `serde(skip)` on the doc, so it rides here explicitly). Every node's `uid` lives in this blob, so
/// a client that loads a model shares identity with whoever created it — it never re-parses SVG to
/// sync, which is what made uids drift. SVG (and any future format) is import/export only.
#[derive(Serialize, Deserialize)]
struct Model {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    document: SvgDocument,
    tree: Option<Tree>,
}

/// One undo step: the document's paths plus the selection that was active. Selection is
/// captured so undo/redo restore it, matching the TS store.
#[derive(Clone)]
struct Snapshot {
    paths: Vec<PathElement>,
    gradients: Vec<Gradient>,
    /// The structural tree — captured so undo/redo restore structural edits (group/reorder/…),
    /// not just geometry.
    tree: Option<Tree>,
    /// The document-level fields ops change (`SetViewBox`, `SetBackdrop`) — without them an undo
    /// of either is a step that changes nothing. `None` only for the empty editor.
    canvas: Option<Canvas>,
    selection: Option<NodeRef>,
    selected_path: Option<usize>,
}

#[derive(Clone)]
struct Canvas {
    view_box: ViewBox,
    view_box_explicit: bool,
    backdrop: Option<String>,
}

/// The nib editing engine — owns the document, selection, and undo history.
#[wasm_bindgen]
pub struct Editor {
    doc: Option<SvgDocument>,
    selection: Option<NodeRef>,
    selected_path: Option<usize>,
    dirty: bool,
    history: History<Snapshot>,
}

// --- native core: used by the WASM surface below and directly by `cargo test` ---
impl Editor {
    fn snapshot(&self) -> Snapshot {
        let doc = self.doc.as_ref();
        Snapshot {
            paths: doc.map(|d| d.paths.clone()).unwrap_or_default(),
            gradients: doc.map(|d| d.gradients.clone()).unwrap_or_default(),
            tree: doc.and_then(|d| d.tree.clone()),
            canvas: doc.map(|d| Canvas {
                view_box: d.view_box,
                view_box_explicit: d.view_box_explicit,
                backdrop: d.backdrop.clone(),
            }),
            selection: self.selection,
            selected_path: self.selected_path,
        }
    }

    fn restore(&mut self, snap: &Snapshot) {
        if let Some(doc) = self.doc.as_mut() {
            doc.paths = snap.paths.clone();
            doc.gradients = snap.gradients.clone();
            doc.tree = snap.tree.clone();
            if let Some(c) = &snap.canvas {
                doc.view_box = c.view_box;
                doc.view_box_explicit = c.view_box_explicit;
                doc.backdrop = c.backdrop.clone();
            }
        }
        self.selection = snap.selection;
        self.selected_path = snap.selected_path;
    }

    /// Replace the document from SVG source. Errors (without mutating) if it won't parse —
    /// so a failed edit in the SOURCE drawer leaves the current doc intact.
    pub fn load_source(&mut self, source: &str) -> Result<(), String> {
        let mut doc = parse_svg(source)?;
        // The model's paths come from the tree projection — so imported primitives (rect/circle/
        // …) are editable paths, and each carries the `uid` linking it back to its tree node.
        if let Some(tree) = &doc.tree {
            doc.paths = tree.project_paths();
        }
        self.doc = Some(doc);
        self.selection = None;
        self.selected_path = None;
        self.dirty = false;
        self.history.reset(self.snapshot());
        Ok(())
    }

    /// Build the native model (doc + structural tree) from the current document, `None` if empty.
    fn build_model(&self) -> Option<Model> {
        let doc = self.doc.as_ref()?;
        Some(Model {
            schema_version: SCHEMA_VERSION,
            document: doc.clone(),
            tree: doc.tree.clone(),
        })
    }

    /// Replace the whole document from a native model (doc + tree), ids intact — no SVG re-parse.
    fn set_model(&mut self, model: Model) {
        let mut doc = model.document;
        doc.tree = model.tree; // the tree is serde(skip) on the doc, so restore it from the model
        self.doc = Some(doc);
        self.selection = None;
        self.selected_path = None;
        self.dirty = false;
        self.history.reset(self.snapshot());
    }

    /// Serialize the document to the native model JSON — what the backend persists + serves. `None`
    /// if there's no document.
    pub fn to_model_json(&self) -> Option<String> {
        self.build_model()
            .and_then(|m| serde_json::to_string(&m).ok())
    }

    /// Load the document from native model JSON (ids intact). Errors (without mutating) on bad JSON.
    pub fn load_model_json(&mut self, json: &str) -> Result<(), String> {
        let model: Model = serde_json::from_str(json).map_err(|e| e.to_string())?;
        self.set_model(model);
        Ok(())
    }

    /// Apply one op as a live edit (no commit). Returns whether it mutated the document.
    pub fn apply(&mut self, op: &Op) -> bool {
        match self.doc.as_mut() {
            Some(doc) => ops::apply(doc, op),
            None => false,
        }
    }

    /// Apply a batch of ops as a live edit (no commit).
    pub fn apply_many(&mut self, ops: &[Op]) {
        if let Some(doc) = self.doc.as_mut() {
            for op in ops {
                ops::apply(doc, op);
            }
        }
    }

    /// Select a node (implies selecting its path); `None` clears the node selection.
    pub fn set_selection(&mut self, sel: Option<NodeRef>) {
        self.selection = sel;
        if let Some(r) = sel {
            self.selected_path = Some(r.path_index);
        }
    }

    /// Select a whole path with no node (clears the node selection).
    pub fn set_selected_path(&mut self, index: Option<usize>) {
        self.selected_path = index;
        self.selection = None;
    }

    /// What the `<text>` node `uid` says and which font it asks for — the host resolves that
    /// family/weight/style to real font bytes (installed fonts in the browser, fontdb natively).
    /// `None` unless `uid` is a `<text>` with words in it (see [`Tree::text_info`]).
    pub fn text_info(&self, uid: &str) -> Option<TextInfo> {
        self.doc.as_ref()?.tree.as_ref()?.text_info(uid)
    }

    /// Every outlinable label in the document, in document order — for a caller resolving a name
    /// ("the title") to a target, or outlining all of them.
    pub fn text_infos(&self) -> Vec<TextInfo> {
        self.doc
            .as_ref()
            .and_then(|d| d.tree.as_ref())
            .map(Tree::text_infos)
            .unwrap_or_default()
    }

    /// Shape the `<text>` node `uid` with `font` and return its glyph outlines as a path `d` — the
    /// payload of a `TextToPath` op. Pure: nothing is mutated until that op is applied.
    /// `face_index` picks a face out of a `.ttc` collection (0 for a plain `.ttf`/`.otf`).
    pub fn text_outline_d(&self, uid: &str, font: &[u8], face_index: u32) -> Option<String> {
        let info = self.text_info(uid)?;
        text::outline_runs_d(font, face_index, &info.layout(), 3)
    }

    pub fn doc(&self) -> Option<&SvgDocument> {
        self.doc.as_ref()
    }
    pub fn selection(&self) -> Option<NodeRef> {
        self.selection
    }
    pub fn selected_path(&self) -> Option<usize> {
        self.selected_path
    }
}

// --- WASM surface: thin serde wrappers over the core above ---
#[wasm_bindgen]
impl Editor {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Editor {
        Editor {
            doc: None,
            selection: None,
            selected_path: None,
            dirty: false,
            history: History::new(),
        }
    }

    /// Replace the document from SVG source; throws (leaving the doc untouched) on bad markup.
    #[wasm_bindgen(js_name = load)]
    pub fn load_js(&mut self, source: &str) -> Result<(), JsValue> {
        self.load_source(source).map_err(|e| JsValue::from_str(&e))
    }

    /// Create an empty document to draw on if none is loaded. No-op otherwise.
    #[wasm_bindgen(js_name = ensureBlank)]
    pub fn ensure_blank(&mut self) {
        if self.doc.is_none() {
            let _ = self.load_source(BLANK_SVG);
        }
    }

    pub fn clear(&mut self) {
        self.doc = None;
        self.selection = None;
        self.selected_path = None;
        self.dirty = false;
        self.history.reset(Snapshot {
            paths: Vec::new(),
            gradients: Vec::new(),
            tree: None,
            canvas: None,
            selection: None,
            selected_path: None,
        });
    }

    /// Replace the whole document from a serialized `SvgDocument` — used to rehydrate a
    /// persisted session, which stores the *edited* model, not just the source string.
    #[wasm_bindgen(js_name = setDocument)]
    pub fn set_document(&mut self, doc: JsValue) -> Result<(), JsValue> {
        let mut doc: SvgDocument = serde_wasm_bindgen::from_value(doc)?;
        // A persisted session carries its structural tree; an older one (or a doc set without a
        // tree) rebuilds it from the source — deterministic uids line the projection back up.
        if doc.tree.is_none() {
            doc.tree = parse_tree(&doc.source).ok();
        }
        self.doc = Some(doc);
        self.selection = None;
        self.selected_path = None;
        self.dirty = false;
        self.history.reset(self.snapshot());
        Ok(())
    }

    /// Serialize the document to the native model (doc + tree) for the frontend to persist/send —
    /// the single source of truth. `null` if there's no document. Maps serialize as plain objects.
    #[wasm_bindgen(js_name = toModel)]
    pub fn to_model_js(&self) -> Result<JsValue, JsValue> {
        match self.build_model() {
            Some(model) => {
                let serializer =
                    serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
                model.serialize(&serializer).map_err(Into::into)
            }
            None => Ok(JsValue::NULL),
        }
    }

    /// Load the document from a native model (doc + tree) — ids intact, no SVG re-parse. The
    /// connected-mode open path (a client hydrates from the backend's model, sharing identity).
    #[wasm_bindgen(js_name = loadModel)]
    pub fn load_model_js(&mut self, json: JsValue) -> Result<(), JsValue> {
        let model: Model = serde_wasm_bindgen::from_value(json)?;
        self.set_model(model);
        Ok(())
    }

    /// Apply one serialized `Op` as a live edit (no commit). Returns whether it mutated.
    #[wasm_bindgen(js_name = applyOp)]
    pub fn apply_op(&mut self, op: JsValue) -> Result<bool, JsValue> {
        let op: Op = serde_wasm_bindgen::from_value(op)?;
        Ok(self.apply(&op))
    }

    /// Apply a serialized array of `Op`s as a live edit (no commit).
    #[wasm_bindgen(js_name = applyOps)]
    pub fn apply_ops(&mut self, ops: JsValue) -> Result<(), JsValue> {
        let ops: Vec<Op> = serde_wasm_bindgen::from_value(ops)?;
        self.apply_many(&ops);
        Ok(())
    }

    /// Record the live-edited state as one undo step.
    pub fn commit(&mut self) {
        if self.doc.is_none() {
            return;
        }
        self.dirty = true;
        let snap = self.snapshot();
        self.history.commit(snap);
    }

    /// Abandon an in-flight gesture, restoring the last committed state.
    pub fn revert(&mut self) {
        if let Some(snap) = self.history.current().cloned() {
            self.restore(&snap);
        }
    }

    pub fn undo(&mut self) -> bool {
        if let Some(snap) = self.history.undo().cloned() {
            self.restore(&snap);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(snap) = self.history.redo().cloned() {
            self.restore(&snap);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Select a node (implies its path). Pass `null` to clear the node selection.
    pub fn select(&mut self, node_ref: JsValue) -> Result<(), JsValue> {
        let sel: Option<NodeRef> = serde_wasm_bindgen::from_value(node_ref)?;
        self.set_selection(sel);
        Ok(())
    }

    #[wasm_bindgen(js_name = selectPath)]
    pub fn select_path(&mut self, index: Option<u32>) {
        self.set_selected_path(index.map(|i| i as usize));
    }

    pub fn deselect(&mut self) {
        self.selection = None;
        self.selected_path = None;
    }

    #[wasm_bindgen(js_name = markSaved)]
    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    /// Serialize the structural tree for persistence — it's `serde(skip)` on the doc (kept off
    /// the per-frame `state()` payload), so it's saved separately + only when the debounced
    /// persist runs. `null` if there's no tree.
    #[wasm_bindgen(js_name = treeJson)]
    pub fn tree_json(&self) -> Result<JsValue, JsValue> {
        let tree = self.doc.as_ref().and_then(|d| d.tree.clone());
        serde_wasm_bindgen::to_value(&tree).map_err(Into::into)
    }

    /// Restore a persisted structural tree (overriding the source-rebuilt one), so structural
    /// edits (group/hide/reorder) survive a session reload. Resets the undo baseline to match.
    #[wasm_bindgen(js_name = setTree)]
    pub fn set_tree(&mut self, json: JsValue) -> Result<(), JsValue> {
        let tree: Option<Tree> = serde_wasm_bindgen::from_value(json)?;
        if let Some(doc) = self.doc.as_mut()
            && tree.is_some()
        {
            doc.tree = tree;
        }
        self.history.reset(self.snapshot());
        Ok(())
    }

    /// Reconcile drawn (`added`) paths into the tree — a no-op for a current session, but migrates
    /// one persisted before drawn content lived in the tree (its added paths had no tree node) by
    /// appending a `<path>` node per orphan. Called once after `setDocument`/`setTree` on load.
    #[wasm_bindgen(js_name = syncDrawn)]
    pub fn sync_drawn(&mut self) {
        if let Some(doc) = self.doc.as_mut() {
            ops::ensure_drawn_in_tree(doc);
        }
        self.history.reset(self.snapshot());
    }

    /// The document's render tree (the root `<svg>`'s children) — what the canvas draws
    /// declaratively. The frontend fetches this per source change; edits pull live geometry from
    /// `doc.paths` by uid, structural ops re-fetch it.
    #[wasm_bindgen(js_name = renderTree)]
    pub fn render_tree(&self) -> Result<JsValue, JsValue> {
        let nodes = self
            .doc
            .as_ref()
            .and_then(|d| d.tree.as_ref())
            .map(|t| t.render_children())
            .unwrap_or_default();
        let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
        nodes.serialize(&serializer).map_err(Into::into)
    }

    /// The root `<svg>`'s presentation attributes (`fill`, `stroke`, fonts, `style`, …) — what the
    /// canvas puts on the group standing in for the root, so its children inherit them.
    #[wasm_bindgen(js_name = rootPresentation)]
    pub fn root_presentation(&self) -> Result<JsValue, JsValue> {
        let attrs = self
            .doc
            .as_ref()
            .and_then(|d| d.tree.as_ref())
            .map(|t| t.root_presentation())
            .unwrap_or_default();
        let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
        attrs.serialize(&serializer).map_err(Into::into)
    }

    /// What the `<text>` node `uid` says and which font it asks for (`{text, family, weight, style,
    /// fontSize, x, y, letterSpacing, anchor}`), so the app can find matching font bytes. `null`
    /// plus its `runs` — one per `<tspan>`, so a multi-line label converts as the lines it is.
    /// `null` when `uid` isn't a `<text>`, or holds no words.
    #[wasm_bindgen(js_name = textInfo)]
    pub fn text_info_js(&self, uid: &str) -> Result<JsValue, JsValue> {
        let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
        self.text_info(uid)
            .serialize(&serializer)
            .map_err(Into::into)
    }

    /// Every outlinable label in the document, in document order — what an "outline all text"
    /// pass walks, and how a caller starting from a name finds its target.
    #[wasm_bindgen(js_name = textInfos)]
    pub fn text_infos_js(&self) -> Result<JsValue, JsValue> {
        let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
        self.text_infos().serialize(&serializer).map_err(Into::into)
    }

    /// Glyph outlines for the `<text>` node `uid`, shaped with the given font bytes, as a path `d`
    /// — hand this to a `textToPath` op to do the conversion. `undefined` when the label can't be
    /// outlined (not a `<text>`, no ink, or bytes that aren't a raw `.ttf`/`.otf`/`.ttc` face
    /// — a compressed `.woff2` is not).
    #[wasm_bindgen(js_name = outlineText)]
    pub fn outline_text_js(&self, uid: &str, font: &[u8], face_index: u32) -> Option<String> {
        self.text_outline_d(uid, font, face_index)
    }

    /// The sfnt bytes inside a `.woff2`, or `undefined` if these bytes aren't one (already a raw
    /// face, or not a font). Every font-taking method decodes WOFF2 transparently, so this is only
    /// worth calling to *store* the decoded face — a host that caches fonts saves decompressing the
    /// same download on every conversion.
    #[wasm_bindgen(js_name = decodeWoff2)]
    pub fn decode_woff2_js(font: &[u8]) -> Option<Vec<u8>> {
        text::woff2_to_sfnt(font)
    }

    /// Every face inside these font bytes (`{index, family, style, weight, italic}` each) — how a
    /// caller holding only a picked file chooses between the faces of a `.ttc` collection. An empty
    /// array means these aren't bytes nib can shape with (a compressed `.woff2`, say), which is
    /// worth knowing before offering to outline anything with them.
    #[wasm_bindgen(js_name = facesIn)]
    pub fn faces_in_js(font: &[u8]) -> Result<JsValue, JsValue> {
        let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
        text::faces_in(font)
            .serialize(&serializer)
            .map_err(Into::into)
    }

    /// Which face inside these font bytes carries `postscriptName` — a system font is often a
    /// collection (`Helvetica.ttc`), and the browser hands over the whole file plus the name of the
    /// face it matched. Pass the result as `outlineText`'s `faceIndex`; 0 for a plain `.ttf`/`.otf`.
    #[wasm_bindgen(js_name = faceIndexFor)]
    pub fn face_index_for_js(font: &[u8], postscript_name: &str) -> u32 {
        text::face_index_for(font, postscript_name)
    }

    /// Current document exported to SVG — the **canonical** export (the native model is the source
    /// of truth now): every element regenerated cleanly from the model, primitives kept as
    /// primitives (only freeform-reshaped shapes become `<path>`). For an exact byte-preserving
    /// export use the model's faithful path; for paths-only use `toSvgNormalized`.
    #[wasm_bindgen(js_name = toSvg)]
    pub fn to_svg(&self) -> String {
        match &self.doc {
            Some(doc) => match &doc.tree {
                Some(tree) => serialize_canonical(doc, tree, 3),
                // Fallback (no tree, e.g. a doc set without source): the flat splice serializer.
                None => serialize_svg(doc),
            },
            None => String::new(),
        }
    }

    #[wasm_bindgen(getter)]
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    #[wasm_bindgen(getter, js_name = canUndo)]
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    #[wasm_bindgen(getter, js_name = canRedo)]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    #[wasm_bindgen(getter, js_name = hasDocument)]
    pub fn has_document(&self) -> bool {
        self.doc.is_some()
    }

    /// A snapshot of everything the UI needs to render, pulled after each mutation: the
    /// document, the selection, and the undo/dirty flags. Maps serialize as plain JS objects
    /// (not `Map`s) so `attributes.fill` reads work.
    pub fn state(&self) -> Result<JsValue, JsValue> {
        // Compute live-boolean group results here (not stored on the doc) so the UI can render
        // the baked geometry while the operands stay editable in `document.paths`. Derived from
        // the tree's `<g boolean_op>` nodes over the live `doc.paths` geometry, keyed by group uid.
        let boolean_results: Vec<BooleanResultDto> = self
            .doc
            .as_ref()
            .map(|doc| {
                tree_boolean_results(doc)
                    .into_iter()
                    .map(|r| BooleanResultDto {
                        uid: r.uid,
                        subpaths: r.subpaths,
                        attributes: r.attributes,
                        operand_uids: r.operand_uids,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let framed_paths = self
            .doc
            .as_ref()
            .map(model::transform::framed_paths)
            .unwrap_or_default()
            .into_iter()
            .map(|f| FramedDto {
                index: f.index,
                subpaths: f.subpaths,
                box_angle: f.box_angle,
            })
            .collect();
        let state = EditorState {
            document: self.doc.as_ref(),
            selection: self.selection,
            selected_path: self.selected_path,
            dirty: self.dirty,
            can_undo: self.history.can_undo(),
            can_redo: self.history.can_redo(),
            boolean_results,
            framed_paths,
        };
        let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
        state.serialize(&serializer).map_err(Into::into)
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

/// The UI-facing editor snapshot (see [`Editor::state`]).
#[derive(Serialize)]
struct EditorState<'a> {
    document: Option<&'a SvgDocument>,
    selection: Option<NodeRef>,
    #[serde(rename = "selectedPath")]
    selected_path: Option<usize>,
    dirty: bool,
    #[serde(rename = "canUndo")]
    can_undo: bool,
    #[serde(rename = "canRedo")]
    can_redo: bool,
    /// Computed geometry of each live-boolean group (derived, not stored on the doc).
    #[serde(rename = "booleanResults")]
    boolean_results: Vec<BooleanResultDto>,
    /// Each shape inside a transformed group, as the document shows it.
    #[serde(rename = "framedPaths")]
    framed_paths: Vec<FramedDto>,
}

/// A shape inside a transformed group in document coordinates (its model geometry stays in its
/// own; see [`model::transform`]).
#[derive(Serialize)]
struct FramedDto {
    index: usize,
    subpaths: Vec<Subpath>,
    #[serde(rename = "boxAngle")]
    box_angle: f64,
}

/// A live-boolean group's computed render geometry + the paint it inherits (subject style).
#[derive(Serialize)]
struct BooleanResultDto {
    /// The boolean group node's stable uid (the canvas keys the painted result on it).
    uid: String,
    subpaths: Vec<Subpath>,
    attributes: IndexMap<String, String>,
    /// Uids of the group's operand paths — so the overlay can outline the editable sources.
    #[serde(rename = "operandUids")]
    operand_uids: Vec<String>,
}

/// The core crate version, surfaced in the UI to confirm the WASM engine is loaded.
#[wasm_bindgen]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::types::Point;

    const SAMPLE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
  <path id="a" d="M 10 10 L 90 10 L 90 90" fill="none" stroke="black"/>
</svg>"##;

    fn nref(path: usize, subpath: usize, node: usize) -> NodeRef {
        NodeRef {
            path_index: path,
            subpath_index: subpath,
            node_index: node,
        }
    }

    #[test]
    fn version_matches_cargo() {
        assert_eq!(core_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn canonical_export_is_valid_and_a_fixed_point() {
        // The default export is canonical (regenerated from the model), not byte-preserving — so
        // it need not equal the source, but it must be valid + stable (parse→export→export is a
        // fixed point) and keep the path's geometry.
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        assert!(ed.has_document());
        assert!(!ed.can_undo());
        let out = ed.to_svg();
        assert!(out.contains("M 10 10"), "geometry preserved: {out}");
        // The root namespace MUST survive regeneration — without it the file isn't a valid
        // standalone SVG (browsers/Illustrator/Inkscape won't open it). roxmltree hides `xmlns` as a
        // namespace (not an attr), so the canonical (regenerated) open tag would drop it if we didn't
        // capture declared namespaces at parse.
        assert!(
            out.contains(r#"xmlns="http://www.w3.org/2000/svg""#),
            "canonical export keeps the SVG namespace: {out}"
        );
        // Re-loading the export and re-exporting yields the same bytes (no drift each save).
        let mut ed2 = Editor::new();
        ed2.load_source(&out).unwrap();
        assert_eq!(ed2.to_svg(), out, "canonical export is a fixed point");
    }

    #[test]
    fn a_save_changes_only_the_lines_that_changed() {
        // A file kept in a repo shows its edits as diffs: recolouring one shape must not rewrite
        // its neighbours' path data (relative commands, arcs) or re-indent the file.
        let src = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\">\n    \
                   <path id=\"bar\" d=\"M21 9h22\"/>\n    \
                   <path id=\"jar\" d=\"M7 7a7 7 0 0 0 7 7\"/>\n    \
                   <rect id=\"box\" x=\"1.5\" y=\"2\" width=\"10\" height=\"10\"/>\n    \
                   <path id=\"dot\" d=\"M30 30h4v4h-4z\" fill=\"#000\"/>\n</svg>\n";
        let mut ed = Editor::new();
        ed.load_source(src).unwrap();
        assert_eq!(ed.to_svg(), src, "an untouched file saves as it was");
        assert!(ed.apply(&Op::SetStyle {
            path: 3,
            key: "fill".into(),
            value: Some("#f00".into()),
        }));
        let out = ed.to_svg();
        let changed: Vec<(&str, &str)> = src
            .lines()
            .zip(out.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(
            changed,
            vec![(
                "    <path id=\"dot\" d=\"M30 30h4v4h-4z\" fill=\"#000\"/>",
                "    <path id=\"dot\" d=\"M30 30h4v4h-4z\" fill=\"#f00\"/>"
            )],
            "only the recoloured shape's line changes: {out}"
        );
        // A shape that moves gets regenerated geometry; the others still keep theirs.
        assert!(ed.apply(&Op::MovePathBy {
            path: 0,
            dx: 1.0,
            dy: 0.0
        }));
        let moved = ed.to_svg();
        assert!(moved.contains("d=\"M 22 9 L 44 9\""), "{moved}");
        assert!(moved.contains("d=\"M7 7a7 7 0 0 0 7 7\""), "{moved}");
    }

    #[test]
    fn canonical_export_indents_as_the_source_did() {
        let tabbed = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\">\n\t<g>\n\t\t\
                      <path d=\"M0 0h4\"/>\n\t</g>\n</svg>\n";
        let mut ed = Editor::new();
        ed.load_source(tabbed).unwrap();
        assert_eq!(ed.to_svg(), tabbed, "tabs stay tabs");
        // A one-liner has no indent to keep: two spaces.
        ed.load_source(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><g><path d=\"M0 0h4\"/></g></svg>",
        )
        .unwrap();
        assert_eq!(
            ed.to_svg(),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\">\n  <g>\n    \
             <path d=\"M0 0h4\"/>\n  </g>\n</svg>\n"
        );
    }

    #[test]
    fn a_file_written_flush_stays_flush() {
        // Every child at column 0, one per line: a recolour is still a one-line diff.
        let src = include_str!("../tests/fixtures/umpio-flush.svg");
        let mut ed = Editor::new();
        ed.load_source(src).unwrap();
        assert_eq!(ed.to_svg(), src, "an untouched file saves as it was");
        assert!(ed.apply(&Op::SetStyle {
            path: 3,
            key: "fill".into(),
            value: Some("#000".into()),
        }));
        let out = ed.to_svg();
        let changed: Vec<&str> = src
            .lines()
            .zip(out.lines())
            .filter(|(a, b)| a != b)
            .map(|(_, b)| b)
            .collect();
        assert_eq!(
            changed,
            vec![r##"<circle cx="32" cy="38" r="7" fill="#000" stroke="none"/>"##],
            "{out}"
        );
    }

    #[test]
    fn a_shape_in_a_scaled_group_is_edited_in_document_coordinates() {
        // The jar sits in `translate(219.2 -11) scale(4.4)`: on screen, one of its units is 4.4.
        let mut ed = Editor::new();
        ed.load_source(include_str!("../tests/fixtures/umpio-flush.svg"))
            .unwrap();
        let shown = model::transform::framed_paths(ed.doc().unwrap());
        let bar = &shown.iter().find(|f| f.index == 0).unwrap().subpaths[0].nodes[0].point;
        assert!(
            (bar.x - 311.6).abs() < 1e-9 && (bar.y - 28.6).abs() < 1e-9,
            "{bar:?}"
        );

        // A move of 4.4 on screen is one unit of the jar's own.
        assert!(ed.apply(&Op::MovePathBy {
            path: 3,
            dx: 4.4,
            dy: 0.0
        }));
        assert!(ed.to_svg().contains(r##"<circle cx="33" cy="38" r="7""##));
        // A node dragged to a point on screen lands under it.
        let to = Point::new(311.6 + 4.4, 28.6);
        assert!(ed.apply(&Op::MoveNode {
            node: NodeRef {
                path_index: 0,
                subpath_index: 0,
                node_index: 0
            },
            to,
        }));
        let own = ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point;
        assert!(
            (own.x - 22.0).abs() < 1e-9 && (own.y - 9.0).abs() < 1e-9,
            "{own:?}"
        );
    }

    /// The umpio jar: four shapes in `translate(219.2 -11) scale(4.4)` with a grey stroke.
    fn jar() -> Editor {
        let mut ed = Editor::new();
        ed.load_source(include_str!("../tests/fixtures/umpio-flush.svg"))
            .unwrap();
        ed
    }

    fn group_uid(ed: &Editor) -> String {
        let tree = ed.doc().unwrap().tree.as_ref().unwrap();
        let model::tree::Node::Element { children, .. } = &tree.root else {
            unreachable!()
        };
        children
            .iter()
            .find_map(|c| match c {
                model::tree::Node::Element { uid, tag, .. } if tag == "g" => Some(uid.clone()),
                _ => None,
            })
            .unwrap()
    }

    /// Every shape's geometry as the document shows it.
    fn on_screen(ed: &Editor) -> Vec<Vec<model::types::Subpath>> {
        let view = model::transform::document_view(ed.doc().unwrap());
        view.paths
            .iter()
            .filter(|p| !p.deleted)
            .map(|p| p.subpaths.clone())
            .collect()
    }

    fn same_drawing(a: &[Vec<model::types::Subpath>], b: &[Vec<model::types::Subpath>]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            for (sx, sy) in x.iter().zip(y) {
                for (nx, ny) in sx.nodes.iter().zip(&sy.nodes) {
                    assert!(
                        (nx.point.x - ny.point.x).abs() < 1e-3
                            && (nx.point.y - ny.point.y).abs() < 1e-3,
                        "{:?} vs {:?}",
                        nx.point,
                        ny.point
                    );
                }
            }
        }
    }

    #[test]
    fn a_copy_of_a_shape_in_a_group_lands_beside_it() {
        let mut ed = jar();
        let dot = ed.doc().unwrap().paths[3].uid.clone();
        // 44 on screen is ten of the jar's units.
        assert!(ed.apply(&Op::DuplicateNode {
            uid: dot,
            new_uid: None,
            name: None,
            m: Some([1.0, 0.0, 0.0, 1.0, 44.0, 0.0]),
        }));
        let svg = ed.to_svg();
        assert!(
            svg.contains(
                "<circle cx=\"32\" cy=\"38\" r=\"7\" fill=\"#f78f08\" stroke=\"none\"/>\n\
                 <circle cx=\"42\" cy=\"38\" r=\"7\" fill=\"#f78f08\" stroke=\"none\"/>\n</g>"
            ),
            "{svg}"
        );
        let doc = ed.doc().unwrap();
        assert_eq!(doc.paths[4].id, "circle-3-copy");
    }

    #[test]
    fn a_copied_group_is_the_whole_group() {
        let mut ed = jar();
        assert!(ed.apply(&Op::DuplicateNode {
            uid: group_uid(&ed),
            new_uid: Some("jar-2".into()),
            name: Some("jar-copy".into()),
            m: Some([1.0, 0.0, 0.0, 1.0, 10.0, 0.0]),
        }));
        let svg = ed.to_svg();
        assert!(
            svg.contains(r##"<g transform="translate(219.2 -11.0) scale(4.4)" stroke="#525252""##)
        );
        assert!(
            svg.contains(
                r##"<g transform="translate(229.2 -11) scale(4.4)" stroke="#525252" stroke-linecap="round" stroke-linejoin="round" id="jar-copy">"##
            ),
            "{svg}"
        );
        assert_eq!(ed.doc().unwrap().paths.len(), 8);
    }

    #[test]
    fn a_mirrored_copy_flips_where_it_is_drawn() {
        let mut ed = jar();
        let dot = ed.doc().unwrap().paths[3].uid.clone();
        // The dot is drawn at x 360; mirrored about x 400 it's drawn at 440, which is own 50.182.
        assert!(ed.apply(&Op::DuplicateNode {
            uid: dot,
            new_uid: None,
            name: None,
            m: Some([-1.0, 0.0, 0.0, 1.0, 800.0, 0.0]),
        }));
        let svg = ed.to_svg();
        assert!(
            svg.contains(r##"<circle cx="50.182" cy="38" r="7""##),
            "{svg}"
        );
        assert_eq!(ed.doc().unwrap().paths[4].id, "circle-3-mirrored");
    }

    #[test]
    fn ungrouping_keeps_the_drawing_as_it_was() {
        let mut ed = jar();
        let before = on_screen(&ed);
        assert!(ed.apply(&Op::UngroupNode {
            uid: group_uid(&ed)
        }));
        same_drawing(&before, &on_screen(&ed));
        let svg = ed.to_svg();
        assert!(!svg.contains("<g"), "{svg}");
        assert!(
            svg.contains(
                r##"<path d="M21 9h22M21 14h22" stroke-width="2.5" transform="translate(219.2 -11.0) scale(4.4)" stroke="#525252" stroke-linecap="round" stroke-linejoin="round"/>"##
            ),
            "{svg}"
        );
        // The dot's own `stroke="none"` still wins over the group's grey.
        assert!(svg.contains(r##"<circle cx="32" cy="38" r="7" fill="#f78f08" stroke="none" transform="translate(219.2 -11.0) scale(4.4)" stroke-linecap"##));
    }

    #[test]
    fn a_drawn_path_ungrouped_keeps_the_group_s_transform() {
        let mut ed = Editor::new();
        ed.load_source(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"></svg>"#)
            .unwrap();
        let mut style = IndexMap::new();
        style.insert("stroke".to_string(), "#f00".to_string());
        assert!(ed.apply(&Op::AddPath {
            id: "mark".into(),
            subpaths: model::path::parse_path_d("M10 10H20"),
            attributes: style,
            uid: Some("mark".into()),
        }));
        assert!(ed.apply(&Op::GroupNodes {
            uids: vec!["mark".into()],
            uid: "grp".into(),
            name: "grp".into(),
        }));
        for (key, value) in [("transform", "translate(5 0)"), ("stroke", "#00f")] {
            assert!(ed.apply(&Op::SetNodeAttr {
                uid: "grp".into(),
                key: key.into(),
                value: Some(value.into()),
            }));
        }
        assert!(ed.apply(&Op::UngroupNode { uid: "grp".into() }));
        let svg = ed.to_svg();
        assert!(
            svg.contains(
                r##"<path stroke="#f00" transform="translate(5 0)" d="M 10 10 L 20 10"/>"##
            ),
            "{svg}"
        );
    }

    #[test]
    fn a_shape_moved_out_of_a_group_and_back_stays_put() {
        let mut ed = jar();
        let (dot, jar) = (ed.doc().unwrap().paths[3].uid.clone(), group_uid(&ed));
        let before = on_screen(&ed);
        assert!(ed.apply(&Op::MoveTreeNode {
            uid: dot.clone(),
            ref_uid: jar.clone(),
            position: "after".into(),
        }));
        same_drawing(&before, &on_screen(&ed));
        assert!(
            ed.to_svg().contains(
                r##"</g>
<circle cx="32" cy="38" r="7" fill="#f78f08" stroke="none" transform="translate(219.2 -11) scale(4.4)"/>"##
            ),
            "{}",
            ed.to_svg()
        );
        assert!(ed.apply(&Op::MoveTreeNode {
            uid: dot,
            ref_uid: jar,
            position: "inside".into(),
        }));
        assert!(
            ed.to_svg()
                .contains(r##"<circle cx="32" cy="38" r="7" fill="#f78f08" stroke="none"/>"##)
        );
    }

    #[test]
    fn grouping_keeps_a_shape_locked_and_turned() {
        let mut ed = jar();
        let (dot, bar) = {
            let p = &ed.doc().unwrap().paths;
            (p[3].uid.clone(), p[0].uid.clone())
        };
        assert!(ed.apply(&Op::SetPathLocked {
            path: 3,
            locked: true
        }));
        assert!(ed.apply(&Op::SetPathBoxAngle {
            path: 3,
            angle: 0.5
        }));
        assert!(ed.apply(&Op::GroupNodes {
            uids: vec![bar, dot.clone()],
            uid: "pair".into(),
            name: "pair".into(),
        }));
        let p = ed
            .doc()
            .unwrap()
            .paths
            .iter()
            .find(|p| p.uid == dot)
            .unwrap();
        assert!(p.locked);
        assert!(
            (model::transform::angle_to_document(
                model::transform::path_frame(ed.doc().unwrap(), p.index).unwrap(),
                p.box_angle
            ) - 0.5)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn a_canvas_with_a_size_keeps_it() {
        // 720×330, as the file says: a shape dropped past the edge is cropped, not a reason for
        // the image to change size and shape wherever it's embedded.
        let mut ed = Editor::new();
        ed.load_source(include_str!("../tests/fixtures/umpio-flush.svg"))
            .unwrap();
        assert!(ed.apply(&Op::AddPath {
            id: "tab".into(),
            subpaths: model::path::parse_path_d("M700 100H780V140H700Z"),
            attributes: IndexMap::new(),
            uid: None,
        }));
        let head = |ed: &Editor| ed.to_svg().lines().next().unwrap().to_string();
        assert!(
            head(&ed).contains(r#"viewBox="0 0 720 330" width="720" height="330""#),
            "{}",
            head(&ed)
        );

        // Widening it is deliberate, and the drawing keeps its scale: the image grows with it.
        assert!(ed.apply(&Op::SetViewBox {
            min_x: 0.0,
            min_y: 0.0,
            width: 780.0,
            height: 330.0
        }));
        assert!(head(&ed).contains(r#"viewBox="0 0 780 330" width="780" height="330""#));
    }

    #[test]
    fn a_canvas_without_a_size_grows_to_fit() {
        let mut ed = Editor::new();
        ed.load_source(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">\n</svg>\n",
        )
        .unwrap();
        assert!(ed.apply(&Op::AddPath {
            id: "tab".into(),
            subpaths: model::path::parse_path_d("M90 10H120V30H90Z"),
            attributes: IndexMap::new(),
            uid: None,
        }));
        assert!(ed.to_svg().contains(r#"viewBox="0 0 120 100""#));
    }

    #[test]
    fn a_handle_past_the_edge_grows_nothing() {
        // The arch's handles reach y = -5, but the curve itself only rises to y = 8.75.
        let src = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">\n  \
                   <path d=\"M10 50C10-5 90-5 90 50\"/>\n</svg>\n";
        let mut ed = Editor::new();
        ed.load_source(src).unwrap();
        assert_eq!(ed.to_svg(), src);
    }

    /// Every line of an export, for the whitespace-hygiene assertions below.
    fn lines(svg: &str) -> Vec<&str> {
        svg.lines().collect()
    }

    fn assert_no_blank_lines(svg: &str) {
        assert!(
            !lines(svg).iter().any(|l| l.trim().is_empty()),
            "no blank / whitespace-only lines: {svg:?}"
        );
        assert!(
            svg.ends_with(">\n"),
            "exactly one trailing newline: {svg:?}"
        );
        assert!(!svg.ends_with(">\n\n"), "not two: {svg:?}");
        assert!(
            !lines(svg).iter().any(|l| l.ends_with(' ')),
            "no trailing spaces: {svg:?}"
        );
    }

    /// Re-loading an export and re-exporting must reproduce the same bytes — otherwise formatting
    /// drifts a little on every save.
    fn assert_fixed_point(svg: &str) {
        let mut ed = Editor::new();
        ed.load_source(svg).unwrap();
        assert_eq!(ed.to_svg(), svg, "export is a fixed point");
    }

    const THREE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
  <path id="a" d="M 10 10 L 40 10 L 40 40 Z" fill="#f00"/>
  <path id="b" d="M 50 10 L 80 10 L 80 40 Z" fill="#0f0"/>
  <path id="c" d="M 10 50 L 40 50 L 40 80 Z" fill="#00f"/>
</svg>"##;

    #[test]
    fn deleting_a_path_leaves_no_blank_line() {
        // The tree keeps the source's indentation as text nodes; a deleted element used to emit
        // nothing while its leading "\n  " survived — a blank line (with trailing spaces) per
        // delete. The canonical export re-derives whitespace, so the hole closes up.
        let mut ed = Editor::new();
        ed.load_source(THREE).unwrap();
        ed.apply(&Op::DeletePath { path: 1 });
        let out = ed.to_svg();
        assert!(!out.contains(r##"id="b""##), "the path is gone: {out}");
        assert_eq!(out.matches("<path").count(), 2);
        assert_no_blank_lines(&out);
        assert_fixed_point(&out);
    }

    #[test]
    fn grouping_indents_the_members_on_their_own_lines() {
        // group_in grabs only the member *elements*, leaving their separator whitespace behind in
        // the parent — the members used to land jammed onto one line inside the new <g>.
        let mut ed = Editor::new();
        ed.load_source(THREE).unwrap();
        let uids: Vec<String> = ed
            .doc()
            .unwrap()
            .paths
            .iter()
            .take(2)
            .map(|p| p.uid.clone())
            .collect();
        ed.apply(&Op::GroupNodes {
            uids,
            uid: "g1".into(),
            name: "pair".into(),
        });
        let out = ed.to_svg();
        let ls = lines(&out);
        let g = ls
            .iter()
            .position(|l| l.contains(r##"<g id="pair""##))
            .expect("group emitted");
        assert_eq!(ls[g], r##"  <g id="pair">"##, "group at depth 1: {out}");
        assert!(
            ls[g + 1].starts_with("    <path") && ls[g + 2].starts_with("    <path"),
            "members one per line, indented inside the group: {out}"
        );
        assert_eq!(ls[g + 3], "  </g>", "close tag re-derived: {out}");
        assert_no_blank_lines(&out);
        assert_fixed_point(&out);
    }

    #[test]
    fn bring_to_front_stays_inside_the_root_indentation() {
        // reorder_extreme pushes the node as the *last* child — past the root's trailing "\n" text
        // node, so it used to be emitted flush against `</svg>`.
        let mut ed = Editor::new();
        ed.load_source(THREE).unwrap();
        let uid = ed.doc().unwrap().paths[0].uid.clone();
        ed.apply(&Op::ReorderNodeExtreme { uid, front: true });
        let out = ed.to_svg();
        let ls = lines(&out);
        assert!(
            ls.iter()
                .all(|l| !l.starts_with("<path") && !l.contains("/><")),
            "no node flush against the root or its sibling: {out}"
        );
        assert_eq!(ls[ls.len() - 1], "</svg>");
        assert!(
            ls[ls.len() - 2].starts_with(r##"  <path id="a""##),
            "the moved path is last, indented: {out}"
        );
        assert_no_blank_lines(&out);
        assert_fixed_point(&out);
    }

    #[test]
    fn pretty_export_keeps_significant_text_verbatim() {
        // Whitespace inside <text>/<tspan>/<style> RENDERS — re-indenting it would change the
        // document, so an element with significant content emits its children verbatim, inline.
        let src = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>.a { fill: red; }</style><text x="5" y="20" font-size="8">Hello <tspan fill="#f00">there</tspan> you</text><rect x="1" y="1" width="2" height="2"/></svg>"##;
        let mut ed = Editor::new();
        ed.load_source(src).unwrap();
        let out = ed.to_svg();
        assert!(
            out.contains(r##">Hello <tspan fill="#f00">there</tspan> you</text>"##),
            "text content byte-identical, no injected whitespace: {out}"
        );
        assert!(
            out.contains("<style>.a { fill: red; }</style>"),
            "style content untouched: {out}"
        );
        assert_no_blank_lines(&out);
        assert_fixed_point(&out);
    }

    #[test]
    fn pretty_export_keeps_a_label_made_only_of_tspans_inline() {
        // No text of its own, but the gap between two tspans is a rendered space.
        let src = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><text x="5" y="20"><tspan>stays in&#160;</tspan><tspan font-weight="600">umpio</tspan><tspan fill="#f78f08">.</tspan></text></svg>"##;
        let mut ed = Editor::new();
        ed.load_source(src).unwrap();
        let out = ed.to_svg();
        assert!(
            out.contains(r##"<text x="5" y="20"><tspan>stays in&#160;</tspan><tspan font-weight="600">umpio</tspan><tspan fill="#f78f08">.</tspan></text>"##),
            "tspans stay adjacent: {out}"
        );
        assert_fixed_point(&out);
    }

    #[test]
    fn pretty_export_expands_a_minified_one_liner() {
        // An SVGO-style one-liner saves as a readable, stably-formatted file.
        let src = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><g fill="red"><rect x="1" y="1" width="2" height="2"/><circle cx="5" cy="5" r="2"/></g></svg>"##;
        let mut ed = Editor::new();
        ed.load_source(src).unwrap();
        let out = ed.to_svg();
        assert_eq!(
            lines(&out).len(),
            6,
            "svg / g / rect / circle / /g / /svg: {out}"
        );
        assert!(out.contains("\n    <circle"), "nested at depth 2: {out}");
        assert_no_blank_lines(&out);
        assert_fixed_point(&out);
    }

    #[test]
    fn canonical_export_keeps_namespaces_without_leaking_them_to_children() {
        // A doc that declares both the SVG default namespace AND xmlns:xlink on the root: canonical
        // export must re-emit both on <svg> exactly once, and NOT sprinkle xmlns onto child elements
        // (the default namespace is inherited, so children must not re-declare it).
        let mut ed = Editor::new();
        ed.load_source(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 100"><rect x="1" y="1" width="8" height="8"/></svg>"##,
        )
        .unwrap();
        // Force a regenerate (canonical) by editing the rect's fill.
        ed.apply(&crate::ops::Op::SetStyle {
            path: 0,
            key: "fill".into(),
            value: Some("#f00".into()),
        });
        let out = ed.to_svg();
        assert_eq!(
            out.matches(r#"xmlns="http://www.w3.org/2000/svg""#).count(),
            1,
            "default namespace declared exactly once, on the root: {out}"
        );
        assert!(
            out.contains(r#"xmlns:xlink="http://www.w3.org/1999/xlink""#),
            "xlink namespace preserved: {out}"
        );
    }

    #[test]
    fn canonical_export_gives_use_old_illustrator_xlink_backcompat() {
        // A component + a <use> written with SVG2 bare `href`. Canonical export must ADD `xlink:href`
        // (old Illustrator only resolves that) + declare `xmlns:xlink`, keep the `href`, and stay a
        // fixed point (no duplicate attrs/decls on the round-trip).
        let mut ed = Editor::new();
        ed.load_source(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><g id="die"><rect x="0" y="0" width="9" height="9"/></g></defs><use href="#die" x="10" y="10"/></svg>"##,
        )
        .unwrap();
        let out = ed.to_svg();
        assert!(
            out.contains(r#"xmlns:xlink="http://www.w3.org/1999/xlink""#),
            "root declares xlink: {out}"
        );
        assert!(
            out.contains(r##"xlink:href="#die""##),
            "use mirrors href → xlink:href: {out}"
        );
        assert!(
            out.contains(r##"href="#die""##),
            "keeps the SVG2 href too: {out}"
        );
        assert_eq!(
            out.matches("xlink:href").count(),
            1,
            "no dup xlink:href: {out}"
        );
        assert_eq!(
            out.matches("xmlns:xlink").count(),
            1,
            "one xmlns:xlink: {out}"
        );
        let mut ed2 = Editor::new();
        ed2.load_source(&out).unwrap();
        assert_eq!(
            ed2.to_svg(),
            out,
            "canonical export with xlink compat is a fixed point"
        );
    }

    #[test]
    fn canonical_export_preserves_namespaced_attribute_prefixes() {
        // roxmltree drops attribute prefixes (`xlink:href` → `href`); canonical regeneration must
        // reconstruct them, or an `<image xlink:href>` (or inkscape:*/sodipodi:*) would be mangled.
        let mut ed = Editor::new();
        ed.load_source(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 100"><image xlink:href="pic.png" x="0" y="0" width="10" height="10"/><rect x="1" y="1" width="2" height="2"/></svg>"##,
        )
        .unwrap();
        let out = ed.to_svg();
        assert!(
            out.contains(r#"xlink:href="pic.png""#),
            "namespaced attr prefix preserved (not mangled to bare href): {out}"
        );
    }

    #[test]
    fn model_json_round_trip_preserves_uids_and_svg() {
        // The native model is the source of truth: loading it must reproduce identical node uids
        // (so structural ops replay across clients) and the same document — no SVG re-parse.
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        let uids0: Vec<String> = ed
            .doc()
            .unwrap()
            .paths
            .iter()
            .map(|p| p.uid.clone())
            .collect();
        let svg0 = ed.to_svg();
        let model = ed.to_model_json().expect("model json");

        let mut ed2 = Editor::new();
        ed2.load_model_json(&model).unwrap();
        let uids1: Vec<String> = ed2
            .doc()
            .unwrap()
            .paths
            .iter()
            .map(|p| p.uid.clone())
            .collect();
        assert!(
            !uids0.is_empty() && !uids0[0].is_empty(),
            "paths carry uids"
        );
        assert_eq!(uids0, uids1, "uids survive the model round-trip");
        assert!(ed2.doc().unwrap().tree.is_some(), "tree rides in the model");
        assert_eq!(ed2.to_svg(), svg0, "svg round-trips through the model");
    }

    #[test]
    fn load_rejects_bad_markup_without_mutating() {
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        let good = ed.to_svg();
        assert!(ed.load_source("<div>nope</div>").is_err());
        assert_eq!(ed.to_svg(), good); // untouched by the failed load
    }

    #[test]
    fn commit_then_undo_redo_restores_geometry() {
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        let before = ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point;

        ed.apply(&Op::MoveNode {
            node: nref(0, 0, 0),
            to: Point::new(0.0, 0.0),
        });
        ed.commit();
        assert!(ed.can_undo());
        assert_eq!(
            ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point,
            Point::new(0.0, 0.0)
        );

        assert!(ed.undo());
        assert_eq!(
            ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point,
            before
        );
        assert!(ed.redo());
        assert_eq!(
            ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point,
            Point::new(0.0, 0.0)
        );
    }

    #[test]
    fn undo_takes_back_a_canvas_size_and_a_backdrop() {
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        let before = ed.doc().unwrap().view_box;

        ed.apply(&Op::SetViewBox {
            min_x: 0.0,
            min_y: 0.0,
            width: 10.0,
            height: 10.0,
        });
        ed.commit();
        ed.apply(&Op::SetBackdrop {
            color: Some("#14161a".into()),
        });
        ed.commit();

        assert!(ed.undo());
        assert_eq!(ed.doc().unwrap().backdrop, None);
        assert_eq!(ed.doc().unwrap().view_box.width, 10.0);
        assert!(ed.undo());
        assert_eq!(ed.doc().unwrap().view_box, before);
        assert!(!ed.doc().unwrap().view_box_explicit);
        assert!(ed.redo() && ed.redo());
        assert_eq!(ed.doc().unwrap().backdrop.as_deref(), Some("#14161a"));
        assert!(ed.doc().unwrap().view_box_explicit);
    }

    #[test]
    fn revert_abandons_an_uncommitted_edit() {
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        let before = ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point;
        ed.apply(&Op::MoveNode {
            node: nref(0, 0, 0),
            to: Point::new(1.0, 2.0),
        });
        ed.revert();
        assert_eq!(
            ed.doc().unwrap().paths[0].subpaths[0].nodes[0].point,
            before
        );
    }

    #[test]
    fn selection_helpers_mirror_the_ts_store() {
        let mut ed = Editor::new();
        ed.load_source(SAMPLE).unwrap();
        ed.set_selection(Some(nref(0, 0, 1)));
        assert_eq!(ed.selection(), Some(nref(0, 0, 1)));
        assert_eq!(ed.selected_path(), Some(0)); // node selection implies its path

        ed.set_selected_path(Some(3));
        assert_eq!(ed.selected_path(), Some(3));
        assert_eq!(ed.selection(), None); // path selection clears the node

        ed.deselect();
        assert_eq!(ed.selected_path(), None);
        assert_eq!(ed.selection(), None);
    }

    #[test]
    fn ops_round_trip_through_json() {
        // Validates the internally-tagged serde shape the WASM boundary (and MCP) rely on.
        let ops = vec![
            Op::MoveNode {
                node: nref(0, 0, 1),
                to: Point::new(3.5, -2.0),
            },
            Op::SetStyle {
                path: 0,
                key: "fill".into(),
                value: Some("red".into()),
            },
            Op::DeletePath { path: 2 },
        ];
        for op in ops {
            let json = serde_json::to_string(&op).unwrap();
            let back: Op = serde_json::from_str(&json).unwrap();
            assert_eq!(op, back, "op did not round-trip: {json}");
        }
        // spot-check the discriminant shape
        let json = serde_json::to_string(&Op::DeletePath { path: 2 }).unwrap();
        assert!(json.contains("\"type\":\"deletePath\""), "{json}");
    }
}
