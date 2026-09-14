import { describe, expect, it } from "vitest";
import { endNotAfterStart, normaliseHours, parseClock } from "./clock";

describe("a clock time as someone types it", () => {
  it("becomes the 24-hour HH:MM the API takes", () => {
    expect(parseClock("09:30")).toBe("09:30");
    expect(parseClock("9")).toBe("09:00");
    expect(parseClock("17")).toBe("17:00");
    expect(parseClock("930")).toBe("09:30");
    expect(parseClock("9:30")).toBe("09:30");
    expect(parseClock("0930")).toBe("09:30");
    expect(parseClock("1730")).toBe("17:30");
    expect(parseClock(" 00:00 ")).toBe("00:00");
    expect(parseClock("23:59")).toBe("23:59");
  });

  it("is refused when it is not a time of day", () => {
    for (const refused of ["", "  ", "25", "24:01", "12:60", "9:5", ":30", "12345", "9.30", "5 pm", "09:30:00", "-1", "ab:cd"]) {
      expect(parseClock(refused), JSON.stringify(refused)).toBeNull();
    }
  });

  it("reads 24:00 only where the end of the day is allowed", () => {
    expect(parseClock("24:00")).toBeNull();
    expect(parseClock("24")).toBeNull();
    expect(parseClock("24:00", { allowEndOfDay: true })).toBe("24:00");
    expect(parseClock("2400", { allowEndOfDay: true })).toBe("24:00");
    expect(parseClock("24:30", { allowEndOfDay: true })).toBeNull();
  });
});

describe("opening hours as the schedule editor holds them", () => {
  it("are sent with every time in HH:MM", () => {
    expect(
      normaliseHours([
        { days: ["mon", "tue"], start: "9", end: "1730" },
        { days: ["sat"], start: "22:00", end: "24" },
      ]),
    ).toEqual([
      { days: ["mon", "tue"], start: "09:00", end: "17:30" },
      { days: ["sat"], start: "22:00", end: "24:00" },
    ]);
  });

  it("cannot be sent while any time cannot be read", () => {
    expect(normaliseHours([{ days: ["mon"], start: "09:00", end: "17:3" }])).toBeNull();
    expect(normaliseHours([{ days: ["mon"], start: "24:00", end: "08:00" }])).toBeNull();
  });

  it("cannot be sent while a rule does not end after it starts", () => {
    expect(normaliseHours([{ days: ["fri"], start: "22:00", end: "06:00" }])).toBeNull();
    expect(normaliseHours([{ days: ["mon"], start: "18:00", end: "00:00" }])).toBeNull();
    expect(normaliseHours([{ days: ["mon"], start: "9", end: "0900" }])).toBeNull();
  });

  it("send a night shift as two rules, the second from 00:00", () => {
    expect(
      normaliseHours([
        { days: ["fri"], start: "22", end: "24" },
        { days: ["sat"], start: "0", end: "6" },
      ]),
    ).toEqual([
      { days: ["fri"], start: "22:00", end: "24:00" },
      { days: ["sat"], start: "00:00", end: "06:00" },
    ]);
  });
});

describe("a rule's end against its start", () => {
  it("is wrong at or before the start, since a rule ends on the day it starts", () => {
    expect(endNotAfterStart({ start: "22:00", end: "06:00" })).toBe(true);
    expect(endNotAfterStart({ start: "18:00", end: "00:00" })).toBe(true);
    expect(endNotAfterStart({ start: "9", end: "09:00" })).toBe(true);
  });

  it("is fine later the same day, up to 24:00", () => {
    expect(endNotAfterStart({ start: "22:00", end: "24" })).toBe(false);
    expect(endNotAfterStart({ start: "00:00", end: "06:00" })).toBe(false);
    expect(endNotAfterStart({ start: "08:59", end: "0900" })).toBe(false);
  });

  it("is not judged while either time cannot be read, which is marked on its own", () => {
    expect(endNotAfterStart({ start: "22:0", end: "06:00" })).toBe(false);
    expect(endNotAfterStart({ start: "22:00", end: "" })).toBe(false);
    expect(endNotAfterStart({ start: "24:00", end: "08:00" })).toBe(false);
  });
});
