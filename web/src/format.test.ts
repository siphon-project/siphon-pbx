import { describe, expect, it } from "vitest";
import { ago, duration, initials, offset } from "./format";

describe("formatting", () => {
  it("reads lengths the way people say them", () => {
    expect(duration(4800)).toBe("4.8 s");
    expect(duration(20_000)).toBe("20 s");
    expect(duration(180_000)).toBe("3:00");
    expect(duration(3_723_000)).toBe("1:02:03");
  });

  it("gives call offsets to the millisecond", () => {
    expect(offset(0)).toBe("0:00.000");
    expect(offset(4800)).toBe("0:04.800");
    expect(offset(188_310)).toBe("3:08.310");
  });

  it("says how long ago something happened", () => {
    const now = Date.parse("2026-09-16T15:28:00Z");
    expect(ago("2026-09-16T15:27:40Z", now)).toBe("just now");
    expect(ago("2026-09-16T15:24:00Z", now)).toBe("4 min ago");
    expect(ago("2026-09-16T12:28:00Z", now)).toBe("3 h ago");
  });

  it("makes initials from names", () => {
    expect(initials("Alex Morgan")).toBe("AM");
    expect(initials("Reception")).toBe("RE");
    expect(initials("  ")).toBe("?");
  });
});
