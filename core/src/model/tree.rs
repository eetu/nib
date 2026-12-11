//! Phase-E full-document **node tree** — parse an SVG into a tree where *every* node (element,
//! text, comment, PI) carries its verbatim source span, and re-emit by walking the tree.
//!
//! This is the foundation for editing any element, not just `<path>`: the flat paths-only model
//! keeps non-path content in an opaque `source` string, whereas here the whole document is
//! structured. The safety property (Phase E's whole premise) is **per-node dirty tracking**: an
//! unedited element re-emits its `original_open`/`original_close` verbatim, so byte-for-byte
//! preservation generalizes from paths to all elements; only an *edited* node regenerates its
//! tag. Element types nib doesn't model deeply still round-trip as structured-but-opaque nodes.
//!
//! **Wired into the `Editor`:** it holds a parsed `Tree` as the constant serialization base;
//! `project_paths` seeds the working model (so imported primitives are editable) and
//! `reconcile_paths` + `serialize_tree` write edits back on export (`serialize_via_tree`). Ops +
//! undo stay on the flat `doc.paths`. Byte-for-byte holds *by construction*: the source is
//! partitioned into slices along child boundaries, each owned by exactly one node, so
//! concatenating reproduces it; edits regenerate only their own node.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::document::STYLE_KEYS;
use super::path::{parse_path_d, path_to_d_prec};
use super::shapes::{ellipse_nodes, line_nodes, rect_nodes};
use super::types::{PathElement, PathNode, Point, Subpath};

/// Geometry attributes stripped when an edited primitive is converted to a `<path>` — its shape
/// now lives in the regenerated `d`, so `x`/`cx`/`points`/… would be dead weight.
const GEOMETRY_ATTRS: [&str; 14] = [
    "x", "y", "width", "height", "cx", "cy", "r", "rx", "ry", "x1", "y1", "x2", "y2", "points",
];

/// The root `<svg>` attributes that reach its content (`Tree::root_presentation`): the inherited
/// presentation properties, the group-level ones that apply to everything inside, and `style`.
const ROOT_PRESENTATION: [&str; 46] = [
    "style",
    "color",
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-width",
    "stroke-opacity",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "paint-order",
    "vector-effect",
    "marker",
    "marker-start",
    "marker-mid",
    "marker-end",
    "clip-rule",
    "font",
    "font-family",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "letter-spacing",
    "word-spacing",
    "text-anchor",
    "dominant-baseline",
    "direction",
    "writing-mode",
    "text-rendering",
    "shape-rendering",
    "image-rendering",
    "color-interpolation",
    "color-interpolation-filters",
    "visibility",
    "opacity",
    "filter",
    "mask",
    "clip-path",
    "mix-blend-mode",
    "isolation",
];

/// Element tags nib can turn into editable anchor-node geometry (subpaths). `<path>` parses its
/// `d`; the primitives convert to the same shape builders drawn shapes use. Anything else stays
/// a structured-but-opaque node (E4/E5 promote text/image/use/defs).
pub const SHAPE_TAGS: [&str; 7] = [
    "path", "rect", "circle", "ellipse", "line", "polygon", "polyline",
];

/// Container elements whose *contents* are not directly-editable canvas content — a `<defs>`
/// subtree (gradients, `<clipPath>`, `<mask>`, `<pattern>`, `<marker>`, `<symbol>`) renders only by
/// reference. Their inner shapes must NOT project as editable paths (else a `<circle>` inside a
/// `<clipPath>` becomes a phantom path in the panel + `doc.paths`); they stay opaque + re-emit
/// verbatim. The render walk still emits them so the defs keep working.
pub const DEF_CONTAINERS: [&str; 8] = [
    "defs",
    "clipPath",
    "mask",
    "pattern",
    "marker",
    "symbol",
    "linearGradient",
    "radialGradient",
];

/// Parse a numeric attribute (SVG geometry values are plain numbers, optionally with a unit
/// suffix like `px` — take the leading number, mirroring JS `parseFloat`).
fn num(attrs: &[(String, String)], key: &str, default: f64) -> f64 {
    let Some(s) = attr(attrs, key) else {
        return default;
    };
    let t = s.trim_start();
    let end = t
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
        .unwrap_or(t.len());
    t[..end].parse::<f64>().unwrap_or(default)
}

/// Parse a `points` list ("x,y x,y" / "x y x y") into corner nodes.
fn parse_points(s: &str) -> Vec<PathNode> {
    let nums: Vec<f64> = s
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse::<f64>().ok())
        .collect();
    nums.as_chunks::<2>()
        .0
        .iter()
        .map(|p| PathNode::corner(Point::new(p[0], p[1])))
        .collect()
}

/// Convert a shape element (tag + attrs) into editable anchor-node subpaths — the bridge that
/// lets imported primitives be edited like drawn shapes. `None` if the tag isn't a shape or its
/// geometry is degenerate/unparseable (→ it stays a structured-but-opaque node, never editable).
pub fn shape_subpaths(tag: &str, attrs: &[(String, String)]) -> Option<Vec<Subpath>> {
    let closed = |nodes: Vec<PathNode>| {
        Some(vec![Subpath {
            nodes,
            closed: true,
        }])
    };
    let open = |nodes: Vec<PathNode>| {
        Some(vec![Subpath {
            nodes,
            closed: false,
        }])
    };
    match tag {
        "path" => {
            let sp = parse_path_d(attr(attrs, "d")?);
            (!sp.is_empty()).then_some(sp)
        }
        "rect" => {
            let (x, y, w, h) = (
                num(attrs, "x", 0.0),
                num(attrs, "y", 0.0),
                num(attrs, "width", 0.0),
                num(attrs, "height", 0.0),
            );
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            // Read `rx`/`ry` so an imported rounded `<rect>` projects with rounded geometry.
            closed(rect_nodes(
                x,
                y,
                x + w,
                y + h,
                num(attrs, "rx", 0.0),
                num(attrs, "ry", 0.0),
            ))
        }
        "circle" => {
            let r = num(attrs, "r", 0.0);
            if r <= 0.0 {
                return None;
            }
            closed(ellipse_nodes(
                num(attrs, "cx", 0.0),
                num(attrs, "cy", 0.0),
                r,
                r,
            ))
        }
        "ellipse" => {
            let (rx, ry) = (num(attrs, "rx", 0.0), num(attrs, "ry", 0.0));
            if rx <= 0.0 || ry <= 0.0 {
                return None;
            }
            closed(ellipse_nodes(
                num(attrs, "cx", 0.0),
                num(attrs, "cy", 0.0),
                rx,
                ry,
            ))
        }
        "line" => open(line_nodes(
            num(attrs, "x1", 0.0),
            num(attrs, "y1", 0.0),
            num(attrs, "x2", 0.0),
            num(attrs, "y2", 0.0),
        )),
        "polygon" | "polyline" => {
            let nodes = parse_points(attr(attrs, "points")?);
            if nodes.len() < 2 {
                return None;
            }
            if tag == "polygon" {
                closed(nodes)
            } else {
                open(nodes)
            }
        }
        _ => None,
    }
}

/// Match tolerance (document units) for deciding an edited primitive still fits its form.
const REFIT_EPS: f64 = 1e-3;

fn fnum(v: f64, precision: usize) -> String {
    let s = format!("{v:.precision$}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Axis-aligned bounds of all node *anchor points* (not bezier extrema — the primitives put
/// their anchors at the extremes, which is what we compare against).
fn points_bbox(subpaths: &[Subpath]) -> Option<(f64, f64, f64, f64)> {
    let mut pts = subpaths
        .iter()
        .flat_map(|s| s.nodes.iter().map(|n| n.point));
    let first = pts.next()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for p in pts {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Some((x0, y0, x1, y1))
}

fn pt_close(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() < REFIT_EPS && (a.y - b.y).abs() < REFIT_EPS
}
fn opt_close(a: Option<Point>, b: Option<Point>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => pt_close(a, b),
        _ => false,
    }
}
/// Do two subpath sets match node-for-node (points + handles) within `REFIT_EPS`?
fn subpaths_match(a: &[Subpath], b: &[Subpath]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(sa, sb)| {
            sa.closed == sb.closed
                && sa.nodes.len() == sb.nodes.len()
                && sa.nodes.iter().zip(&sb.nodes).all(|(na, nb)| {
                    pt_close(na.point, nb.point)
                        && opt_close(na.handle_in, nb.handle_in)
                        && opt_close(na.handle_out, nb.handle_out)
                })
        })
}

/// [`subpaths_match`] for one closed outline, whichever way it runs and wherever it starts: a
/// mirrored rect or circle is still that primitive, drawn the other way round from another corner.
fn same_outline(a: &[Subpath], b: &[Subpath]) -> bool {
    if subpaths_match(a, b) {
        return true;
    }
    let ([sa], [sb]) = (a, b) else {
        return false;
    };
    if !sa.closed || !sb.closed || sa.nodes.len() != sb.nodes.len() {
        return false;
    }
    let reversed = crate::model::path::reversed_subpath(sa);
    [sa, &reversed].into_iter().any(|s| {
        (0..s.nodes.len()).any(|k| {
            let mut nodes = s.nodes.clone();
            nodes.rotate_left(k);
            subpaths_match(
                &[Subpath {
                    nodes,
                    closed: true,
                }],
                b,
            )
        })
    })
}

fn any_handles(sp: &Subpath) -> bool {
    sp.nodes
        .iter()
        .any(|n| n.handle_in.is_some() || n.handle_out.is_some())
}

/// If the edited geometry *still fits* the primitive `tag`, return the geometry attributes to
/// re-emit it as that primitive (so a moved/resized `<rect>` stays a `<rect>`). `None` means the
/// edit broke the form (e.g. a dragged corner) → the caller falls back to a `<path>`. Detection
/// is by rebuild-and-compare: reconstruct the canonical primitive from the current bounds/points
/// and check it matches, so any form-preserving transform (translate/axis-scale) round-trips.
fn refit(tag: &str, subpaths: &[Subpath], precision: usize) -> Option<Vec<(String, String)>> {
    let n = |v: f64| fnum(v, precision);
    match tag {
        "rect" => {
            let (x0, y0, x1, y1) = points_bbox(subpaths)?;
            // refit recognises only a SHARP axis-aligned rect; a rounded one (8 nodes) won't match
            // this 4-node rebuild and falls to `<path>` — correct (its `d` carries the radii).
            let rebuilt = [Subpath {
                nodes: rect_nodes(x0, y0, x1, y1, 0.0, 0.0),
                closed: true,
            }];
            same_outline(subpaths, &rebuilt).then(|| {
                vec![
                    ("x".into(), n(x0)),
                    ("y".into(), n(y0)),
                    ("width".into(), n(x1 - x0)),
                    ("height".into(), n(y1 - y0)),
                ]
            })
        }
        "circle" | "ellipse" => {
            let (x0, y0, x1, y1) = points_bbox(subpaths)?;
            let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            let (rx, ry) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
            if rx <= 0.0 || ry <= 0.0 {
                return None;
            }
            let rebuilt = [Subpath {
                nodes: ellipse_nodes(cx, cy, rx, ry),
                closed: true,
            }];
            if !same_outline(subpaths, &rebuilt) {
                return None;
            }
            if tag == "circle" {
                // Only stays a circle while still round; a non-uniform resize → not a circle.
                ((rx - ry).abs() < REFIT_EPS).then(|| {
                    vec![
                        ("cx".into(), n(cx)),
                        ("cy".into(), n(cy)),
                        ("r".into(), n(rx)),
                    ]
                })
            } else {
                Some(vec![
                    ("cx".into(), n(cx)),
                    ("cy".into(), n(cy)),
                    ("rx".into(), n(rx)),
                    ("ry".into(), n(ry)),
                ])
            }
        }
        "line" => {
            let sp = subpaths.first()?;
            (subpaths.len() == 1 && !sp.closed && sp.nodes.len() == 2 && !any_handles(sp)).then(
                || {
                    let (a, b) = (sp.nodes[0].point, sp.nodes[1].point);
                    vec![
                        ("x1".into(), n(a.x)),
                        ("y1".into(), n(a.y)),
                        ("x2".into(), n(b.x)),
                        ("y2".into(), n(b.y)),
                    ]
                },
            )
        }
        "polygon" | "polyline" => {
            let sp = subpaths.first()?;
            let want_closed = tag == "polygon";
            if subpaths.len() != 1
                || sp.closed != want_closed
                || any_handles(sp)
                || sp.nodes.len() < 2
            {
                return None; // a bezier handle or open/closed flip → no longer a straight poly
            }
            let points = sp
                .nodes
                .iter()
                .map(|nd| format!("{},{}", n(nd.point.x), n(nd.point.y)))
                .collect::<Vec<_>>()
                .join(" ");
            Some(vec![("points".into(), points)])
        }
        _ => None,
    }
}

/// One node in the document tree. Serde round-trips it for persistence (localStorage) + the
/// undo Snapshot — the tree is the mutable structural model, not a derived view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Node {
    /// An element: its parsed tag name + attributes (for editing), plus the verbatim open/close
    /// tag text so an unedited node re-emits byte-for-byte. `edited` flips emit to regenerate.
    Element {
        /// Stable in-memory identity — the address human clicks *and* LLM/MCP ops both use, so
        /// they hit the same node under concurrent edits (positional paths desync; ids don't).
        /// Assigned at parse in walk order; never re-derived; not emitted to SVG (pure handle).
        uid: String,
        tag: String,
        attrs: Vec<(String, String)>,
        original_open: String,
        original_close: String,
        children: Vec<Node>,
        edited: bool,
        /// Show/hide this node + its subtree (structural op `SetNodeHidden`) → `display="none"`
        /// on export, skipped in the render.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
        /// In-app-created node (a drawn path/shape or a group made in the editor) — it has no
        /// verbatim source, so it always regenerates on emit and projects with `added: true`
        /// (drives the STYLE panel's whole-style editing). Parsed nodes are `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        added: bool,
        /// When `Some("union"/"subtract"/"intersect"/"exclude")` this `<g>` is a **live boolean**:
        /// its element children are editable operands and it renders/exports the *computed* boolean
        /// of them (recomputed live) instead of the children themselves. `None` = a plain group.
        #[serde(rename = "booleanOp", default, skip_serializing_if = "Option::is_none")]
        boolean_op: Option<String>,
    },
    /// Verbatim text (incl. whitespace between elements + element text content).
    Text(String),
    /// Verbatim comment, including the `<!-- -->` delimiters.
    Comment(String),
    /// Verbatim anything else nib doesn't structure (processing instruction, CDATA, …).
    Other(String),
}

