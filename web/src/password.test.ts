import { describe, expect, it } from "vitest";
import { MIN_PASSWORD_CHARS, newPasswordProblems, passwordChangeProblems } from "./password";

describe("a new password", () => {
  it("is accepted with at least 12 characters, typed the same twice", () => {
    expect(MIN_PASSWORD_CHARS).toBe(12);
    expect(newPasswordProblems("twelve chars", "twelve chars")).toEqual([]);
    expect(newPasswordProblems("correct horse battery staple", "correct horse battery staple")).toEqual([]);
  });

  it("needs at least 12 characters", () => {
    expect(newPasswordProblems("eleven char", "eleven char")).toEqual(["The password needs at least 12 characters."]);
    expect(newPasswordProblems("", "")).toEqual(["The password needs at least 12 characters."]);
  });

  it("counts characters as the server does, not UTF-16 units", () => {
    // Eleven emoji are 22 UTF-16 units but eleven characters, which the server refuses.
    const eleven = "\u{1F511}".repeat(11);
    expect(eleven.length).toBe(22);
    expect(newPasswordProblems(eleven, eleven)).toEqual(["The password needs at least 12 characters."]);
    const twelve = "é".repeat(12);
    expect(newPasswordProblems(twelve, twelve)).toEqual([]);
  });

  it("must be typed the same twice", () => {
    expect(newPasswordProblems("correct horse battery staple", "correct horse battery stapel")).toEqual(["The passwords differ."]);
    expect(newPasswordProblems("short", "shorter")).toEqual(["The password needs at least 12 characters.", "The passwords differ."]);
  });
});

describe("changing a password", () => {
  const entries = { current: "the old password", password: "correct horse battery staple", repeat: "correct horse battery staple" };

  it("can be sent with the current password and a new one that meets the rule", () => {
    expect(passwordChangeProblems(entries)).toEqual([]);
  });

  it("asks for the current password first", () => {
    expect(passwordChangeProblems({ ...entries, current: "" })).toEqual(["Enter your current password."]);
    expect(passwordChangeProblems({ current: "", password: "short", repeat: "" })).toEqual([
      "Enter your current password.",
      "The password needs at least 12 characters.",
      "The passwords differ.",
    ]);
  });

  it("holds the new password to the same rule as setup", () => {
    expect(passwordChangeProblems({ ...entries, password: "short", repeat: "short" })).toEqual(["The password needs at least 12 characters."]);
    expect(passwordChangeProblems({ ...entries, repeat: "something else entirely" })).toEqual(["The passwords differ."]);
  });
});
