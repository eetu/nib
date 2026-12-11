// The nib document model — pure data, no Svelte, no DOM. Everything editable is
// normalized to absolute cubic-bezier anchor nodes so one uniform shape covers
// M/L/H/V/C/S/Q/T/A on import and serializes back to a compact `d`.

export type Point = { x: number; y: number };

/** SVG `matrix(a b c d e f)`: x' = a·x + c·y + e, y' = b·x + d·y + f. The wire form of the
 *  `affinePath` op, in the same order SVG writes it so one notation covers both. */
export type AffineMatrix = [number, number, number, number, number, number];

/** A smooth node keeps its two handles collinear (mirror on drag); a corner
 *  node moves them independently. */
export type NodeType = "corner" | "smooth";

/** An anchor point plus its optional bezier control handles, stored in
 *  absolute document coordinates. A segment between two adjacent nodes is a
 *  straight line iff the outgoing handle of the first and the incoming handle
 *  of the second are both absent. */
export type PathNode = {
  point: Point;
  handleIn?: Point;
  handleOut?: Point;
  type: NodeType;
};

export type Subpath = {
  nodes: PathNode[];
  closed: boolean;
};

/** A single <path> element: its editable model plus what we need to write the
 *  edit back into the original SVG source without disturbing anything else. */
export type PathElement = {
  /** Stable id for selection — the element's `id` attr, else `path-<index>`. */
  id: string;
  /** Stable handle linking this path to its source tree node (empty for drawn paths). Not
   *  written to SVG; used by the core to reconcile edits back onto the right node. */
  uid?: string;
  /** 0-based position among editable shape elements in document order; maps to the
   *  live DOM node when rendering. */
  index: number;
  /** The `d` attribute exactly as it appeared in the source. */
  originalD: string;
  subpaths: Subpath[];
  /** Set once the user changes the geometry — only edited paths get their `d`
   *  re-serialized on export; everything else is preserved verbatim. */
  edited: boolean;
  /** True for paths drawn in-app (the pen tool): not present in the source, so
   *  they're appended on export and rendered from the model, not the imported
   *  DOM. */
  added?: boolean;
  /** Presentation attributes. For added paths this is the whole style (edited
   *  directly). For imported paths it's the style parsed from the source (used
   *  to display + reset); edits go to `styleOverride`. */
  attributes?: Record<string, string>;
  /** Style edits to an imported path — merged over `attributes` and spliced
   *  into the source tag on export (keeps everything else byte-for-byte). */
  styleOverride?: Record<string, string>;
  /** The imported path's opening `<path …>` tag exactly as in the source —
   *  the anchor for surgical d/style rewrites on export. */
  originalTag?: string;
  /** Soft-deleted: kept in the array (so indices stay stable + undo restores
   *  it) but omitted from render, hit-testing, and export. */
  deleted?: boolean;
  /** The user renamed this path — write its `id` into the exported markup. */
  renamed?: boolean;
  /** Per-path visibility toggle (hidden = dropped from render + display:none on export). */
  hidden?: boolean;
  /** Editor-only lock: a locked path isn't hit-testable/selectable on the canvas (not exported). */
  locked?: boolean;
  /** The tilt of this path's selection box, radians clockwise — accumulated by every rotation
   *  applied to it. Geometry is baked in document space, so this is the only record of which way
   *  the shape was turned; bounds measured in the frame it names give the box its own axes. An
   *  editor annotation like `locked`: never exported to SVG. */
  boxAngle?: number;
  /** Client-side only, on a shape inside a transformed group: its geometry in its own
   *  coordinates, which is what the canvas draws inside that group. `subpaths` and `boxAngle` are
   *  then the document's view of it, which everything else (hit-testing, the overlay, snapping,
   *  ops) works in. */
  ownSubpaths?: Subpath[];
};

export type ViewBox = {
  minX: number;
  minY: number;
  width: number;
  height: number;
};

/** A live boolean group's computed render geometry + the paint it inherits (subject style).
 *  Derived by the core each snapshot (not stored on the doc); the canvas renders these. */
export type BooleanResult = {
  /** The boolean group node's stable uid (the canvas keys the painted result on it). */
  uid: string;
  subpaths: Subpath[];
  attributes: Record<string, string>;
  /** Uids of the group's operand paths — so the overlay can outline the editable sources. */
  operandUids: string[];
};

export type GradientStop = { offset: number; color: string; opacity?: number };

