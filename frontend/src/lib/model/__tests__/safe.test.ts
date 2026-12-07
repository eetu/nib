import { describe, expect, it } from "vitest";

import { safeAttrs } from "../safe";

describe("safeAttrs", () => {
  it("drops handlers and links that run something, and keeps what paints", () => {
    expect(
      safeAttrs({
        fill: "red",
        onclick: "alert(1)",
        ONMOUSEOVER: "alert(2)",
        href: " JaVa\nscript:alert(3)",
        "xlink:href": "data:text/html,x",
        transform: "rotate(10)",
      }),
    ).toEqual({ fill: "red", transform: "rotate(10)" });
  });

  it("keeps fragment, image and web links", () => {
    const attrs = { href: "#grad", "xlink:href": "data:image/png;base64,AA==" };
    expect(safeAttrs(attrs)).toEqual(attrs);
  });
});
