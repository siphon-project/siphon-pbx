import { describe, expect, it } from "vitest";
import { toHostname } from "./hostname";

describe("a hostname as an operator types it", () => {
  it("becomes the one form siphon-pbx stores and compares", () => {
    expect(toHostname("Office.Example.com.")).toBe("office.example.com");
    expect(toHostname("  office.test ")).toBe("office.test");
    expect(toHostname("a-b.c-d.test")).toBe("a-b.c-d.test");
    // An internationalised name in the form browsers send.
    expect(toHostname("bücher.example")).toBe("xn--bcher-kva.example");
  });

  it("is refused when it is not a name DNS would resolve", () => {
    for (const refused of [
      "",
      "   ",
      ".",
      "office.test:8080",
      "office.test/setup",
      "https://office.test",
      "admin@office.test",
      "office test",
      "*.example.com",
      "office_1.test",
      "-office.test",
      "office-.test",
      "a..test",
      "192.0.2.10",
      "10.1.2",
      "[2001:db8::1]",
      `${"a".repeat(64)}.test`,
      `${Array(5).fill("a".repeat(60)).join(".")}.test`,
    ]) {
      expect(toHostname(refused), JSON.stringify(refused)).toBeNull();
    }
  });
});
