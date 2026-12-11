// The shell renders either the full-screen flow editor or a page inside the sidebar, and it decides
// that with an early return. React counts hooks per component, so a hook left below that return is
// skipped while a flow is open and runs again when it closes — "rendered fewer hooks than expected",
// which blanks the whole app rather than warning. This reads the source because the mistake is in the
// order of the lines, not in anything a rendered component would expose.

import { describe, expect, it } from "vitest";
import type { Me, OperatorMe } from "./api/types";
import { operatorBoot, organisationBoot } from "./App";
import { isSecondFactorAsked } from "./secondFactor";
import { afterSessionRefused } from "./sessionEnded";
import source from "./App.tsx?raw";
import enrolmentSource from "./components/EnrolmentRequired.tsx?raw";
import signInSource from "./pages/SignIn.tsx?raw";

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

// A session that must set up a second factor first is refused every other call, so nothing that loads data
// may start for it: not the shell, not the console, not the directory.
describe("a session that may only enrol a second factor", () => {
  it("is sent to the enrolment screen before the directory or the shell is touched", () => {
    const enter = source.slice(source.indexOf("const enter = useCallback"));
    const body = enter.slice(0, enter.indexOf("}, []);"));
    const guard = body.indexOf("organisationBoot(me)");
    expect(guard, "enter() decides by the standing").toBeGreaterThan(-1);
    expect(guard).toBeLessThan(body.indexOf("allowDirectory("));
    // The directory only loads for the app, never for the enrolment screen.
    expect(body.slice(body.indexOf("allowDirectory(") - 160, body.indexOf("allowDirectory("))).toContain('next.state === "signed-in"');
    const decision = source.slice(source.indexOf("export function organisationBoot"));
    expect(decision.slice(0, decision.indexOf("\n}\n"))).toContain("mustEnrol(me.user?.second_factor)");
  });

  it("never reaches the console for an operator in that standing", () => {
    const operatorBoot = source.slice(source.indexOf("export function operatorBoot"));
    const body = operatorBoot.slice(0, operatorBoot.indexOf("\n}\n"));
    expect(body).toContain("mustEnrol(answer.second_factor)");
    expect(body).toContain('state: "enrolment-operator"');
    // Every way an operator gets in goes through it, so none can skip the guard.
    expect(source).not.toMatch(/setBoot\(\{ state: "operator",/);
    expect(source).not.toMatch(/\? \{ state: "operator",/);
  });

  it("renders the enrolment screen, not the shell or the console, for both", () => {
    for (const state of ["enrolment-user", "enrolment-operator"]) {
      const at = source.indexOf(`case "${state}":`);
      expect(at, state).toBeGreaterThan(-1);
      const body = source.slice(at, source.indexOf("break;", at));
      expect(body).toContain("<EnrolmentRequired");
      expect(body).not.toMatch(/<Shell|<Console/);
    }
  });

  it("reads the session again when a requirement arrives while the app is open", () => {
    expect(source).toContain("whenEnrolmentRequired(");
  });

  it("makes no other call from the enrolment screen than the account's own enrolment ones", () => {
    expect(enrolmentSource).not.toMatch(/from "\.\.\/api\/client"[^;]*\bapi\b/);
    expect(enrolmentSource).toContain("<Passkeys");
    expect(enrolmentSource).toContain("enrolling");
  });
});

describe("signing in with a password", () => {
  const answer: OperatorMe = {
    operator: { operator_id: "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d", name: "Robin Hale", email: "operator@example.com" },
    locale: null,
    second_factor: { required: true, standing: "compliant", deadline: null },
  };

  it("lands in the console, not back on the form with the session-ended notice still up", () => {
    // The page was left on the sign-in form with the notice of the session that ended before it.
    expect(afterSessionRefused("operator").notice).not.toBeNull();
    // The answer to a right password is who signed in; the form moves on only when it is not read as a
    // request for a second step (which would leave the boot state, and its notice, where they were).
    expect(isSecondFactorAsked(answer)).toBe(false);
    expect(operatorBoot(answer).state).toBe("operator");
  });

  it("is sent to enrolment when the session may only enrol, still without being asked for a code", () => {
    const owed: OperatorMe = { ...answer, second_factor: { required: true, standing: "enrolment_only", deadline: null } };
    expect(isSecondFactorAsked(owed)).toBe(false);
    expect(operatorBoot(owed).state).toBe("enrolment-operator");
  });
});

describe("the session-ended notice on the sign-in page", () => {
  it("is an info notice above the fields, not bare text between the password and the button", () => {
    const notice = signInSource.indexOf("{notice && !pending && !error");
    expect(notice).toBeGreaterThan(-1);
    expect(signInSource.slice(notice, notice + 120)).toContain('className="notice info"');
    expect(notice).toBeLessThan(signInSource.indexOf('label="Password"'));
  });
});

describe("an organisation user signing in with a password and no authenticator app", () => {
  const me = (standing: "not_required" | "compliant" | "enrolment_only"): Me =>
    ({
      user: {
        user_id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
        name: "Alex Morgan",
        email: "admin@example.com",
        role: "administrator",
        extensions: [],
        sections: [],
        second_factor: { required: standing !== "not_required", standing, deadline: null },
      },
      organisation: { name: "Example Office", time_zone: "Europe/Amsterdam" },
    }) as unknown as Me;

  it("lands in the organisation's app, not back on the form", () => {
    for (const standing of ["not_required", "compliant"] as const) {
      const answer = me(standing);
      expect(isSecondFactorAsked(answer), standing).toBe(false);
      expect(organisationBoot(answer).state, standing).toBe("signed-in");
    }
  });

  it("is sent to enrolment when the session may only enrol, without being asked for a code", () => {
    const answer = me("enrolment_only");
    expect(isSecondFactorAsked(answer)).toBe(false);
    expect(organisationBoot(answer).state).toBe("enrolment-user");
  });
});