/** A gradient parsed from the imported source `<defs>` (via the render tree). `editable` = it fits
 *  nib's model (objectBoundingBox units, no gradientTransform/spreadMethod/focal point) → can be
 *  adopted into `doc.gradients` + edited in place; otherwise it's shown read-only. Coords mirror
 *  the `Gradient` model (objectBoundingBox fractions). */
export type ImportedGradient = {
  kind: "linear" | "radial";
  stops: GradientStop[];
  editable: boolean;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  cx: number;
  cy: number;
  r: number;
};

/** A gradient paint, referenced by fill/stroke as `url(#id)` and injected into `<defs>` on
 *  export. Coords are objectBoundingBox fractions (0..1). Matches the Rust `Gradient`. */
export type Gradient = {
  id: string;
  kind: "linear" | "radial";
  stops: GradientStop[];
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  cx: number;
  cy: number;
  r: number;
};

/** A node in the canvas's declarative render tree (the root `<svg>`'s children). Elements carry
 *  tag + attrs + children + `uid`; editable shapes (uid matches a `doc.paths` entry) are redrawn
 *  from the model as `<path>`, everything else renders verbatim. Matches the Rust `RenderNode`. */
export type RenderNode =
  | {
      kind: "element";
      uid: string;
      tag: string;
      attrs: Record<string, string>;
      children: RenderNode[];
      hidden: boolean;
      /** Set on a live-boolean `<g>` — the canvas paints the computed result (from
       *  `booleanResults`, keyed by this node's `uid`) instead of recursing into the operands. */
      booleanOp?: "union" | "subtract" | "intersect" | "exclude";
    }
  | { kind: "text"; text: string };

export type SvgDocument = {
  /** Original SVG text, kept so unedited markup exports byte-for-byte. */
  source: string;
  viewBox: ViewBox;
  paths: PathElement[];
  /** Gradient paints, injected into a `<defs>` on export. */
  gradients?: Gradient[];
  /** What the artwork is meant to be seen against (`#rrggbb`), e.g. dark for a dark-theme logo.
   *  Saved with the document, never exported; absent = transparent (the checker). */
  backdrop?: string | null;
};

/** A `<text>` label's type-setting, as the core reads it off the document (`Editor.textInfo`) —
 *  what the app needs to find matching font bytes before outlining it. `family` is the CSS list as
 *  authored (`Inter, Helvetica, sans-serif`), since only the host knows which faces exist. */
export type TextRun = {
  text: string;
  /** Where this run starts, when it says so; absent = continue from the previous run. */
  x?: number;
  y?: number;
  fontSize: number;
  letterSpacing: number;
  anchor: string;
  /** This run's own font properties — a `<tspan>` may differ from its label. */
  family: string;
  weight: string;
  style: string;
};

export type TextInfo = {
  uid: string;
  /** The human-facing label (its SVG `id`), empty when it has none. */
  name: string;
  text: string;
  family: string;
  weight: string;
  style: string;
  fontSize: number;
  x: number;
  y: number;
  letterSpacing: number;
  anchor: string;
  /** The label's words as positioned, styled runs: one for a plain `<text>`, one per `<tspan>`
   *  otherwise. The fields above describe the label as a whole and mirror the first run. */
  runs: TextRun[];
};

/** Addresses one anchor node inside the document — the unit of selection and
 *  the identity a drag operates on. */
export type NodeRef = {
  pathIndex: number;
  subpathIndex: number;
  nodeIndex: number;
};

export function nodeRefEquals(a: NodeRef | null, b: NodeRef | null): boolean {
  if (!a || !b) return a === b;
  return (
    a.pathIndex === b.pathIndex && a.subpathIndex === b.subpathIndex && a.nodeIndex === b.nodeIndex
  );
}

/** A parametric primitive — the payload of the core's addShape/setShape ops. Matches the
 *  Rust `ShapeSpec` (serde tag "shape"). Shapes are built into ordinary editable paths. */
export type ShapeSpec =
  | { shape: "ellipse"; cx: number; cy: number; rx: number; ry: number }
  | { shape: "rect"; x0: number; y0: number; x1: number; y1: number; rx?: number; ry?: number }
  | { shape: "line"; x0: number; y0: number; x1: number; y1: number }
  | { shape: "polygon"; cx: number; cy: number; r: number; sides: number; rotation: number }
  | {
      shape: "star";
      cx: number;
      cy: number;
      outer: number;
      inner: number;
      points: number;
      rotation: number;
    };