/// A parsed document: the root `<svg>` element plus the exact text around it (XML declaration,
/// doctype, comments, trailing whitespace) so the whole file round-trips, not just the root.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tree {
    pub prolog: String,
    pub root: Node,
    pub epilog: String,
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// Plain text as the raw XML a `Node::Text` holds.
pub fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The characters a `Node::Text`'s raw XML stands for: character and predefined entity references
/// decoded, CDATA sections unwrapped. Text nodes keep their source bytes so an untouched label
/// re-emits exactly, which means everything that *reads* the words — the canvas, the Inspector,
/// shaping — has to come through here, or `in&#160;umpio` renders as those nine characters. An
/// unknown entity (one a DTD would define) is left as written.
pub fn xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find(['&', '<']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some(body) = rest.strip_prefix("<![CDATA[") {
            let end = body.find("]]>").unwrap_or(body.len());
            out.push_str(&body[..end]);
            rest = body.get(end + 3..).unwrap_or("");
            continue;
        }
        let decoded = rest
            .strip_prefix('&')
            .and_then(|r| r.find(';').filter(|&j| j <= 10).map(|j| (&r[..j], j + 2)))
            .and_then(|(name, len)| {
                let c = match name {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    _ => {
                        let code = match name.strip_prefix("#x").or(name.strip_prefix("#X")) {
                            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                            None => name.strip_prefix('#')?.parse().ok()?,
                        };
                        char::from_u32(code)?
                    }
                };
                Some((c, len))
            });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A fresh, globally-unique node id. Minted once at creation (parse or a drawn/group op) and then
/// carried in ops + stored in the model — so no two processes ever invent a different id for the
/// same node (the identity cornerstone). Not emitted to SVG; a pure in-memory/model handle.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Build a node from a roxmltree node, slicing verbatim spans out of `source`. Children are
/// walked with gap-filling so any inter-child text (whitespace roxmltree may omit as nodes) is
/// captured — guaranteeing the slices cover every byte of the element's span. Each element gets a
/// fresh globally-unique `uid` at parse (the import mints identity once; it's then carried).
fn build(node: roxmltree::Node, source: &str) -> Node {
    if node.is_comment() {
        let r = node.range();
        return Node::Comment(source[r].to_string());
    }
    if node.is_text() {
        let r = node.range();
        return Node::Text(source[r].to_string());
    }
    if !node.is_element() {
        let r = node.range();
        return Node::Other(source[r].to_string());
    }

    let uid = new_id();
    let r = node.range();
    // The QUALIFIED tag name (`dc:format`, `rdf:RDF`), not just the local name. A *regenerated*
    // (canonical) open tag is built from this via `regen_open`, while the close is emitted verbatim
    // (`original_close`) — so a local-only `tag` produces `<format>…</dc:format>`: mismatched,
    // unparseable XML that no consumer renders. Reconstruct `prefix:local` from the element's
    // namespace URI + in-scope prefix, exactly like the attribute reconstruction just below. SVG's
    // default namespace has an empty prefix, so `<path>`/`<g>`/`<defs>` stay bare and every
    // `tag == "path"` / `DEF_CONTAINERS` check below still matches on the local name.
    let tag = match node
        .tag_name()
        .namespace()
        .and_then(|uri| node.lookup_prefix(uri))
    {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}:{}", node.tag_name().name()),
        _ => node.tag_name().name().to_string(),
    };
    // roxmltree exposes namespace declarations (`xmlns`, `xmlns:xlink`) separately from attributes,
    // so capture the ones DECLARED on this node (its in-scope set minus the parent's) as leading
    // attrs. Without this a *regenerated* (canonical) `<svg>` open tag drops `xmlns`, and the file no
    // longer renders standalone / imports into Illustrator/Inkscape. Byte-preserving save is
    // unaffected (it re-emits the verbatim span); this only feeds the regenerated form.
    let parent_ns: Vec<(Option<&str>, &str)> = node
        .parent_element()
        .map(|p| p.namespaces().map(|n| (n.name(), n.uri())).collect())
        .unwrap_or_default();
    let mut attrs: Vec<(String, String)> = node
        .namespaces()
        .filter(|n| !parent_ns.contains(&(n.name(), n.uri())))
        .map(|n| {
            let key = match n.name() {
                Some(prefix) => format!("xmlns:{prefix}"),
                None => "xmlns".to_string(),
            };
            (key, n.uri().to_string())
        })
        .collect();
    // roxmltree's `attributes()` returns the LOCAL name (`href`), dropping the prefix — so a
    // *regenerated* (canonical) tag would mangle `xlink:href`/`inkscape:label`/`sodipodi:*` into
    // bare `href`/`label`/…, losing the namespace binding. Reconstruct `prefix:local` from the
    // attribute's namespace URI + the in-scope prefix. Byte-preserving save re-emits verbatim, so
    // this only feeds the regenerated form.
    attrs.extend(node.attributes().map(|a| {
        let key = match a.namespace().and_then(|uri| node.lookup_prefix(uri)) {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}:{}", a.name()),
            _ => a.name().to_string(),
        };
        (key, a.value().to_string())
    }));
    let kids: Vec<roxmltree::Node> = node.children().collect();

    if kids.is_empty() {
        // Self-closing (`<path/>`) or empty (`<g></g>`): the whole span is the "open" text and
        // there is no separate close — emitting `original_open` reproduces it exactly.
        return Node::Element {
            uid,
            tag,
            attrs,
            original_open: source[r.clone()].to_string(),
            original_close: String::new(),
            children: Vec::new(),
            edited: false,
            hidden: false,
            added: false,
            boolean_op: None,
        };
    }

    let first = kids.first().unwrap().range().start;
    let last = kids.last().unwrap().range().end;
    let original_open = source[r.start..first].to_string();
    let original_close = source[last..r.end].to_string();

    let mut children = Vec::new();
    let mut cursor = first;
    for k in kids {
        let kr = k.range();
        if kr.start > cursor {
            children.push(Node::Text(source[cursor..kr.start].to_string())); // gap = whitespace
        }
        children.push(build(k, source));
        cursor = kr.end;
    }

    Node::Element {
        uid,
        tag,
        attrs,
        original_open,
        original_close,
        children,
        edited: false,
        hidden: false,
        added: false,
        boolean_op: None,
    }
}

/// Parse an SVG source string into the full document tree. Errors on markup with no `<svg>`
/// root or that fails to parse (mirrors `parse_svg`).
/// Max element nesting depth accepted by the parser. nib's tree walks (build / emit /
/// collect_paths / render / reconcile) are recursive, and roxmltree's own parse recurses too — a
/// pathologically deep document (thousands of nested `<g>`) would overflow the stack and abort the
/// WASM instance. No real SVG nests anywhere near this; reject deeper input gracefully.
pub const MAX_NESTING_DEPTH: usize = 256;

/// Cheap **streaming** (non-recursive) check for over-deep nesting, run *before* any recursive
/// parse/walk touches the source. Uses the same tokenizer roxmltree does, so comments, CDATA, and
/// quoted `>` inside attributes don't fool the depth count.
pub fn nesting_too_deep(source: &str) -> bool {
    use xmlparser::{ElementEnd, Token, Tokenizer};
    let mut depth: usize = 0;
    for tok in Tokenizer::from(source) {
        match tok {
            Ok(Token::ElementEnd {
                end: ElementEnd::Open,
                ..
            }) => {
                depth += 1;
                if depth > MAX_NESTING_DEPTH {
                    return true;
                }
            }
            Ok(Token::ElementEnd {
                end: ElementEnd::Close(..),
                ..
            }) => depth = depth.saturating_sub(1),
            // ElementEnd::Empty (self-closing `/>`) is net-zero depth.
            Err(_) => break, // malformed — let roxmltree produce the real parse error
            _ => {}
        }
    }
    false
}

pub fn parse_tree(source: &str) -> Result<Tree, String> {
    if nesting_too_deep(source) {
        return Err("SVG nesting is too deep".to_string());
    }
    // Allow a DTD/`<!DOCTYPE svg …>` — Inkscape/Illustrator exports commonly carry one, and
    // roxmltree rejects it by default (the doctype stays in the verbatim prolog on re-emit).
    let opts = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(source, opts)
        .map_err(|e| format!("could not parse SVG: {e}"))?;
    let root_el = doc.root_element();
    if root_el.tag_name().name() != "svg" {
        return Err("no <svg> root element found".to_string());
    }
    let r = root_el.range();
    Ok(Tree {
        prolog: source[..r.start].to_string(),
        root: build(root_el, source),
        epilog: source[r.end..].to_string(),
    })
}

/// Regenerate an element's open tag from its parsed tag + attributes (used when `edited`).
fn regen_open(tag: &str, attrs: &[(String, String)], self_closing: bool) -> String {
    let a: String = attrs
        .iter()
        .map(|(k, v)| format!(" {k}=\"{}\"", escape_attr(v)))
        .collect();
    if self_closing {
        format!("<{tag}{a}/>")
    } else {
        format!("<{tag}{a}>")
    }
}

/// Insert `display="none"` into an open tag (before its closing `>` / `/>`), unless it already
/// carries a `display`. Keeps the rest of the tag verbatim.
fn with_display_none(open: &str) -> String {
    if open.contains("display=") {
        return open.to_string();
    }
    let cut = if let Some(i) = open.rfind("/>") {
        i
    } else if let Some(i) = open.rfind('>') {
        i
    } else {
        return open.to_string();
    };
    format!(
        "{} display=\"none\"{}",
        open[..cut].trim_end(),
        &open[cut..]
    )
}

/// Read an element node's presentation style (the `STYLE_KEYS` attrs) into a map — the paint an
/// operand contributes to a baked/rendered boolean result.
fn node_style(attrs: &[(String, String)]) -> IndexMap<String, String> {
    let mut style = IndexMap::new();
    for key in STYLE_KEYS {
        if let Some(v) = attr(attrs, key) {
            style.insert(key.to_string(), v.to_string());
        }
    }
    style
}

/// Turn a boolean group's element children into operand `PathElement`s (skipping hidden ones and
/// non-shape/opaque nodes) — the live inputs a boolean is computed from.
fn node_operands(children: &[Node]) -> Vec<PathElement> {
    children
        .iter()
        .filter_map(|c| match c {
            Node::Element {
                tag,
                attrs,
                hidden: false,
                ..
            } => shape_subpaths(tag, attrs).map(|subpaths| PathElement {
                id: String::new(),
                uid: String::new(),
                index: 0,
                original_d: String::new(),
                subpaths,
                edited: false,
                added: true,
                attributes: Some(node_style(attrs)),
                style_override: None,
                original_tag: None,
                deleted: false,
                renamed: false,
                hidden: false,
                locked: false,
                box_angle: 0.0,
            }),
            _ => None,
        })
        .collect()
}

/// Compute a live-boolean group's baked `<path .../>` from its operand children. `None` when the
/// boolean can't be formed (< 2 operands or empty geometry) so the caller emits the operands.
fn baked_boolean(children: &[Node], op: &str, precision: usize) -> Option<String> {
    let operands = node_operands(children);
    if operands.len() < 2 {
        return None;
    }
    let refs: Vec<&PathElement> = operands.iter().collect();
    let subpaths = crate::model::booleans::boolean(op, &refs)?;
    if subpaths.is_empty() {
        return None;
    }
    // Subject paint = the first operand that actually fills (so a filled shape + a stroke-only
    // cutter keeps the fill), else the first operand.
    let subject = operands
        .iter()
        .find(|p| {
            p.attributes
                .as_ref()
                .and_then(|a| a.get("fill"))
                .map(|f| f != "none")
                .unwrap_or(true)
        })
        .or_else(|| operands.first());
    let style: String = subject
        .and_then(|p| p.attributes.as_ref())
        .map(|a| a.iter().map(|(k, v)| format!(" {k}=\"{v}\"")).collect())
        .unwrap_or_default();
    Some(format!(
        "<path d=\"{}\"{} />",
        path_to_d_prec(&subpaths, precision),
        style
    ))
}

fn emit_prec(node: &Node, out: &mut String, precision: usize) {
    match node {
        Node::Text(s) | Node::Comment(s) | Node::Other(s) => out.push_str(s),
        Node::Element {
            tag,
            attrs,
            original_open,
            original_close,
            children,
            edited,
            hidden,
            boolean_op,
            uid: _,
            added: _,
        } => {
            let open = if *edited {
                regen_open(tag, attrs, original_close.is_empty())
            } else {
                original_open.clone()
            };
            out.push_str(&if *hidden {
                with_display_none(&open)
            } else {
                open
            });
            // A live-boolean `<g>` bakes to ONE computed `<path>` — SVG can't express the live op,
            // so export renders correctly everywhere; the liveness lives in nib's model. Falls back
            // to emitting the operands if the boolean can't be formed (< 2 operands / empty).
            match boolean_op
                .as_deref()
                .and_then(|op| baked_boolean(children, op, precision))
            {
                Some(baked) => {
                    out.push_str("\n    ");
                    out.push_str(&baked);
                    out.push('\n');
                }
                None => {
                    for c in children {
                        emit_prec(c, out, precision);
                    }
                }
            }
            out.push_str(original_close);
        }
    }
}

/// Re-emit the tree to SVG text. Unedited nodes emit verbatim (byte-for-byte); edited elements
/// regenerate their open tag from `tag` + `attrs`. Baked booleans + drawn geometry use precision 3.
pub fn serialize_tree(tree: &Tree) -> String {
    serialize_tree_prec(tree, 3)
}

/// Re-emit the tree at a chosen numeric precision (for regenerated `d`/baked-boolean geometry).
pub fn serialize_tree_prec(tree: &Tree, precision: usize) -> String {
    let mut out = String::with_capacity(tree.prolog.len() + tree.epilog.len() + 256);
    out.push_str(&tree.prolog);
    emit_prec(&tree.root, &mut out, precision);
    out.push_str(&tree.epilog);
    out
}

/// Is this text node pure inter-element whitespace (the source's indentation)? Such nodes are the
/// only thing the pretty emitter drops — anything with content is significant.
fn is_blank_text(node: &Node) -> bool {
    matches!(node, Node::Text(s) if s.trim().is_empty())
}

/// A node reconciliation blanked out (a deleted path): empty tags, no children, not edited. It
/// emits nothing either way; the pretty emitter must not give it a line of its own.
fn is_blanked(node: &Node) -> bool {
    matches!(
        node,
        Node::Element {
            original_open,
            original_close,
            children,
            edited: false,
            ..
        } if original_open.is_empty() && original_close.is_empty() && children.is_empty()
    )
}

/// Elements whose inter-child whitespace renders. Inside a label the gap between two `<tspan>`s is
/// a space on screen, so a `<text>` made only of tspans — which has no non-blank text of its own —
/// still can't be re-indented: "in&#160;<tspan>umpio</tspan><tspan>.</tspan>" would read
/// "umpio ." on the next export.
const TEXT_CONTENT: [&str; 3] = ["text", "tspan", "textPath"];

/// Does this element hold **significant** content — a label, non-blank text or opaque/CDATA
/// nodes, or an explicit `xml:space="preserve"`? `<text>`/`<tspan>`/`<title>`/`<style>`/`<script>`
/// do, and re-indenting them would change what renders, so their children emit inline + verbatim.
fn has_inline_content(tag: &str, attrs: &[(String, String)], children: &[Node]) -> bool {
    if TEXT_CONTENT.contains(&tag) || attr(attrs, "xml:space") == Some("preserve") {
        return true;
    }
    children
        .iter()
        .any(|c| matches!(c, Node::Other(_)) || matches!(c, Node::Text(s) if !s.trim().is_empty()))
}

