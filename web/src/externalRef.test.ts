import { describe, expect, it } from "vitest";
import { externalRefIsOpen, MAX_EXTERNAL_REF, readExternalRef } from "./externalRef";

describe("an organisation's external reference", () => {
  it("can be given once, to an organisation that has none, and is then neither changed nor removed", () => {
    expect(externalRefIsOpen({ external_ref: null })).toBe(true);
    expect(externalRefIsOpen({ external_ref: "CUST-0042" })).toBe(false);
  });

  it("is trimmed, and an empty field is nothing to save", () => {
    expect(readExternalRef("  CUST-0042 ")).toEqual({ value: "CUST-0042", problem: null });
    expect(readExternalRef("acct 42/a")).toEqual({ value: "acct 42/a", problem: null });
    expect(readExternalRef("   ")).toEqual({ value: null, problem: null });
    expect(readExternalRef("x".repeat(MAX_EXTERNAL_REF)).problem).toBeNull();
  });

  it("is refused past the server's length or outside printable ASCII", () => {
    for (const refused of ["x".repeat(MAX_EXTERNAL_REF + 1), "CUST\n42", "CUST\t42", "Kundé", "CUST‮42"]) {
      const read = readExternalRef(refused);
      expect(read.value, JSON.stringify(refused)).toBeNull();
      expect(read.problem, JSON.stringify(refused)).not.toBeNull();
    }
  });
});
