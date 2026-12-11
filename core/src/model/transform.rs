//! Where a shape sits in the document: the SVG `transform`s between its own coordinates and the
//! document's.
//!
//! A shape's geometry stays in its own coordinates, the ones its `d` is written in. That is what
//! lets an untouched path keep its `d` on save, and what a `<g transform>` around it renders
//! through. Everything that works on the drawing as it is seen (the canvas, hit-testing, snapping,
//! MCP's bounds, the export's edge check) works in document coordinates instead, so a shape inside
//! a transformed group is mapped through its **frame**: its ancestors' transforms composed with
//! its own.
//!
//! Ops carry document coordinates. [`localize`] rewrites one aimed at a framed shape into that
//! shape's own coordinates before it applies, so neither the UI nor MCP deals in frames, and a peer
//! replaying the op on the same tree lands on the same geometry.

use std::collections::HashMap;

use kurbo::{Affine, CubicBez, ParamCurveExtrema};

use crate::model::geometry::{affine_subpaths, subpaths_bounds};
use crate::model::tree::{Node, Tree};
use crate::model::types::{PathElement, Point, Subpath, SvgDocument};
use crate::ops::Op;

/// An SVG transform list (`translate(…) scale(…)`, `matrix(…)`, …) as one matrix; `None` when it
/// doesn't parse, which a browser renders as no transform at all.
pub fn parse_transform(s: &str) -> Option<Affine> {
    let mut m = Affine::IDENTITY;
    let mut rest = skip_separators(s);
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let close = open + rest[open..].find(')')?;
        let args = numbers(&rest[open + 1..close])?;
        let t = match (rest[..open].trim(), args.as_slice()) {
            ("matrix", &[a, b, c, d, e, f]) => Affine::new([a, b, c, d, e, f]),
            ("translate", &[x]) => Affine::translate((x, 0.0)),
            ("translate", &[x, y]) => Affine::translate((x, y)),
            ("scale", &[s]) => Affine::scale(s),
            ("scale", &[x, y]) => Affine::scale_non_uniform(x, y),
            ("rotate", &[a]) => Affine::rotate(a.to_radians()),
            ("rotate", &[a, cx, cy]) => Affine::rotate_about(a.to_radians(), (cx, cy)),
            ("skewX", &[a]) => Affine::skew(a.to_radians().tan(), 0.0),
            ("skewY", &[a]) => Affine::skew(0.0, a.to_radians().tan()),
            _ => return None,
        };
        m *= t;
        rest = skip_separators(&rest[close + 1..]);
    }
    m.is_finite().then_some(m)
}

fn skip_separators(s: &str) -> &str {
    s.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',')
}

/// The numbers in a transform's argument list, which may run together (`translate(2-3)`).
fn numbers(s: &str) -> Option<Vec<f64>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() || b[i] == b',' {
            i += 1;
            continue;
        }
        let start = i;
        if b[i] == b'+' || b[i] == b'-' {
            i += 1;
        }
        let mut digits = false;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
                digits = true;
            }
        }
        if !digits {
            return None;
        }
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            let mark = i;
            i += 1;
            if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                i += 1;
            }
            let exponent = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == exponent {
                i = mark;
            }
        }
        out.push(s[start..i].parse().ok()?);
    }
    Some(out)
}

fn own_transform(attrs: &[(String, String)]) -> Affine {
    attrs
        .iter()
        .find(|(k, _)| k == "transform")
        .and_then(|(_, v)| parse_transform(v))
        .unwrap_or(Affine::IDENTITY)
}

/// A frame worth mapping through: not the identity, and invertible.
fn usable(m: Affine) -> Option<Affine> {
    (m != Affine::IDENTITY && m.is_finite() && m.determinant().abs() > 1e-12).then_some(m)
}