/// Pretty (canonical) emit: one element per line, `indent` per level, dropping the source's
/// inter-element whitespace entirely. Structural edits (delete/group/reorder/move) leave that
/// whitespace stranded — blank lines, jammed-together group children, misindented moved nodes —
/// so the canonical export re-derives it instead of carrying it. Elements with significant
/// content emit their children inline + verbatim so nothing that renders is disturbed.
fn emit_pretty(node: &Node, out: &mut String, precision: usize, depth: usize, indent: &str) {
    match node {
        Node::Text(s) | Node::Other(s) => out.push_str(s),
        Node::Comment(s) => {
            newline_indent(out, depth, indent);
            out.push_str(s.trim());
        }
        Node::Element {
            tag,
            attrs,
            children,
            edited: _,
            hidden,
            boolean_op,
            original_open: _,
            original_close: _,
            uid: _,
            added: _,
        } => {
            // A live-boolean `<g>` bakes to ONE computed `<path>`; otherwise the emittable children
            // are everything but the source's indentation + dropped (deleted) nodes.
            let baked = boolean_op
                .as_deref()
                .and_then(|op| baked_boolean(children, op, precision));
            let inline = baked.is_none() && has_inline_content(tag, attrs, children);
            let kids: Vec<&Node> = match (&baked, inline) {
                (Some(_), _) => Vec::new(),
                (None, true) => children.iter().collect(), // verbatim: keep every byte
                (None, false) => children
                    .iter()
                    .filter(|c| !is_blank_text(c) && !is_blanked(c))
                    .collect(),
            };
            // Self-closing is decided by "is there anything to emit", NOT by the source's shape —
            // that's what makes the output a fixed point (`<g>\n</g>` → `<g/>`, not `<g></g>` then
            // `<g/>` on the next save).
            let empty = baked.is_none() && kids.is_empty();
            let open = regen_open(tag, attrs, empty);
            newline_indent(out, depth, indent);
            out.push_str(&if *hidden {
                with_display_none(&open)
            } else {
                open
            });
            if empty {
                return;
            }
            match (baked, inline) {
                // A live boolean's computed `<path>`, alone on its own line.
                (Some(baked), _) => {
                    newline_indent(out, depth + 1, indent);
                    out.push_str(&baked);
                    newline_indent(out, depth, indent);
                }
                // Mixed/text content: emit verbatim, no added whitespace, close on the same line.
                (None, true) => {
                    for c in kids {
                        emit_prec(c, out, precision);
                    }
                }
                (None, false) => {
                    for c in kids {
                        emit_pretty(c, out, precision, depth + 1, indent);
                    }
                    newline_indent(out, depth, indent);
                }
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    }
}

/// Break to a fresh line at `depth` (no leading break at the root, which starts the document).
fn newline_indent(out: &mut String, depth: usize, indent: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    for _ in 0..depth {
        out.push_str(indent);
    }
}

/// The indent the file was written with: the whitespace that starts the root's first child line —
/// two spaces, four, a tab, or nothing when children sit flush with the root. A file nib writes
/// keeps the style it came in, so the first save of a hand-written SVG doesn't re-indent every
/// line. Two spaces for a one-liner, which has no child line to go by.
fn indent_unit(tree: &Tree) -> String {
    let Node::Element { children, .. } = &tree.root else {
        return "  ".to_string();
    };
    children
        .iter()
        .find_map(|c| match c {
            Node::Text(s) => {
                let (_, after) = s.rsplit_once('\n')?;
                let uniform = after.bytes().all(|b| b == b' ') || after.bytes().all(|b| b == b'\t');
                uniform.then(|| after.to_string())
            }
            _ => None,
        })
        .unwrap_or_else(|| "  ".to_string())
}

/// Re-emit the tree **pretty-printed** — the canonical export's formatter (see [`emit_pretty`]),
/// indented as the source was ([`indent_unit`]). Prolog/epilog are trimmed to their own lines and
/// the file ends with exactly one newline.
pub fn serialize_tree_pretty(tree: &Tree, precision: usize) -> String {
    let mut out = String::with_capacity(tree.prolog.len() + tree.epilog.len() + 256);
    let prolog = tree.prolog.trim();
    if !prolog.is_empty() {
        out.push_str(prolog);
    }
    let indent = indent_unit(tree);
    emit_pretty(&tree.root, &mut out, precision, 0, &indent);
    let epilog = tree.epilog.trim();
    if !epilog.is_empty() {
        out.push('\n');
        out.push_str(epilog);
    }
    out.push('\n');
    out
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

// --- text → outlines --------------------------------------------------------------------------

/// Attributes that only mean something while the element still has words. They're dropped when a
/// `<text>` converts to a `<path>`, so the resulting markup says nothing about type-setting a
/// shape that is now pure geometry.
fn is_type_setting_attr(key: &str) -> bool {
    matches!(
        key,
        "x" | "y"
            | "dx"
            | "dy"
            | "rotate"
            | "textLength"
            | "lengthAdjust"
            | "text-anchor"
            | "dominant-baseline"
            | "alignment-baseline"
            | "baseline-shift"
            | "writing-mode"
            | "letter-spacing"
            | "word-spacing"
            | "xml:space"
    ) || key.starts_with("font")
}

/// The font properties in force at a node — SVG inherits these down the tree, so a `<g>` can set
/// the size for a label that declares none.
#[derive(Debug, Clone)]
struct TextProps {
    family: String,
    weight: String,
    style: String,
    size: f64,
    letter_spacing: f64,
    anchor: String,
}

impl TextProps {
    /// The initial values SVG starts from at the root.
    fn root() -> TextProps {
        TextProps {
            family: "sans-serif".to_string(),
            weight: "normal".to_string(),
            style: "normal".to_string(),
            size: 16.0,
            letter_spacing: 0.0,
            anchor: "start".to_string(),
        }
    }

    /// Fold in whatever this element declares, leaving the rest inherited.
    fn inherit(&self, attrs: &[(String, String)]) -> TextProps {
        let style = parse_style_attr(attrs);
        let get = |key: &str| style_or_attr(attrs, &style, key).map(str::to_string);
        let number = |key: &str, fallback: f64| {
            style_or_attr(attrs, &style, key)
                .map(|v| leading_number(v, fallback))
                .unwrap_or(fallback)
        };
        TextProps {
            family: get("font-family").unwrap_or_else(|| self.family.clone()),
            weight: get("font-weight").unwrap_or_else(|| self.weight.clone()),
            style: get("font-style").unwrap_or_else(|| self.style.clone()),
            size: number("font-size", self.size),
            letter_spacing: number("letter-spacing", self.letter_spacing),
            anchor: get("text-anchor").unwrap_or_else(|| self.anchor.clone()),
        }
    }
}

/// One positioned, styled stretch of a label's words. A flat `<text>` is a single run; a label
/// built from `<tspan>`s is one run per tspan, which is how multi-line text arrives from every
/// design tool that exports SVG.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextRun {
    pub text: String,
    /// Where this run starts, when it says so. `None` = continue from the previous run's pen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(rename = "fontSize")]
    pub font_size: f64,
    #[serde(rename = "letterSpacing")]
    pub letter_spacing: f64,
    pub anchor: String,
    /// The font properties in force for *this* run — a tspan may differ from its label.
    pub family: String,
    pub weight: String,
    pub style: String,
}

/// Everything the host needs to pick a font for a label, plus everything the outliner needs to
/// shape it. The host resolves `family`/`weight`/`style` to actual font bytes (installed fonts in
/// the browser, fontdb on the backend); the rest is pure layout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextInfo {
    pub uid: String,
    /// The human-facing label (the SVG `id`), empty when it has none — what a co-author calls it.
    pub name: String,
    pub text: String,
    /// The CSS font-family *list* as authored (e.g. `Inter, Helvetica, sans-serif`) — the host
    /// walks it in order, since only it knows which faces exist.
    pub family: String,
    pub weight: String,
    pub style: String,
    #[serde(rename = "fontSize")]
    pub font_size: f64,
    pub x: f64,
    pub y: f64,
    #[serde(rename = "letterSpacing")]
    pub letter_spacing: f64,
    pub anchor: String,
    /// The label's words as positioned, styled runs — one for a flat `<text>`, one per `<tspan>`
    /// otherwise. This is what gets shaped; the fields above describe the label as a whole (which
    /// font to fetch, what it says) and mirror the first run.
    pub runs: Vec<TextRun>,
}

impl TextInfo {
    /// The layout half of this info — what [`crate::text::outline_runs_d`] shapes.
    pub fn layout(&self) -> Vec<crate::text::RunLayout> {
        self.runs
            .iter()
            .map(|r| crate::text::RunLayout {
                text: r.text.clone(),
                x: r.x,
                y: r.y,
                font_size: r.font_size,
                letter_spacing: r.letter_spacing,
                anchor: crate::text::Anchor::parse(&r.anchor),
            })
            .collect()
    }

    /// Families this label's runs ask for that aren't the label's own — the tspans a single-font
    /// conversion will shape in the wrong typeface, so a caller can say so.
    pub fn foreign_families(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for run in &self.runs {
            if run.text.trim().is_empty() || run.family.eq_ignore_ascii_case(&self.family) {
                continue;
            }
            if !out.iter().any(|f| f.eq_ignore_ascii_case(&run.family)) {
                out.push(run.family.clone());
            }
        }
        out
    }
}

/// Parse an inline `style="font-size:20px;fill:red"` into its declarations.
fn parse_style_attr(attrs: &[(String, String)]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(style) = attr(attrs, "style") else {
        return out;
    };
    for decl in style.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            out.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    out
}

/// A presentation property, inline `style` first (CSS beats the attribute), then the attribute.
fn style_or_attr<'a>(
    attrs: &'a [(String, String)],
    style: &'a HashMap<String, String>,
    key: &str,
) -> Option<&'a str> {
    style
        .get(key)
        .map(String::as_str)
        .or_else(|| attr(attrs, key))
}

/// The leading number of an SVG length (`"20"`, `"20px"`, `"20 30"` → 20); `fallback` for
/// anything relative or keyword-valued (`em`, `larger`, `normal`), which nib doesn't resolve.
fn leading_number(value: &str, fallback: f64) -> f64 {
    let t = value.trim_start();
    let end = t
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
        .unwrap_or(t.len());
    let Ok(n) = t[..end].parse::<f64>() else {
        return fallback;
    };
    // Relative units resolve against the inherited size / viewport, which needs a CSS cascade nib
    // doesn't run — so keep inheriting rather than read "1.5em" as 1.5 user units.
    let unit = t[end..].trim_start();
    if unit.starts_with("em") || unit.starts_with("ex") || unit.starts_with('%') {
        fallback
    } else {
        n
    }
}

/// Read `node` as an outlinable label, given the font properties it inherits. `None` for anything
/// that isn't a `<text>` with words in it.
fn text_info_of(node: &Node, props: &TextProps) -> Option<TextInfo> {
    let Node::Element {
        uid,
        tag,
        attrs,
        children,
        ..
    } = node
    else {
        return None;
    };
    if tag != "text" {
        return None;
    }
    let label_props = props;
    let mut runs = Vec::new();
    collect_runs(children, label_props, attrs, &mut runs);
    if runs.iter().all(|r| r.text.trim().is_empty()) {
        return None; // nothing to outline
    }
    Some(TextInfo {
        uid: uid.clone(),
        name: attr(attrs, "id").unwrap_or_default().to_string(),
        // The whole label as one string — what a human or an LLM calls it, whatever it's built from.
        text: runs.iter().map(|r| r.text.as_str()).collect(),
        family: label_props.family.clone(),
        weight: label_props.weight.clone(),
        style: label_props.style.clone(),
        font_size: label_props.size,
        x: runs.first().and_then(|r| r.x).unwrap_or(0.0),
        y: runs.first().and_then(|r| r.y).unwrap_or(0.0),
        letter_spacing: label_props.letter_spacing,
        anchor: label_props.anchor.clone(),
        runs,
    })
}

/// The `x`/`y` an element positions its text at, if it states one. `None` means "carry on from
/// where the last run ended" — which is what a `<tspan>` with no position does, and the difference
/// between `<text>Hello <tspan>world</tspan></text>` reading as one line or two words stacked.
fn own_position(attrs: &[(String, String)]) -> (Option<f64>, Option<f64>) {
    let style = parse_style_attr(attrs);
    let coord = |key: &str, delta: &str| {
        let base = style_or_attr(attrs, &style, key).map(|v| leading_number(v, 0.0));
        let shift = style_or_attr(attrs, &style, delta)
            .map(|v| leading_number(v, 0.0))
            .unwrap_or(0.0);
        base.map(|b| b + shift)
    };
    (coord("x", "dx"), coord("y", "dy"))
}

/// Flatten a label's children into runs, in document order: each stretch of text with the font
/// properties in force there and whatever position its element states.
///
/// A `<tspan>` is a run of its own because it can move and restyle itself; nested ones flatten the
/// same way, since what matters downstream is the sequence of positioned, styled strings — not how
/// deeply the markup nested them.
fn collect_runs(
    children: &[Node],
    props: &TextProps,
    container_attrs: &[(String, String)],
    out: &mut Vec<TextRun>,
) {
    let (cx, cy) = own_position(container_attrs);
    // The container's own position belongs to whatever text starts inside it.
    let mut pending = (cx, cy);
    for child in children {
        match child {
            Node::Text(text) => {
                out.push(TextRun {
                    text: xml_text(text),
                    x: pending.0.take(),
                    y: pending.1.take(),
                    font_size: props.size,
                    letter_spacing: props.letter_spacing,
                    anchor: props.anchor.clone(),
                    family: props.family.clone(),
                    weight: props.weight.clone(),
                    style: props.style.clone(),
                });
            }
            Node::Element {
                tag,
                attrs,
                children: inner,
                hidden: false,
                ..
            } if tag == "tspan" => {
                collect_runs(inner, &props.inherit(attrs), attrs, out);
                // A positioned tspan consumed the pending start; an unpositioned one advanced the
                // pen, so either way the next sibling text continues from there.
                pending = (None, None);
            }
            // Anything else a `<text>` can hold (a hidden tspan, `<a>`, a comment) contributes no
            // glyphs of its own.
            _ => {}
        }
    }
}

/// Depth-first hunt for `uid`, carrying the inherited font properties down as it goes.
fn find_text_info(node: &Node, uid: &str, inherited: &TextProps) -> Option<TextInfo> {
    let Node::Element {
        uid: node_uid,
        attrs,
        children,
        ..
    } = node
    else {
        return None;
    };
    let props = inherited.inherit(attrs);
    if node_uid == uid {
        return text_info_of(node, &props);
    }
    children.iter().find_map(|c| find_text_info(c, uid, &props))
}

