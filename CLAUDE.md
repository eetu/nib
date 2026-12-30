# nib — repo overview

A direct-manipulation SVG **path editor**: paste/open an LLM-generated SVG, drag
its anchor points and bezier handles, snap endpoints together to close loops,
save back. The LLM roughs out the shape; nib does the last-5% by-hand tuning
that prose can't. Sibling in eetu's homebrew family ([halo](../halo),
[ocular](../ocular), [scribe](../scribe)) — shares the halo-design system.

**A Rust/WASM core + a SvelteKit SPA.** The editing engine — document model,
operation vocabulary + reducer, geometry, parse/serialize, snapping, undo history
— lives in a Rust crate (`core/`, `nib-core`) compiled to **WASM**. The SPA is the
view + interaction layer over it: the `document` store is a thin facade that drives
the WASM `Editor` with **ops** and mirrors its `state()` back into Svelte runes.
One engine, so the *same* core runs native in the backend (`backend/`, `nib-backend`):
documents as files in a folder + realtime sync + an MCP tool surface. It runs two ways —
**deployed** (OIDC users, each with a folder) and **local** (`nib serve <dir>` on one of
the user's own folders, which the `@anarkisti/nib` Vite plugin in `npm/` launches). The
**live demo** stays the standalone editor, a static build on **GitHub Pages**
(`.github/workflows/pages.yaml` → https://eetu.github.io/nib/) with `fallback:
index.html` (the family backend contract), reading/writing the user's files via the File
System Access API. The SPA stays the editor, never a place logic migrates out of.

## Layout

```
core/             Rust nib-core engine → WASM (browser) + native (backend):
                  model, ops + reducer, geometry, parse/serialize, snap, undo
backend/          rust-axum nib-backend: files store, sessions, sync, MCP, OIDC;
                  `nib-backend serve <dir>` is local mode
frontend/         SvelteKit (Svelte 5 runes) + Vite SPA, adapter-static → dist/;
                  consumes core/pkg (wasm-pack output) via a link: dep
npm/              @anarkisti/nib: Vite plugin + `nib` command + per-platform
                  binary packages (platforms/*), published by release.yaml
.claude/skills/   nib-design skill (glyph, wordmark, layout, voice)
justfile          task runner (just dev / build / validate / test / test-e2e)
```

Per-area detail in `frontend/CLAUDE.md`.

## Conventions (the load-bearing invariants)

- **Model + ops + geometry live in the Rust core** (`core/src`, `nib-core`),
  compiled to WASM. Paths normalize to absolute cubic-bezier anchor nodes
  (M/L/H/V/C/S/Q/T/A fold in via `kurbo::BezPath::from_svg`, quads elevated to
  cubics); every edit is an `Op` applied by a pure reducer, and the Svelte
  `document` store is a thin facade over the WASM `Editor`. The TS unit tests were
  ported to `cargo test` as the parity oracle. The parallel TS *engine*
  (parse/serialize/edit) is gone; `frontend/src/lib/model` + `snap` keep only the
  pure client render + hit-test + snap helpers the canvas/tools need locally, plus
  the TS type contract for the untyped WASM boundary — the authoritative engine is
  the Rust core.
- **Native document model = the single source of truth (Phase C).** The engine's
  `SvgDocument` + structural `Tree` (nodes, geometry, styles, gradients, and every node's
  stable `uid`) is the authoritative model, serialized as **versioned JSON**
  (`Editor::toModel`/`loadModel`, `schemaVersion`). The backend persists + serves *this*
  (a sidecar beside each SVG file — see Phase C), and a client **loads the model** — it never
  re-parses SVG to sync. **SVG (and any future format) is import/export
  only.** This is what makes co-editing correct: identity is shared, so ops (structural
  uid-ops included) replay on every client. Standalone/browser-only still round-trips SVG
  fine; the model just rides in localStorage. *(JSON now; a binary serde encoding or a CRDT
  are documented future swaps behind the same types.)*
- **Dual identity — every node carries a `uid` AND a `name`.** `uid` = a stable, globally-
  unique (UUID) machine id, minted **once** at creation by whoever makes the node, **carried
  in the op** (create-ops carry it; the op funnels — frontend `stampCreateUid`, backend
  `ensure_create_uid` — stamp one if absent) and stored in the model, so no client ever
  re-invents it. `name` (the SVG `id`) = the human-facing label a co-author refers to ("the
  hand"): semantic, mutable, may collide. The MCP **`find`** tool resolves a name to candidate
  object(s) so the LLM disambiguates ("left or right?") instead of guessing. Rename changes
  `name`, never `uid`. This is the load-bearing invariant for human↔LLM co-authorship.
- **SVG export is canonical.** SVG is an *export* format now, not the store of record, so
  `to_svg` regenerates the whole document cleanly from the model (`serialize_canonical`):
  every element re-emitted from its tag+attrs, but **only an edited shape's geometry
  regenerates** (`p.edited` in `reconcile_node`): an untouched path keeps its `d` as written and
  an untouched primitive its attrs. That's sound because projection parses `d` as written, with
  no ancestor transform folded in, so an unedited shape's attrs *are* its model geometry — and
  it's what makes a recolour a one-line diff rather than every number in the file reformatted.
  **Primitives kept** — a form-preserving `<rect>`/`<circle>`/… stays that primitive (via
  `refit`), only a freeform reshape falls to `<path>`. Canonical export also **re-derives the
  whitespace** (`serialize_tree_pretty`):
  the source's indentation rides in the tree as `Node::Text`, and structural edits
  (delete/group/reorder/move) strand it — blank lines, group children jammed on one line,
  a brought-to-front node flush against `</svg>`. So the clean export drops blank text
  nodes and pretty-prints instead: one element per line, indented by **the source's own unit**
  (`indent_unit`: the whitespace after the root's first newline, tabs or spaces, or nothing when
  the children sit at column 0; two spaces only for a one-liner — a file re-indented on save is a
  whole-file diff), regenerated close
  tags, self-closing when empty (that's what keeps it a **fixed point** — re-save = same
  bytes), one trailing newline. Elements with *significant* content (`<text>`/`<tspan>`/
  `<style>`/CDATA/`xml:space="preserve"`) emit their children inline + verbatim, so nothing
  that renders is disturbed — a label **by its tag**, since one made only of `<tspan>`s holds no
  text of its own yet the gap between two tspans is a space on screen. Byte-for-byte preservation is dropped as a contract; a faithful
  byte-preserving serializer (`serialize_via_tree`, no pretty pass) is retained for
  round-trip tests + as a capability, but isn't the default. The native model — not any SVG
  form — is the identity substrate.
- **One representation: the document tree** (`core/src/model/tree.rs`, `Node`/`Tree`).
  Imported *and* drawn content are nodes in the same tree — imported nodes parse from
  source, keeping their verbatim spans for the byte-preserving serializer; **drawn (added) paths** are `<path>`
  nodes created by `add_drawn` (a fresh uid, appended to the root = top of z-order),
  carrying `added: true` + their whole style in `attributes`. Every editable shape
  projects to a flat `PathElement` (by `uid`) that tools/geometry/undo run on; edits
  reconcile back onto its node by uid on serialize. There is **no separate drawn
  zone** — the canvas renders one `g.artwork` from `editor.renderTree()`, the LAYERS
  panel renders the same tree, and export walks the same tree.
- **A text node holds raw XML, not characters.** `Node::Text` keeps its source bytes (entity
  references, CDATA) so an untouched label re-emits exactly. Every reader of the words — the render
  tree, `text_info` and shaping — decodes through `xml_text`, and every writer (`SetNodeText`,
  `AddText`) escapes through `escape_text`. Skip the first and `in&#160;umpio` renders as those
  nine characters; skip the second and a typed `&` exports XML nothing can parse.
- **The canvas stands a group in for the root `<svg>`.** It draws the root's *children* inside an
  `<svg>` of its own, so `g.artwork` carries the root's presentation attributes
  (`rootPresentation()`: `fill`, `stroke`, fonts, `style`, …). Without them a logo whose outlines
  rely on a root `fill="none"` paints every outline solid black.
- **Groups = `<g>` nodes at any nesting depth.** The Inspector **LAYERS** panel *is*
  the object tree: every path/shape is a row, every `<g>` a collapsible group (nested,
  reversed so top-of-stack shows first), **z-order = document order**. **Group**
  (`GroupNodes {uids,uid,name}`) wraps sibling nodes in a new `<g id="name">`;
  **Ungroup** (`UngroupNode`) splices its children back into the parent; **reorder**
  (`ReorderNode {uid,forward}`, bring-forward/send-backward in the row context menu)
  swaps a node with its adjacent element sibling; **drag a row** (`MoveTreeNode {uid,refUid,
  position}`) reorders arbitrarily + moves nodes in/out of groups (before/after a sibling, or inside
  a group). **Show/hide** is per-node
  (`SetNodeHidden` → `Node.hidden`, a group + its subtree) or per-path (`SetPathHidden`
  → `PathElement.hidden`); both export `display="none"`. *Caveat:* `GroupNodes` needs the selection to
  share one parent (top-level selections always do); cross-level grouping is a no-op.
- **Live (non-destructive) booleans** are a `<g>` node with `Node.boolean_op` set
  (union/subtract/intersect/exclude). Its element children stay editable **operands**;
  the doc renders + exports the *computed* boolean of them (subject = the first child
  that fills), recomputed live as operands change. This is a **parametric concept SVG
  can't express**, so it lives in nib's model (the tree is persisted in localStorage) —
  on **serialize the `<g>` bakes to one `<path/>`** (source = export = valid SVG
  everywhere), and re-parsing edited source flattens it to a plain group (lossy but
  graceful). The computed geometry is *not stored on the doc* — the core recomputes it
  in `state()` from the tree over live `doc.paths` and hands the UI
  `EditorState.booleanResults` (`{uid, subpaths, attributes, operandUids}` per group,
  keyed by the group node's uid). Ops: `SetNodeBoolean {uid,op?}` (set/flip/flatten);
  the facade's `makeBooleanGroup` does `GroupNodes` + `SetNodeBoolean` as one undo step.
  Frontend: `EditorCanvas`'s `renderNode` paints a `<g booleanOp>` node's computed
  result (from `booleanResults`, keyed by uid) instead of recursing into the operands;
  operands stay **hit-testable via model geometry** (click/drag/node-edit → live re-cut)
  and show as faint dashed outlines in the Overlay (by `operandUids`) when the group is
  active. UI: a "live (non-destructive)" toggle on the multi-select boolean buttons +
  palette + a group-header badge/context-menu. Distinct from the **destructive**
  `BooleanOp` (bakes + deletes inputs immediately).
- **Interaction follows the family discipline** (`homebrew:halo-interaction`), and where nib
  deviates it says so here. **One context menu** (`lib/menu.svelte.ts` + `ContextMenu.svelte`,
  mounted at the app root so no panel can clip it): every surface that has verbs calls
  `openMenu(event, subject, items)` and none renders its own. The browser's menu is suppressed
  **app-wide** except in text fields — checked against the real target at the window, since an
  ancestor handler is how a number input silently loses paste. Canvas objects, nodes, LAYERS rows,
  groups and file rows all answer; a verb that doesn't apply is **greyed with the reason**
  rather than filtered out. There is deliberately **no scrim**: closing on a window-level
  pointerdown lets the click through, so right-clicking a second shape *moves* the menu to it.
  **One `Modal`** owns veil, focus, Escape, geometry and Enter-to-confirm (with the guard that a
  focused button keeps Enter); every dialog is built on it, with `align="top"` the single knob (a
  launcher sits near the top, a question in the middle). **`askConfirm`** replaces the browser's
  `confirm()` and is reserved for what undo can't take back. **Selection vocabulary is one cue per
  meaning:** solid accent border = selected, dashed = borrowed (a live-boolean operand), marching
  ants = marquee, and the pen's dashed rubber band is a live aid that exists only under the hand.
  *Deviation:* the canvas selection box takes the accent border **without** the family's soft fill
  — tinting artwork you're trying to judge is worse than useless.
- **A reload is undoable** (`workspace.savedSvg`): undo lives in memory, so without a baseline a
  reload is the one gesture that makes every unsaved change permanent. The document as it last
  stood on disk is persisted beside the working draft, and **Revert** (⌘K, asks first) goes back
  to it. Loading *any* source bumps `treeVersion`, because re-parsing mints fresh uids even for
  identical markup — without it, reverting to the same bytes leaves the canvas drawing a cached
  tree whose uids match nothing, i.e. blank.
- **The canvas size is a chosen thing** (`SetViewBox` → `doc.view_box` + `view_box_explicit`).
  Export normally *grows* the viewBox to cover content drawn outside it, so a shape that wandered
  past the edge isn't clipped when the file is reopened elsewhere — right for content that
  escaped, wrong for a size someone picked, since cropping is the entire point of setting a
  smaller canvas. So an explicit size exports verbatim and the net is off; it also always rewrites
  the emitted attribute, because then the declared box *is* the computed one and the only stale
  copy left is in the source text. **A file that declares its own `width` and `height` is just as
  chosen** (`sized`): it's an artboard, so content past the edge is cropped rather than one stray
  drag changing the image's size and aspect wherever it's embedded; widening it is a deliberate
  `SetViewBox` ("fit canvas to artwork"). So growth is for a viewBox-only drawing, and measures
  **ink** (tight curve bounds through each shape's frame, hidden/deleted skipped), not control
  handles, which routinely overshoot a curve. A `SetViewBox` **scales `width`/`height` with the
  box** (by new over declared, keeping the unit, `%` left alone): a box widened under a fixed width
  would render the same drawing smaller.
- **Two coordinate systems in the canvas.** Artwork is drawn in a scaled `<g>`
  (document units); the editing overlay is drawn in screen space so handles stay
  a constant pixel size at any zoom. `viewport.toScreen/toDoc` bridge them.
- **A shape keeps its own coordinates; whatever edits it speaks the document's**
  (`core/src/model/transform.rs`). A path inside `<g transform="translate(…) scale(4.4)">` holds
  its geometry as written, which is what keeps an edit a one-line diff, so its **frame** (every
  ancestor's `transform` composed with its own; `<defs>` and the root skipped) maps it to where
  it's drawn. Ops carry **document** coordinates and `ops::apply` `localize`s the
  coordinate-carrying ones into the shape's frame before the reducer: a rotation stays a rotation
  under a conformal frame, scale/flip stay themselves under an axis-aligned one, anything else
  becomes a conjugated `AffinePath`, and a `box_angle` is turned (and mirrored) across too. Doing
  it in the core is what makes peers and MCP right for free: they replay the same op through the
  same frame. Readers get a document-space view — `state().framedPaths` → the store's `doc`
  (`shownAsDrawn`, keeping `ownSubpaths` for the canvas, which draws inside the group that applies
  the rest) while `#coreDoc`, the core's own, is what persists; MCP reads through `shown()`
  (`document_view`). Core code reading `doc.paths` sees **own** coordinates: use
  `framed_paths`/`ink_bounds` for where a shape is drawn.
  **Structural ops keep the drawing as it was**, since a group gives its children both a frame and
  the presentation they inherit. `UngroupNode` hands each child the group's `transform`, every
  inherited property it doesn't set itself, and its opacity (`tree::push_down`); a `clip-path`,
  `mask` or `filter` has no exact per-child form and is lost. `MoveTreeNode` across frames gives the
  node the difference as its own `transform` (`compose_transform`, written as plainly as it reads,
  and removed when it cancels). `DuplicateNode` copies a subtree to just above its source, in the
  same parent, and places it through a document-space matrix: baked into a shape, ahead of anything
  else's `transform`. That's what keeps a copy of the jar's dot the jar's size and stroke; a copy
  added at the root would be neither. One trap: **a drawn path's attributes are the model's**
  (`PathElement.attributes`, regenerated over its element on export), so anything that writes an
  attribute onto its tree node has to write it there too (`set_node_transform`); an imported
  shape's are re-read from its element on every re-projection.
- **Tools are a pluggable seam** (`frontend/src/lib/tools`): each is
  `{ id, cursor, begin() → DragSession?, hover?() }`. Add a tool = add a module +
  registry entry; the rail groups them (`ToolRail`: select · create · transform · nodes) so
  it stays scannable as they grow. `hover()` drives live aids (pen rubber-band,
  circle centre-snap). Tools: select/move, pen (draw new paths — and *resume*
  an open subpath by clicking either endpoint; grabbing the head reverses the
  subpath so appends still run off the tail, via `editor.reverseSubpath`), text, eyedropper,
  the shape primitives circle/rect/line/polygon/star, rotate, tilt, add-node, delete-node. A
  primitive is drawn as an editable path built from a `ShapeSpec` (`AddShape`/`SetShape`), not a
  native `<circle>`/`<rect>`.
  **`TRANSFORM_TOOLS`** (`tools/types.ts`) names the tools that work on the selection's *box* rather
  than its nodes (rotate, tilt): while one is active anchors are neither drawn nor hit-tested. That
  isn't decluttering — a circle's four anchors sit exactly on its box's edge-midpoint handles and
  anchors win the hit-test, so without it the tilt tool could not grab an ellipse at all.
- **Rotate about a movable pivot is its own tool** (`tools/rotate.ts`, `e`, advanced-only). The
  select tool's box turns about the box centre, which covers most rotation; what it can't do is
  swing a shape *around something else* — an arm about a shoulder, a spoke about a hub. A pivot
  handle inside the select tool would sit exactly where drag-to-move and double-click-to-node-edit
  already live, so it lives in a tool where nothing competes for the canvas. **A click places the
  pivot, a drag turns the selection about it** (decided at release, past a few px of travel), and
  dragging the pivot itself moves it, snapping to the selection box's corners/midpoints/centre.
  `tools.pivot` (doc units, `null` = the selection's centre) is deliberately **not persisted** and
  clears when the selection changes: a pivot belongs to the shape you're working on, and a stale
  one rotates the next shape into orbit. Numeric **rotate and skew honour it too** — with the
  marker on screen, typing an angle has to mean what dragging one means. The op vocabulary already
  took a pivot (`RotatePath {cx, cy}`, one shared pivot for a multi-selection), so this is UI over
  a core that was ready — and MCP gets the same rotation without knowing the tool exists.
  **The box turns while you turn it and stays turned** (Pixelmator-style), which needs the tilt
  *stored*, because the geometry isn't: a rotation bakes into the anchors. So `PathElement`
  carries **`box_angle`** — radians, accumulated by `RotatePath` (and negated by `FlipPath`),
  settable live by a drag via `SetPathBoxAngle`. Bounds are then measured **in the frame it names**
  (`orientedBounds` = tight bounds of the geometry rotated back by −θ; `framedCorners`/
  `framedCenter` put them back), which is what gives a turned shape a box that hugs it. That falls
  out of the same arithmetic for free during a drag: geometry and angle turn *together*, so bounds
  measured in the turning frame keep their size and the box swings instead of breathing
  wide-to-tall — the old `interaction.rotation` "draw the box the drag started with" store is gone.
  The point of a turned box is that its handles are the shape's **own axes**, so **the scale drag
  runs entirely in that frame** (`handleAnchor` on the framed bounds, the cursor rotated in,
  `scaleSubpathsFramed` out) — otherwise the east handle would travel along the box's edge while
  the shape stretched across the document's x. `editor.selectionFrame` is the one source for box +
  hit-test + drag; **a multi-selection only takes a tilt when its members agree on one** (turning a
  group about a shared pivot leaves them equal, so the common case works; a box at one member's
  angle around differently-turned shapes would hug none of them). `box_angle` is a **nib
  annotation like `locked`** — it rides the native model (persists + syncs) and is **never written
  to SVG**, so a round-trip through a file comes back upright; storing a real element `transform`
  instead would survive that, at the cost of every document-space consumer having to compose it.
  The Inspector's numeric X/Y/W/H stays **document-space** on purpose: X/Y there is a corner you
  can point at, and the fields scale along the axes they're quoted in.
  **A non-shape element reaches the same place by a different route: its rotation is already
  stored** — the composed `transform` matrix on the node, so it needs no `box_angle`. Its box is
  measured as the element's *own* untransformed `getBBox()` mapped through its `getScreenCTM()`
  (which includes that matrix): turned while turning, still turned afterwards. A
  `getBoundingClientRect` can't do this — it's the axis-aligned box *around* a turned label, so a
  box drawn from it snaps upright on release and can't say which way the label's own edges run.
  That last part is the point: the handles land on the label's **own axes**, so **scale and rotate
  compose on the element's side** (`m0 · L`, in the space `getBBox` lives in) rather than the
  parent's — dragging the east handle of a box turned 30° widens the label along its own baseline
  instead of shearing it out across the parent's x. Move stays in the *parent* space, since
  "follow the cursor" is a screen direction. Both mappers are captured once per gesture.
- **Tilt is affine, and that's the whole design** (`tools/distort.ts`, `k`, advanced-only). Dragging
  a box edge leans the shape with the opposite edge pinned; one drag carries both halves, since the
  motion *along* the edge shears and the motion *across* it foreshortens — which is what reads as a
  face tipping away rather than as two operations. It is **flat/parallel projection, not
  perspective**: parallel edges stay parallel. The reason is a hard one and worth keeping — an
  affine map sends a cubic bezier to a cubic, so mapping the anchors *and their handles* IS the
  transform (exact, reversible, `affine_subpaths`), whereas a projective map sends a cubic to a
  **rational** cubic that SVG cannot express, so true vanishing-point perspective must subdivide and
  approximate to a tolerance. That makes real perspective a live/parametric node like a live boolean
  (recomputed, baked on serialize) rather than an op — deliberately post-1.0. Only the four **edge**
  handles are live: a corner drag can't specify an affine map (pinning the opposite corner leaves
  two free — one equation, two unknowns), and its honest resolution is the general quad this tool
  exists to avoid, so corners and the knob aren't drawn. The core op is **`AffinePath {path, m, cx,
  cy}`** — SVG's own `matrix(a b c d e f)` about a pivot — which exists because **skew had no op**:
  the numeric and interactive versions wrote a wholesale `SetSubpaths`, so the intent never reached
  the core and MCP could rotate/scale/move/flip but not shear. It sits *alongside*
  `RotatePath`/`ScalePath` (those carry an intent a bare matrix can't — rotation accumulates
  `box_angle`) and deliberately leaves `box_angle` alone, since a sheared shape has no single tilt.
  MCP gets `skew` (degrees) and `transform` (raw matrix) over it.
- **The selection box is a `BoxFrame` — points, not a rect** (`tools/transform.ts`): four screen-
  space corners plus the eight handles, the knob, and the box's tilt. A turned box can't be an
  `x/y/width/height` rect plus a rotation without the drawing and the hit-test each doing that
  arithmetic separately, which is how they drift apart; points are the one representation both
  share (`Overlay` traces a `<polygon>`, `frameHit`/`insideQuad` measure the same points). The
  upright case is the degenerate one, so shapes and elements draw through the same snippet — and
  when a path finally stores an angle, it supplies turned corners and nothing else changes. Only
  the parts drawn at a fixed pixel size read `frame.angle`: the handle squares and the resize
  cursors (`transformCursor(handle, angle)` — an `ew-resize` arrow on a 45°-turned box points
  somewhere the drag won't go).
- **Selection = node + path (+ element).** `selection` is the active node;
  `selectedPath` is an explicit path selection (LAYERS row / path-body click).
  `selectedPathIndex` is the effective selected path: the selected node's path if
  any, else `selectedPath`. The STYLE panel targets it. `selectedElementUid`
  (orthogonal — each clears the other) selects a **non-shape element** (text/image/
  use) by its tree `uid`; the Inspector's element section edits it. **Group selection
  (Figma-style):** clicking a shape inside a `<g>` selects the whole outermost group
  (`selectGroup` → its member path indices as a multi-selection + `selectedGroupUid` to
  mark it a group, so clicking a member doesn't reduce it); double-click drills in to
  node-edit that shape.
- **Non-shape elements (text/image/use) are transformable objects (E4).** They
  aren't editable paths (no anchor geometry), so they carry no `PathElement`;
  instead the canvas selects them by `data-uid` on the rendered DOM (when the model
  hit-test misses), measures their box from the rendered DOM (`getBoundingClientRect`
  — the model can't know font metrics), draws the shared transform box, and
  move/resize/rotate compose an SVG `transform` matrix on the node (a plain move with
  no existing transform edits `x`/`y` for clean markup). Ops: `SetNodeAttr {uid,key,
  value?}` (any attr — x/y/width/height/transform/fill/font-size) + `SetNodeText
  {uid,text}` (content). The Inspector element section edits authored attrs + text.
  **The gesture math runs in the element's PARENT coordinate space, not document
  space** (`localMapper` in `EditorCanvas`, captured once per gesture) — both the
  composed `transform` and the `x`/`y` written are interpreted there, so a doc-space
  delta is only right for an element sitting in the artwork root. Nested under a
  `<g transform="scale(8)">` it moved eight times too far. The transform box is still
  *drawn* from the doc-space measured box; the grabbed anchor/centre are mapped across,
  so the anchor stays under the handle whatever the ancestors do.
  **Double-clicking a `<text>` edits its words in place** — an input overlaid at the
  label's own rendered size, seeded + select-all, Enter/blur commits one `SetNodeText`
  undo step, Escape abandons. It resolves the target through `selectedElementUid`, not
  `e.target`: pointerdown captures the pointer on the `<svg>`, which retargets the
  compatibility mouse events so the double-click never reports the `<text>` itself.
  A `<text>` with element children (tspans) stays Inspector-only, where it gets **a field per
  tspan** (`SetNodeText` on that tspan's uid; text between tspans shows read-only) — a single
  string would silently flatten that structure.
- **Text converts to outlines** (`TextToPath {uid,d}`) — the escape hatch out of the
  previous bullet's limits: a label carries no anchor geometry, so it can't be node-edited,
  boolean'd or offset, and it renders wrong wherever the font is missing. Converting replaces
  the `<text>` node **in place, keeping its uid** with a `<path>` of its shaped glyphs, so it
  projects as an ordinary editable path; presentation (fill/stroke/transform/class/id) rides
  along, type-setting attrs (`font-*`/`x`/`y`/`text-anchor`/…) drop. Destructive + one undo
  step, and **explicit** — a text is never auto-outlined into a boolean (`node_operands` skips
  non-shape children, so a label in a boolean group is simply ignored until converted).
  **Shaping lives in the core** (`core/src/text.rs`, rustybuzz + ttf-parser → HarfBuzz-grade
  ligatures/kerning/RTL/complex scripts), but **font bytes are a host resource, not document
  state**: the browser reads them from the **Local Font Access API** (Chromium-only,
  permission-gated) or a **picked `.ttf`/`.otf`/`.ttc`/`.woff2` file, cached per
  family+weight+style in IndexedDB (`lib/text/fonts.ts`, `lib/persistence/idb.ts`); the backend
  resolves them with **fontdb** (`backend/src/fonts.rs`, which also gives `render_document` real
  text; the container image bundles a curated Liberation + DejaVu set — see Deployment).
  **`.woff2` is decoded in-core** (`wuff`, brotli-only features → Brotli plus reversing WOFF2's
  glyph-table transform), because a font *download* is a `.woff2` — it's what someone actually has
  on disk when they go looking for a face. Every font-taking entry point decodes it transparently;
  `Editor.decodeWoff2` exists so the browser can *cache the decoded face* instead of decompressing
  the same download on every conversion. Malformed bytes yield no faces rather than a panic, which
  is how the picker rejects a non-font. **Shaping + WOFF2 are the `.wasm`'s bulk** — 895KB → 1.7MB
  optimized (656KB gzipped), ~590KB of that rustybuzz and ~210KB the decoder; a first visit pays
  it once, then the browser caches it. Accepted deliberately: correct shaping and the format fonts
  actually ship in are worth more than the bytes. *If first load ever does become the problem, the
  answer is a **smaller first-load bundle**, not less capability* — the engine splits along an
  obvious seam (geometry + ops boot the editor; shaping and the WOFF2 decoder are only needed the
  first time someone outlines a label), so those move to a second module fetched on demand. That
  costs another wasm-pack target in the justfile, the Dockerfile and CI, which is why it isn't
  worth doing before the size is felt. **A collection needs choosing:** an
  installed face is identified by its PostScript name (`faceIndexFor`), but a picked `.ttc` says
  nothing about which face the label wanted, so `bestFace` scores them on the asked-for slant and
  weight — taking face 0 outlines a bold heading in regular, which reads as a shaping bug rather
  than a wrong face. **A substitution is announced** (`workspace.notice`, the calm twin of the
  error bar): the outlines are right either way, but they're no longer the letterforms the document
  named, and silence there reads as nib having mangled the text. The op carries the
  **computed `d`** — the author has the font, a peer replaying the op doesn't need it, which is
  what keeps sync and MCP correct. **A tspan label converts as the lines it is:** `TextInfo.runs`
  is one positioned, styled run per `<tspan>` (nested ones flatten — what matters downstream is the
  sequence of positioned strings, not the nesting), and `outline_runs_d` shapes them in order,
  each starting where it says to and otherwise continuing from the previous run's pen, so
  `<text>a<tspan>b</tspan></text>` reads "ab" while a two-tspan label keeps its two lines. That's
  what makes design-tool exports (Figma/Illustrator write multi-line text as tspans) outlinable at
  all. **One font shapes a whole label**, so a tspan asking for another family changes typeface —
  `TextInfo::foreign_families` reports which, and both the notice and the MCP ack say so rather
  than letting it pass silently. `Editor::text_info`/`text_infos` resolve what's outlinable + which
  font it asks for. Surfaces: Inspector "convert to outlines", ⌘K (one / all), MCP `outline_text`.
  *(Clicking a label to select it climbs past the `<tspan>`'s own `data-uid` — every rendered node
  has one, and the label is the object; the run inside it isn't.)*
- **Object vs node mode (one tool, like Figma), switched by double-click.** The
  select tool defaults to **object mode**: clicking a path selects it
  (`objectSelected` = a path selected with *no* node *and* not node-editing) and
  the Overlay draws the **transform box** — a dashed box (padded, `SELECT_PAD_PX`)
  + **8 resize handles** + a **rotate knob** above the top-centre + an accent
  **centerline** (light casing + accent core so it reads on any stroke). Drag a
  corner (both axes) / edge (one axis) to scale about the opposite anchor (shift
  keeps aspect), drag the knob to rotate about the box centre (shift → 15° steps),
  drag the body to move the whole shape. **Anchors are hidden and not hit-tested
  in object mode**, so a drag unambiguously moves the shape — crucial when zoomed
  out and nodes cluster. **Double-clicking a shape enters node mode**
  (`document.nodeEditIndex`): its anchors + handles appear and become editable and
  the transform box hides; Esc, a tool switch, or clicking empty returns to object
  mode. Non-select tools (pen/add-node/delete-node) always show + hit anchors.
  **Once in node mode, double-clicking an anchor toggles it corner↔smooth**
  (Pixelmator-style, via `SetNodeType`): smooth synthesizes tangent handles (Catmull-
  Rom), corner strips them back to a hard point (a cusp — a corner with independent
  handles — is still reachable by dragging one out). Anchors render square for a
  corner, circle for smooth. Hit-testing (`lib/tools/{hit,transform}.ts` + the `transform`/`rotate` Hit kinds
  + `select`'s scale/rotate/pathDrag) gates anchors/handles on this mode, so a
  path's own nodes are never shadowed by transform handles. Deleting the last node
  soft-deletes the now-empty path.
- **Styling.** Drawn/shape paths (`added`) carry an `attributes` map the STYLE
  panel edits directly (fill/stroke/width/opacity). New paths are stamped with
  `tools.newStyle` at creation, editable up front: with a create tool active and
  nothing selected, the panel becomes "new shape style" and edits those defaults
  (persisted). Imported paths edit a
  `style_override` map, merged over their parsed `attributes` for display and
  written onto their element on export. `deleted` paths are dropped from render/export.
- **Source is editable + persistence is layered.** The SOURCE drawer re-parses
  edited SVG via `editor.importDocument` (fail-safe: the core's parse rejects bad markup
  before anything mutates, so the doc is untouched and an error shows). The
  document + selection persist in localStorage; File System Access **handles**
  persist in **IndexedDB** (`workspace/handles.ts`) so save-back survives HMR
  and reload (permission re-checked, re-requested on the Save gesture).
- **Canvas gestures = an XState statechart** (`lib/canvas/machine.ts`, wrapped
  by `stores/canvas.svelte.ts`). States: idle · panning · dragging (+ a
  transient `gesture` that branches on whether the tool returned a DragSession).
  EditorCanvas sends DOWN/MOVE/UP/CANCEL; the machine owns *when* pan/move/up/
  cancel fire and holds the active session. Tools stay the behavior units; add a
  gesture state here, not another flag in the component. **Zoom/pan bypass the
  machine** (they're pure viewport, not edits): pinch — a trackpad pinch arrives
  as `ctrl+wheel`, and two fingers on a touchscreen are tracked directly in
  EditorCanvas — plus `⌘/ctrl+wheel` zoom; a plain wheel / two-finger scroll,
  space-drag, or middle-drag pans. A second pointer cancels any in-flight edit.
- **A moving view trades fidelity for frames** (`interacting` in `EditorCanvas`): while the
  gesture machine is panning/dragging — or a wheel/pinch is moving the viewport, which the machine
  never sees, so those report themselves through a debounced flag — the scene carries
  `.interacting`, which drops `filter` across the artwork and hints `will-change: transform`. The
  accurate frame paints the moment the gesture ends. This is not a micro-optimization: **WebKit
  sizes a filter's surface from the object in *device* space**, so a drop shadow on a shape at 400x
  zoom becomes a several-hundred-megapixel blur that it re-rasterizes every frame — measured at
  **3.6fps panning, against 60fps in Chromium on the same document**, since Chromium clips the
  filter to the viewport. Dropping filters alone recovers 40fps; the `will-change` hint takes it to
  60. (The hint by itself changes nothing — 3.9fps — and shrinking the filter region only doubles
  it. Gradients are the same shape of problem, an order of magnitude smaller, and need nothing once
  the filter is gone.) e2e pins the mechanism rather than a frame rate, which is too
  machine-dependent to assert.
- **Live-edit then commit.** Mutations change the model continuously during a
  drag; the tool calls `editor.commit()` once at gesture end = one undo step. A
  plain click (no move) doesn't commit — selecting never dirties history.
- **Editing conveniences** live in the `+page` keyboard handler + the select
  tool: shift-drag axis-locks (nodes/handles/whole-shape), arrows nudge the
  selection (shift ×10), ⌘C/V/X/D copy/paste/cut/duplicate (an internal
  `#clipboard`; pastes are `added` paths offset +10,+10 at the root, while a duplicate is a
  `DuplicateNode` of each selected shape, group or label, +10,+10 beside it), Delete removes the
  selected node or path. Esc keeps the tool and steps out one rung at a time: cancel the
  drag → release a borrowed tool → finish the pen path → leave node edit → deselect.
- **The shell has three regions, by role** (halo-interaction's layout): **navigate** on the left
  (`SidePanel` — layers · files as *tabs*; they're all lists you go to, pick from and
  leave, and stacked they competed for one column), the **surface** in the middle, and the
  **subject** on the right (`Inspector` — properties of what's selected, the defaults a create
  tool is about to use, or — with nothing selected — the **document** itself: canvas origin/size
  plus fit-to-artwork. That last one is deliberately not an auto-selection: selecting is something
  the user does, and a shape chosen on their behalf is one Delete away from being lost). Layers is the navigator's default tab: it's the list tied to the document
  in front of you rather than the session around it. Each region folds, and the fold is a *global*
  pref — chrome layout doesn't belong to a document. The **tool rail sits beside the subject
  panel**, at the right edge: a rail on the far side of the canvas from the options it produces is
  two unrelated strips, and adjacency is the entire point of pairing them. Against the window edge
  its flyouts have to open *inward*, or a shapes popup lands off screen.
- **Shared state = rune stores** (`frontend/src/lib/stores/*.svelte.ts`), read
  directly, never prop-drilled: `document` (doc + selection + mutations +
  history), `viewport`, `tool` (+ snap/grid settings), `workspace`, `interaction`
  (transient drag feedback), `settings` (theme + interface level).
- **Theming.** Light/dark/auto via `data-theme` on `<html>` (not a media query),
  so it's user-selectable in `SettingsDialog`. `halo.css` is light-first +
  `[data-theme='dark']`; the root `+layout` resolves the mode (auto → system,
  live) and `app.html` sets it pre-paint (no flash). The *artwork* preview surface is
  **the document's backdrop** (`SvgDocument.backdrop`, `#rrggbb`; none = the transparency
  checker) — absolute, orthogonal to the UI theme — switched from the header (`BackdropSwitch`:
  transparent · light · dark, plus a swatch for any other colour MCP set) or MCP's `backdrop`.
  It's the document's rather than a viewer pref because a dark-theme logo is *meant* to sit on
  dark, and because the co-author should see what the human sees: it rides the model (persists,
  syncs, and `render_document` composites on it) and, like `locked`, is never written to SVG —
  so changing it is an undo step that leaves `dirty` alone, since saving would write the same
  file. One control, not a global default plus a per-document override: with two sources for
  one surface, a switcher for either sometimes changes nothing on screen. Hex only, because every client paints
  it as a CSS background and a free-form value from a peer (`url(…)`) would make every viewer
  fetch what it names. Accent stays the brand orange (a purple axis could drop in later, like
  scene's `data-accent`).

## Working on this repo

- **Toolchain:** Rust + `wasm-pack` (`cargo install wasm-pack`) + the
  `wasm32-unknown-unknown` target, alongside Node/yarn; optionally **binaryen**
  (`brew install binaryen`) for the `.wasm` size pass. `just build-core`
  (wasm-pack → `core/pkg`) runs first from `dev`/`build`/`install` so the
  frontend's `link:` dep resolves; `build` also runs `opt-core` (`wasm-opt -Oz`,
  skipped if binaryen is absent).
- Dev: `just dev` (or `cd frontend && yarn dev`) → http://localhost:5173.
- Validate: `just validate` (typecheck + lint + format). Tests: `just test`
  (`cargo test` + vitest); `just test-e2e` (Playwright browser smoke on a built app).
- **CI:** `ci.yaml` runs on pull requests and weekly on main. A pull request runs only the jobs
  for the areas it touches (Rust: the workspace's fmt/clippy/tests; Frontend: the WASM core, then
  validate + unit + build + e2e; the npm package's gate), and Rust and Frontend skip on inputs
  that already passed; docs run nothing. `CI gate` is main's one required check, since a skipped
  job never reports. `pages.yaml` builds + deploys the demo (size-optimizing the `.wasm` when
  binaryen installs). wasm-pack comes from its prebuilt release through
  `.github/actions/wasm-pack`, at the version the Dockerfile pins.
- **Releasing** (the flow `../umpio` uses): `just release X.Y.Z` (from an up-to-date main) opens a
  pull request from `release/X.Y.Z` with the version bumped everywhere it lives (Cargo workspace,
  `frontend/package.json`, the npm packages) and `[Unreleased]` dated. CI's **Release check**
  holds those to one untagged version; once the PR is ready and green, **Ship** squash-merges it,
  tags `vX.Y.Z` and dispatches `release.yaml` (npm, then a GitHub release with the changelog
  section as notes), `dockerimage.yaml` for the tag, and `pages.yaml` — a merge or tag made by
  Actions' own token triggers no workflow, so without those dispatches keel would never see the
  release. The tag's image build also publishes `:main` while the tag is main's head, so one
  build serves both; the release PR itself skips the image build, since it only bumps versions.
  A draft PR is neither checked nor shipped. npm publishes by **trusted
  publishing** (OIDC, provenance; the repo is public): each package names `eetu/nib` +
  `release.yaml` on npmjs.com. The five names were claimed with `0.0.0` placeholders, to be
  deprecated once a real version is out.
- Yarn is the repo-vendored release (no corepack); recipes invoke it via node.
- **Pages deploy:** a project page lives under `/nib/`, so the Pages build sets
  `BASE_PATH=/nib` (→ `paths.base` in `svelte.config.js`), as the npm package's sets `/__nib`;
  dev + the deployed backend's build stay at the root (`BASE_PATH` unset). Manual asset links in
  `app.html` use `%sveltekit.assets%` so they resolve under the base. The
  workflow copies `index.html`→`404.html` for deep-link fallback; `.nojekyll`
  ships from `static/`.
- **Folder mode (open a folder, save back) is Chromium-only** (File System
  Access API). Fallbacks work everywhere: paste text / open single file / download.
- Hooks: `./install-hooks.sh` once (frontend lint+format pre-commit).

## Roadmap (post-Phase-0)

There is an approved roadmap to grow nib to a pro-tier vector editor on the
Rust/WASM core. **Phases A, B, and E have landed — the editor is feature-complete; the remaining
editor work is finalization (real-SVG corpus coverage, robustness, large-doc perf, UX polish → 1.0).
Phase C (backend/MCP/sync) is the parallel/after track.** Phase A (the core-first rewrite):
model, ops, geometry, parse/serialize, snap, undo in `nib-core`. Phase B (the
client-side pro pillars, all running on the core):

- **Landed:** stroke cap/join/dash + fill-rule, rect/line/polygon/star primitives,
  numeric-precision inspector; **unified object tree** (imported + drawn content are
  one tree of nodes — nested `<g>` groups at any depth, z-order = document order,
  show/hide, thumbnails, group/ungroup/reorder, right-click context menus; the flat
  `doc.layers` model is retired — see the "One representation" convention); multi-select +
  marquee + align/distribute; **rotate** (box centre) + **skew** (numeric);
  **path craft** — boolean ops (union/subtract/intersect/exclude via `i_overlay`,
  both **destructive** *and* **live/non-destructive** boolean groups),
  **compound paths** (combine/release), **simplify** (RDP), **outline-stroke** +
  **offset-path** (kurbo stroke ⊕ i_overlay);
  smart guides; **gradients** (linear/radial, draggable stops, radial cx/cy/r);
  command palette (⌘K); plus workflow polish (New/Save-As, copy-style, source
  prettify + reveal, double-click node editing, friendly path names, content-aware
  fit + export viewBox, tight selection bounds).
- **1.0 tools + fidelity — landed this cycle (all core-op-first, so MCP + sync get them free):**
  first-class **rotation** (`RotatePath`; numeric + 90° buttons + MCP) and **flip H/V** (`FlipPath`,
  ⇧H/⇧V); a **drop-shadow** effect (`SetDropShadow` → an `feDropShadow` filter def); **rounded-rect**
  corner radius (`ShapeSpec.rx/ry` + an interactive rect-tool radius); **bring-to-front / send-to-back**
  (`ReorderNodeExtreme`, ⌘]/⌘[ + ⌘⇧]/⌘⇧[, MCP `reorder`); **lock/unlock** (`SetPathLocked` — editor-only,
  hit-test-skipped, never exported); **select-all** (⌘A); a **text creation tool** (`AddText` + MCP
  `add_text`) and an **eyedropper** (`sampleAt`) that answers only where a shape **paints** — its fill inside, its stroke within the stroke's width — so an unfilled frame on top stops answering for the whole scene under it, and resolves what it finds to a real colour (`currentColor` → what it renders as, a gradient → its first stop); while armed it draws a **loupe** card showing that colour and the named shape it comes from, which is the read a vector editor can give and a pixel magnifier can't; **⌘/Ctrl snap-bypass** + **snap-to-grid on shape
  drag**; **reusable components** (a `<g>` in `<defs>` projects as editable shapes, `<use>` instances,
  stamp, edit-once-propagates, plus **detach**-to-bake and **delete**-cascade) with a full MCP surface
  (`create_component`/`stamp`/`list_components`/`group_named`); **export-fidelity fixes** (canonical
  export was dropping the root `xmlns` and mangling namespaced attribute prefixes; `<use>` now emits
  `xlink:href` back-compat); **text → outlines** (`TextToPath`, shaped in-core with rustybuzz —
  see the convention above — via the Inspector, ⌘K one/all, and MCP `outline_text`, which also
  gave `render_document` real text through fontdb). Header/rail **UX pass** (cluster dividers,
  centred document title, consolidated tool groups).
- **Open issues → 1.0 (finalization — verification + polish, not new capability):**
  1. **Export fidelity on a real-SVG corpus — automated half LANDED.** `core/tests/fidelity.rs`
     rasterizes **source vs. canonical export** with resvg (a dev-dep, so it never touches the WASM
     build) and pixel-diffs the whole corpus — the render-grade gate the byte-preserving
     `roundtrip.rs` can't be (canonical *regenerates* markup). It immediately caught a real bug:
     canonical regenerate-all dropped the **namespace prefix on element open tags** (`<format>…
     </dc:format>` → unparseable XML), now fixed in `tree.rs` `build` by reconstructing `prefix:local`
     for element names like it already did for attrs. Corpus grew with Figma clip-path/rounded-rect,
     an SVGO one-liner with group-inherited fill, and radial/stop-opacity gradients. **Manual pass
     done:** nib's exports were opened + re-exported through **Pixelmator Pro 3.8** (all six render
     correctly); that real Pixelmator file is folded back into the corpus as `pixelmator.svg` — nib
     imports it, round-trips it **byte-for-byte**, and canonically exports it render-equivalent, so
     the whole nib→app→nib loop is a standing test. More producers (Figma/Inkscape) welcome but the
     gate + a real third-party round-trip is the 1.0 bar.
  2. **Cross-browser smoke — LANDED.** `playwright.config.ts` runs **WebKit** + **Firefox**
     projects on a `@cross`-tagged smoke subset (boot+render+undo, pointer draw, blank doc,
     dblclick node-edit, palette/keyboard, history) — proving the WASM core boots, renders, and
     takes edits on all three engines — while Chromium runs the full suite (incl. the
     File-System-Access / clipboard paths those engines gate). CI installs all three.
  3. **Pixel-verify the new tools — LANDED.** `core/tests/tool_pixels.rs` applies each tool's op,
     canonically exports, rasterizes with resvg, and asserts the *pixels* changed as promised (not
     just the model): rotate 90° swaps a portrait bbox to landscape, flip-H mirrors an asymmetric
     shape's mass across the centre (bbox preserved), rounded-rect hollows the corners, drop-shadow
     paints ink past the shape (which also confirms resvg renders `feDropShadow`), and
     **text→outlines** — itself the proof, since the outlined label paints ink where the `<text>`
     rendered nothing with no fonts loaded. Shared resvg helpers factored to `tests/common/`.
     *Placing* a `<text>` stays the manual pass (resvg needs system fonts to raster glyphs);
     **eyedropper** (a frontend pixel-sample→set-fill) is covered by its Playwright e2e.
  4. **Large-document performance — LANDED (measured linear).** `core/tests/perf.rs` times
     parse → project → canonical-serialize + a deep apply-op at n=1k…8k (min-of-3 for noise) and
     asserts near-linear scaling (per-node growth 4k→8k stays ~1.0, gate fails >1.8 = quadratic).
     Result: every stage doubles as n doubles (8k paths ≈ 50ms end-to-end: parse 18 / project 4 /
     serialize 28) and apply-op is flat at ~1µs (O(1), independent of doc size). Canvas render is
     DOM-linear by construction and covered by the "large document stays interactive" e2e.
  5. **UI follow-ups — LANDED:** the duplicated grid toggle now lives *only* in the header snap
     popover (the rail button is gone); the **basic/advanced** UI level gets a **first-run chooser**
     (`WelcomeDialog`, shown once when `settings.uiLevelChosen` is false — persisting the pick retires
     it, then it's Settings-only). e2e seed `nib:uiLevel` in a `beforeEach` so tests boot as returning
     users; a dedicated first-run test covers the chooser.
  6. **Rotate/skew about a freely-movable pivot — LANDED.** It is a tool of its own (`e`), which
     is what the conflict with the select tool's drag-to-move + double-click-to-node-edit always
     implied: click places the pivot, drag turns about it, and numeric rotate/skew follow the same
     point. See the tools convention above.
  7. **A selection box that stays turned — LANDED.** Pixelmator-style: the box holds the angle it
     was rotated to instead of snapping to axis-aligned bounds, and its handles resize along the
     shape's own edges. Shapes needed the tilt *stored* (`PathElement::box_angle`, a nib annotation
     like `locked`); a text/image/use element already stored it as a node `transform`, so its box
     is measured from `getBBox` × `getScreenCTM` instead. Both draw through one `BoxFrame` of
     screen-space points. See the two conventions above.
  8. **The editor is frozen; the MCP surface is what's still moving.** Every drawing tool added to
     `/mcp` (`draw_path`, bulk targeting, `scale`/`move`/`mirror`/`measure`, `apply_ops`,
     `undo`) came out of *actually drawing something through it* and noticing where it fought back
     — and each session has found real bugs the unit tests didn't (a uid minted from a per-process
     counter, a flip pivot silently ignored, a name that couldn't find a shape just drawn). That
     loop hasn't converged, so **1.0 waits on more pair-drawing and fine-tuning of the tool
     surface**, not on more editor features. Drive the tools against a live server when changing
     them; compiling and unit tests have missed every one of those bugs.
- **Editor track = A → B → E → finalize; Phase C rides alongside.** Phase E is the
  *editor's capstone* — once it lands the editor is feature-complete and the remaining work
  is **finalization** (coverage/fidelity on a real-SVG corpus, robustness + large-doc perf,
  UX polish, ship a 1.0), not new capability. Phase C wraps the *same* core in
  co-editing/persistence infra, and the browser-only editor stays fully functional without it —
  **but co-editing is the point of nib, so Phase C is in 1.0**, not a parallel track that ships
  later. A human and an LLM drawing on one document is the thing the whole model-as-source-of-
  truth design exists to make correct; shipping 1.0 as a local file editor would be shipping the
  half that was never the interesting half. What that adds to the 1.0 bar is **production-grade
  backend**, tracked in the Phase C section below.
- **Phase C (additive, flag-gated): the backend co-editing track — mostly LANDED.** A
  rust-axum backend (`backend/`) links the **same `nib-core` natively**. **Documents are files**:
  an SVG in a folder plus a sidecar holding the native model; SQLite (sqlx) holds only **users**
  (real OIDC users, kanidm in production) and their tokens. **The op vocabulary the editor already
  runs on IS the surface** (`moveNode` … `booleanOp` … `groupNodes`). What's live:
  - **Files store** (`store.rs`). A document's identity is its **workspace-relative path**
    (forward slashes, `.svg`). `Workspace::walk` confines every path: segments match directory
    entries **byte-for-byte** (a case mismatch answers "did you mean" with the full corrected
    path, rather than silently opening a second name for one file on a case-insensitive disk), no
    symlinks, no dot-segments. The model lives in **`.nib/models/<path>.json`** =
    `{schemaVersion, svgHash, projectId?, model}`: hash matches the SVG → load the model; mismatch
    → **the SVG wins** (someone edited it outside nib), the stale sidecar is retired to
    `.nib/trash` on the first write, and the open says so; an orphan sidecar whose hash matches a
    moved file is adopted; a newer schema is refused rather than downgraded. **Opening writes
    nothing.** Writes are atomic through `.nib/tmp`, SVG first then sidecar. Deleted and replaced
    files go to `.nib/trash` (30 days). `.nib/.gitignore` keeps models/trash/tmp/lock out of git:
    a sidecar holds only while its SVG is unchanged, so a committed one goes stale at the first
    merge or formatter run. An untouched older default (no `models/`) is rewritten; an edited one
    is left alone, which is how a project opts in to committing them. `Files::{Local, PerUser}`
    is the tenancy seam:
    deployed, each user gets `users/<sha256(sub)[..16]>` under `NIB_FILES` (default `files/` beside
    the database, so it lands in the same snapshotted volume). REST: `/api/me`,
    `/api/token/rotate`, `/api/files` (list/create), `/api/files/{*path}` (get → model+svg+
    generation / `PUT` replaces from svg / `PATCH {to}` moves / `DELETE` trashes).
  - **Migration from projects** (`export.rs`): the deployed server writes every remaining
    `projects` row out as a file at boot (`slug` of its name, `-2` on collision, the row's id kept
    in the sidecar as `projectId`), marking `exported_at` (migration 0008) so it happens once. The
    table stays as the backup until it's dropped in a later release.
  - **Auth — one resolver, three credentials, and each surface picks which it accepts**
    (`auth.rs` `resolve` + `Tiers`; the OIDC dance in `login.rs`/`oidc.rs`/`config.rs`, ported
    from the sibling apps). A **signed `nib_session` cookie** (the browser) carries the OIDC
    `sub`; a **per-user bearer token** (`users.token`, minted at first login, rotatable) is the
    API credential; `NIB_DEV_AUTH` synthesizes a `developer` identity so `just dev` needs no
    kanidm. Two deliberate asymmetries: **`/api/me` + rotate are cookie-only** (a leaked token
    must not read itself back or mint its replacement), and **`/mcp` is bearer-only** — that's
    what "the MCP path bypasses SSO" means, and it's also the CSRF answer, since `/mcp` is
    same-origin with the SPA. There is **no forward-auth tier**: nib runs its own OIDC client
    rather than sitting behind oauth2-proxy, so trusting `X-Auth-Request-*` would mean trusting
    a header nothing sets. Config is **all-four-`OIDC_*`-or-none** and discovery is **lazy**
    (`OidcLazy`), which is what makes a fleet bootstrap safe: a client secret is issued by a
    *running* kanidm, and until it exists nib runs healthy with no OIDC and simply can't sign
    anyone in — rather than crash-looping on an issuer that isn't up yet.
  - **Sessions** (`session.rs`): one authoritative in-memory `Editor` per open file, keyed by
    **absolute path** (so two routes to one file share one session), hydrated **from the sidecar
    model**. Every edit funnels through `apply_ops` → `ensure_create_uid` (stamp a uid on create-ops
    that lack one) → mutate → **broadcast ops** → schedule a write. All clients share the model
    (identical `uid`s), so ops — structural uid-ops included — replay correctly; no snapshot
    resync. The **writer is latest-wins**: a burst of ops is one write of the newest state, under
    an io lock so a rename/delete/outside-change never interleaves with it. **Echo guard:** the
    session remembers the hash of the file as it last wrote or read it (`on_disk`), and the watcher
    or a writer finding anything else on disk is an **edit from outside, and the disk wins**. Only
    the latest hash: a `git restore` to a version nib wrote earlier is someone else's change too,
    and remembering older hashes would let it pass as nib's own, so the next save would write over
    the restore. The session reloads from it,
    nib's version goes to the trash, every client gets a reload + notice. Rename keeps the session
    (clients get `moved`); delete closes it (clients get `gone` and keep a local copy). **Undo is
    the file's**: a connected tab's ⌘Z sends `{history}` over the socket and the server steps the
    shared history (→ reload), because an undo taken in one browser would leave its canvas and the
    file disagreeing. The evictor drops a session only when nothing else holds it.
  - **MCP** (`mcp.rs`, `rmcp` 0.5) nested at **`/mcp`** (Streamable-HTTP): token-authed (no
    token in local mode) + scoped to the caller's folder, with one open file per MCP session. File
    tools: `list_files`/`create_file`/`open_file`/**`write_file`** (a whole SVG; overwriting an
    existing file needs `replace: true` and keeps the old version in the trash, since a
    replacement resets undo)/`rename_file`/**`delete_file`** (to the trash). Acks, `list_files`
    (`{folder, files}`) and `open_file` name the folder (`Files::describe`), so the model knows
    *where* it drew — a client registered by address reaches whichever folder's nib holds the
    port. Then `get_document`
    (a **cheap text outline** — one line per path: `#index`, name, bounds, fill/stroke; every
    report and computed op is in **document coordinates**, read through `shown()`, so a shape in
    a scaled group is reported where it's drawn),
    **`find`** (resolve a co-author's *name* — "the hand" — to candidate objects with #index +
    bounds so the LLM disambiguates "left or right?" instead of guessing), `get_svg`,
    **`render_document`** (rasterize to a PNG via `resvg` + return it as an **image** so the LLM can
    *see*/verify its work; opt-in `width` cost knob, plus `around` a name / an explicit `x,y,w,h`
    to **crop** — rendered through a translate into a region-sized pixmap, never by scaling the
    whole document and cutting it up — labels render with the host's system fonts via
    fontdb, so a `scratch` image still draws none), **`apply_op`** (full op vocabulary), + ergonomic
    wrappers `add_shape` (optional `name`; a `line` takes `x2,y2` for its far endpoint, since a
    bounding box can only draw the ↘ diagonal)/`set_style`/`boolean_op`/**`group`** (indices→`GroupNodes`
    by tree uid)/**`rename`**/**`outline_text`** (one label by id-or-words, or all of them → editable
    glyph outlines; ambiguity is an error listing candidates, since outlining is destructive — and
    `get_document` now lists labels, which have no `#index`, so the LLM can see the words at all).
    **Transform + history:** **`scale`** (a real `ScalePath` core op, so the browser gets numeric
    resize too — uniform `factor`, per-axis, or just `toWidth`/`toHeight`), **`move`** (dx/dy or
    `toX`/`toY` to place the centre), **`mirror`** (copy + flip about a line in one call, renaming
    left↔right — the symmetric-half move; like `duplicate` it's `DuplicateNode`, so each copy lands
    just above its original in the same group, and a named group is copied whole rather than
    shape by shape), **`measure`** (a shape's *own* box: width, height, tilt,
    centre and four corners — and it reads the tilt back out of **rectangle geometry** when
    `box_angle` is absent, which it is on anything rotated before nib recorded it, so placing work
    inside an imported tilted frame stops being hand-trig), **`apply_ops`** (a batch, so a scene is
    one call not thirty), and **`undo`/`redo`** — which can't broadcast as ops (a peer can't replay
    "undo"), so they ride the `reload` channel the same way a whole-document import does, and their
    history is the *document's*, shared with the human.
    **Drawing tools (what makes it an editor rather than a shape-assembler):** **`draw_path {d}`**
    takes SVG path data straight into `parse_path_d` — the same road an import takes — so anything
    curved is expressible and lands as ordinary editable anchors; **`duplicate`** and
    **`set_gradient`** (a real `<defs>` entry with the browser's own angle parameterisation, so the
    human can pick up its stops). **Every transform takes `index` OR `indices` OR a `name`**, and a
    name that resolves to a **`<g>` expands to every shape inside it** — tilting a 19-shape scene is
    one call, not nineteen; a multi-target `rotate` with no pivot defaults to the *shared* centre,
    since spinning each shape in place is never what "rotate the crab" means. Name resolution
    matches **`PathElement.id` as well as tree `id` attrs**: a shape you just drew carries its name
    on the path and has no tree id, so an attrs-only lookup made every fresh shape unaddressable by
    the name the ack had just printed. `flip` fills in whichever pivot axis the caller omits,
    because the op falls back to the shape's own centre unless *both* are given — `flip {cx}` alone
    would otherwise mirror in place, silently. `get_document` appends a turned shape's **own size +
    angle** (from `box_angle`) beside its document-axis box, which for a 57×74 frame tilted 26°
    reads 84×92 and is nobody's idea of its size; its bounds also **include control handles**, or an
    arc drawn from two anchors reports height 0. The surface is **shaped to coach the model** (mirrors the sibling
    `../maquette`): a workflow playbook in the server `instructions`, per-tool descriptions that say
    when *not* to spend an expensive call, and mutations that return a **one-line ack** (never the
    whole doc) — so the LLM names + groups shapes into a labeled hierarchy and spends few tokens per
    step. Structural ops (group/boolean/reorder) renumber `#index`, so the acks say "call get_document".
  - **C2 live sync** (`sync.rs`): `GET /ws/files/{*path}?token=…` — the browser + the LLM edit the
    **same file live**; MCP `apply_op` broadcasts to the WS, and WS ops broadcast back
    (echo-guarded by `clientId`). Resolving the path against the caller's folder is the access
    check.
  - **Putting a drawing on the human's screen** (`tabs.rs`, `GET /ws/me`): every connected-mode
    tab holds a per-user socket, so an MCP call can switch it to a file — "open the logo we just
    made in nib". **`show {path}`** switches the screen; the same socket carries `files` when the
    folder changes, so the list stays current. The switch is immediate, since the human just asked
    for it, except that it waits out a drag and asks before discarding an *unlinked* drawing's
    unsaved changes. A `show` no tab receives is held 10 minutes for the next tab to load, because
    asking first and opening nib second is the natural order. It takes a **`backdrop`**
    (`dark`/`light`/`#rrggbb`/`none`), applied before the switch so the tab opens on it: showing a
    dark-theme logo on dark is what lets the human and the LLM judge it on what it sits on.
  - **Local mode** (`local.rs`, `nib-backend serve <dir> [--port] [--dist] [--base]`): one folder, one
    implicit user, no sign-in — **reaching the loopback port is the credential**, so what can reach
    it is the whole security question. It binds `127.0.0.1` only, and the `trust` middleware
    refuses the two ways a web page could still get in: a **DNS name rebound** to 127.0.0.1
    (`Host` must be loopback) and a **cross-origin request** from a page the browser has open
    (`Origin` must equal `http://`+Host; `Sec-Fetch-Site: cross-site` refused). An MCP client
    sends neither and passes. Users live in an in-memory SQLite. **One server per folder**:
    `.nib/lock` is held with `File::try_lock`, and a second `serve` prints the holder's JSON line
    with `reused: true` and exits — two servers would each see the other's writes as outside
    edits. It asks for **port 3062** (so a client registered by address usually finds it) and
    falls back to an ephemeral port, naming whoever holds 3062 via its `/status`. **stdout is
    one JSON line** (`url`, `mcp`, `port`, `root`, `reused`) for whatever launched it; logs go to
    stderr. A `notify` watcher (250ms debounce) feeds `external_change` + the tab `files` signal.
    SIGINT/SIGTERM/SIGHUP stop it, with a 2s grace before exit, since an open tab's socket never
    ends on its own. `local::{open_folder, claim, start}` are the pieces `serve` is made of, so
    `nib mcp` runs the same server. **`--base`** is the path the SPA in `--dist` was built for
    (`BASE_PATH`): the page and every route are served under it, `/` redirects there, and the routes
    stay at the root too, where `/mcp` is registered. The npm package's is `/__nib`, on its own port
    as on a dev server. Plan + review: `~/.claude/plans/nib-vite-plugin.md`.
  - **`nib mcp <dir>`** (`stdio.rs`): MCP on stdio, so a committed `.mcp.json` names a *folder*
    rather than a port — right in every checkout, and another project's nib holding 3062 can't
    intercept it. It resolves the folder through `.nib/lock` (`local::claim`): a live holder →
    forward to its `/mcp`; none → serve the folder in-process (`local::start`) for the session,
    where a later `nib serve` or Vite plugin finds and shares it. It's a thin Streamable-HTTP
    client: each stdin line is POSTed with the session id + protocol version and the JSON or SSE
    reply written back one message per line; requests run concurrently (a render is slow), while
    `initialize`, notifications and responses go in order. **It outlives the server it forwards
    to** (a dev server stopping its nib): on a connection error, or a 404 for its session, it
    re-resolves the lock, replays the cached `initialize` + `notifications/initialized` and retries
    once. The MCP session's open file is lost then; the tools' "open a file first" error says so.
    On stdin EOF it DELETEs the session and, serving the folder itself, waits a second so the last
    write lands. stdout is protocol only.
  - **`@anarkisti/nib`** (`npm/`, the esbuild/biome pattern): a wrapper package (the Vite plugin
    at `/vite`, a `nib` command, the connected-mode editor in `app/`) plus one package per
    platform (`platforms/*`, `os`/`cpu`-gated optional deps) shipping the binary as `bin/nib`. The
    plugin spawns `nib serve`, reads the JSON line, passes `/__nib/…` on to it (`forward.ts`: page,
    API and sockets) and logs the MCP URL plus the `nib mcp <folder>` registration for the project;
    one nib per folder is shared across a Vite restart. **What the plugin passes on reaches nib from
    loopback**, past everything `trust` checks, so `refusal` makes those checks on the dev server:
    the connection's address, `Host` and `Origin`, on requests and sockets alike. A nib from a release
    with its page at the root, already serving the folder, is redirected to instead. Versions follow the Cargo
    workspace (`yarn sync-version`); `release.yaml` builds the editor once, the four binaries
    (darwin on macOS runners, linux-musl via cargo-zigbuild), smokes and publishes on a `v*` tag.
    Gate: `just npm-smoke` (with `just npm-app` + `just npm-binary` first, it runs the real
    binary).
  - **Frontend connected mode — LANDED (flagged):** build-flagged (`VITE_NIB_BACKEND`) so the
    **standalone / GitHub-Pages build ships zero backend code** and stays a pure local file editor;
    when on, the files tab (`FilesPanel`: open · new · **rename** by double-click or context menu ·
    **delete** to the trash, the LAYERS-row pattern) + `FileSync` (WS) + `DocumentStore.applyRemote`
    + `FileLink` (the header's "saved · local copy · down", which also reattaches on boot, honouring
    `?file=`) + `AccountSettings` (who you're signed in as and your token — or, local, the folder
    and the MCP URL) make the co-editing visible in the browser. File CRUD is plain REST, **not**
    the op vocabulary. Clicking the file that's already open does nothing: reconnecting would drop
    the socket that hears where the file goes next. Connected, the browser's own folder mode is
    off (`workspace.foldersSupported`) — two lists of files under one name.
    **Ops describe edits *to* a document, so replacing the document wholesale is a separate
    event.** `editor.importDocument` (drop / open file / paste / source-drawer apply) announces it
    via a replace sink — the twin of `setSyncSink`; connected mode pushes the SVG to the open
    file with `PUT`, then adopts the server's model so node `uid`s stay shared, while a **New**
    document detaches instead. `PUT /api/files/{*path}` updates the **live session**, not just the
    file. Skipping any of this is how the canvas and the file silently diverge: sync stays
    connected, later ops address nodes the backend never had, and the file ends up holding
    something that matches neither side. Everything backend-side is reached through a **dynamic import behind
    the flag** — a static one would pull the client into the Pages bundle, so new connected-mode
    UI belongs in its own component, not inline in a shared one. A 401 on an `/api` path bounces
    to `/auth/login?next=…` from inside the fetch wrapper; any other error surfaces as
    "backend unreachable" rather than a redirect loop. Plan:
    `~/.claude/plans/happy-crunching-blum.md`.
  - **Deployment — LANDED (v0.1.0).** A 6-stage `Dockerfile` (the family's `xx` cross-compile →
    `scratch`, plus a wasm-pack stage no sibling needs, because `frontend/` consumes `core/pkg`
    via a `link:` dep, and a **fonts** stage) publishes `ghcr.io/eetu/nib` for arm64 via
    `.github/workflows/dockerimage.yaml`. **`../keel`** deploys it (Pulumi-managed quadlets;
    successor to the deprecated pyinfra repo `../raspi`) as a **`houseApp` stamp** in
    `src/config/services.local.ts`: `ghcr.io/eetu/nib:main` on **port 3009**, `/var/lib/nib`
    mounted at `/data` (so the nightly snapshot covers the SQLite file and `files/` beside it), a
    **256MB cap** (measured ~60 — twice a plain app's, since it rasterizes for MCP and holds an
    `Editor` per open file), and **`auth: "oidc"`**, which is the one thing that changes its networking:
    an OIDC stamp shares the **host network namespace** rather than the internal bridge, because
    the login's back channel (discovery, token exchange, JWKS) is made by nib itself to kanidm's
    vhost, and a bridge address is in no route allowlist. Its `OIDC_*` are composed by keel from
    whichever entry claims the identity role, with the client secret read from **kanidm's own
    vault item** (field `nib_client_secret`) — see the bootstrap note in the auth section above.
    nib's own `env` (`NIB_PORT`/`NIB_DB`/`NIB_DIST`) stays the entry's, since a deployment can't
    guess an app's variable names. The image builds on
    either builder arch (x86_64 CI *or* an Apple Silicon machine): stage 1's wasm-pack **and**
    wasm-bindgen come from `uname -m`-matched releases, the CLI version read out of `Cargo.lock` so
    it can't drift from the crate (wasm-pack rejects a mismatch, and only knows how to fetch an
    x86_64 one itself).
    **Fonts ship in the image** (`/usr/share/fonts/nib`, ~7.5MB): a `scratch` runtime otherwise has
    none, which would leave server-side `outline_text` with nothing to shape and `render_document`
    drawing no words — working locally, broken deployed. The set is curated from alpine's
    `font-liberation` + `font-dejavu` (the two packages whole are 14.8MB of Condensed/ExtraLight/
    TeX-math faces nobody asks for): all four **Liberation** families, which are *metric-compatible*
    with Arial/Times/Courier so an outlined label keeps its authored advances and centring, plus
    DejaVu Sans's four styles and one Serif/Mono for wider coverage. There's no fontconfig in the
    image, so `backend/src/fonts.rs` does its two jobs explicitly: **generic families**
    (`sans-serif`→Liberation Sans, …, since fontdb defaults them to Microsoft core fonts nothing
    has) and an **alias table** mapping the names documents actually carry (Arial, Helvetica,
    Segoe UI, Inter, Georgia, Consolas, …) onto the bundled faces, with an unmatched family
    falling back to sans-serif rather than failing the conversion. **`NIB_FONT_DIR`** adds a
    mounted directory on top, for brand faces, without a rebuild.
  - **Production-grade hardening — partly LANDED.** With co-editing inside 1.0, the backend has
    to survive being the shared surface, not just work.
    - **Landed:** SQLite runs in **WAL** with a 5s `busy_timeout` (the default rollback journal
      locks out readers for the whole write);
      `session::lock` **recovers a poisoned mutex** instead of unwrapping (one panic used to mark
      the file's lock poisoned forever, making it unopenable by everyone for the life of the
      process); a **`CatchPanicLayer`** turns a handler panic into a 500 with a log line; the REST
      surface carries a **30s timeout and a 16MB body cap** — deliberately *not* global, since the
      WebSocket and MCP's Streamable-HTTP stream are long-lived by design and a global timeout
      would cut the session itself; `TraceLayer` for request logs.
    - **Expensive calls are bounded at the input**, which is the half of "rate limiting" a proxy
      structurally can't do: it counts requests per source IP, but `/mcp` is authed per *token*
      (every client behind one VPN exit is one IP) and a request's cost is not its count —
      `/api/version` and a rasterize look identical to Traefik. So `render_document` clamps
      `width` to 128–1024 and `apply_ops` caps a batch at `MAX_BATCH_OPS`, since a batch holds the
      file's lock for its whole run. A **generic req/s throttle stays an edge concern** —
      Traefik already fronts every entry with a `rateLimit` middleware available, nib binds
      loopback only (`127.0.0.1`, even under the host-network OIDC stamp), and its vhost is
      `internal-only`; enabling it is a keel change, not a nib one.
    - **A replacement can't clobber one it never saw.** A session's **generation** (`BOOT-n`, in
      memory — the boot prefix makes a restart invalidate every old one) changes on each
      whole-document REPLACEMENT, and `PUT` takes the caller's `If-Match`; stale → **409** naming
      the current generation. Deliberately *not* a write counter: ops can't conflict (one
      authoritative session applies them in order and broadcasts them, so every client converges),
      and bumping per op would make a client stale the instant anyone drew, turning the guard into
      noise. The check and the replacement happen under the session lock, so two importers can't
      both pass. No header = forced, which is what a deliberate overwrite looks like. The browser
      refuses the import, reloads the file's current document and says so — it stays attached,
      because nothing was lost and the retry from the refreshed state succeeds.
    - **A bearer token is stored as a SHA-256 hash**, never in the clear. The lever that closes is
      the *backup*, not the break-in: `/var/lib/nib` is in the nightly snapshot, so every copy of
      it used to hold live credentials, and a snapshot gets copied around far more casually than a
      host gets compromised. Unsalted and no KDF on purpose — those make *low-entropy* secrets
      expensive to guess, and a token is 32 random server-minted bytes, so a work factor would buy
      nothing but latency per request while an unsalted digest keeps the lookup one indexed read.
      The consequence is that a token is **show-once**: `/api/me` returns a `tokenHint` (its first
      characters, enough to say *which* token a client holds), and the value itself exists on
      screen only in the moment `/api/token/rotate` mints it. Migration 0006 **discards** existing
      tokens rather than converting them — hashing a secret that has already sat readable in every
      backup preserves the exposure while looking solved — so each user rotates once after the
      upgrade. The old column is **renamed and overwritten, not dropped**: dropping it means
      rebuilding the table (its inline `unique` from 0001 carries an index SQLite won't drop on its
      own), and `drop table users` violates `projects.user_id` the moment a project exists.
      `PRAGMA foreign_keys` can't be turned off from inside a migration — SQLite ignores it within
      a transaction and sqlx wraps each migration in one — and deferring the check only moves the
      same failure to COMMIT. **A migration has to be tested against a database that already holds
      rows:** every test starting from an empty file is exactly what let the table rebuild pass CI
      and then crash-loop the deployment on its first real project. Same-origin the browser needs no token at all (the WebSocket authenticates by
      session cookie); the cross-origin dev split does, so Settings has a field to paste one into.
