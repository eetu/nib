import { describe, expect, it } from "vitest";

import { firstFile } from "../first-file";

const file = (path: string, modified: string) => ({ path, name: path, modified });

const files = [
  file("a.svg", "2026-12-01T10:00:00Z"),
  file("logos/b.svg", "2026-12-03T10:00:00Z"),
  file("c.svg", "2026-12-02T10:00:00Z"),
];

describe("firstFile", () => {
  it("comes back to the file open last, over whatever is on the canvas", () => {
    expect(firstFile(files, "a.svg", false)).toBe("a.svg");
    expect(firstFile(files, "a.svg", true)).toBe("a.svg");
  });

  it("opens the most recently changed file on a first visit", () => {
    expect(firstFile(files, null, false)).toBe("logos/b.svg");
  });

  it("opens the most recently changed file when the last one is gone", () => {
    expect(firstFile(files, "deleted.svg", false)).toBe("logos/b.svg");
  });

  it("leaves a drawing that is no file on the canvas", () => {
    expect(firstFile(files, null, true)).toBeNull();
    expect(firstFile(files, "deleted.svg", true)).toBeNull();
  });

  it("has nothing to open in an empty folder", () => {
    expect(firstFile([], null, false)).toBeNull();
  });
});