/// Collect every outlinable label in the subtree, in document order.
fn collect_text_infos(node: &Node, inherited: &TextProps, out: &mut Vec<TextInfo>) {
    let Node::Element {
        attrs, children, ..
    } = node
    else {
        return;
    };
    let props = inherited.inherit(attrs);
    if let Some(info) = text_info_of(node, &props) {
        out.push(info);
    }
    for child in children {
        collect_text_infos(child, &props, out);
    }
}

fn collect_paths(node: &Node, out: &mut Vec<PathElement>) {
    let Node::Element {
        uid,
        tag,
        attrs,
        original_open,
        children,
        added,
        ..
    } = node
    else {
        return;
    };
    // A **component definition** is a `<g>` living directly inside a `<defs>` (referenced by
    // `<use>`): descend into those `<g>`s so their shapes project as editable paths — edit the
    // definition once and every `<use>` instance updates. Everything else a `<defs>` holds
    // (gradients/clipPath/mask/filter/symbol/pattern/marker) renders only by reference, so it stays
    // opaque + re-emits verbatim (no phantom rows/paths).
    if tag == "defs" {
        for c in children {
            if matches!(c, Node::Element { tag, .. } if tag == "g") {
                collect_paths(c, out);
            }
        }
        return;
    }
    // Any other def container (or a non-`<g>` in `<defs>`) never projects its inner shapes.
    if DEF_CONTAINERS.contains(&tag.as_str()) {
        return;
    }
    // `<path>` always projects (even an empty `d`, matching the flat parser); the other
    // primitives project only when they have valid geometry (else stay opaque/uneditable).
    let subpaths = if tag == "path" {
        Some(parse_path_d(attr(attrs, "d").unwrap_or("")))
    } else {
        shape_subpaths(tag, attrs)
    };
    if let Some(subpaths) = subpaths {
        let index = out.len();
        // A path keeps the flat parser's `path-N` fallback name; shapes get a friendly
        // `rect-N`/`circle-N`. Explicit `id` attr wins for either.
        let id = attr(attrs, "id")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{tag}-{index}"));
        // A drawn (added) node has no source tag: its `attributes` carry the *whole* style (every
        // non-geometry attr), edited directly by the STYLE panel and regenerated on emit. An
        // imported node keeps only the parsed `STYLE_KEYS` subset (its full tag is preserved
        // verbatim); style edits accumulate in `style_override`.
        let style: IndexMap<String, String> = if *added {
            attrs
                .iter()
                .filter(|(k, _)| k != "id" && k != "d" && !GEOMETRY_ATTRS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        } else {
            node_style(attrs)
        };
        // original_d is the source `d` for a path; shapes have none (their `d` is regenerated
        // on edit via reconcile).
        let original_d = if tag == "path" {
            attr(attrs, "d").unwrap_or("").to_string()
        } else {
            String::new()
        };
        out.push(PathElement {
            id,
            uid: uid.clone(),
            index,
            subpaths,
            attributes: Some(style),
            original_tag: if *added {
                None
            } else {
                Some(original_open.clone())
            },
            original_d,
            edited: false,
            added: *added,
            style_override: None,
            deleted: false,
            renamed: false,
            hidden: false,
            locked: false,
            box_angle: 0.0,
        });
    }
    for c in children {
        collect_paths(c, out);
    }
}

fn set_or_push(attrs: &mut Vec<(String, String)>, key: &str, value: &str) {
    match attrs.iter_mut().find(|(k, _)| k == key) {
        Some((_, v)) => *v = value.to_string(),
        None => attrs.push((key.to_string(), value.to_string())),
    }
}

fn reconcile_node(
    node: &mut Node,
    by_uid: &HashMap<&str, &PathElement>,
    precision: usize,
    regenerate_all: bool,
) {
    let Node::Element {
        uid,
        tag,
        attrs,
        original_open,
        original_close,
        children,
        edited,
        hidden,
        added,
        ..
    } = node
    else {
        return;
    };
    // Canonical export: regenerate every element from its parsed tag+attrs (drop the verbatim span)
    // — a clean, fully-derived copy vs the faithful byte-preserving save. Text nodes still emit
    // verbatim, so whitespace/structure is kept; primitives are kept as primitives via `refit`.
    if regenerate_all {
        *edited = true;
    }
    if let Some(p) = by_uid.get(uid.as_str()) {
        if p.deleted {
            // Drop the element: blank its tags + children so it emits nothing (the flat model
            // soft-deletes; this reflects that in the tree without touching indices).
            original_open.clear();
            original_close.clear();
            children.clear();
            *edited = false;
            return;
        }
        if *added {
            // A drawn node regenerates wholesale from the model: `attributes` is its whole style
            // (+ id if named) and the current geometry `d` (drawn shapes are always `<path>`).
            let mut regen: Vec<(String, String)> = Vec::new();
            if p.renamed {
                regen.push(("id".to_string(), p.id.clone()));
            }
            if let Some(a) = &p.attributes {
                for (k, v) in a {
                    regen.push((k.clone(), v.clone()));
                }
            }
            regen.push(("d".to_string(), path_to_d_prec(&p.subpaths, precision)));
            *attrs = regen;
            *tag = "path".to_string();
            *edited = true;
        } else {
            // Keep the primitive if the edited geometry still fits its form (`refit`); a freeform
            // reshape that broke the form falls to `<path>`. Only an edited shape's geometry is
            // regenerated, canonical export included: an unedited one keeps the `d` and attributes
            // it was written with (its arcs, its relative commands), so a save changes the lines
            // that changed and no others. That's sound because a projected shape's geometry is
            // its own attributes read as written, and every op that moves geometry marks it edited.
            if p.edited {
                if tag == "path" {
                    set_or_push(attrs, "d", &path_to_d_prec(&p.subpaths, precision));
                } else if let Some(geo) = refit(tag, &p.subpaths, precision) {
                    // A move/resize keeps the primitive in form → re-emit it as itself with
                    // updated geometry attrs (a `<rect>` stays a `<rect>`), preserving clean markup.
                    for (k, v) in geo {
                        set_or_push(attrs, &k, &v);
                    }
                } else {
                    // The edit broke the form (e.g. a dragged corner), or we're normalizing →
                    // become a `<path>` (its geometry is the `d`; shape attrs would be dead weight).
                    attrs.retain(|(k, _)| !GEOMETRY_ATTRS.contains(&k.as_str()));
                    *tag = "path".to_string();
                    set_or_push(attrs, "d", &path_to_d_prec(&p.subpaths, precision));
                }
                *edited = true;
            }
            if p.renamed {
                set_or_push(attrs, "id", &p.id);
                *edited = true;
            }
            if let Some(so) = &p.style_override {
                for (k, v) in so {
                    set_or_push(attrs, k, v);
                    *edited = true;
                }
            }
        }
        // Per-path hide (SetPathHidden) exports as `display="none"`, OR'd with any structural hide.
        if p.hidden {
            *hidden = true;
        }
    }
    for c in children {
        reconcile_node(c, by_uid, precision, regenerate_all);
    }
}

impl Tree {
    /// The root `<svg>`'s children as UI render nodes — what the canvas draws declaratively (the
    /// svg element itself is the canvas's own viewport, so only its children are rendered).
    pub fn render_children(&self) -> Vec<RenderNode> {
        match &self.root {
            Node::Element { children, .. } => children.iter().filter_map(to_render).collect(),
            _ => Vec::new(),
        }
    }

    /// The root `<svg>`'s presentation attributes: what its children inherit (`fill="none"`, a
    /// shared `stroke` or font) or what applies to all of them (`opacity`, `filter`). The canvas
    /// draws only the children, inside an `<svg>` of its own, so it re-applies these to the group
    /// that stands in for the root; without them a logo whose outlines rely on a root
    /// `fill="none"` paints every outline solid black. Viewport attributes (`viewBox`, `width`,
    /// `xmlns`, …) are the canvas's business and stay out, as does anything not on the list.
    pub fn root_presentation(&self) -> IndexMap<String, String> {
        match &self.root {
            Node::Element { attrs, .. } => attrs
                .iter()
                .filter(|(k, _)| ROOT_PRESENTATION.contains(&k.as_str()))
                .cloned()
                .collect(),
            _ => IndexMap::new(),
        }
    }

    /// Project the flat `<path>` view the editor/frontend runs on out of the tree, in document
    /// order — the bridge that lets the `Editor` be tree-backed while the paths UI keeps working.
    /// Every editable shape element (`path`/`rect`/`circle`/… via `shape_subpaths`) becomes a
    /// `PathElement` carrying its node `uid`; non-editable elements stay opaque tree nodes.
    pub fn project_paths(&self) -> Vec<PathElement> {
        let mut out = Vec::new();
        collect_paths(&self.root, &mut out);
        out
    }

    /// Write the flat paths view's edits back onto the tree, matched to nodes by stable `uid`
    /// (robust to reorder/grouping): an edited path/shape regenerates its `d` (a shape converts to
    /// `<path>`), renamed → `id`, style overrides → attrs, deleted → dropped — each marking only
    /// that node edited so siblings stay verbatim. The return direction of `project_paths`; drawn
    /// (added) paths have no `uid`/node and are appended separately on export.
    pub fn reconcile_paths(&mut self, paths: &[PathElement], precision: usize) {
        self.reconcile_paths_opt(paths, precision, false);
    }

    /// Like [`reconcile_paths`], but `regenerate_all` re-emits every node canonically (drops the
    /// verbatim spans) — the canonical export. `false` = faithful (only edited nodes regenerate).
    pub fn reconcile_paths_opt(
        &mut self,
        paths: &[PathElement],
        precision: usize,
        regenerate_all: bool,
    ) {
        let by_uid: HashMap<&str, &PathElement> = paths
            .iter()
            .filter(|p| !p.uid.is_empty())
            .map(|p| (p.uid.as_str(), p))
            .collect();
        reconcile_node(&mut self.root, &by_uid, precision, regenerate_all);
    }

    /// Show/hide the element with stable id `uid` (structural op). Returns whether it was found.
    pub fn set_hidden(&mut self, uid: &str, hidden: bool) -> bool {
        self.root
            .find_by_uid_mut(uid)
            .map(|n| n.set_hidden(hidden))
            .unwrap_or(false)
    }

    /// Wrap the elements `uids` (which must share one parent) in a new `<g uid id="name">` at the
    /// first member's position. Returns false if they aren't all siblings under one node.
    pub fn group(&mut self, uids: &[String], new_uid: &str, name: &str) -> bool {
        group_in(&mut self.root, uids, new_uid, name)
    }

    /// Dissolve the group `uid`, splicing its children into its parent in place. What the group
    /// gave them goes onto each child (see [`push_down`]), so nothing moves or changes colour.
    /// `None` if the uid isn't an element below the root.
    pub fn ungroup(&mut self, uid: &str) -> Option<Dissolved> {
        ungroup_in(&mut self.root, uid)
    }

    /// Copy the element `uid` and its whole subtree to directly after it: one step above it, in the
    /// same parent. The copy is `new_uid`, and its descendants' uids derive from it in document
    /// order, so a peer replaying the op mints the same ones. Every `id` in the copy goes through
    /// `rename`, since an SVG id names one element. Returns `(source, copy)` uid pairs for every
    /// element copied, or `None` when `uid` is the root or isn't in the tree.
    pub fn duplicate(
        &mut self,
        uid: &str,
        new_uid: &str,
        rename: &mut dyn FnMut(&str) -> String,
    ) -> Option<Vec<(String, String)>> {
        if self.root.uid() == Some(uid) {
            return None;
        }
        let source = find_uid(&self.root, uid)?;
        let mut pairs = Vec::new();
        let mut counter = 0;
        let copy = clone_fresh(
            source,
            new_uid.to_string(),
            new_uid,
            &mut counter,
            rename,
            &mut pairs,
        );
        insert_rel(&mut self.root, uid, copy, "after").ok()?;
        Some(pairs)
    }

    /// Every `id` attribute in the document.
    pub fn ids(&self) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        all_ids(&self.root, &mut out);
        out
    }

    /// Detach the node `uid` and its whole subtree from the tree. Returns whether it was found.
    pub fn remove(&mut self, uid: &str) -> bool {
        remove_node(&mut self.root, uid).is_some()
    }

    /// Swap the node `uid` with its adjacent element sibling — `forward` (toward the end / higher
    /// z) or backward. No-op at the end of the run. Returns whether the node was found.
    pub fn reorder(&mut self, uid: &str, forward: bool) -> bool {
        reorder_in(&mut self.root, uid, forward)
    }

    /// Move the node `uid` to the front (`front: true`, last element among its siblings = top of z)
    /// or the back (first element = bottom) — bring-to-front / send-to-back. Returns whether it
    /// actually moved (false when found but already at that extreme, or not found).
    pub fn reorder_extreme(&mut self, uid: &str, front: bool) -> bool {
        reorder_extreme_in(&mut self.root, uid, front).unwrap_or(false)
    }

    /// Set (`Some`) or remove (`None`) an attribute on the element `uid`, marking it edited so it
    /// regenerates on emit. Returns whether the node was found + changed.
    pub fn set_node_attr(&mut self, uid: &str, key: &str, value: Option<&str>) -> bool {
        match self.root.find_by_uid_mut(uid) {
            Some(Node::Element { attrs, edited, .. }) => {
                match value {
                    Some(v) => match attrs.iter_mut().find(|(k, _)| k == key) {
                        Some((_, val)) => *val = v.to_string(),
                        None => attrs.push((key.to_string(), v.to_string())),
                    },
                    None => {
                        let before = attrs.len();
                        attrs.retain(|(k, _)| k != key);
                        if attrs.len() == before {
                            return false; // nothing to remove
                        }
                    }
                }
                *edited = true;
                true
            }
            _ => false,
        }
    }

    /// Replace a text-bearing element's content with `text` (one child text node) — e.g. editing a
    /// `<text>` label. Marks it edited. Returns whether the node was found.
    pub fn set_node_text(&mut self, uid: &str, text: &str) -> bool {
        match self.root.find_by_uid_mut(uid) {
            Some(Node::Element {
                tag,
                children,
                edited,
                original_close,
                ..
            }) => {
                // A self-closing element (no close tag) needs a real open/close pair to hold text,
                // else the regenerated open would be `<tag/>` and the child would fall outside it.
                if original_close.is_empty() {
                    *original_close = format!("</{tag}>");
                }
                *children = vec![Node::Text(escape_text(text))];
                *edited = true;
                true
            }
            _ => false,
        }
    }

    /// Resolve everything needed to outline the `<text>` node `uid`: its words plus the font
    /// properties in force there, each inherited down the ancestor chain the way SVG inherits them
    /// (a `font-size` on an enclosing `<g>` governs a label that sets none) and with an inline
    /// `style="…"` winning over the presentation attribute, as CSS does.
    ///
    /// `None` for a missing node, a non-`<text>` one, or a label with element children: `<tspan>`s
    /// carry their own positions and font properties, and flattening them into one shaped run would
    /// silently move the words.
    pub fn text_info(&self, uid: &str) -> Option<TextInfo> {
        find_text_info(&self.root, uid, &TextProps::root())
    }

    /// Every label in the document that can be outlined, in document order — how a caller that
    /// starts from a *name* ("the title") rather than a uid finds its target, and what an
    /// "outline all text" pass walks.
    pub fn text_infos(&self) -> Vec<TextInfo> {
        let mut out = Vec::new();
        collect_text_infos(&self.root, &TextProps::root(), &mut out);
        out
    }

    /// Replace the `<text>` node `uid` with a `<path d=…>` carrying its outlined glyphs — the
    /// destructive half of "convert to outlines". Presentation (fill/stroke/opacity/transform/
    /// class/id) rides along so the shape looks identical; the type-setting attributes go, since
    /// there are no words left to set. Returns whether the node was found and converted.
    pub fn text_to_path(&mut self, uid: &str, d: &str) -> bool {
        match self.root.find_by_uid_mut(uid) {
            Some(Node::Element {
                tag,
                attrs,
                children,
                edited,
                original_close,
                ..
            }) if tag == "text" => {
                attrs.retain(|(k, _)| !is_type_setting_attr(k));
                match attrs.iter_mut().find(|(k, _)| k == "d") {
                    Some((_, v)) => *v = d.to_string(),
                    None => attrs.push(("d".to_string(), d.to_string())),
                }
                *tag = "path".to_string();
                // The words were the only children, and a `<path>` holds none — so it emits
                // self-closing, like every other shape nib writes.
                *children = Vec::new();
                *original_close = String::new();
                *edited = true;
                true
            }
            _ => false,
        }
    }

    /// Remove `<linearGradient>`/`<radialGradient>` nodes whose `id` is in `ids` — the model has
    /// adopted them into `doc.gradients` (editable), so they re-emit from there via `inject_defs`;
    /// dropping the source node avoids a duplicate id. A no-op when `ids` is empty, so an unedited
    /// document (nothing adopted) still round-trips byte-for-byte.
    pub fn remove_gradient_defs(&mut self, ids: &std::collections::HashSet<String>) {
        fn is_adopted(n: &Node, ids: &std::collections::HashSet<String>) -> bool {
            matches!(n, Node::Element { tag, attrs, .. }
                if (tag == "linearGradient" || tag == "radialGradient")
                    && attrs.iter().any(|(k, v)| k == "id" && ids.contains(v)))
        }
        fn walk(node: &mut Node, ids: &std::collections::HashSet<String>) {
            if let Node::Element { children, .. } = node {
                children.retain(|c| !is_adopted(c, ids));
                for c in children.iter_mut() {
                    walk(c, ids);
                }
            }
        }
        if !ids.is_empty() {
            walk(&mut self.root, ids);
        }
    }

    /// Move the node `uid` relative to `ref_uid`: `"before"`/`"after"` places it as a sibling in
    /// `ref_uid`'s parent (reparenting across levels); `"inside"` appends it into `ref_uid`'s
    /// children (drop onto a group). No-op if the target is the node itself, missing, or a
    /// descendant of the moved node (would create a cycle). The drag-drop reorder op.
    pub fn move_node(&mut self, uid: &str, ref_uid: &str, position: &str) -> bool {
        if uid == ref_uid {
            return false;
        }
        // Validate before mutating: `uid` exists, `ref_uid` exists + isn't inside `uid` (cycle).
        match find_uid(&self.root, uid) {
            Some(n) if !contains_uid(n, ref_uid) => {}
            _ => return false,
        }
        if find_uid(&self.root, ref_uid).is_none() {
            return false;
        }
        let Some(node) = remove_node(&mut self.root, uid) else {
            return false;
        };
        insert_rel(&mut self.root, ref_uid, node, position).is_ok()
    }

    /// Set (`Some`) or clear (`None`) the live-boolean op on the group node `uid`. Returns whether
    /// it was found (any element node can carry the marker; the frontend only sets it on groups).
    pub fn set_boolean(&mut self, uid: &str, op: Option<String>) -> bool {
        match self.root.find_by_uid_mut(uid) {
            Some(Node::Element { boolean_op, .. }) => {
                *boolean_op = op;
                true
            }
            _ => false,
        }
    }

    /// Append a freshly-built drawn node as the last child of the root `<svg>` (top of z-order),
    /// on its own indented line. A childless root (self-closing `<svg/>` or empty `<svg></svg>`,
    /// where the close tag folded into `original_open`) is regenerated into a real open + close so
    /// the appended node lands *inside* the root.
    pub fn append_drawn(&mut self, node: Node) {
        if let Node::Element {
            tag,
            attrs,
            children,
            original_open,
            original_close,
            edited,
            ..
        } = &mut self.root
        {
            if original_close.is_empty() {
                *original_open = regen_open(tag, attrs, false);
                *original_close = format!("</{tag}>");
                *edited = true;
            }
            children.push(Node::Text("\n  ".to_string()));
            children.push(node);
        }
    }

    /// Create a **component**: lift the sibling `members` out of their shared parent into a new
    /// `<g id=name>` (uid `comp_uid`) placed inside the document's `<defs>` (created with `defs_uid`
    /// if none exists), and drop a `<use href="#name">` (uid `use_uid`) where they were. Returns
    /// false if `members` aren't co-siblings, `name` is blank, or `name` collides with an existing id.
    pub fn make_component(
        &mut self,
        members: &[String],
        comp_uid: &str,
        use_uid: &str,
        defs_uid: &str,
        name: &str,
    ) -> bool {
        if name.trim().is_empty() {
            return false;
        }
        let mut ids = std::collections::HashSet::new();
        all_ids(&self.root, &mut ids);
        if ids.contains(name) {
            return false; // the `<use href="#name">` target must be unique
        }
        let use_node = make_element_node(
            use_uid,
            "use",
            vec![("href".to_string(), format!("#{name}"))],
            Vec::new(),
        );
        let grabbed = match lift_into(&mut self.root, members, use_node) {
            Ok(g) => g,
            Err(_) => return false, // members weren't all co-siblings → nothing moved
        };
        let g = make_element_node(
            comp_uid,
            "g",
            vec![("id".to_string(), name.to_string())],
            grabbed,
        );
        append_into_defs(&mut self.root, defs_uid, g);
        true
    }

    /// Append a `<use>` instance (uid `uid`) with `attributes` (typically `href` + `x`/`y`) as the
    /// last child of the root `<svg>` — a new instance of a component, at the top of z-order.
    pub fn append_instance(&mut self, uid: &str, attributes: &IndexMap<String, String>) {
        let attrs: Vec<(String, String)> = attributes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.append_drawn(make_element_node(uid, "use", attrs, Vec::new()));
    }

    /// Append a `<text ...>content</text>` element as the last root child (top of z) — the text
    /// tool + MCP add-text. `attributes` carries x/y + font-size/fill; the content is one text child.
    pub fn append_text(&mut self, uid: &str, attributes: &IndexMap<String, String>, text: &str) {
        let attrs: Vec<(String, String)> = attributes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.append_drawn(make_element_node(
            uid,
            "text",
            attrs,
            vec![Node::Text(escape_text(text))],
        ));
    }

    /// Rename the component `<g uid>`: set its `id` to `name` AND rewrite every `<use>` whose `href`
    /// pointed at the old id — `<use>` is id-coupled, so a plain attr edit would dangle instances.
    /// Returns false if the uid isn't a component, `name` is blank, or collides with another id.
    pub fn rename_component(&mut self, uid: &str, name: &str) -> bool {
        if name.trim().is_empty() {
            return false;
        }
        let old = match self.root.find_by_uid_mut(uid) {
            Some(Node::Element { attrs, .. }) => attr(attrs, "id").map(str::to_string),
            _ => return false,
        };
        let Some(old) = old else { return false };
        if old == name {
            return true;
        }
        let mut ids = std::collections::HashSet::new();
        all_ids(&self.root, &mut ids);
        if ids.contains(name) {
            return false;
        }
        if let Some(Node::Element { attrs, edited, .. }) = self.root.find_by_uid_mut(uid) {
            for (k, v) in attrs.iter_mut() {
                if k == "id" {
                    *v = name.to_string();
                }
            }
            *edited = true;
        }
        rewrite_hrefs(&mut self.root, &old, name);
        true
    }

    /// Bake one `<use>` instance (`uid`) into an independent, editable copy: replace it with a `<g>`
    /// (`g_uid`) wrapping deep clones of the referenced component's shapes (fresh, deterministic uids
    /// derived from `g_uid`), carrying the instance's `transform` + `x`/`y` composed onto the group so
    /// the copy lands where the instance was. The definition is left intact (other instances keep
    /// tracking it). Returns false if `uid` isn't a `<use>`, its href doesn't resolve to a component
    /// `<g>`, or that component is empty.
    pub fn detach_instance(&mut self, uid: &str, g_uid: &str) -> bool {
        // Read the instance's placement as owned values (so the immutable borrow ends before mutation).
        let (name, x, y, transform) = {
            let Some(Node::Element { tag, attrs, .. }) = find_uid(&self.root, uid) else {
                return false;
            };
            if tag != "use" {
                return false;
            }
            let Some(href) = attr(attrs, "href").or_else(|| attr(attrs, "xlink:href")) else {
                return false;
            };
            (
                href.trim_start_matches('#').to_string(),
                attr(attrs, "x").map(str::to_string),
                attr(attrs, "y").map(str::to_string),
                attr(attrs, "transform").map(str::to_string),
            )
        };
        // Deep-clone the component definition's element children with fresh deterministic uids.
        let cloned: Vec<Node> = {
            let Some(children) = component_children(&self.root, &name) else {
                return false;
            };
            let mut counter = 0usize;
            children
                .iter()
                .filter_map(|c| clone_reid(c, g_uid, &mut counter))
                .collect()
        };
        if cloned.is_empty() {
            return false;
        }
        // Compose the instance transform: `<use transform=T x y>` renders T then translate(x,y), so
        // the wrapper group gets `T translate(x y)` (outermost-first).
        let mut t = transform.unwrap_or_default();
        let dx = x.as_deref().unwrap_or("0");
        let dy = y.as_deref().unwrap_or("0");
        if dx != "0" || dy != "0" {
            if !t.is_empty() {
                t.push(' ');
            }
            t.push_str(&format!("translate({dx} {dy})"));
        }
        let attrs = if t.is_empty() {
            Vec::new()
        } else {
            vec![("transform".to_string(), t)]
        };
        let g = make_element_node(g_uid, "g", attrs, cloned);
        replace_node(&mut self.root, uid, g).is_ok()
    }

    /// Delete a component: remove its definition `<g uid>` AND cascade-remove every `<use>` instance
    /// that referenced it (`<use>` is id-coupled, so an orphaned instance would paint nothing).
    /// Returns false if `uid` isn't an element with an `id` (i.e. not a component definition group).
    pub fn delete_component(&mut self, uid: &str) -> bool {
        let name = match find_uid(&self.root, uid) {
            Some(Node::Element { tag, attrs, .. }) if tag == "g" => {
                attr(attrs, "id").map(str::to_string)
            }
            _ => return false,
        };
        let Some(name) = name else {
            return false;
        };
        if remove_node(&mut self.root, uid).is_none() {
            return false;
        }
        remove_uses_of(&mut self.root, &name);
        true
    }

    /// Canonical-export back-compat: mirror each `<use>`'s `href` to `xlink:href` and declare
    /// `xmlns:xlink` on the root if any `<use>` needs it. Old Illustrator only resolves the xlink
    /// form of `<use>`; modern renderers use bare `href`, so this only *adds* compatibility (nib
    /// authors `href`). Idempotent — a `<use>` that already carries `xlink:href` is left alone, and
    /// the root decl is inserted right after `xmlns` (where a re-parse re-captures it) so canonical
    /// export stays a fixed point.
    pub fn add_use_xlink_compat(&mut self) {
        fn walk(node: &mut Node, any: &mut bool) {
            if let Node::Element {
                tag,
                attrs,
                children,
                edited,
                ..
            } = node
            {
                if tag == "use" {
                    let href = attrs
                        .iter()
                        .find(|(k, _)| k == "href")
                        .map(|(_, v)| v.clone());
                    let has_xlink = attrs.iter().any(|(k, _)| k == "xlink:href");
                    if let (Some(h), false) = (href, has_xlink) {
                        attrs.push(("xlink:href".to_string(), h));
                        *edited = true;
                        *any = true;
                    }
                }
                for c in children {
                    walk(c, any);
                }
            }
        }
        let mut any = false;
        walk(&mut self.root, &mut any);
        if any
            && let Node::Element { attrs, edited, .. } = &mut self.root
            && !attrs.iter().any(|(k, _)| k == "xmlns:xlink")
        {
            let pos = attrs
                .iter()
                .position(|(k, _)| k == "xmlns")
                .map_or(0, |i| i + 1);
            attrs.insert(
                pos,
                (
                    "xmlns:xlink".to_string(),
                    "http://www.w3.org/1999/xlink".to_string(),
                ),
            );
            *edited = true;
        }
    }

    /// Build (or replace) a drop-shadow `<filter id>` — an `feDropShadow` — in a `<defs>`, so a path
    /// can reference it via `filter="url(#id)"`. Re-applying with the same `id` replaces the def
    /// (no pile-up). A generous filter region keeps the blurred/offset shadow from clipping.
    #[allow(clippy::too_many_arguments)]
    pub fn set_drop_shadow_filter(
        &mut self,
        id: &str,
        uid: &str,
        dx: f64,
        dy: f64,
        blur: f64,
        color: &str,
        opacity: f64,
    ) {
        remove_filter_by_id(&mut self.root, id);
        let fmt = |n: f64| {
            let s = format!("{n:.3}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            if s.is_empty() || s == "-0" {
                "0".to_string()
            } else {
                s.to_string()
            }
        };
        let fe = make_element_node(
            &format!("{uid}-fe"),
            "feDropShadow",
            vec![
                ("dx".to_string(), fmt(dx)),
                ("dy".to_string(), fmt(dy)),
                ("stdDeviation".to_string(), fmt(blur)),
                ("flood-color".to_string(), color.to_string()),
                ("flood-opacity".to_string(), fmt(opacity)),
            ],
            Vec::new(),
        );
        let filter = make_element_node(
            uid,
            "filter",
            vec![
                ("id".to_string(), id.to_string()),
                ("x".to_string(), "-40%".to_string()),
                ("y".to_string(), "-40%".to_string()),
                ("width".to_string(), "180%".to_string()),
                ("height".to_string(), "180%".to_string()),
            ],
            vec![fe],
        );
        append_into_defs(&mut self.root, &format!("{uid}-defs"), filter);
    }

    /// A fresh globally-unique uid for a drawn node/group created without a caller-supplied one
    /// (standalone/local use). Sync producers instead carry the uid in the op so all clients agree;
    /// this is the fallback when none is given. UUID-backed, so no scan for collisions is needed.
    pub fn fresh_uid(&self) -> String {
        new_id()
    }
}

