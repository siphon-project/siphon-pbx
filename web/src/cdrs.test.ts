import { afterEach, describe, expect, it, vi } from "vitest";
import fixture from "./api/cdrs.fixture.json";
import { api } from "./api/client";
import type { Cdr, CdrDelivery, CdrDeliveryRead, CdrPage } from "./api/types";
import {
  CSV_COLUMNS,
  NO_NARROWING,
  appendOlder,
  callLogLink,
  callStillExists,
  canResendDelivery,
  cdrQuery,
  cdrsToCsv,
  csvCell,
  csvFileName,
  deliveryStateLabel,
  deliveryTone,
  directionLabel,
  dispositionView,
  handledByLabel,
  isNarrowed,
  narrow,
  nextDeliveryPage,
  pullPages,
  reachesBack,
  resendFromBody,
  resendFromProblem,
  whyNotResentDelivery,
} from "./cdrs";

afterEach(() => {
  vi.unstubAllGlobals();
});

/** What the Rust server emitted for the page of records (crates/siphon-pbx-api/tests/api.rs writes it). */
const emitted = fixture.newest_page as unknown as CdrPage;
const record = emitted.cdrs[0] as Cdr;

/** A record with `changes`, for a case the fixture does not hold. */
function cdr(changes: Partial<Cdr> = {}): Cdr {
  return { ...record, ...changes };
}

