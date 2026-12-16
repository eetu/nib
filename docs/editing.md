# Editing in nib

## What you can do

- **Nodes.** Drag anchors and bezier handles. Double-click a shape to edit its nodes, and
  double-click an anchor to switch it between corner and smooth. You can add and delete nodes, and
  close a loop by snapping an endpoint onto its start.
- **Objects.** Move, scale and rotate from the selection box, which stays turned with the shape. You
  can also rotate about a pivot you place, tilt, flip, align and distribute. Objects snap to the
  grid, to points and to smart guides.
- **Drawing.** Use the pen, text, circle, rectangle (with rounded corners), line, polygon and star.
  The pen can resume any open path from either end.
- **Path craft.** Union, subtract, intersect and exclude can be baked or *live*, which keeps the
  operands editable. There are also compound paths, simplify, outline stroke and offset.
- **Style.** Fill and stroke take solid colours or linear and radial gradients. You can set stroke
  caps, joins and dashes, opacity and drop shadow, and pick colours with an eyedropper.
- **Structure.** The layers tree shows nested groups. Drag to reorder or regroup, and show, hide or
  lock a layer. Components are `<use>` instances that follow their source.
- **Text.** Edit a label in place, or convert it to outlines using an installed font or a font file
  you pick.
- **Files.** Paste, drop or open an SVG, or open a whole folder in Chromium browsers. You can edit
  the source directly, save in place or download, and revert to the saved file. The header sets the
  backdrop behind the drawing.

The editor starts in *advanced* mode. *Basic*, in Settings, leaves only the touch-up tools.

## What saving does to a file

nib writes one element per line, in the file's own indentation. A path you didn't touch keeps its
data as written, and a rectangle you only moved stays a `<rect>`. Once a file has that shape,
recolouring one element changes one line.

## Keyboard shortcuts

Use `Ctrl` in place of `⌘` when you're not on a Mac.

| Tool | Key |
| --- | --- |
| Select | `V` |
| Pen | `P` |
| Text | `T` |
| Eyedropper | `I` |
| Circle, rectangle, line, polygon, star | `C` `R` `L` `G` `S` |
| Rotate about a pivot | `E` |
| Tilt | `K` |
| Add node, delete node | `A` `D` |

| Action | Keys |
| --- | --- |
| Command palette | `⌘K` |
| Undo, redo | `⌘Z` `⇧⌘Z` |
| Copy, cut, paste, duplicate | `⌘C` `⌘X` `⌘V` `⌘D` |
| Select all | `⌘A` |
| Group, ungroup | `⌘G` `⇧⌘G` |
| Forward, backward | `⌘]` `⌘[` |
| To front, to back | `⇧⌘]` `⇧⌘[` |
| Flip horizontally, vertically | `⇧H` `⇧V` |
| Nudge, nudge ×10 | arrows, `⇧` + arrows |
| Delete the selection | `Delete` |
| Finish a pen path | `Enter` |
| Finish the path, leave node edit or deselect | `Esc` |

| While dragging or viewing | Keys |
| --- | --- |
| Lock the axis, keep the aspect, or turn in 15° steps | `⇧` |
| Skip snapping | `⌘` |
| Fit the drawing | `0` |
| Zoom | pinch, or `⌘` + scroll |
| Pan | scroll, `Space` + drag, or middle-drag |