/// Build a drawn `<path>` node from its style `attributes` + geometry `d`. `edited: true` +
/// `added: true` so it always regenerates on emit and projects with `added`; no verbatim source.
pub fn make_path_node(uid: &str, attributes: &IndexMap<String, String>, d: &str) -> Node {
    let mut attrs: Vec<(String, String)> = attributes
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    attrs.push(("d".to_string(), d.to_string()));
    Node::Element {
        uid: uid.to_string(),
        tag: "path".to_string(),
        attrs,
        original_open: String::new(),
        original_close: String::new(),
        children: Vec::new(),
        edited: true,
        hidden: false,
        added: true,
        boolean_op: None,
    }
}

/// Build a drawn element node of ANY tag (`<use>`, `<g>`, `<defs>`, …) from attrs + children — the
/// general constructor beside `make_path_node` (which is `<path>`-only). `edited + added` so it has
/// no verbatim source and regenerates on emit; the open/close tags derive from whether it has
/// children (a childless node like `<use/>` self-closes).
pub fn make_element_node(
    uid: &str,
    tag: &str,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
) -> Node {
    let self_closing = children.is_empty();
    Node::Element {
        uid: uid.to_string(),
        tag: tag.to_string(),
        original_open: regen_open(tag, &attrs, self_closing),
        original_close: if self_closing {
            String::new()
        } else {
            format!("</{tag}>")
        },
        attrs,
        children,
        edited: true,
        hidden: false,
        added: true,
        boolean_op: None,
    }
}