describe("the records the server emits", () => {
  it("carry exactly the fields the client types declare", () => {
    // A field renamed or added on the Rust side fails here, rather than rendering blank in the console.
    expect(Object.keys(record).sort()).toEqual(
      [
        "version", "cdr_id", "call_id", "linked_call_id", "sip_call_id", "organisation", "direction", "dialled_number",
        "caller", "callee", "trunk", "started_at", "answered_at", "ended_at", "duration_ms", "billable_ms",
        "disposition", "hangup", "handled_by", "flow", "legs", "recordings", "node",
      ].sort(),
    );
    expect(Object.keys(record.legs[0] ?? {}).sort()).toEqual(
      ["position", "kind", "from", "to", "extension", "started_at", "answered_at", "ended_at", "billable_ms", "disposition", "sip_code"].sort(),
    );
    expect(Object.keys(emitted).sort()).toEqual(["cdrs", "more", "next_cursor"]);
  });

  it("carry the CSV's columns, each read from the record", () => {
    const row = Object.fromEntries(CSV_COLUMNS.map((column) => [column.heading, column.value(record)]));
    expect(row.cdr_id).toBe(record.cdr_id);
    expect(row.direction).toBe("inbound");
    expect(row.disposition).toBe("answered");
    expect(row.leg_count).toBe(2);
    expect(row.caller_number).toBe("+15550142");
    expect(row.hangup_by).toBe("bridged_party");
    expect(row.handled_by_kind).toBe("extension");
    expect(row.trunk_id).toBeNull();
  });

  it("are read through the client as a page with a cursor to carry on from", async () => {
    const fetch = vi.fn(async (_url: string) => new Response(JSON.stringify(fixture.newest_page), { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    const page = await api.cdrs.list(cdrQuery({ order: "newest", limit: 1 }));
    expect(fetch.mock.calls[0]?.[0]).toBe("/api/v1/cdrs?order=newest&limit=1");
    expect(page.cdrs).toHaveLength(1);
    expect(page.more).toBe(true);
    expect(page.next_cursor).toBe("CURSOR");
    await api.operator.cdrs.list(cdrQuery({ organisation: "o-1" }));
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/operator/cdrs?organisation=o-1");
  });
});

describe("a call's outcome", () => {
  it("is emerald, amber, red or muted, and never the accent colour", () => {
    expect(dispositionView("answered").tone).toBe("ok");
    expect(dispositionView("no_answer").tone).toBe("warn");
    expect(dispositionView("busy").tone).toBe("warn");
    expect(dispositionView("failed").tone).toBe("crit");
    expect(dispositionView("cancelled").tone).toBe("idle");
    for (const disposition of ["answered", "no_answer", "busy", "failed", "cancelled"] as const) {
      // `live` is the orange accent of the primary action and the call's path.
      expect(dispositionView(disposition).tone, disposition).not.toBe("live");
    }
    // The tones that carry a meaning are told apart: a failure is not an unanswered call.
    expect(new Set(["answered", "no_answer", "failed", "cancelled"].map((d) => dispositionView(d as Cdr["disposition"]).tone)).size).toBe(4);
  });

  it("reads a disposition a later release adds as muted, by its name", () => {
    expect(dispositionView("rejected" as Cdr["disposition"])).toEqual({ label: "rejected", tone: "idle" });
  });

  it("names the direction, and a recording session's missing one as unknown", () => {
    expect(directionLabel("inbound")).toBe("Inbound");
    expect(directionLabel("internal")).toBe("Internal");
    expect(directionLabel(null)).toBe("Unknown");
  });

  it("names who handled it with their number and name when there are some", () => {
    expect(handledByLabel({ kind: "extension", id: "101", name: "Alex Morgan" })).toBe("Extension 101 Alex Morgan");
    expect(handledByLabel({ kind: "queue", id: null, name: "Sales" })).toBe("Queue Sales");
    expect(handledByLabel({ kind: "flow", id: null, name: null })).toBe("Flow");
  });

  it("links to the call log by Call-ID and the call's own id, only while the call exists", () => {
    expect(callLogLink({ sip_call_id: "a@example.invalid", call_id: "c-1" })).toBe("/calls?call_id=a%40example.invalid&open=c-1");
    expect(callStillExists([{ id: "c-1" }], { call_id: "c-1" })).toBe(true);
    // A caller who redials can reuse a Call-ID: the other call is not this record's.
    expect(callStillExists([{ id: "c-2" }], { call_id: "c-1" })).toBe(false);
    expect(callStillExists([], { call_id: "c-1" })).toBe(false);
  });
});

describe("the CSV export", () => {
  it("leaves a plain value bare and a missing one empty", () => {
    expect(csvCell("answered")).toBe("answered");
    expect(csvCell(30000)).toBe("30000");
    expect(csvCell(false)).toBe("false");
    expect(csvCell(null)).toBe("");
    expect(csvCell("")).toBe("");
  });

  it("quotes a value with a comma, a quote or a line break, and doubles the quotes inside", () => {
    expect(csvCell("Carter, Sam")).toBe('"Carter, Sam"');
    expect(csvCell('Sam "the boss" Carter')).toBe('"Sam ""the boss"" Carter"');
    expect(csvCell("two\nlines")).toBe('"two\nlines"');
    expect(csvCell("carriage\rreturn")).toBe('"carriage\rreturn"');
    expect(csvCell('"')).toBe('""""');
  });

  it("keeps a dial string whole and defuses what a spreadsheet would run as a formula", () => {
    expect(csvCell("+15550142")).toBe("+15550142");
    expect(csvCell("*21#")).toBe("*21#");
    expect(csvCell("=HYPERLINK(\"http://example.invalid\")")).toBe('"\'=HYPERLINK(""http://example.invalid"")"');
    expect(csvCell("@sum(1)")).toBe("'@sum(1)");
    expect(csvCell("-1+1")).toBe("'-1+1");
    expect(csvCell("+1+1")).toBe("'+1+1");
    // A number is a number: a negative one never comes from the record, but is not text to defuse either.
    expect(csvCell(-5)).toBe("-5");
  });

  it("is a heading row and a row per record, CRLF ended, with as many cells as headings", () => {
    const text = cdrsToCsv([record, cdr({ cdr_id: "x", caller: { ...record.caller, name: 'Sam, "Q"' } })]);
    expect(text.endsWith("\r\n")).toBe(true);
    const lines = text.split("\r\n");
    expect(lines).toHaveLength(4);
    expect(lines[0]).toBe(CSV_COLUMNS.map((column) => column.heading).join(","));
    expect(lines[0]?.startsWith("cdr_id,call_id,linked_call_id,sip_call_id")).toBe(true);
    expect(lines[1]).toContain(",answered,bridged_party,");
    expect(lines[2]).toContain('"Sam, ""Q"""');
    expect(lines[3]).toBe("");
  });

  it("is just the heading for no records", () => {
    expect(cdrsToCsv([])).toBe(`${CSV_COLUMNS.map((column) => column.heading).join(",")}\r\n`);
  });

  it("names its file from the day it was made", () => {
    expect(csvFileName(new Date("2026-12-06T10:00:00Z"))).toBe("call-records-2026-12-06.csv");
  });
});

describe("pulling pages", () => {
  /** A pretend server holding `total` records, `size` to a page, newest first, that records every request. */
  function server(total: number, size: number) {
    const asked: (string | null)[] = [];
    const all = Array.from({ length: total }, (_, index) => cdr({ cdr_id: `r-${index}` }));
    const fetchPage = vi.fn(async (cursor: string | null): Promise<CdrPage> => {
      asked.push(cursor);
      const start = cursor === null ? 0 : Number(cursor.replace("c", ""));
      const cdrs = all.slice(start, start + size);
      const end = start + cdrs.length;
      return { cdrs, next_cursor: cdrs.length === 0 ? cursor : `c${end}`, more: end < total };
    });
    return { fetchPage, asked };
  }

  it("stops when the API says there is no more, passing each cursor back unchanged", async () => {
    const { fetchPage, asked } = server(5, 2);
    const pulled = await pullPages(fetchPage);
    expect(pulled.records.map((one) => one.cdr_id)).toEqual(["r-0", "r-1", "r-2", "r-3", "r-4"]);
    expect(pulled.more).toBe(false);
    expect(asked).toEqual([null, "c2", "c4"]);
    expect(pulled.cursor).toBe("c5");
  });

  it("reads one page when asked for one, and says there is more with the cursor to carry on from", async () => {
    const { fetchPage } = server(5, 2);
    const first = await pullPages(fetchPage, { maxPages: 1 });
    expect(first.records).toHaveLength(2);
    expect(first.more).toBe(true);
    expect(first.cursor).toBe("c2");
    const next = await pullPages(fetchPage, { cursor: first.cursor, maxPages: 1 });
    expect(next.records.map((one) => one.cdr_id)).toEqual(["r-2", "r-3"]);
    expect(appendOlder(first.records, next.records)).toHaveLength(4);
  });

  it("stops early when what is wanted has been read, leaving more", async () => {
    const { fetchPage, asked } = server(10, 2);
    const pulled = await pullPages(fetchPage, { stopWhen: (records) => records.length >= 3 });
    expect(pulled.records).toHaveLength(4);
    expect(pulled.more).toBe(true);
    expect(asked).toEqual([null, "c2"]);
  });

  it("is bounded, so reading back to a date cannot run without end", async () => {
    const { fetchPage } = server(1000, 1);
    const pulled = await pullPages(fetchPage, { maxPages: 7 });
    expect(pulled.records).toHaveLength(7);
    expect(pulled.more).toBe(true);
  });

  it("keeps the cursor it had when a page comes back empty", async () => {
    const { fetchPage } = server(0, 2);
    const pulled = await pullPages(fetchPage, { cursor: "c9" });
    expect(pulled).toEqual({ records: [], cursor: "c9", more: false });
  });

  it("keeps a record once when a refresh overlaps a page already held", () => {
    const held = [cdr({ cdr_id: "a" }), cdr({ cdr_id: "b" })];
    expect(appendOlder(held, [cdr({ cdr_id: "b" }), cdr({ cdr_id: "c" })]).map((one) => one.cdr_id)).toEqual(["a", "b", "c"]);
  });

  it("asks for the order, the page size, the cursor and the organisation, and nothing else", () => {
    expect(cdrQuery({})).toBe("");
    expect(cdrQuery({ order: "newest", limit: 100, cursor: "Mjg0MTAuMw", organisation: "o-1" })).toBe(
      "?order=newest&limit=100&cursor=Mjg0MTAuMw&organisation=o-1",
    );
    expect(cdrQuery({ cursor: null })).toBe("");
  });
});

describe("narrowing the loaded records", () => {
  const at = (iso: string, changes: Partial<Cdr> = {}) => cdr({ started_at: iso, ...changes });

  it("is off until something is chosen", () => {
    expect(isNarrowed(NO_NARROWING)).toBe(false);
    expect(narrow([record], NO_NARROWING)).toEqual([record]);
    expect(isNarrowed({ ...NO_NARROWING, disposition: "busy" })).toBe(true);
    // Half a date is no date.
    expect(isNarrowed({ ...NO_NARROWING, from: "2026-12" })).toBe(false);
  });

  it("keeps the records of the days chosen, both ends included, in the browser's zone", () => {
    const local = (day: string, time: string) => new Date(`${day}T${time}`).toISOString();
    const records = [
      at(local("2026-11-30", "23:59:59"), { cdr_id: "before" }),
      at(local("2026-12-01", "00:00:00"), { cdr_id: "first" }),
      at(local("2026-12-02", "23:59:59"), { cdr_id: "last" }),
      at(local("2026-12-03", "00:00:00"), { cdr_id: "after" }),
    ];
    expect(narrow(records, { ...NO_NARROWING, from: "2026-12-01", to: "2026-12-02" }).map((one) => one.cdr_id)).toEqual(["first", "last"]);
    expect(narrow(records, { ...NO_NARROWING, from: "2026-12-02" }).map((one) => one.cdr_id)).toEqual(["last", "after"]);
    expect(narrow(records, { ...NO_NARROWING, to: "2026-12-01" }).map((one) => one.cdr_id)).toEqual(["before", "first"]);
  });

  it("keeps the outcome and the direction chosen", () => {
    const records = [
      cdr({ cdr_id: "a", disposition: "busy", direction: "inbound" }),
      cdr({ cdr_id: "b", disposition: "answered", direction: "inbound" }),
      cdr({ cdr_id: "c", disposition: "busy", direction: "outbound" }),
    ];
    const ids = (narrowing: Parameters<typeof narrow>[1]) => narrow(records, narrowing).map((one) => one.cdr_id);
    expect(ids({ ...NO_NARROWING, disposition: "busy" })).toEqual(["a", "c"]);
    expect(ids({ ...NO_NARROWING, disposition: "busy", direction: "outbound" })).toEqual(["c"]);
    expect(ids({ ...NO_NARROWING, direction: "internal" })).toEqual([]);
  });

  it("knows when what is loaded already reaches back past a date, so there is nothing older to load for it", () => {
    const local = (day: string) => new Date(`${day}T12:00:00`).toISOString();
    const records = [at(local("2026-12-05")), at(local("2026-12-02"))];
    expect(reachesBack(records, "2026-12-03")).toBe(true);
    expect(reachesBack(records, "2026-12-02")).toBe(false);
    expect(reachesBack(records, "")).toBe(false);
    expect(reachesBack([], "2026-12-03")).toBe(false);
  });
});

describe("the delivery list", () => {
  const deliveries = fixture.deliveries as unknown as CdrDelivery[];

  it("carries exactly the fields the client types declare", () => {
    expect(Object.keys(deliveries[0] ?? {}).sort()).toEqual(
      [
        "id", "cdr_id", "call_id", "organisation_id", "receiver", "state", "attempts", "next_attempt_at",
        "last_error", "last_status", "queued_at", "delivered_at",
      ].sort(),
    );
    const read = fixture.organisation_receiver as unknown as CdrDeliveryRead;
    expect(Object.keys(read).sort()).toEqual(["deployment_url", "organisations_may_set_their_own", "own", "own_in_use"]);
    expect(Object.keys(read.own ?? {}).sort()).toEqual(["enabled", "has_signing_secret", "has_token", "url"]);
    expect(fixture.resent).toEqual({ queued: expect.any(Number) });
  });

  it("is read, narrowed and resent through the routes of the organisation and of the operator", async () => {
    const fetch = vi.fn(async (url: string) => new Response(url.includes("resend") ? "" : JSON.stringify(fixture.deliveries), { status: url.includes("resend") ? 202 : 200 }));
    vi.stubGlobal("fetch", fetch);
    await expect(api.cdrDelivery.deliveries({ state: "dead", limit: 100, before: 12 })).resolves.toHaveLength(2);
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/cdr-deliveries?state=dead&limit=100&before=12");
    await api.cdrDelivery.deliveries();
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/cdr-deliveries");
    await api.operator.cdrDelivery.deliveries({ organisation: "o-1", state: "due" });
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/operator/cdr-deliveries?state=due&organisation=o-1");
    await api.cdrDelivery.resend(7);
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/cdr-deliveries/7/resend");
    await api.operator.cdrDelivery.resend(8);
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/operator/cdr-deliveries/8/resend");
  });

  it("writes a receiver and reads the signing secret back once, as the server emits it", async () => {
    const fetch = vi.fn(async (_url: string) => new Response(JSON.stringify(fixture.organisation_receiver_written), { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    const written = await api.cdrDelivery.set({ url: "https://own.example.com/cdrs", token: "t", enabled: true });
    expect(written.signing_secret).toHaveLength(64);
    expect(written.own?.has_token).toBe(true);
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/cdr-delivery");
    const operator = vi.fn(async (_url: string) => new Response(JSON.stringify(fixture.deployment_receiver_written), { status: 200 }));
    vi.stubGlobal("fetch", operator);
    const stored = await api.operator.cdrDelivery.set({ url: "https://deployment.example.com/cdrs", token: "t" });
    expect(stored.signing_secret).toHaveLength(64);
    expect(stored.organisations_may_set_their_own).toBe(true);
  });

  it("queues a range again for a receiver and reads how many were queued", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify(fixture.resent), { status: 202 }),
    );
    vi.stubGlobal("fetch", fetch);
    const queued = await api.operator.cdrDelivery.resendFrom({ receiver: "deployment", since: "2026-12-01T00:00:00.000Z" });
    expect(queued.queued).toBe(fixture.resent.queued);
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/operator/cdr-deliveries/resend-from");
    expect(JSON.parse(String(fetch.mock.lastCall?.[1].body))).toEqual({ receiver: "deployment", since: "2026-12-01T00:00:00.000Z" });
  });

  it("says a state in words and a tone, and offers a resend for what is not still queued", () => {
    expect(deliveryStateLabel("due")).toBe("Queued");
    expect(deliveryStateLabel("dead")).toBe("Given up");
    expect(deliveryTone("delivered")).toBe("ok");
    expect(deliveryTone("dead")).toBe("crit");
    expect(deliveryTone("due")).toBe("idle");
    expect(canResendDelivery({ state: "dead" })).toBe(true);
    expect(canResendDelivery({ state: "delivered" })).toBe(true);
    expect(canResendDelivery({ state: "due" })).toBe(false);
    expect(whyNotResentDelivery({ state: "due" })).toContain("still queued");
    expect(whyNotResentDelivery({ state: "dead" })).toBeNull();
  });

  it("reads the next page from the last id, and only when a page was full", () => {
    const page = (ids: number[]) => ids.map((id) => ({ ...(deliveries[0] as CdrDelivery), id }));
    expect(nextDeliveryPage(page([9, 8, 7]), 3)).toBe(7);
    expect(nextDeliveryPage(page([9, 8]), 3)).toBeUndefined();
    expect(nextDeliveryPage([], 3)).toBeUndefined();
  });

  it("needs a time to send again from, which is sent as UTC", () => {
    expect(resendFromProblem("")).toMatch(/time/);
    expect(resendFromProblem("not a time")).toMatch(/not a time/);
    expect(resendFromProblem("2026-12-01T09:30")).toBeNull();
    const body = resendFromBody("organisation", "2026-12-01T09:30");
    expect(body.receiver).toBe("organisation");
    expect(body.since).toBe(new Date("2026-12-01T09:30").toISOString());
    expect(body.since?.endsWith("Z")).toBe(true);
  });
});
