import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import {
  afterSecondStepFailed,
  CODE_PROBLEM,
  codeProblem,
  groupedSecret,
  isSecondFactorAsked,
  PASSWORD_PROBLEM,
  passwordProblem,
  RECOVERY_CODE_PROBLEM,
  recoveryCodeProblem,
  recoveryCodesLeft,
  secondStep,
} from "./secondFactor";

describe("the secret key", () => {
  it("is shown in groups of four, as it is typed into an app", () => {
    expect(groupedSecret("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ")).toBe("GEZD GNBV GY3T QOJQ GEZD GNBV GY3T QOJQ");
    expect(groupedSecret("ABCDEF")).toBe("ABCD EF");
    expect(groupedSecret("")).toBe("");
  });
});

describe("a code from the app", () => {
  it("is six digits, with spaces allowed between them", () => {
    expect(codeProblem("123456")).toBeNull();
    expect(codeProblem(" 123 456 ")).toBeNull();
  });

  it("says what is wanted otherwise", () => {
    for (const typed of ["", "12345", "1234567", "12345a", "١٢٣٤٥٦"]) {
      expect(codeProblem(typed)).toBe(CODE_PROBLEM);
    }
  });
});

describe("a recovery code", () => {
  it("is sixteen hex digits, in any case, with dashes and spaces allowed", () => {
    expect(recoveryCodeProblem("0a1b-2c3d-4e5f-6a7b")).toBeNull();
    expect(recoveryCodeProblem(" 0A1B 2C3D 4E5F 6A7B ")).toBeNull();
    expect(recoveryCodeProblem("0a1b2c3d4e5f6a7b")).toBeNull();
  });

  it("says what is wanted otherwise", () => {
    for (const typed of ["", "0a1b-2c3d-4e5f-6a7", "0a1b-2c3d-4e5f-6a7b-0", "0a1b-2c3d-4e5f-6a7g"]) {
      expect(recoveryCodeProblem(typed)).toBe(RECOVERY_CODE_PROBLEM);
    }
  });
});

describe("a password a change needs", () => {
  it("only has to be there: the server checks it", () => {
    expect(passwordProblem("")).toBe(PASSWORD_PROBLEM);
    expect(passwordProblem("x")).toBeNull();
  });
});

describe("the second step of signing in", () => {
  it("is asked for when the answer names a pending sign-in rather than who signed in", () => {
    expect(isSecondFactorAsked({ second_factor: { pending: "00ff", expires_at: "2026-09-14T09:05:00Z" } })).toBe(true);
    expect(
      isSecondFactorAsked({
        user: { user_id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", name: "Alex Morgan", email: "admin@example.com" },
        organisation: { name: "Example Office", time_zone: "Europe/Amsterdam" },
      }),
    ).toBe(false);
    expect(
      isSecondFactorAsked({
        operator: { operator_id: "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d", name: "Robin Hale", email: "operator@example.com" },
      }),
    ).toBe(false);
  });

  it("is not asked for by a signed-in answer that carries the second factor requirement", () => {
    // What the server answers a password sign-in with since the requirement was added to both: who signed in,
    // and `second_factor` as where the session stands. It has no pending sign-in, so nothing is asked.
    const standing = { required: true, standing: "compliant", deadline: null };
    expect(
      isSecondFactorAsked({
        operator: { operator_id: "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d", name: "Robin Hale", email: "operator@example.com" },
        locale: null,
        second_factor: standing,
      }),
    ).toBe(false);
    expect(
      isSecondFactorAsked({
        user: { user_id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", name: "Alex Morgan", email: "admin@example.com" },
        second_factor: { required: false, standing: "not_required", deadline: null },
      }),
    ).toBe(false);
    // The control: a pending sign-in beside it is still asked for.
    expect(isSecondFactorAsked({ second_factor: { pending: "00ff", expires_at: "2026-09-14T09:05:00Z" } })).toBe(true);
  });

  it("sends either the code or the recovery code, without the spaces around it", () => {
    expect(secondStep("code", " 123 456 ")).toEqual({ code: "123456" });
    expect(secondStep("recovery", " 0a1b-2c3d-4e5f-6a7b ")).toEqual({ recovery_code: "0a1b-2c3d-4e5f-6a7b" });
  });

  it("starts over after too many wrong codes or once expired, and stays for another try otherwise", () => {
    expect(afterSecondStepFailed(new ApiError(403, "sign_in_again", "sign in again", null))).toEqual({
      startOver: true,
      message: "sign in again",
    });
    expect(afterSecondStepFailed(new ApiError(403, "second_factor", "the code is not right", null))).toEqual({
      startOver: false,
      message: "the code is not right",
    });
    expect(afterSecondStepFailed(new Error("siphon-pbx cannot be reached"))).toEqual({
      startOver: false,
      message: "siphon-pbx cannot be reached",
    });
  });

  it("starts over once the account is locked, and says when to try again", () => {
    const locked = (seconds: number | null) =>
      afterSecondStepFailed(new ApiError(429, "second_factor_locked", "locked; try again later", null, seconds));
    expect(locked(840)).toEqual({ startOver: true, message: "Too many wrong codes in a row. Try again in 14 minutes." });
    expect(locked(900)).toEqual({ startOver: true, message: "Too many wrong codes in a row. Try again in 15 minutes." });
    expect(locked(61).message).toBe("Too many wrong codes in a row. Try again in 2 minutes.");
    expect(locked(60).message).toBe("Too many wrong codes in a row. Try again in a minute.");
    expect(locked(1).message).toBe("Too many wrong codes in a row. Try again in a minute.");
    // Without a wait to go by, the server's own words.
    expect(locked(null)).toEqual({ startOver: true, message: "locked; try again later" });
  });
});

describe("recovery codes left", () => {
  it("are counted in words", () => {
    expect(recoveryCodesLeft(10)).toBe("10 recovery codes left");
    expect(recoveryCodesLeft(1)).toBe("1 recovery code left");
    expect(recoveryCodesLeft(0)).toBe("No recovery codes left");
  });
});