/// Every `id` attribute anywhere in the tree — components must not collide with an existing id (the
/// `<use href="#id">` reference target), and the reserved `nib-` prefix is off-limits (the canvas
/// injects `nib-grid`/gradient ids into the same live `<svg>`).
fn all_ids(node: &Node, out: &mut std::collections::HashSet<String>) {
    if let Node::Element {
        attrs, children, ..
    } = node
    {
        if let Some(id) = attr(attrs, "id") {
            out.insert(id.to_string());
        }
        for c in children {
            all_ids(c, out);
        }
    }
}

/// Depth-first immutable lookup by uid.
fn find_uid<'a>(node: &'a Node, uid: &str) -> Option<&'a Node> {
    if node.uid() == Some(uid) {
        return Some(node);
    }
    if let Node::Element { children, .. } = node {
        for c in children {
            if let Some(n) = find_uid(c, uid) {
                return Some(n);
            }
        }
    }
    None
}

/// Whether `uid` is `node` or anywhere in its subtree (cycle guard for moves).
fn contains_uid(node: &Node, uid: &str) -> bool {
    match node {
        Node::Element {
            uid: u, children, ..
        } => u == uid || children.iter().any(|c| contains_uid(c, uid)),
        _ => false,
    }
}

/// Detach + return the node `uid` from wherever it sits in the tree.
fn remove_node(node: &mut Node, uid: &str) -> Option<Node> {
    if let Node::Element { children, .. } = node {
        if let Some(i) = children.iter().position(|c| c.uid() == Some(uid)) {
            return Some(children.remove(i));
        }
        for c in children.iter_mut() {
            if let Some(n) = remove_node(c, uid) {
                return Some(n);
            }
        }
    }
    None
}

/// Replace the element with `uid` by `new`, in place (same slot). `Err(new)` bubbles the node back if
/// `uid` isn't in this subtree, so a sibling can take it (mirrors `insert_rel`'s carry).
// The big `Err` is the point: it carries the node's *ownership* back up the recursion, it isn't an
// error payload. Boxing it would allocate on every miss along the walk.
#[allow(clippy::result_large_err)]
fn replace_node(node: &mut Node, uid: &str, new: Node) -> Result<(), Node> {
    let Node::Element { children, .. } = node else {
        return Err(new);
    };
    if let Some(i) = children.iter().position(|c| c.uid() == Some(uid)) {
        children[i] = new;
        return Ok(());
    }
    let mut carry = new;
    for c in children.iter_mut() {
        match replace_node(c, uid, carry) {
            Ok(()) => return Ok(()),
            Err(n) => carry = n,
        }
    }
    Err(carry)
}

/// The element children of the component `<g id=name>` (its shape definitions), if it exists.
fn component_children<'a>(node: &'a Node, name: &str) -> Option<&'a Vec<Node>> {
    if let Node::Element {
        tag,
        attrs,
        children,
        ..
    } = node
    {
        if tag == "g" && attr(attrs, "id") == Some(name) {
            return Some(children);
        }
        for c in children {
            if let Some(found) = component_children(c, name) {
                return Some(found);
            }
        }
    }
    None
}

/// Deep-clone an element subtree for a **detach/bake**: every element gets a fresh deterministic uid
/// (`{base}-{n}` in document pre-order — so all clients derive identical ids without carrying each)
/// and a regenerated verbatim span. Left **unedited + not-added** on purpose: a baked primitive
/// then stays a primitive (`refit` keeps `<rect>`/`<circle>`/… in canonical export; byte-preserving
/// re-emits the verbatim span) rather than degrading to `<path>` — matching the "primitives kept"
/// cornerstone. It still projects as independent editable geometry (imported shapes project by tag,
/// not by `added`). Whitespace/comment text is dropped — serialization re-indents. `None` for
/// non-element nodes.
fn clone_reid(node: &Node, base: &str, counter: &mut usize) -> Option<Node> {
    let Node::Element {
        tag,
        attrs,
        children,
        hidden,
        boolean_op,
        ..
    } = node
    else {
        return None;
    };
    let uid = format!("{base}-{}", *counter);
    *counter += 1;
    let kids: Vec<Node> = children
        .iter()
        .filter_map(|c| clone_reid(c, base, counter))
        .collect();
    let self_closing = kids.is_empty();
    Some(Node::Element {
        uid,
        tag: tag.clone(),
        original_open: regen_open(tag, attrs, self_closing),
        original_close: if self_closing {
            String::new()
        } else {
            format!("</{tag}>")
        },
        attrs: attrs.clone(),
        children: kids,
        edited: false,
        hidden: *hidden,
        added: false,
        boolean_op: boolean_op.clone(),
    })
}

/// Remove every `<use>` instance referencing `name` (as `#name` or `name`) — the cascade half of a
/// component delete (the definition `<g>` is removed by its uid separately).
fn remove_uses_of(node: &mut Node, name: &str) {
    if let Node::Element { children, .. } = node {
        children.retain(|c| {
            !matches!(c, Node::Element { tag, attrs, .. }
                if tag == "use" && href_name(attrs).as_deref() == Some(name))
        });
        for c in children.iter_mut() {
            remove_uses_of(c, name);
        }
    }
}

/// Remove any `<filter>` with the given `id` from every `<defs>` — so re-applying a drop shadow
/// replaces its def instead of piling duplicates up.
fn remove_filter_by_id(node: &mut Node, id: &str) {
    if let Node::Element { children, .. } = node {
        children.retain(|c| {
            !matches!(c, Node::Element { tag, attrs, .. }
                if tag == "filter" && attr(attrs, "id") == Some(id))
        });
        for c in children.iter_mut() {
            remove_filter_by_id(c, id);
        }
    }
}

/// The component name a `<use>`'s `href`/`xlink:href` targets, with any leading `#` stripped.
fn href_name(attrs: &[(String, String)]) -> Option<String> {
    attr(attrs, "href")
        .or_else(|| attr(attrs, "xlink:href"))
        .map(|h| h.trim_start_matches('#').to_string())
}

/// Insert `new` relative to `ref_uid` (`before`/`after` as a sibling, `inside` as a child). Returns
/// `Err(new)` if `ref_uid` isn't in this subtree, bubbling the node back so a sibling can take it.
#[allow(clippy::result_large_err)] // ownership carry, not an error payload — see `replace_node`
fn insert_rel(node: &mut Node, ref_uid: &str, new: Node, pos: &str) -> Result<(), Node> {
    let Node::Element { children, .. } = node else {
        return Err(new);
    };
    if let Some(i) = children.iter().position(|c| c.uid() == Some(ref_uid)) {
        match pos {
            "before" => children.insert(i, new),
            "after" => children.insert(i + 1, new),
            "inside" => match &mut children[i] {
                Node::Element { children: gc, .. } => gc.push(new),
                _ => return Err(new),
            },
            _ => return Err(new),
        }
        return Ok(());
    }
    let mut carry = new;
    for c in children.iter_mut() {
        match insert_rel(c, ref_uid, carry, pos) {
            Ok(()) => return Ok(()),
            Err(n) => carry = n,
        }
    }
    Err(carry)
}

fn reorder_in(node: &mut Node, uid: &str, forward: bool) -> bool {
    if let Node::Element { children, .. } = node {
        if let Some(i) = children.iter().position(|c| c.uid() == Some(uid)) {
            // Adjacent *element* sibling (skipping whitespace text nodes between them).
            let j = if forward {
                (i + 1..children.len()).find(|&k| matches!(children[k], Node::Element { .. }))
            } else {
                (0..i)
                    .rev()
                    .find(|&k| matches!(children[k], Node::Element { .. }))
            };
            if let Some(j) = j {
                children.swap(i, j);
            }
            return true;
        }
        for c in children.iter_mut() {
            if reorder_in(c, uid, forward) {
                return true;
            }
        }
    }
    false
}

/// Move `uid` to the front (last element) or back (first element) of its siblings. `Some(true)` =
/// moved, `Some(false)` = found but already at that extreme, `None` = not in this subtree.
fn reorder_extreme_in(node: &mut Node, uid: &str, front: bool) -> Option<bool> {
    if let Node::Element { children, .. } = node {
        if let Some(i) = children.iter().position(|c| c.uid() == Some(uid)) {
            let at_extreme = if front {
                children
                    .iter()
                    .rposition(|c| matches!(c, Node::Element { .. }))
                    == Some(i)
            } else {
                children
                    .iter()
                    .position(|c| matches!(c, Node::Element { .. }))
                    == Some(i)
            };
            if at_extreme {
                return Some(false);
            }
            let n = children.remove(i);
            if front {
                children.push(n); // last child = top of z among siblings
            } else {
                let at = children
                    .iter()
                    .position(|c| matches!(c, Node::Element { .. }))
                    .unwrap_or(0);
                children.insert(at, n);
            }
            return Some(true);
        }
        for c in children.iter_mut() {
            if let Some(moved) = reorder_extreme_in(c, uid, front) {
                return Some(moved);
            }
        }
    }
    None
}

/// Lift the sibling `members` out of their shared parent (like `group_in`), inserting `replacement`
/// at the first member's slot, and return the grabbed member nodes (order preserved). `Err` carries
/// `replacement` back if the members aren't all direct children of one node (so a sibling can retry).
#[allow(clippy::result_large_err)] // ownership carry, not an error payload — see `replace_node`
fn lift_into(node: &mut Node, members: &[String], replacement: Node) -> Result<Vec<Node>, Node> {
    if let Node::Element { children, .. } = node {
        let positions: Vec<usize> = children
            .iter()
            .enumerate()
            .filter(|(_, c)| c.uid().is_some_and(|u| members.iter().any(|x| x == u)))
            .map(|(i, _)| i)
            .collect();
        if !members.is_empty() && positions.len() == members.len() {
            let at = positions[0];
            let mut grabbed: Vec<Node> = positions
                .iter()
                .rev()
                .map(|&i| children.remove(i))
                .collect();
            grabbed.reverse();
            children.insert(at.min(children.len()), replacement);
            return Ok(grabbed);
        }
        let mut carry = replacement;
        for c in children.iter_mut() {
            match lift_into(c, members, carry) {
                Ok(g) => return Ok(g),
                Err(n) => carry = n,
            }
        }
        return Err(carry);
    }
    Err(replacement)
}

/// Append `child` into the document's `<defs>` — the first `<defs>` child of the root, created (with
/// `defs_uid`) as the root's first element child if none exists. A self-closing `<defs/>` is
/// regenerated into an open/close pair so the child lands inside it.
fn append_into_defs(root: &mut Node, defs_uid: &str, child: Node) {
    let Node::Element { children, .. } = root else {
        return;
    };
    match children
        .iter()
        .position(|c| matches!(c, Node::Element { tag, .. } if tag == "defs"))
    {
        Some(i) => {
            if let Node::Element {
                tag,
                attrs,
                children: dc,
                original_open,
                original_close,
                edited,
                ..
            } = &mut children[i]
            {
                if original_close.is_empty() {
                    *original_open = regen_open(tag, attrs, false);
                    *original_close = format!("</{tag}>");
                    *edited = true;
                }
                dc.push(Node::Text("\n    ".to_string()));
                dc.push(child);
            }
        }
        None => {
            // No <defs> yet: create one holding the child, as the root's first element child.
            let defs = make_element_node(defs_uid, "defs", Vec::new(), vec![child]);
            let at = children
                .iter()
                .position(|c| matches!(c, Node::Element { .. }))
                .unwrap_or(0);
            children.insert(at, defs);
            children.insert(at + 1, Node::Text("\n  ".to_string()));
        }
    }
}

/// Rewrite every `<use>` whose `href` referenced `old` (as `#old` or `old`) to `#new`, marking each
/// edited — keeps instances pointing at a renamed component.
fn rewrite_hrefs(node: &mut Node, old: &str, new: &str) {
    if let Node::Element {
        tag,
        attrs,
        children,
        edited,
        ..
    } = node
    {
        if tag == "use" {
            for (k, v) in attrs.iter_mut() {
                if (k == "href" || k == "xlink:href") && (v == &format!("#{old}") || v == old) {
                    *v = format!("#{new}");
                    *edited = true;
                }
            }
        }
        for c in children {
            rewrite_hrefs(c, old, new);
        }
    }
}

fn group_in(node: &mut Node, uids: &[String], new_uid: &str, name: &str) -> bool {
    if let Node::Element { children, .. } = node {
        let positions: Vec<usize> = children
            .iter()
            .enumerate()
            .filter(|(_, c)| c.uid().is_some_and(|u| uids.iter().any(|x| x == u)))
            .map(|(i, _)| i)
            .collect();
        // All uids are direct children here → group them at the first's slot.
        if !uids.is_empty() && positions.len() == uids.len() {
            let at = positions[0];
            let mut grabbed: Vec<Node> = positions
                .iter()
                .rev()
                .map(|&i| children.remove(i))
                .collect();
            grabbed.reverse();
            let g = Node::Element {
                uid: new_uid.to_string(),
                tag: "g".to_string(),
                attrs: vec![("id".to_string(), name.to_string())],
                original_open: format!("<g id=\"{}\">", escape_attr(name)),
                original_close: "</g>".to_string(),
                children: grabbed,
                edited: false,
                hidden: false,
                added: true,
                boolean_op: None,
            };
            children.insert(at.min(children.len()), g);
            return true;
        }
        for c in children.iter_mut() {
            if group_in(c, uids, new_uid, name) {
                return true;
            }
        }
    }
    false
}

/// A dissolved group: its attributes, and the elements it held.
pub struct Dissolved {
    pub attrs: Vec<(String, String)>,
    pub children: Vec<String>,
}

