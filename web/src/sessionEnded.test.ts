import { describe, expect, it } from "vitest";
import { SESSION_ENDED, afterSessionRefused } from "./sessionEnded";

describe("a session the server stopped honouring", () => {
  it("tells a signed-in user, with their app open or only enrolling, that the session ended", () => {
    for (const state of ["signed-in", "enrolment-user"]) {
      expect(afterSessionRefused(state), state).toEqual({ state: "signed-out", notice: SESSION_ENDED });
    }
  });

  it("tells a signed-in operator the same, and sends them to the operator sign-in", () => {
    for (const state of ["operator", "enrolment-operator"]) {
      expect(afterSessionRefused(state), state).toEqual({ state: "operator-signed-out", notice: SESSION_ENDED });
    }
  });

  it("says nothing to anybody who was not signed in, which is the control for the notice above", () => {
    for (const state of ["loading", "signed-out", "invite", "join", "unreachable"]) {
      expect(afterSessionRefused(state), state).toEqual({ state: "signed-out", notice: null });
    }
    for (const state of ["operator-signed-out", "operator-setup", "operator-join"]) {
      expect(afterSessionRefused(state), state).toEqual({ state: "operator-signed-out", notice: null });
    }
  });

  it("does not promise a reason the server did not give", () => {
    expect(SESSION_ENDED).not.toMatch(/idle|inactiv|expired|minutes/i);
  });
});
