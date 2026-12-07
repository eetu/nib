// The attribute half of the canvas's render filter, for the maps that come straight from the model
// (a shape's attributes, a live boolean's) rather than through the core's render tree, which is
// filtered there (`is_safe_attr` in core/src/model/tree.rs — keep the two rules in step). The canvas
// spreads these onto live DOM, where an `onclick` runs and a `javascript:` link navigates.

function localName(key: string): string {
  return (key.split(":").pop() ?? key).toLowerCase();
}

/** Whether one attribute may reach the DOM: no `on*` handler, no link that runs something. */
export function isSafeAttr(key: string, value: string): boolean {
  const name = localName(key);
  if (name.startsWith("on")) return false;
  if (name === "href") {
    // Read the scheme as a browser does: case-insensitively, skipping whitespace and controls.
    // biome-ignore lint/suspicious/noControlCharactersInRegex: matching control characters is the point
    const v = value.replace(/[\s\u0000-\u001f\u007f]/g, "").toLowerCase();
    if (
      v.startsWith("javascript:") ||
      v.startsWith("vbscript:") ||
      (v.startsWith("data:") && !v.startsWith("data:image/"))
    )
      return false;
  }
  return true;
}

/** `attrs` minus anything [`isSafeAttr`] refuses. */
export function safeAttrs(attrs: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const k in attrs) if (isSafeAttr(k, attrs[k])) out[k] = attrs[k];
  return out;
}
