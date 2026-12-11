// The row the operator and grace banners occupy in the flow editor.
//
// The editor is a grid whose areas are named (head, palette, canvas, inspector). A banner dropped into it as a
// bare child has no area, so it was auto-placed into a free cell: the 220px palette, where the sentence wrapped
// one word per line. This wrapper gives it the full-width `notices` row between the head and the body, and
// renders nothing at all when there is no banner so the row collapses.

import type { ReactNode } from "react";

export function EditorNotices({ banner }: { banner?: ReactNode }) {
  if (!banner) return null;
  return <div className="editor-notices">{banner}</div>;
}
