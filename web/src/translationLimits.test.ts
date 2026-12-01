import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import fixture from "./api/translation-limits.fixture.json";
import storageFixture from "./api/storage.fixture.json";
import type { StorageView as StorageViewData, TranslationLimits } from "./api/types";
import { TranslationLimitsTable } from "./operator/TranslationLimits";
import { TranslationUsage } from "./operator/Storage";
import {
  MAX_TRANSLATION_LIMIT,
  formatTranslated,
  inUseNote,
  limitFromInput,
  limitLabel,
  limitToInput,
  monthOf,
} from "./translationLimits";

// Written by the API's own tests from what the server answered (crates/siphon-pbx-api/tests/api.rs), so a field
// renamed on one side fails here rather than leaving the page reading nothing.
const unlimited = fixture.unlimited as TranslationLimits;
const limited = fixture.limited as TranslationLimits;
const measured = storageFixture.measured as StorageViewData;

describe("what is typed in a cap field", () => {
  it("is no limit when blank, a whole number otherwise, and zero is a limit", () => {
    expect(limitFromInput("")).toEqual({ ok: true, value: null });
    expect(limitFromInput("  ")).toEqual({ ok: true, value: null });
    expect(limitFromInput("3")).toEqual({ ok: true, value: 3 });
    expect(limitFromInput(" 0 ")).toEqual({ ok: true, value: 0 });
    expect(limitFromInput(String(MAX_TRANSLATION_LIMIT))).toEqual({ ok: true, value: MAX_TRANSLATION_LIMIT });
  });

  it("refuses what the server would refuse, saying what is wanted", () => {
    for (const text of ["-1", "1.5", "two", "1e3", String(MAX_TRANSLATION_LIMIT + 1)]) {
      const parsed = limitFromInput(text);
      expect(parsed.ok, text).toBe(false);
    }
  });

  it("round-trips through the field", () => {
    expect(limitToInput(null)).toBe("");
    expect(limitToInput(0)).toBe("0");
    expect(limitFromInput(limitToInput(7))).toEqual({ ok: true, value: 7 });
  });
});

describe("what a cap says", () => {
  it("names no limit, none allowed, one and many", () => {
    expect(limitLabel(null)).toBe("No limit");
    expect(limitLabel(0)).toBe("None allowed");
    expect(limitLabel(1)).toBe("1 call at once");
    expect(limitLabel(20)).toBe("20 calls at once");
    expect(inUseNote(2, 3)).toBe("2 of 3 in use");
    expect(inUseNote(2, null)).toBe("2 in use");
  });

  it("writes translated seconds as hours, minutes and seconds", () => {
    expect(formatTranslated(0)).toBe("0:00:00");
    expect(formatTranslated(125)).toBe("0:02:05");
    expect(formatTranslated(43_200)).toBe("12:00:00");
    expect(formatTranslated(3_661)).toBe("1:01:01");
  });

  it("names the month a moment is in, in UTC", () => {
    expect(monthOf(new Date("2026-11-30T23:59:59Z"))).toBe("2026-11");
    expect(monthOf(new Date("2026-12-01T00:00:00Z"))).toBe("2026-12");
  });
});

describe("the caps table", () => {
  const render = (limits: TranslationLimits) =>
    renderToStaticMarkup(
      createElement(TranslationLimitsTable, {
        limits,
        onSaveDeployment: async () => undefined,
        onSaveOrganisation: async () => undefined,
      }),
    );

  it("reads what the server emitted: the deployment's row, each organisation's, and what is in use", () => {
    const html = render(limited);
    expect(html).toContain("Every organisation together");
    expect(html).toContain("20 calls at once");
    expect(html).toContain("0 of 20 in use");
    expect(html).toContain("Example Office");
    expect(html).toContain("3 calls at once");
    expect(html).toContain('value="20"');
    expect(html).toContain('value="3"');
  });

  it("says no limit, and leaves the field blank, where there is none", () => {
    const html = render(unlimited);
    expect(html).toContain("No limit");
    expect(html).toContain("0 in use");
    expect(html).not.toContain('value="3"');
  });
});

describe("the translated time on the Storage page", () => {
  it("lists every organisation with its seconds, from what the server emitted", () => {
    const html = renderToStaticMarkup(
      createElement(TranslationUsage, { usage: measured.translation, month: "2026-11", onMonth: () => undefined }),
    );
    expect(measured.translation.month).toBe("2026-11");
    expect(html).toContain("Translated time");
    expect(html).toContain("0:02:05");
    expect(html).toContain("125");
    expect(html).toContain('value="2026-11"');
  });
});