/// Every element's frame that isn't the identity, by uid. `<defs>` content is skipped: it renders
/// only where something references it, in that referrer's frame.
pub fn frames(tree: &Tree) -> HashMap<String, Affine> {
    fn walk(node: &Node, parent: Affine, out: &mut HashMap<String, Affine>) {
        let Node::Element {
            uid,
            tag,
            attrs,
            children,
            ..
        } = node
        else {
            return;
        };
        if tag == "defs" {
            return;
        }
        let m = parent * own_transform(attrs);
        if let Some(m) = usable(m) {
            out.insert(uid.clone(), m);
        }
        for c in children {
            walk(c, m, out);
        }
    }
    let mut out = HashMap::new();
    if let Node::Element { children, .. } = &tree.root {
        for c in children {
            walk(c, Affine::IDENTITY, &mut out);
        }
    }
    out
}

/// The frame of the path at `index`, or `None` when its coordinates are the document's.
pub fn path_frame(doc: &SvgDocument, index: usize) -> Option<Affine> {
    fn find(node: &Node, parent: Affine, target: &str) -> Option<Affine> {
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
        if tag == "defs" {
            return None;
        }
        let m = parent * own_transform(attrs);
        if uid == target {
            return Some(m);
        }
        children.iter().find_map(|c| find(c, m, target))
    }
    let p = doc.paths.get(index)?;
    if p.uid.is_empty() {
        return None;
    }
    let Node::Element { children, .. } = &doc.tree.as_ref()?.root else {
        return None;
    };
    usable(
        children
            .iter()
            .find_map(|c| find(c, Affine::IDENTITY, &p.uid))?,
    )
}

/// What the element `uid` is drawn through besides its own `transform`: its ancestors' transforms
/// composed, the identity at the top level. `None` when it isn't in the drawing (missing, or inside
/// `<defs>`).
pub fn parent_frame(tree: &Tree, uid: &str) -> Option<Affine> {
    fn find(node: &Node, parent: Affine, target: &str) -> Option<Affine> {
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
        if tag == "defs" {
            return None;
        }
        if uid == target {
            return Some(parent);
        }
        let m = parent * own_transform(attrs);
        children.iter().find_map(|c| find(c, m, target))
    }
    let Node::Element { children, .. } = &tree.root else {
        return None;
    };
    children.iter().find_map(|c| find(c, Affine::IDENTITY, uid))
}

/// The element `uid`'s `transform` attribute as written.
pub fn transform_attr(tree: &Tree, uid: &str) -> Option<String> {
    fn find(node: &Node, target: &str) -> Option<Option<String>> {
        let Node::Element {
            uid,
            attrs,
            children,
            ..
        } = node
        else {
            return None;
        };
        if uid == target {
            return Some(
                attrs
                    .iter()
                    .find(|(k, _)| k == "transform")
                    .map(|(_, v)| v.clone()),
            );
        }
        children.iter().find_map(|c| find(c, target))
    }
    find(&tree.root, uid).flatten()
}

/// Whether `a` and `b` place things the same, to well under a document unit's thousandth.
pub fn same_place(a: Affine, b: Affine) -> bool {
    let (a, b) = (a.as_coeffs(), b.as_coeffs());
    (0..4).all(|i| (a[i] - b[i]).abs() < 1e-5) && (4..6).all(|i| (a[i] - b[i]).abs() < 1e-3)
}