fn ungroup_in(node: &mut Node, uid: &str) -> Option<Dissolved> {
    let Node::Element { children, .. } = node else {
        return None;
    };
    let Some(i) = children.iter().position(|c| c.uid() == Some(uid)) else {
        return children.iter_mut().find_map(|c| ungroup_in(c, uid));
    };
    let Node::Element {
        children: inner,
        attrs: group,
        hidden: group_hidden,
        ..
    } = &children[i]
    else {
        return None;
    };
    let (group, group_hidden, mut inner) = (group.clone(), *group_hidden, inner.clone());
    let mut held = Vec::new();
    for c in inner.iter_mut() {
        if let Node::Element {
            uid,
            attrs,
            hidden,
            edited,
            ..
        } = c
        {
            push_down(attrs, &group);
            *hidden |= group_hidden;
            *edited = true;
            held.push(uid.clone());
        }
    }
    children.splice(i..=i, inner);
    Some(Dissolved {
        attrs: group,
        children: held,
    })
}

/// The presentation properties an element inherits from its parent.
const INHERITED: &[&str] = &[
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "cursor",
    "direction",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "font",
    "font-family",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "image-rendering",
    "letter-spacing",
    "marker",
    "marker-end",
    "marker-mid",
    "marker-start",
    "paint-order",
    "pointer-events",
    "shape-rendering",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-rendering",
    "visibility",
    "word-spacing",
    "writing-mode",
];

/// Give a child what its group gave it, for when the group goes away: the group's `transform`
/// ahead of its own, each inherited property it doesn't set itself, the group's `opacity`
/// multiplied into its own, and a `display="none"`. A `clip-path`, `mask` or `filter` applies to
/// the group as a whole and has no exact per-child form, so it's left behind.
pub fn push_down(child: &mut Vec<(String, String)>, group: &[(String, String)]) {
    let group_style = parse_style_attr(group);
    let given = |key: &str| style_or_attr(group, &group_style, key).map(str::to_string);
    if let Some(t) = attr(group, "transform").filter(|t| !t.trim().is_empty()) {
        let t = match attr(child, "transform").filter(|own| !own.trim().is_empty()) {
            Some(own) => format!("{t} {own}"),
            None => t.to_string(),
        };
        set_or_push(child, "transform", &t);
    }
    let own_style = parse_style_attr(child);
    for key in INHERITED {
        if style_or_attr(child, &own_style, key).is_none()
            && let Some(v) = given(key)
        {
            set_or_push(child, key, &v);
        }
    }
    let opacity = |v: Option<&str>| v.and_then(|v| v.trim().parse::<f64>().ok());
    if let Some(g) = opacity(given("opacity").as_deref()).filter(|g| *g != 1.0) {
        let own = opacity(style_or_attr(child, &own_style, "opacity")).unwrap_or(1.0);
        let v = format!("{:.4}", g * own);
        let v = v.trim_end_matches('0').trim_end_matches('.');
        set_property(child, "opacity", if v.is_empty() { "0" } else { v });
    }
    if given("display").as_deref() == Some("none") {
        set_property(child, "display", "none");
    }
}

/// Set a property where it takes effect: in the inline `style` when that already declares it
/// (CSS beats the attribute), otherwise as the attribute.
fn set_property(attrs: &mut Vec<(String, String)>, key: &str, value: &str) {
    if let Some((_, style)) = attrs.iter_mut().find(|(k, _)| k == "style") {
        let decls: Vec<&str> = style.split(';').collect();
        if decls
            .iter()
            .any(|d| d.split_once(':').is_some_and(|(k, _)| k.trim() == key))
        {
            *style = decls
                .iter()
                .map(|d| match d.split_once(':') {
                    Some((k, _)) if k.trim() == key => format!("{key}:{value}"),
                    _ => d.to_string(),
                })
                .collect::<Vec<_>>()
                .join(";");
            return;
        }
    }
    set_or_push(attrs, key, value);
}

/// A deep copy of `node` as `uid` (see [`Tree::duplicate`]), recording each element's
/// `(source, copy)` uids. Text is copied as it is, so a label keeps its words.
fn clone_fresh(
    node: &Node,
    uid: String,
    base: &str,
    counter: &mut usize,
    rename: &mut dyn FnMut(&str) -> String,
    pairs: &mut Vec<(String, String)>,
) -> Node {
    let Node::Element {
        uid: source,
        tag,
        attrs,
        children,
        hidden,
        added,
        boolean_op,
        ..
    } = node
    else {
        return node.clone();
    };
    pairs.push((source.clone(), uid.clone()));
    let attrs: Vec<(String, String)> = attrs
        .iter()
        .map(|(k, v)| {
            let v = if k == "id" { rename(v) } else { v.clone() };
            (k.clone(), v)
        })
        .collect();
    let children: Vec<Node> = children
        .iter()
        .map(|c| {
            *counter += 1;
            let uid = format!("{base}-{counter}");
            clone_fresh(c, uid, base, counter, rename, pairs)
        })
        .collect();
    let self_closing = children.is_empty();
    Node::Element {
        original_open: regen_open(tag, &attrs, self_closing),
        original_close: if self_closing {
            String::new()
        } else {
            format!("</{tag}>")
        },
        uid,
        tag: tag.clone(),
        attrs,
        children,
        edited: true,
        hidden: *hidden,
        added: *added,
        boolean_op: boolean_op.clone(),
    }
}

/// A UI-facing render node — the tree the canvas draws declaratively. Elements carry their tag +
/// attrs (as an object) + children + `uid`; text carries its content. Comments / PIs are dropped
/// (they don't paint). Editable shape elements (matched by `uid` to the live `doc.paths`) are
/// re-drawn from the model as `<path>`; everything else renders verbatim from these attrs.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RenderNode {
    Element {
        uid: String,
        tag: String,
        attrs: IndexMap<String, String>,
        children: Vec<RenderNode>,
        hidden: bool,
        /// Set on a live-boolean `<g>` — the canvas paints the computed result (from
        /// `booleanResults`, keyed by this node's `uid`) instead of recursing into the operands.
        #[serde(rename = "booleanOp", skip_serializing_if = "Option::is_none")]
        boolean_op: Option<String>,
    },
    Text {
        text: String,
    },
}

fn to_render(node: &Node) -> Option<RenderNode> {
    match node {
        Node::Element {
            uid,
            tag,
            attrs,
            children,
            hidden,
            boolean_op,
            ..
        } => {
            if !renders_safely(tag, attrs) {
                return None;
            }
            Some(RenderNode::Element {
                uid: uid.clone(),
                tag: tag.clone(),
                attrs: attrs
                    .iter()
                    .filter(|(k, v)| is_safe_attr(k, v))
                    .cloned()
                    .collect(),
                children: children.iter().filter_map(to_render).collect(),
                hidden: *hidden,
                boolean_op: boolean_op.clone(),
            })
        }
        Node::Text(s) => Some(RenderNode::Text { text: xml_text(s) }),
        Node::Comment(_) | Node::Other(_) => None,
    }
}

/// Elements the canvas never draws. The canvas turns the render tree into live DOM, where a
/// `<script>` runs and a `<foreignObject>` can hold an iframe — so a document from anywhere (a
/// cloned repo, a paste, a co-author's op) would run with the editor's own access to every file it
/// can write. Only the drawing is withheld: the document keeps them, and export writes them back.
const UNSAFE_TAGS: [&str; 7] = [
    "script",
    "foreignobject",
    "iframe",
    "embed",
    "object",
    "handler",
    "listener",
];

fn local_name(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_ascii_lowercase()
}

/// Whether an element may be drawn at all: not an [`UNSAFE_TAGS`] element, and not an animation
/// that sets a handler or a link — `<set attributeName="href" to="javascript:…">` brings back what
/// the attribute filter took out.
fn renders_safely(tag: &str, attrs: &[(String, String)]) -> bool {
    let tag = local_name(tag);
    if UNSAFE_TAGS.contains(&tag.as_str()) {
        return false;
    }
    if matches!(
        tag.as_str(),
        "set" | "animate" | "animatemotion" | "animatetransform"
    ) {
        let target = attrs
            .iter()
            .find(|(k, _)| local_name(k) == "attributename")
            .map(|(_, v)| local_name(v.trim()));
        if target.is_some_and(|t| t.starts_with("on") || t == "href") {
            return false;
        }
    }
    true
}

/// Whether an attribute may reach the DOM: no event handler (`on*`), and no link that runs
/// something (`javascript:`, `vbscript:`, a non-image `data:` document). The scheme is read the way
/// a browser reads it, ignoring case and the whitespace and control characters it skips.
pub fn is_safe_attr(key: &str, value: &str) -> bool {
    let name = local_name(key);
    if name.starts_with("on") {
        return false;
    }
    if name == "href" {
        let v: String = value
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && !c.is_control())
            .collect::<String>()
            .to_ascii_lowercase();
        if v.starts_with("javascript:")
            || v.starts_with("vbscript:")
            || (v.starts_with("data:") && !v.starts_with("data:image/"))
        {
            return false;
        }
    }
    true
}

impl Node {
    /// Set (or add) an attribute and mark the element edited so it regenerates on emit. Returns
    /// false for non-element nodes.
    pub fn set_attr(&mut self, key: &str, value: &str) -> bool {
        if let Node::Element { attrs, edited, .. } = self {
            match attrs.iter_mut().find(|(k, _)| k == key) {
                Some((_, v)) => *v = value.to_string(),
                None => attrs.push((key.to_string(), value.to_string())),
            }
            *edited = true;
            true
        } else {
            false
        }
    }

    /// This element's stable uid (`None` for non-element nodes).
    pub fn uid(&self) -> Option<&str> {
        match self {
            Node::Element { uid, .. } => Some(uid),
            _ => None,
        }
    }

    /// Show/hide this element (structural op). Returns false for non-element nodes.
    pub fn set_hidden(&mut self, value: bool) -> bool {
        if let Node::Element { hidden, .. } = self {
            *hidden = value;
            true
        } else {
            false
        }
    }

