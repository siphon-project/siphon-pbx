import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import fixture from "../api/cdrs.fixture.json";
import type { Cdr } from "../api/types";
import { CallRecords, CdrDetail, CdrTable } from "./CallRecords";

afterEach(() => {
  vi.unstubAllGlobals();
});

const record = (fixture.newest_page.cdrs[0] ?? null) as unknown as Cdr;
const older = (fixture.older_page.cdrs[0] ?? null) as unknown as Cdr;

describe("the call records list", () => {
  it("shows a record's caller, dialled number, handler, outcome and lengths in the columns", () => {
    const markup = renderToStaticMarkup(createElement(CdrTable, { records: [record], open: null, onOpen: () => undefined, operator: false }));
    for (const heading of ["Started", "Direction", "Caller", "Dialled", "Handled by", "Outcome", "Length", "Billable", "Trunk"]) {
      expect(markup).toContain(`<th`);
      expect(markup).toContain(heading);
    }
    expect(markup).toContain("+15550142");
    expect(markup).toContain("Test Caller");
    expect(markup).toContain("Extension 202");
    expect(markup).toContain("Inbound");
    // The answered call is emerald, its figures are mono.
    expect(markup).toContain('class="pill ok">Answered');
    expect(markup).toContain('class="mono" style="text-align:right">30 s');
    expect(markup).toContain('class="mono" style="text-align:right">28 s');
  });

  it("colours each outcome by its tone and none by the accent", () => {
    const records = (["answered", "no_answer", "busy", "failed", "cancelled"] as const).map((disposition, index) => ({
      ...record,
      cdr_id: `r-${index}`,
      disposition,
    }));
    const markup = renderToStaticMarkup(createElement(CdrTable, { records, open: null, onOpen: () => undefined, operator: false }));
    for (const [tone, label] of [["ok", "Answered"], ["warn", "No answer"], ["warn", "Busy"], ["crit", "Failed"], ["idle", "Cancelled"]]) {
      expect(markup).toContain(`class="pill ${tone}">${label}`);
    }
    expect(markup).not.toContain("pill live");
  });

  it("adds the organisation's name to the operator's rows and not to the organisation's", () => {
    const render = (operator: boolean) =>
      renderToStaticMarkup(createElement(CdrTable, { records: [record], open: null, onOpen: () => undefined, operator }));
    expect(render(true)).toContain("<th>Organisation</th>");
    expect(render(true)).toContain("Example Office");
    expect(render(false)).not.toContain("<th>Organisation</th>");
  });

  it("opens one record under its row, the others closed", () => {
    const markup = renderToStaticMarkup(
      createElement(CdrTable, { records: [record, older], open: record.cdr_id, onOpen: () => undefined, operator: false }),
    );
    expect(markup).toContain("Hung up by");
    expect(markup.split("Hung up by").length).toBe(2);
  });

  it("opens a record on its legs, who hung up, who handled it and the SIP code", () => {
    const markup = renderToStaticMarkup(createElement(CdrDetail, { cdr: record, operator: false }));
    expect(markup).toContain("The party the caller was connected to");
    expect(markup).toContain("1. ring");
    expect(markup).toContain("2. ring");
    expect(markup).toContain("ext 201");
    expect(markup).toContain("487");
    expect(markup).toContain("legs@example.invalid");
    expect(markup).toContain(record.cdr_id);
  });

  it("says a call that rang nobody has no legs", () => {
    const markup = renderToStaticMarkup(createElement(CdrDetail, { cdr: older, operator: false }));
    expect(markup).toContain("No legs");
    expect(markup).toContain("Not reported");
    expect(markup).not.toContain("no SIP code");
  });

  it("offers the export and the narrowing from its first render, and says the narrowing is of what is loaded", () => {
    vi.stubGlobal("fetch", vi.fn(async (_url: string) => new Response(JSON.stringify(fixture.newest_page), { status: 200 })));
    const markup = renderToStaticMarkup(createElement(CallRecords));
    expect(markup).toContain("Call records");
    expect(markup).toContain("Export CSV (0)");
    expect(markup).toContain("Narrow the records loaded so far");
    expect(markup).toContain("Loading…");
    // The export is not the one primary action of the screen: the accent stays for something that changes state.
    expect(markup).not.toContain("btn primary");
  });
});
