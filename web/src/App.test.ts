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
  it("supplies the account to page top bars and keeps it out of the sidebar", () => {
    expect(source).toContain("<AccountContext.Provider value={account}>{page}</AccountContext.Provider>");
    const sidebar = source.match(/<aside className="sidebar">.*?<\/aside>/s)?.[0];
    expect(sidebar).toBeDefined();
    expect(sidebar).not.toMatch(/SignedIn|AccountMenu/);
  });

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

// A session opened from the operator console shows the organisation's own app. Two things have to hold on
// every screen of it, and neither is visible in what a single component renders: the operator is told where
// they are, and they can get out. The shell is the only place both are decided.
describe("a session opened from the operator console", () => {
  it("puts the banner in the shell and in the full-screen editor, so every screen carries the way out", () => {
    // The sidebar is not on the editor's screen, so a banner rendered only beside the sidebar would leave the
    // editor with no way out and nothing saying whose organisation it is.
    expect(source).toMatch(/<FlowEditor[^>]*banner=\{banner\}/s);
    const content = source.slice(source.indexOf('<div className="content">'));
    expect(content.slice(0, 120), "the banner is above the page in the shell").toContain("{banner}");
  });

  it("ends the session on the server when the operator leaves, rather than only forgetting it here", () => {
    const leave = source.split("\n").find((line) => line.includes("const leave ="));
    expect(leave, "the shell still has a leave path").toBeDefined();
    expect(leave).toContain("endSession(api.signOut");
    expect(leave).toContain("onSignedOut");
  });

  it("offers no account panel to an operator, who has none in the organisation", () => {
    // Every call behind it is refused with no_account_in_a_view, so offering it would only ever fail.
    expect(source).toContain("const account: Account | null = user");
    expect(source).toContain("<AccountContext.Provider value={account}>");
  });

  it("spends the one-time link at once and keeps it out of the history", () => {
    const view = source.slice(source.indexOf('case "view":'));
    const body = view.slice(0, view.indexOf("break;"));
    expect(body).toContain("replaceState");
    expect(body).toContain("api.enterView(begin.token)");
  });
});
