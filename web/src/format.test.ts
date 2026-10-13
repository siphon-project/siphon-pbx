import { afterEach, describe, expect, it } from "vitest";
import { ago, day, duration, initials, offset, until, weekdayTime } from "./format";
import { setLocale } from "./i18n";

afterEach(() => setLocale("en"));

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

  it("says how long until a future moment, and calls a past one expired", () => {
    const now = Date.parse("2026-09-16T15:28:00Z");
    expect(until("2026-09-16T16:26:00Z", now)).toBe("in 58 min");
    expect(until("2026-09-16T16:28:00Z", now)).toBe("in 1 h");
    expect(until("2026-09-16T15:28:30Z", now)).toBe("in under a minute");
    expect(until("2026-09-16T15:27:00Z", now)).toBe("expired");
  });

  it("gives a moment in a zone on a 24-hour clock, even in a 12-hour locale", () => {
    expect(weekdayTime("2026-09-16T15:30:00Z", "Europe/Amsterdam", "en-US")).toBe("Wed 17:30");
    expect(weekdayTime("2026-09-16T15:30:00Z", "America/New_York", "en-US")).toBe("Wed 11:30");
    // Just after midnight is 00:05, not 24:05.
    expect(weekdayTime("2026-09-16T22:05:00Z", "Europe/Amsterdam", "en-US")).toBe("Thu 00:05");
  });

  it("makes initials from names", () => {
    expect(initials("Alex Morgan")).toBe("AM");
    expect(initials("Reception")).toBe("RE");
    expect(initials("  ")).toBe("?");
  });

  it("gives a calendar day and a weekday in the active language", () => {
    expect(day("2026-09-16T12:00:00Z")).toBe("16 Sept 2026");
    expect(weekdayTime("2026-09-16T15:30:00Z", "Europe/Amsterdam")).toBe("Wed 17:30");
    setLocale("nl");
    expect(day("2026-09-16T12:00:00Z")).toBe("16 sep 2026");
    expect(weekdayTime("2026-09-16T15:30:00Z", "Europe/Amsterdam")).toBe("wo 17:30");
  });
});

describe("formatting in Dutch", () => {
  const now = Date.parse("2026-09-16T15:28:00Z");

  it("reads lengths with a Dutch decimal comma, and clock lengths as they are", () => {
    setLocale("nl");
    expect(duration(4800)).toBe("4,8 s");
    expect(duration(20_000)).toBe("20 s");
    expect(duration(180_000)).toBe("3:00");
    expect(duration(3_723_000)).toBe("1:02:03");
  });

  it("says how long ago something happened", () => {
    setLocale("nl");
    expect(ago("2026-09-16T15:27:40Z", now)).toBe("zojuist");
    expect(ago("2026-09-16T15:24:00Z", now)).toBe("4 min geleden");
    expect(ago("2026-09-16T14:28:00Z", now)).toBe("1 uur geleden");
    expect(ago("2026-09-16T12:28:00Z", now)).toBe("3 uur geleden");
    expect(ago("2026-09-14T12:28:00Z", now)).toBe("14 sep 2026");
  });

  it("says how long until a future moment, and calls a past one expired", () => {
    setLocale("nl");
    expect(until("2026-09-16T16:26:00Z", now)).toBe("over 58 min");
    expect(until("2026-09-16T16:28:00Z", now)).toBe("over 1 uur");
    expect(until("2026-09-16T15:28:30Z", now)).toBe("over minder dan een minuut");
    expect(until("2026-09-16T15:27:00Z", now)).toBe("verlopen");
  });
});