fn number(n: f64) -> String {
    let s = format!("{n:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// `m` as an SVG transform list, in the plainest form that says it: a `translate`, a `scale`, the
/// two together, or a `matrix`.
fn format_affine(m: Affine) -> String {
    let [a, b, c, d, e, f] = m.as_coeffs();
    if !axis_aligned(m) {
        return format!(
            "matrix({} {} {} {} {} {})",
            number(a),
            number(b),
            number(c),
            number(d),
            number(e),
            number(f)
        );
    }
    let moved = e.abs() >= 1e-9 || f.abs() >= 1e-9;
    let scaled = (a - 1.0).abs() >= 1e-9 || (d - 1.0).abs() >= 1e-9;
    let translate = format!("translate({} {})", number(e), number(f));
    let scale = if (a - d).abs() < 1e-9 {
        format!("scale({})", number(a))
    } else {
        format!("scale({} {})", number(a), number(d))
    };
    match (moved, scaled) {
        (true, true) => format!("{translate} {scale}"),
        (false, true) => scale,
        _ => translate,
    }
}

/// A `transform` attribute that draws through `before` and then `existing` (the one written now):
/// `None` when the two cancel out. A result without rotation or skew is written as one plain
/// transform; anything else keeps `existing` as written, after `before`.
pub fn compose_transform(before: Affine, existing: Option<&str>) -> Option<String> {
    let existing = existing.map(str::trim).filter(|e| !e.is_empty());
    // A list that doesn't parse renders as no transform, so it's dropped rather than kept.
    let parsed = existing.and_then(parse_transform);
    let total = before * parsed.unwrap_or(Affine::IDENTITY);
    if same_place(total, Affine::IDENTITY) {
        return None;
    }
    match (existing, parsed) {
        (Some(e), Some(_)) if !axis_aligned(total) => {
            Some(format!("{} {e}", format_affine(before)))
        }
        _ => Some(format_affine(total)),
    }
}

/// A box tilt after its shape is put through `m` (in the shape's own coordinates). A mirror image
/// keeps its box's top on top, as `FlipPath` does, rather than turning it half a turn.
pub fn carried_angle(m: Affine, angle: f64) -> f64 {
    let a = angle_to_document(m, angle);
    if !turn(m).1 {
        return a;
    }
    let pi = std::f64::consts::PI;
    a - pi * ((a - angle) / pi).round()
}

fn map_point(m: Affine, p: Point) -> Point {
    let q = m * kurbo::Point::new(p.x, p.y);
    Point::new(q.x, q.y)
}

fn map_subpaths(m: Affine, subpaths: &[Subpath]) -> Vec<Subpath> {
    affine_subpaths(subpaths, 0.0, 0.0, m.as_coeffs())
}

/// How far `m` turns a direction, and whether it mirrors one.
fn turn(m: Affine) -> (f64, bool) {
    let [a, b, ..] = m.as_coeffs();
    (b.atan2(a), m.determinant() < 0.0)
}

/// A box tilt in the shape's own coordinates, as the document shows it.
pub fn angle_to_document(m: Affine, own: f64) -> f64 {
    let (rho, mirrored) = turn(m);
    if mirrored { rho - own } else { rho + own }
}

fn angle_to_own(m: Affine, document: f64) -> f64 {
    let (rho, mirrored) = turn(m);
    if mirrored {
        rho - document
    } else {
        document - rho
    }
}

/// A shape's geometry and box tilt as the document shows them.
pub fn in_document(p: &PathElement, m: Affine) -> (Vec<Subpath>, f64) {
    (
        map_subpaths(m, &p.subpaths),
        angle_to_document(m, p.box_angle),
    )
}

/// A framed shape as the document shows it (see [`framed_paths`]).
pub struct Framed {
    pub index: usize,
    pub subpaths: Vec<Subpath>,
    pub box_angle: f64,
}

/// Every non-deleted shape with a frame, in document coordinates.
pub fn framed_paths(doc: &SvgDocument) -> Vec<Framed> {
    let Some(tree) = &doc.tree else {
        return Vec::new();
    };
    let frames = frames(tree);
    if frames.is_empty() {
        return Vec::new();
    }
    doc.paths
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.deleted)
        .filter_map(|(index, p)| {
            let m = frames.get(&p.uid)?;
            let (subpaths, box_angle) = in_document(p, *m);
            Some(Framed {
                index,
                subpaths,
                box_angle,
            })
        })
        .collect()
}

/// The document with every framed shape's geometry and tilt in document coordinates: what's on
/// screen, for reading positions and bounds. Never load it back as a model, which would apply each
/// frame a second time.
pub fn document_view(doc: &SvgDocument) -> SvgDocument {
    let mut view = doc.clone();
    for f in framed_paths(doc) {
        view.paths[f.index].subpaths = f.subpaths;
        view.paths[f.index].box_angle = f.box_angle;
    }
    view
}

/// The tight bounds of what a shape draws (its curves, not their control handles), mapped through
/// `m`, as `(min_x, min_y, max_x, max_y)`.
pub fn ink_bounds(subpaths: &[Subpath], m: Affine) -> Option<(f64, f64, f64, f64)> {
    let at = |p: Point| m * kurbo::Point::new(p.x, p.y);
    let mut out: Option<kurbo::Rect> = None;
    let mut add = |r: kurbo::Rect| out = Some(out.map_or(r, |o| o.union(r)));
    for sp in subpaths {
        let n = sp.nodes.len();
        if n == 1 {
            add(kurbo::Rect::from_points(
                at(sp.nodes[0].point),
                at(sp.nodes[0].point),
            ));
        }
        let segments = if sp.closed { n } else { n.saturating_sub(1) };
        for i in 0..segments {
            let (a, b) = (&sp.nodes[i], &sp.nodes[(i + 1) % n]);
            let curve = CubicBez::new(
                at(a.point),
                at(a.handle_out.unwrap_or(a.point)),
                at(b.handle_in.unwrap_or(b.point)),
                at(b.point),
            );
            add(curve.bounding_box());
        }
    }
    out.map(|r| (r.x0, r.y0, r.x1, r.y1))
}

/// The path an op's coordinates are about, for the ops that carry any.
fn coordinate_target(op: &Op) -> Option<usize> {
    match op {
        Op::MoveNode { node, .. }
        | Op::MoveHandle { node, .. }
        | Op::SetPenHandles { node, .. } => Some(node.path_index),
        Op::AppendNode { path, .. }
        | Op::SetSubpaths { path, .. }
        | Op::MovePathBy { path, .. }
        | Op::RotatePath { path, .. }
        | Op::ScalePath { path, .. }
        | Op::FlipPath { path, .. }
        | Op::AffinePath { path, .. }
        | Op::SetPathBoxAngle { path, .. } => Some(*path),
        _ => None,
    }
}

/// `m` turns and scales evenly (a rotation, a uniform scale, possibly mirrored), so an angle means
/// the same thing on both sides of it.
fn conformal(m: Affine) -> bool {
    let [a, b, c, d, ..] = m.as_coeffs();
    let tol = 1e-9 * (a.abs() + b.abs() + c.abs() + d.abs()).max(1.0);
    ((a - d).abs() < tol && (b + c).abs() < tol) || ((a + d).abs() < tol && (b - c).abs() < tol)
}

/// `m` keeps the axes where they were, so a scale or flip along them stays along them.
fn axis_aligned(m: Affine) -> bool {
    let [a, b, c, d, ..] = m.as_coeffs();
    let tol = 1e-9 * (a.abs() + d.abs()).max(1.0);
    b.abs() < tol && c.abs() < tol
}

fn pivot(cx: &Option<f64>, cy: &Option<f64>) -> Option<Point> {
    match (cx, cy) {
        (Some(x), Some(y)) => Some(Point::new(*x, *y)),
        _ => None,
    }
}

/// `op` in its target shape's own coordinates, or `None` when it applies as it is: the shape has
/// no frame, or the op carries no coordinates.
pub fn localize(doc: &SvgDocument, op: &Op) -> Option<Op> {
    let path = coordinate_target(op)?;
    let m = path_frame(doc, path)?;
    let inv = m.inverse();
    let own = |p: &Point| map_point(inv, *p);
    let own_pivot = |cx: &Option<f64>, cy: &Option<f64>| {
        pivot(cx, cy)
            .map(|c| own(&c))
            .map_or((None, None), |p| (Some(p.x), Some(p.y)))
    };
    // The document-space transform `t` about the pivot (the shape's centre on screen when none is
    // given), carried into the shape's own coordinates. For the frames a shape-level op can't
    // express, such as a rotation inside a skewed group.
    let conjugate = |t: Affine, cx: &Option<f64>, cy: &Option<f64>| {
        let c = pivot(cx, cy).or_else(|| {
            let b = subpaths_bounds(&map_subpaths(m, &doc.paths[path].subpaths))?;
            Some(Point::new(
                (b.min_x + b.max_x) / 2.0,
                (b.min_y + b.max_y) / 2.0,
            ))
        })?;
        let about = Affine::translate((c.x, c.y)) * t * Affine::translate((-c.x, -c.y));
        Some(Op::AffinePath {
            path,
            m: (inv * about * m).as_coeffs(),
            cx: Some(0.0),
            cy: Some(0.0),
        })
    };
    match op {
        Op::MoveNode { node, to } => Some(Op::MoveNode {
            node: *node,
            to: own(to),
        }),
        Op::MoveHandle { node, which, to } => Some(Op::MoveHandle {
            node: *node,
            which: *which,
            to: own(to),
        }),
        Op::SetPenHandles { node, out } => Some(Op::SetPenHandles {
            node: *node,
            out: own(out),
        }),
        Op::AppendNode {
            path,
            subpath,
            point,
        } => Some(Op::AppendNode {
            path: *path,
            subpath: *subpath,
            point: own(point),
        }),
        Op::SetSubpaths { path, subpaths } => Some(Op::SetSubpaths {
            path: *path,
            subpaths: map_subpaths(inv, subpaths),
        }),
        Op::MovePathBy { path, dx, dy } => {
            let v = own(&Point::new(*dx, *dy));
            let o = own(&Point::new(0.0, 0.0));
            Some(Op::MovePathBy {
                path: *path,
                dx: v.x - o.x,
                dy: v.y - o.y,
            })
        }
        Op::RotatePath {
            path,
            degrees,
            cx,
            cy,
        } => {
            if conformal(m) {
                let mirrored = m.determinant() < 0.0;
                let (cx, cy) = own_pivot(cx, cy);
                Some(Op::RotatePath {
                    path: *path,
                    degrees: if mirrored { -degrees } else { *degrees },
                    cx,
                    cy,
                })
            } else {
                conjugate(Affine::rotate(degrees.to_radians()), cx, cy)
            }
        }
        Op::ScalePath {
            path,
            sx,
            sy,
            cx,
            cy,
        } => {
            if axis_aligned(m) {
                let (cx, cy) = own_pivot(cx, cy);
                Some(Op::ScalePath {
                    path: *path,
                    sx: *sx,
                    sy: *sy,
                    cx,
                    cy,
                })
            } else {
                conjugate(Affine::scale_non_uniform(*sx, *sy), cx, cy)
            }
        }
        Op::FlipPath {
            path,
            horizontal,
            cx,
            cy,
        } => {
            if axis_aligned(m) {
                let (cx, cy) = own_pivot(cx, cy);
                Some(Op::FlipPath {
                    path: *path,
                    horizontal: *horizontal,
                    cx,
                    cy,
                })
            } else if *horizontal {
                conjugate(Affine::scale_non_uniform(-1.0, 1.0), cx, cy)
            } else {
                conjugate(Affine::scale_non_uniform(1.0, -1.0), cx, cy)
            }
        }
        Op::AffinePath { m: t, cx, cy, .. } => conjugate(Affine::new(*t), cx, cy),
        Op::SetPathBoxAngle { path, angle } => Some(Op::SetPathBoxAngle {
            path: *path,
            angle: angle_to_own(m, *angle),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Affine, b: [f64; 6]) -> bool {
        a.as_coeffs()
            .iter()
            .zip(b)
            .all(|(x, y)| (x - y).abs() < 1e-9)
    }

    #[test]
    fn transform_lists_compose_left_to_right() {
        let m = parse_transform("translate(219.2 -11.0) scale(4.4)").unwrap();
        assert!(close(m, [4.4, 0.0, 0.0, 4.4, 219.2, -11.0]));
        assert!(close(
            parse_transform("translate(2-3)scale(2,3)").unwrap(),
            [2.0, 0.0, 0.0, 3.0, 2.0, -3.0]
        ));
        assert!(close(
            parse_transform("rotate(90 10 10)").unwrap(),
            [0.0, 1.0, -1.0, 0.0, 20.0, 0.0]
        ));
        assert!(close(
            parse_transform("matrix(1,0,0,1,1e1,.5)").unwrap(),
            [1.0, 0.0, 0.0, 1.0, 10.0, 0.5]
        ));
        assert!(close(
            parse_transform("skewX(45)").unwrap(),
            [1.0, 0.0, 1.0, 1.0, 0.0, 0.0]
        ));
        assert!(parse_transform("").is_some_and(|m| m == Affine::IDENTITY));
        assert!(parse_transform("wobble(3)").is_none());
        assert!(parse_transform("translate(1").is_none());
    }

    #[test]
    fn a_composed_transform_is_written_plainly() {
        let jar = "translate(219.2 -11.0) scale(4.4)";
        assert_eq!(
            compose_transform(Affine::translate((10.0, 0.0)), Some(jar)).as_deref(),
            Some("translate(229.2 -11) scale(4.4)")
        );
        assert_eq!(
            compose_transform(parse_transform(jar).unwrap().inverse(), Some(jar)),
            None
        );
        assert_eq!(
            compose_transform(Affine::translate((5.0, 0.0)), Some("rotate(30)")).as_deref(),
            Some("translate(5 0) rotate(30)")
        );
        assert_eq!(
            compose_transform(Affine::scale_non_uniform(-1.0, 1.0), None).as_deref(),
            Some("scale(-1 1)")
        );
    }

    #[test]
    fn a_mirrored_box_keeps_its_top_on_top() {
        let h = Affine::scale_non_uniform(-1.0, 1.0);
        let v = Affine::scale_non_uniform(1.0, -1.0);
        assert!((carried_angle(h, 0.3) + 0.3).abs() < 1e-12);
        assert!((carried_angle(v, 0.3) + 0.3).abs() < 1e-12);
        assert!((carried_angle(Affine::translate((4.0, 2.0)), 0.3) - 0.3).abs() < 1e-12);
    }

    #[test]
    fn tilts_cross_a_mirroring_frame_and_back() {
        let flip = Affine::scale_non_uniform(-1.0, 1.0) * Affine::rotate(0.3);
        let doc = angle_to_document(flip, 0.2);
        assert!((angle_to_own(flip, doc) - 0.2).abs() < 1e-12);
    }

    #[test]
    fn ink_bounds_follow_the_curve_not_its_handles() {
        // An arch whose handles reach y = -10 only bulges to y = -7.5.
        let sp = Subpath {
            closed: false,
            nodes: vec![
                crate::model::types::PathNode {
                    point: Point::new(0.0, 0.0),
                    handle_in: None,
                    handle_out: Some(Point::new(0.0, -10.0)),
                    node_type: crate::model::types::NodeType::Corner,
                },
                crate::model::types::PathNode {
                    point: Point::new(10.0, 0.0),
                    handle_in: Some(Point::new(10.0, -10.0)),
                    handle_out: None,
                    node_type: crate::model::types::NodeType::Corner,
                },
            ],
        };
        let (_, y0, _, y1) = ink_bounds(std::slice::from_ref(&sp), Affine::IDENTITY).unwrap();
        assert!((y0 + 7.5).abs() < 1e-9 && y1.abs() < 1e-9, "{y0} {y1}");
        let (x0, ..) =
            ink_bounds(&[sp], Affine::translate((5.0, 0.0)) * Affine::scale(2.0)).unwrap();
        assert!((x0 - 5.0).abs() < 1e-9);
    }
}
