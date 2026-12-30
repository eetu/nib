import type { FileMeta } from "./client";

/**
 * The file a page opens by itself: the one this browser had open `last`, else the folder's most
 * recently changed. A drawing already on the canvas is only ever replaced by the former, so a new
 * drawing survives a reload.
 */
export function firstFile(
  files: readonly FileMeta[],
  last: string | null,
  hasDrawing: boolean,
): string | null {
  if (files.some((f) => f.path === last)) return last;
  if (hasDrawing || files.length === 0) return null;
  return files.reduce((a, b) => (b.modified > a.modified ? b : a)).path;
}
