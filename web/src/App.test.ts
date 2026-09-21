// The shell renders either the full-screen flow editor or a page inside the sidebar, and it decides
// that with an early return. React counts hooks per component, so a hook left below that return is
// skipped while a flow is open and runs again when it closes — "rendered fewer hooks than expected",
// which blanks the whole app rather than warning. This reads the source because the mistake is in the
// order of the lines, not in anything a rendered component would expose.

import { describe, expect, it } from "vitest";
import source from "./App.tsx?raw";

/** A hook the shell itself calls, not one inside a callback it hands to something else. */
const HOOK =
  /^\s*(const|let)?\s*\[?.*\b(useState|useEffect|useMemo|useRef|useCallback|useSyncExternalStore|useId|useLocation|useDirectory)\(/;

function shellBody(): string[] {
  const lines = source.split("\n");
  const start = lines.findIndex((line) => line.startsWith("function Shell("));
  expect(start, "App.tsx still has a Shell component").toBeGreaterThan(-1);
  const after = lines.slice(start + 1);
  const end = after.findIndex((line) => line.startsWith("function ") || line.startsWith("export "));
  return end === -1 ? after : after.slice(0, end);
}

describe("the shell", () => {
  it("runs every hook before it hands over to the full-screen editor", () => {
    const body = shellBody();
    const returnsEditor = body.findIndex((line) => line.includes("return <FlowEditor"));
    expect(returnsEditor, "the shell still returns the editor early").toBeGreaterThan(-1);

    const skipped = body
      .slice(returnsEditor)
      .map((line, offset) => ({ line: line.trim(), at: returnsEditor + offset }))
      .filter((entry) => HOOK.test(entry.line))
      .map((entry) => `line +${entry.at}: ${entry.line}`);

    expect(skipped, "these hooks are skipped whenever a flow is open").toEqual([]);
  });
});