- **Phase D — LANDED (folded into E3):** arbitrary *nested* groups are the object tree
  itself — `GroupNodes`/`UngroupNode`/`ReorderNode`/`SetNodeHidden` on stable-id (`uid`)
  addressing; drawn + imported content unified into one tree, `<g>`-wrapped on export.
- **Phase E (the big model shift) — LANDED:** grew from **paths-only** (rest
  preserved as an opaque source string) toward a **full SVG element tree** (`core/src/model/
  tree.rs`), so **save re-emits the tree** ("import → native → export" cornerstone). Key
  insight kept it safe: **per-node original text** (unedited node re-emits verbatim →
  byte-preservation generalizes from paths to *all* elements; only edited nodes change).
  **What's live:** the `Editor` holds a parsed `Tree` as a **constant serialization base**;
  `doc.paths` stays the mutable working model (**ops + undo unchanged**), seeded via
  `Tree::project_paths` so **imported primitives (`<rect>`/`<circle>`/`<ellipse>`/`<line>`/
  `<polygon>`/`<polyline>`) are editable paths** (each carries a stable `uid`); serializing
  reconciles flat edits by uid onto a tree clone (deleted dropped, drawn paths + baked booleans
  emitted from their tree nodes), then injects defs + grows the viewBox — `serialize_canonical`
  regenerating every element for the default export, `serialize_via_tree` keeping untouched
  siblings verbatim. Edited primitives **re-fit** on export — a form-preserving move/resize stays
  `<rect>`/`<circle>`/… with updated attrs, only a freeform reshape falls to `<path>`
  (`tree::refit`). **Rendering is fully declarative (#30 landed):** `EditorCanvas` draws the
  whole document from `editor.renderTree()` — editable shapes as `<path>` from the model in
  true z-order, opaque elements verbatim via `<svelte:element>`; the imperative import is
  retired. Fidelity gate: `core/tests/roundtrip.rs` corpus. **E3 real nested groups LANDED**
  (the unified object tree: drawn + imported content, nested `<g>` groups, live booleans, all
  one tree — subsumes D; reorder/group/ungroup go through the tree so they reflect on export).
  **E4 transformable text/image/use LANDED:** non-shape elements are first-class objects — click-
  select on canvas (DOM `data-uid` when the model hit misses) + a transform box (measured from the
  rendered DOM bbox) with move/resize/rotate composing an SVG `transform` matrix (a plain move with
  no existing transform edits x/y for clean markup); the Inspector's element section edits authored
  attrs (x/y/w/h/font-size/fill) + text content via `SetNodeAttr`/`SetNodeText`. **E5 defs
  LANDED:** `<defs>` content is inert — clip/mask/filter/gradient defs render + round-trip
  byte-for-byte, but their inner shapes no longer project as phantom editable paths (`DEF_CONTAINERS`
  skip in `collect_paths`); imported source gradients that fit the model (objectBoundingBox) are
  **editable in place** — the first edit adopts them into `doc.gradients` keeping their id, and
  `serialize_via_tree` drops the source def (`Tree::remove_gradient_defs`) so it defines once
  (byte-for-byte until adoption); ones that don't fit (userSpaceOnUse/gradientTransform/…) stay
  read-only. *(Save is the canonical export — see the "SVG export is canonical" cornerstone.)*
  **E5 — and the editor track (A→B→E) — is complete; what remains is finalization**
  (coverage/fidelity on a real-SVG corpus, robustness + large-doc perf, UX polish, ship 1.0).
  Full plan: `~/.claude/plans/nib-full-svg-dom.md`.
  Paired UX **(landed early, ahead of E):** a persisted **basic/advanced** UI preference
  (`settings.uiLevel`, default **advanced**) — *basic* is the opt-in that declutters to
  touch-up tools (select/node-edit/solid-style/save; hides the shapes rail group, arrange,
  path craft, booleans, gradients, grouping, skew — and makes their shortcuts inert);
  *advanced* is the full pro surface. Engine + LLM/MCP op surface stay full regardless; the
  toggle only gates chrome. `ToolGroup.advanced` + `ADVANCED_TOOL_IDS` gate the rail +
  shortcuts; `settings.uiLevel === "advanced"` gates Inspector sections + PaintInput
  gradients; `SettingsDialog` switches it.

The `added`/`attributes` model + op vocabulary + pluggable tools + grouped rail are
shaped to absorb these. If a feature crosses into an unbuilt area, check the
roadmap and raise scope before building.
