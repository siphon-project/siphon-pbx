import { describe, expect, it } from "vitest";
import { isDate, normaliseHolidays, rangeProblem, withFrom } from "./holidays";

describe("a holiday's days", () => {
  it("run from a day to the same day or a later one", () => {
    expect(rangeProblem({ from: "2026-09-21", to: "2026-09-21", annual: false })).toBeNull();
    expect(rangeProblem({ from: "2026-08-04", to: "2026-08-06", annual: false })).toBeNull();
  });

  it("cannot end before they start, unless the holiday is every year", () => {
    expect(rangeProblem({ from: "2026-09-22", to: "2026-09-21", annual: false })).toContain("last day is before the first");
    expect(rangeProblem({ from: "2026-12-24", to: "2026-01-02", annual: false })).toContain("last day is before the first");
  });

  it("run across New Year every year, whatever the years of the dates", () => {
    expect(rangeProblem({ from: "2026-12-24", to: "2027-01-02", annual: true })).toBeNull();
    expect(rangeProblem({ from: "2026-12-24", to: "2026-01-02", annual: true })).toBeNull();
    expect(rangeProblem({ from: "2026-03-05", to: "2027-03-03", annual: true })).toBeNull();
    expect(rangeProblem({ from: "2028-02-29", to: "2028-02-29", annual: true })).toBeNull();
  });

  it("cover at most 366 days, a leap year's", () => {
    expect(rangeProblem({ from: "2028-01-01", to: "2028-12-31", annual: false })).toBeNull();
    expect(rangeProblem({ from: "2027-01-01", to: "2028-01-01", annual: false })).toBeNull();
    expect(rangeProblem({ from: "2027-01-01", to: "2028-01-02", annual: false })).toContain("at most 366 days");
  });

  it("cannot cover the whole year every year", () => {
    const wholeYears: [string, string][] = [
      ["2026-01-01", "2026-12-31"],
      ["2026-03-05", "2027-03-04"],
      ["2026-03-05", "2026-03-04"],
      // Every day but 29 February, which most years do not have.
      ["2026-03-01", "2027-02-28"],
      ["2028-02-29", "2028-02-28"],
    ];
    for (const [from, to] of wholeYears) {
      expect(rangeProblem({ from, to, annual: true }), `${from} to ${to}`).toContain("the whole year");
    }
    expect(rangeProblem({ from: "2026-01-01", to: "2026-12-30", annual: true })).toBeNull();
  });

  it("are fewer than a year for a holiday every year", () => {
    const tooLong: [string, string][] = [
      ["2026-03-05", "2027-03-05"],
      ["2026-12-20", "2028-01-05"],
      ["2026-03-05", "2031-03-04"],
      ["2027-03-01", "2028-03-01"],
      // A year after 29 February is the last day of the next February, the 28th.
      ["2028-02-29", "2029-02-28"],
      ["2028-02-29", "2029-03-01"],
    ];
    for (const [from, to] of tooLong) {
      expect(rangeProblem({ from, to, annual: true }), `${from} to ${to}`).toContain("shorter than a year");
    }
    expect(rangeProblem({ from: "2026-12-24", to: "2027-01-02", annual: true })).toBeNull();
    expect(rangeProblem({ from: "2028-02-29", to: "2029-02-27", annual: true })).toBeNull();
    // A day short of a year is not too long, but by month and day it leaves no day of the year out.
    expect(rangeProblem({ from: "2026-03-05", to: "2027-03-04", annual: true })).toContain("the whole year");
    const aYearOneOff: [string, string][] = [
      ["2026-03-05", "2027-03-05"],
      ["2028-02-29", "2029-02-28"],
    ];
    for (const [from, to] of aYearOneOff) {
      expect(rangeProblem({ from, to, annual: false }), `one-off ${from} to ${to}`).toBeNull();
    }
    expect(normaliseHolidays([{ name: "Closure", from: "2026-12-20", to: "2028-01-05", annual: true }])).toBeNull();
  });

  it("are not judged while a date cannot be read, which is marked on its own", () => {
    expect(rangeProblem({ from: "", to: "2026-09-21", annual: false })).toBeNull();
    expect(rangeProblem({ from: "2026-09-22", to: "2026-02-30", annual: false })).toBeNull();
    expect(isDate("2026-09-21")).toBe(true);
    expect(isDate("2028-02-29")).toBe(true);
    for (const refused of ["", "2026-02-30", "2027-02-29", "2026-13-01", "2026-9-21", "21-09-2026"]) {
      expect(isDate(refused), JSON.stringify(refused)).toBe(false);
    }
  });
});

describe("moving a holiday's first day", () => {
  it("moves the last day along for a holiday of one day", () => {
    expect(withFrom({ name: "Company day", from: "2026-09-21", to: "2026-09-21", annual: false }, "2026-09-25")).toEqual({
      name: "Company day",
      from: "2026-09-25",
      to: "2026-09-25",
      annual: false,
    });
  });

  it("keeps the last day of a longer holiday", () => {
    expect(withFrom({ name: "Winter closure", from: "2026-12-24", to: "2027-01-02", annual: true }, "2026-12-23")).toEqual({
      name: "Winter closure",
      from: "2026-12-23",
      to: "2027-01-02",
      annual: true,
    });
  });
});

describe("holidays as the schedule editor holds them", () => {
  it("are sent with hours in HH:MM, and hours only for a holiday that has them", () => {
    expect(
      normaliseHolidays([
        { name: "Christmas", from: "2026-12-25", to: "2026-12-25", annual: true },
        { name: "Staff afternoon", from: "2026-09-16", to: "2026-09-16", hours: { start: "13", end: "24" }, annual: false },
      ]),
    ).toEqual([
      { name: "Christmas", from: "2026-12-25", to: "2026-12-25", annual: true },
      { name: "Staff afternoon", from: "2026-09-16", to: "2026-09-16", hours: { start: "13:00", end: "24:00" }, annual: false },
    ]);
  });

  it("are sent in the order of the fields the API writes back", () => {
    const [holiday] = normaliseHolidays([
      { annual: false, hours: { end: "1700", start: "0900" }, to: "2026-09-16", from: "2026-09-16", name: "Training" },
    ]) ?? [];
    expect(JSON.stringify(holiday)).toBe(
      '{"name":"Training","from":"2026-09-16","to":"2026-09-16","hours":{"start":"09:00","end":"17:00"},"annual":false}',
    );
  });

  it("cannot be sent while hours cannot be read or do not end after they start", () => {
    const on = (start: string, end: string) => [
      { name: "Staff afternoon", from: "2026-09-16", to: "2026-09-16", hours: { start, end }, annual: false },
    ];
    expect(normaliseHolidays(on("13:00", "13:00"))).toBeNull();
    expect(normaliseHolidays(on("17:00", "09:00"))).toBeNull();
    expect(normaliseHolidays(on("18:00", "00:00"))).toBeNull();
    expect(normaliseHolidays(on("24:00", "24:00"))).toBeNull();
    expect(normaliseHolidays(on("13:0", "17:00"))).toBeNull();
    expect(normaliseHolidays(on("00:00", "24:00"))).not.toBeNull();
  });

  it("cannot be sent while a date cannot be read or the days cannot be saved", () => {
    expect(normaliseHolidays([{ name: "Closure", from: "", to: "2026-09-21", annual: false }])).toBeNull();
    expect(normaliseHolidays([{ name: "Closure", from: "2026-09-22", to: "2026-09-21", annual: false }])).toBeNull();
    expect(normaliseHolidays([{ name: "Closure", from: "2026-01-01", to: "2026-12-31", annual: true }])).toBeNull();
  });
});