    /// Depth-first search for the element with stable id `uid` — the addressing primitive tree
    /// ops (and the MCP surface) resolve a target through.
    pub fn find_by_uid_mut(&mut self, uid: &str) -> Option<&mut Node> {
        let is_match = matches!(self, Node::Element { uid: u, .. } if u == uid);
        if is_match {
            return Some(self);
        }
        if let Node::Element { children, .. } = self {
            for c in children {
                if let Some(found) = c.find_by_uid_mut(uid) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Depth-first search for the first element with `id`.
    pub fn find_by_id_mut(&mut self, id: &str) -> Option<&mut Node> {
        // Check this node's match first (borrow ends), then recurse — two phases to satisfy the
        // borrow checker (can't hold the `children` borrow while returning `self`).
        let is_match = matches!(self, Node::Element { attrs, .. } if attrs.iter().any(|(k, v)| k == "id" && v == id));
        if is_match {
            return Some(self);
        }
        if let Node::Element { children, .. } = self {
            for c in children {
                if let Some(found) = c.find_by_id_mut(id) {
                    return Some(found);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORPUS: &[&str] = &[
        include_str!("../../tests/fixtures/minimal.svg"),
        include_str!("../../tests/fixtures/icon-group.svg"),
        include_str!("../../tests/fixtures/gradient.svg"),
        include_str!("../../tests/fixtures/mixed-elements.svg"),
        include_str!("../../tests/fixtures/style-block.svg"),
        include_str!("../../tests/fixtures/transforms.svg"),
        include_str!("../../tests/fixtures/prolog.svg"),
        include_str!("../../tests/fixtures/shapes.svg"),
        include_str!("../../tests/fixtures/defs.svg"),
        include_str!("../../tests/fixtures/entities.svg"),
        include_str!("../../tests/fixtures/cdata.svg"),
        include_str!("../../tests/fixtures/use-symbol.svg"),
        include_str!("../../tests/fixtures/text-tspan.svg"),
        include_str!("../../tests/fixtures/doctype-comments.svg"),
        include_str!("../../tests/fixtures/nested-deep.svg"),
        include_str!("../../tests/fixtures/compact-path.svg"),
        include_str!("../../tests/fixtures/components.svg"),
    ];

    #[test]
    fn parse_serialize_is_byte_for_byte_on_the_corpus() {
        for (i, src) in CORPUS.iter().enumerate() {
            let tree = parse_tree(src).unwrap_or_else(|e| panic!("fixture {i}: {e}"));
            assert_eq!(&serialize_tree(&tree), src, "fixture {i} not byte-for-byte");
        }
    }

    #[test]
    fn captures_non_path_elements_as_structured_nodes() {
        // The flat model drops rect/circle/text into an opaque string; the tree structures them.
        let tree = parse_tree(CORPUS[3]).unwrap(); // mixed-elements
        let Node::Element { children, tag, .. } = &tree.root else {
            panic!("root not an element");
        };
        assert_eq!(tag, "svg");
        let tags: Vec<&str> = children
            .iter()
            .filter_map(|c| match c {
                Node::Element { tag, .. } => Some(tag.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tags, ["rect", "circle", "path", "text"]);
    }

    #[test]
    fn every_element_gets_a_unique_stable_uid_not_leaked_to_output() {
        let src = CORPUS[1]; // icon-group: nested <g> + 3 paths
        let tree = parse_tree(src).unwrap();
        // collect all element uids
        fn walk<'a>(n: &'a Node, out: &mut Vec<&'a str>) {
            if let Node::Element { uid, children, .. } = n {
                out.push(uid);
                for c in children {
                    walk(c, out);
                }
            }
        }
        let mut uids = Vec::new();
        walk(&tree.root, &mut uids);
        assert!(uids.len() >= 5, "svg + g + 3 paths: {uids:?}");
        let unique: std::collections::HashSet<_> = uids.iter().collect();
        assert_eq!(unique.len(), uids.len(), "uids must be unique: {uids:?}");
        // uids are a pure in-memory handle — never written to the SVG.
        let out = serialize_tree(&tree);
        assert!(
            uids.iter().all(|u| !out.contains(*u)),
            "a uid leaked into output"
        );
    }

    #[test]
    fn set_hidden_hides_a_node_on_export_and_in_render() {
        let mut tree = parse_tree(CORPUS[1]).unwrap(); // icon-group: <g id="toolbar"> with 3 paths
        let uid = tree
            .root
            .find_by_id_mut("toolbar")
            .and_then(|n| n.uid().map(str::to_string))
            .unwrap();
        assert!(tree.set_hidden(&uid, true));

        let out = serialize_tree(&tree);
        assert!(
            out.contains("<g id=\"toolbar\""),
            "group still there: {out}"
        );
        assert!(
            out.contains("display=\"none\""),
            "group hidden on export: {out}"
        );
        assert!(
            out.contains(r#"<path d="M 3 6 L 21 6"/>"#),
            "children verbatim: {out}"
        );

        // The render node carries the hidden flag so the canvas can skip the subtree.
        fn find(nodes: &[RenderNode], uid: &str) -> Option<bool> {
            for n in nodes {
                if let RenderNode::Element {
                    uid: u,
                    hidden,
                    children,
                    ..
                } = n
                {
                    if u == uid {
                        return Some(*hidden);
                    }
                    if let Some(h) = find(children, uid) {
                        return Some(h);
                    }
                }
            }
            None
        }
        assert_eq!(find(&tree.render_children(), &uid), Some(true));

        // Unhiding restores byte-for-byte.
        assert!(tree.set_hidden(&uid, false));
        assert_eq!(serialize_tree(&tree), CORPUS[1]);
    }

    #[test]
    fn set_node_attr_and_text_edit_a_non_shape_element() {
        let mut tree = parse_tree(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text x="10" y="20" font-size="12">hi</text></svg>"#,
        )
        .unwrap();
        fn uid_of<'a>(n: &'a Node, tag: &str) -> Option<&'a str> {
            if let Node::Element {
                tag: t,
                uid,
                children,
                ..
            } = n
            {
                if t == tag {
                    return Some(uid);
                }
                for c in children {
                    if let Some(u) = uid_of(c, tag) {
                        return Some(u);
                    }
                }
            }
            None
        }
        let uid = uid_of(&tree.root, "text").unwrap().to_string();
        // Edit a geometry attr + the text content.
        assert!(tree.set_node_attr(&uid, "x", Some("30")));
        assert!(tree.set_node_text(&uid, "world"));
        let out = serialize_tree(&tree);
        assert!(out.contains("x=\"30\""), "{out}");
        assert!(out.contains(">world</text>"), "{out}");
        assert!(!out.contains("hi"), "{out}");
        // Removing an attr drops it; a missing attr is a no-op.
        assert!(tree.set_node_attr(&uid, "font-size", None));
        assert!(!serialize_tree(&tree).contains("font-size"));
        assert!(!tree.set_node_attr(&uid, "font-size", None));
        assert!(!tree.set_node_attr("nope", "x", Some("1")));
    }

    #[test]
    fn xml_text_decodes_references_and_unwraps_cdata() {
        assert_eq!(xml_text("in&#160;umpio"), "in\u{a0}umpio");
        assert_eq!(xml_text("&#xA0;&lt;&gt;&amp;&quot;&apos;"), "\u{a0}<>&\"'");
        assert_eq!(xml_text("<![CDATA[a<b & c]]>!"), "a<b & c!");
        // Unknown or malformed references stay as written.
        assert_eq!(xml_text("&nbsp; & &#zz; &"), "&nbsp; & &#zz; &");
        assert_eq!(xml_text(&escape_text("a < b & c > d")), "a < b & c > d");
    }

    #[test]
    fn label_words_are_read_decoded_and_written_escaped() {
        let mut tree = parse_tree(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text>stays in&#160;<tspan>umpio</tspan></text></svg>"#,
        )
        .unwrap();
        let RenderNode::Element { uid, children, .. } = &tree.render_children()[0] else {
            panic!("expected the <text>");
        };
        assert_eq!(
            children[0],
            RenderNode::Text {
                text: "stays in\u{a0}".into()
            }
        );
        let uid = uid.clone();
        let info = tree.text_info(&uid).unwrap();
        assert_eq!(info.text, "stays in\u{a0}umpio");
        // Typed words that are markup characters must not become markup on export.
        assert!(tree.set_node_text(&uid, "a < b & c"));
        let out = serialize_tree(&tree);
        assert!(out.contains(">a &lt; b &amp; c</text>"), "{out}");
        assert_eq!(tree.text_info(&uid).unwrap().text, "a < b & c");
        assert!(parse_tree(&out).is_ok(), "{out}");
    }

    #[test]
    fn root_presentation_keeps_what_children_inherit() {
        let tree = parse_tree(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" width="10" fill="none" stroke-width="2" role="img"><path d="M0 0L1 1"/></svg>"#,
        )
        .unwrap();
        let attrs = tree.root_presentation();
        assert_eq!(
            attrs.into_iter().collect::<Vec<_>>(),
            [
                ("fill".to_string(), "none".to_string()),
                ("stroke-width".to_string(), "2".to_string())
            ]
        );
    }

    #[test]
    fn the_render_tree_carries_nothing_that_runs() {
        let src = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 10 10" onload="alert(1)"><script>alert(2)</script><foreignObject><iframe src="x"/></foreignObject><a xlink:href=" JaVa&#10;script:alert(3)"><rect width="1" height="1" ONCLICK="alert(4)" fill="red"/></a><a href="#ok"><circle r="1"/></a><image href="data:text/html,x"/><image href="data:image/png;base64,AA=="/><set attributeName="href" to="javascript:alert(5)"/><animate attributeName="opacity" to="0"/></svg>"##;
        let tree = parse_tree(src).unwrap();
        let rendered = serde_json::to_string(&tree.render_children()).unwrap();
        for gone in [
            "alert(",
            "onload",
            "ONCLICK",
            "iframe",
            "\"script\"",
            "data:text/html",
        ] {
            assert!(
                !rendered.contains(gone),
                "{gone} reached the canvas: {rendered}"
            );
        }
        // What paints is untouched, and the safe links stay.
        for kept in ["\"fill\":\"red\"", "#ok", "data:image/png", "\"opacity\""] {
            assert!(rendered.contains(kept), "{kept} was dropped: {rendered}");
        }
        // The document still holds all of it: only the drawing is withheld.
        assert!(serialize_tree(&tree).contains("<script>alert(2)</script>"));
    }

    #[test]
    fn find_by_uid_resolves_and_edits_the_addressed_node() {
        let mut tree = parse_tree(CORPUS[1]).unwrap();
        let uid = tree.root.uid().unwrap().to_string(); // the <svg> root
        let node = tree
            .root
            .find_by_uid_mut(&uid)
            .expect("resolve root by uid");
        assert!(node.set_attr("data-x", "1"));
        assert!(serialize_tree(&tree).contains("data-x=\"1\""));
        assert!(tree.root.find_by_uid_mut("nonexistent").is_none());
    }

    #[test]
    fn project_paths_matches_the_flat_parser_for_path_only_docs() {
        // For path-only fixtures the projection reproduces the flat parser exactly (regression
        // guard). Only the new `uid` differs, so compare with uid cleared. Fixtures with
        // primitives (mixed-elements #3, shapes #7, defs #8 — a rect) project extra editable paths,
        // as does components #16 (a `<g>`-in-`<defs>` component whose shapes now project).
        for (i, src) in CORPUS.iter().enumerate() {
            if i == 3 || i == 7 || i == 8 || i == 16 {
                continue;
            }
            let projected: Vec<_> = parse_tree(src)
                .unwrap()
                .project_paths()
                .into_iter()
                .map(|mut p| {
                    p.uid = String::new();
                    p
                })
                .collect();
            let flat = crate::model::document::parse_svg(src).unwrap().paths;
            assert_eq!(
                projected, flat,
                "fixture {i}: projected paths != flat parser"
            );
        }
    }

    #[test]
    fn shapes_sample_projects_every_primitive_as_editable() {
        // The samples/shapes.svg test file: one of each primitive + a path — all seven project
        // as editable paths (confirms the file users open is fully editable).
        let paths = parse_tree(CORPUS[7]).unwrap().project_paths();
        let ids: Vec<&str> = paths.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "rect-0",
                "circle-1",
                "ellipse-2",
                "line-3",
                "polygon-4",
                "polyline-5",
                "path-6"
            ]
        );
        assert!(
            paths
                .iter()
                .all(|p| !p.subpaths.is_empty() && !p.uid.is_empty())
        );
    }

    #[test]
    fn project_paths_includes_editable_primitives() {
        // mixed-elements: <rect>, <circle>, <path>, <text>. The three shapes project as editable
        // paths (text stays opaque, not editable).
        let paths = parse_tree(CORPUS[3]).unwrap().project_paths();
        let ids: Vec<&str> = paths.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["rect-0", "circle-1", "path-2"]); // <text> excluded
        assert!(
            paths.iter().all(|p| !p.uid.is_empty()),
            "each projected path carries a uid"
        );
        assert!(paths[0].subpaths[0].closed && paths[0].subpaths[0].nodes.len() == 4); // rect
    }

    #[test]
    fn moving_or_resizing_a_primitive_keeps_it_as_that_primitive() {
        use crate::model::types::Point;
        let mut tree = parse_tree(CORPUS[7]).unwrap(); // shapes fixture
        let mut paths = tree.project_paths();
        let shift = |p: &mut PathElement, dx: f64, dy: f64| {
            for n in &mut p.subpaths[0].nodes {
                n.point = Point::new(n.point.x + dx, n.point.y + dy);
                n.handle_in = n.handle_in.map(|h| Point::new(h.x + dx, h.y + dy));
                n.handle_out = n.handle_out.map(|h| Point::new(h.x + dx, h.y + dy));
            }
            p.edited = true;
        };
        shift(&mut paths[0], 5.0, 5.0); // rect  (20,20) → (25,25)
        shift(&mut paths[1], 10.0, 0.0); // circle cx 160 → 170
        shift(&mut paths[3], 3.0, 0.0); // line  x1 20 → 23
        shift(&mut paths[4], 0.0, 4.0); // polygon
        tree.reconcile_paths(&paths, 2);
        let out = serialize_tree(&tree);
        assert!(
            out.contains("<rect x=\"25\" y=\"25\""),
            "moved rect stays <rect>: {out}"
        );
        assert!(
            out.contains("<circle cx=\"170\""),
            "moved circle stays <circle>: {out}"
        );
        assert!(
            out.contains("<line x1=\"23\""),
            "moved line stays <line>: {out}"
        );
        assert!(
            out.contains("<polygon points=\""),
            "moved polygon stays <polygon>: {out}"
        );
    }

    #[test]
    fn reshaping_a_primitive_off_form_falls_back_to_a_path() {
        use crate::model::types::Point;
        let mut tree = parse_tree(CORPUS[7]).unwrap();
        let mut paths = tree.project_paths();
        // drag one rect corner inward → no longer axis-aligned → must become a <path>
        paths[0].subpaths[0].nodes[0].point = Point::new(45.0, 45.0);
        paths[0].edited = true;
        tree.reconcile_paths(&paths, 2);
        let out = serialize_tree(&tree);
        assert!(!out.contains("<rect"), "reshaped rect → path: {out}");
        assert!(out.contains("<path"), "a <path> is emitted: {out}");
    }

    #[test]
    fn editing_a_primitive_serializes_it_as_a_path_siblings_verbatim() {
        use crate::model::types::Point;
        let mut tree = parse_tree(CORPUS[3]).unwrap(); // rect, circle, path, text
        let mut paths = tree.project_paths();
        // edit the rect (index 0) — move a corner
        paths[0].subpaths[0].nodes[0].point = Point::new(1.0, 1.0);
        paths[0].edited = true;
        tree.reconcile_paths(&paths, 2);
        let out = serialize_tree(&tree);
        assert!(
            !out.contains("<rect"),
            "edited rect converted away from <rect>: {out}"
        );
        assert!(
            out.contains("fill=\"#f90\""),
            "rect's fill carried onto the path: {out}"
        );
        // untouched siblings stay verbatim
        assert!(
            out.contains("<circle cx=\"50\" cy=\"50\" r=\"30\""),
            "circle verbatim: {out}"
        );
        assert!(
            out.contains("<text x=\"20\" y=\"90\""),
            "text verbatim: {out}"
        );
    }

    #[test]
    fn reconcile_writes_flat_edits_back_and_preserves_siblings() {
        use crate::model::types::Point;
        let mut tree = parse_tree(CORPUS[0]).unwrap(); // minimal: one path, fill="#333"
        let mut paths = tree.project_paths();
        // move the first node — the surgical geometry edit the tools make.
        paths[0].subpaths[0].nodes[0].point = Point::new(5.0, 5.0);
        paths[0].edited = true;
        tree.reconcile_paths(&paths, 2);

        let out = serialize_tree(&tree);
        assert!(out.contains("fill=\"#333\""), "style preserved: {out}");
        assert!(
            !out.contains("M 10 10 L 90 10"),
            "d regenerated (not original): {out}"
        );
        assert!(parse_tree(&out).is_ok(), "reconciled output still parses");
        // an unedited reconcile is a no-op → byte-for-byte
        let mut clean = parse_tree(CORPUS[0]).unwrap();
        clean.reconcile_paths(&clean.project_paths(), 2);
        assert_eq!(
            serialize_tree(&clean),
            CORPUS[0],
            "unedited reconcile stays verbatim"
        );
    }

    #[test]
    fn shape_subpaths_converts_every_primitive_to_editable_geometry() {
        let a = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        // rect → 4 closed corners
        let rect = shape_subpaths(
            "rect",
            &a(&[("x", "10"), ("y", "20"), ("width", "30"), ("height", "40")]),
        )
        .unwrap();
        assert_eq!(rect.len(), 1);
        assert!(rect[0].closed);
        assert_eq!(rect[0].nodes.len(), 4);
        // circle / ellipse → closed 4-node bezier
        assert!(
            shape_subpaths("circle", &a(&[("cx", "5"), ("cy", "5"), ("r", "5")])).unwrap()[0]
                .closed
        );
        assert!(
            shape_subpaths(
                "ellipse",
                &a(&[("cx", "5"), ("cy", "5"), ("rx", "5"), ("ry", "3")])
            )
            .unwrap()[0]
                .closed
        );
        // line → open 2 nodes; polygon closed, polyline open
        let line = shape_subpaths(
            "line",
            &a(&[("x1", "0"), ("y1", "0"), ("x2", "9"), ("y2", "9")]),
        )
        .unwrap();
        assert!(!line[0].closed && line[0].nodes.len() == 2);
        assert!(shape_subpaths("polygon", &a(&[("points", "0,0 10,0 5,8")])).unwrap()[0].closed);
        assert!(!shape_subpaths("polyline", &a(&[("points", "0,0 10,0 5,8")])).unwrap()[0].closed);
        // degenerate / unknown → None (stays opaque, never editable)
        assert!(shape_subpaths("rect", &a(&[("width", "0"), ("height", "10")])).is_none());
        assert!(shape_subpaths("text", &a(&[("x", "0")])).is_none());
        // px units tolerated
        assert!(shape_subpaths("rect", &a(&[("width", "30px"), ("height", "40px")])).is_some());
    }

    #[test]
    fn editing_an_attribute_regenerates_only_that_tag() {
        let mut tree = parse_tree(CORPUS[1]).unwrap(); // icon-group, has id="toolbar"
        let g = tree.root.find_by_id_mut("toolbar").expect("group");
        assert!(g.set_attr("stroke", "#f00"));
        let out = serialize_tree(&tree);
        assert!(
            out.contains("stroke=\"#f00\""),
            "edited attr present: {out}"
        );
        // untouched siblings stay verbatim
        assert!(
            out.contains(r#"<path d="M 3 6 L 21 6"/>"#),
            "siblings verbatim: {out}"
        );
    }
}
