import { createElement, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import trunkLimitsFixture from "./api/trunk-limits.fixture.json";
import trunkProxyFixture from "./api/trunk-proxy.fixture.json";
import trunkRegistrationNumberFixture from "./api/trunk-registration-number.fixture.json";
import type { Reading, Trunk, TrunkHealth, TrunkRegistration } from "./api/types";
import { clearDirectory, emptyDirectory, refresh, useDirectory } from "./directory";
import {
  blankTrunkForm,
  callsAtOnce,
  healthByTrunk,
  healthPill,
  registrationByTrunk,
  removeTrunk,
  renewedEvery,
  saveTrunk,
  type TrunkForm,
  trunkAddress,
  trunkForm,
  trunkProblems,
  trunkSettings,
} from "./trunks";

/** A trunk known by the addresses it sends from, as typed. */
const addressForm: TrunkForm = {
  ...blankTrunkForm(),
  name: "Carrier",
  host: "sip.example.com",
  sourceNetworks: "198.51.100.0/24",
};

/** A trunk registered with by username and password, as typed. */
const digestForm: TrunkForm = {
  ...blankTrunkForm(),
  name: "Registrar",
  direction: "outbound",
  host: "registrar.example.com",
  transport: "tls",
  authentication: "digest",
  username: "office@pbx.example.com",
  password: "carrier secret",
  registers: true,
};

/** The same trunk at a carrier that recognises us by the account instead of the number. */
const keyedOnTheAccount: TrunkForm = { ...digestForm, carrierIdentifiesUsBy: "account" };

/** A digest trunk as the API reads it back. */
const storedRegistrar: Trunk = {
  id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
  name: "Registrar",
  direction: "outbound",
  host: "registrar.example.com",
  port: 5061,
  transport: "tls",
  authentication: "digest",
  carrier_identifies_us_by: "account",
  diversion_headers: "history_info",
  media: "plain",
  username: "office@pbx.example.com",
  has_password: true,
  realm: "registrar.example.com",
  registers: true,
  registration_interval_secs: 600,
  contact_user: "5d0e7a3c8b1f4c2e9d6a7f8e9a0b1c2d",
  source_networks: ["203.0.113.0/24", "2001:db8:10::/48"],
  created_at: "2026-09-14T10:00:00Z",
  updated_at: "2026-09-14T10:00:00Z",
  owner_node: "pbx-node-a",
  handoff_node: null,
  preferred_node: "pbx-node-a",
  outbound_via_owner: true,
  carries_extensions: true,
  presented_number: null,
  proxy: null,
  registration_user: null,
  max_concurrent_calls: null,
  max_calls_per_second: null,
  calls_up: null,
};

describe("a trunk form as settings", () => {
  it("sends a trunk known by its addresses with no credentials, whatever was typed before switching", () => {
    const settings = trunkSettings({
      ...addressForm,
      username: "office@pbx.example.com",
      password: "carrier secret",
      realm: "registrar.example.com",
      registers: true,
    });
    expect(settings).toEqual({
      name: "Carrier",
      direction: "both",
      host: "sip.example.com",
      port: null,
      transport: "udp",
      authentication: "ip",
      carrier_identifies_us_by: "number",
      diversion_headers: "both",
      media: "auto",
      username: null,
      password: null,
      realm: null,
      registers: false,
      registration_interval_secs: 3600,
      source_networks: ["198.51.100.0/24"],
      preferred_node: null,
      outbound_via_owner: false,
      carries_extensions: false,
      proxy: null,
      registration_user: null,
      max_concurrent_calls: null,
      max_calls_per_second: null,
    });
  });

  it("carries extension numbers only on a trunk that places calls", () => {
    expect(trunkSettings({ ...digestForm, carriesExtensions: true }).carries_extensions).toBe(true);
    expect(trunkSettings({ ...digestForm, carriesExtensions: false }).carries_extensions).toBe(false);
    expect(trunkSettings({ ...digestForm, direction: "outbound", carriesExtensions: true }).carries_extensions).toBe(true);
    // The server refuses it on a trunk that only takes calls, so it is not sent.
    expect(trunkSettings({ ...digestForm, direction: "inbound", carriesExtensions: true }).carries_extensions).toBe(false);
    expect(trunkForm(storedRegistrar).carriesExtensions).toBe(true);
    expect(trunkForm({ ...storedRegistrar, carries_extensions: false }).carriesExtensions).toBe(false);
    expect(blankTrunkForm().carriesExtensions).toBe(false);
  });

  it("sends the outbound proxy trimmed, blank as none, and keeps a stored one through an edit", () => {
    expect(trunkSettings({ ...digestForm, proxy: "  sip:sbc.example.com:5060;transport=udp " }).proxy).toBe(
      "sip:sbc.example.com:5060;transport=udp",
    );
    // Blank is none: it is what clears a proxy the trunk had.
    expect(trunkSettings({ ...digestForm, proxy: "   " }).proxy).toBeNull();
    expect(trunkSettings(blankTrunkForm()).proxy).toBeNull();
    const stored: Trunk = { ...storedRegistrar, proxy: "sips:sbc.example.com" };
    expect(trunkForm(stored).proxy).toBe("sips:sbc.example.com");
    expect(trunkSettings(trunkForm(stored)).proxy).toBe("sips:sbc.example.com");
    expect(trunkForm(storedRegistrar).proxy).toBe("");
  });

  it("reads a trunk with a proxy as the server emitted it (api/trunk-proxy.fixture.json) and sends it back", () => {
    const emitted = trunkProxyFixture as Trunk;
    expect(emitted.proxy).toBe("sip:other-sbc.example.com");
    expect(emitted.host).toBe("carrier.invalid");
    expect(trunkForm(emitted).proxy).toBe("sip:other-sbc.example.com");
    expect(trunkSettings(trunkForm(emitted)).proxy).toBe("sip:other-sbc.example.com");
    expect(trunkSettings(trunkForm(emitted)).host).toBe("carrier.invalid");
  });

  it("sends the registration number trimmed, blank as none, only for a digest trunk, and keeps a stored one through an edit", () => {
    expect(trunkSettings({ ...digestForm, registrationUser: " +15550123 " }).registration_user).toBe("+15550123");
    // Blank is none: it is what puts the username back as the address of record's user.
    expect(trunkSettings({ ...digestForm, registrationUser: "   " }).registration_user).toBeNull();
    expect(trunkSettings(blankTrunkForm()).registration_user).toBeNull();
    // A trunk known by its addresses does not register, and the server refuses a number on one.
    expect(trunkSettings({ ...addressForm, registrationUser: "+15550123" }).registration_user).toBeNull();
    const stored: Trunk = { ...storedRegistrar, registration_user: "+15550123" };
    expect(trunkForm(stored).registrationUser).toBe("+15550123");
    expect(trunkSettings(trunkForm(stored)).registration_user).toBe("+15550123");
    expect(trunkForm(storedRegistrar).registrationUser).toBe("");
  });

  it("refuses a registration number the server would", () => {
    expect(trunkProblems({ ...digestForm, registrationUser: "+15550123" }, null)).toEqual([]);
    expect(trunkProblems({ ...digestForm, registrationUser: "" }, null)).toEqual([]);
    for (const refused of ["5550123@carrier.invalid", "555:0123", "555;0123", "555 0123", "a%2", "7".repeat(65)]) {
      const problems = trunkProblems({ ...digestForm, registrationUser: refused }, null);
      expect(problems.some((problem) => problem.includes("registration number")), refused).toBe(true);
    }
  });

  it("reads a trunk with a registration number as the server emitted it (api/trunk-registration-number.fixture.json) and sends it back", () => {
    const emitted = trunkRegistrationNumberFixture as Trunk;
    expect(emitted.registration_user).toBe("+15550124");
    expect(emitted.username).toBe("office-pbx");
    expect(trunkForm(emitted).registrationUser).toBe("+15550124");
    expect(trunkSettings(trunkForm(emitted)).registration_user).toBe("+15550124");
    expect(trunkSettings(trunkForm(emitted)).username).toBe("office-pbx");
  });

  it("reads a trunk's call limits as the server emitted them (api/trunk-limits.fixture.json) and sends them back", () => {
    const emitted = trunkLimitsFixture as Trunk;
    expect(emitted.max_concurrent_calls).toBe(2);
    expect(emitted.max_calls_per_second).toBe(100000);
    expect(emitted.calls_up).toBe(1);
    expect(callsAtOnce(emitted)).toBe("1 of 2 up");
    const sent = trunkSettings(trunkForm(emitted));
    expect(sent.max_concurrent_calls).toBe(2);
    expect(sent.max_calls_per_second).toBe(100000);
    // calls_up is the server's: read, never sent.
    expect("calls_up" in sent).toBe(false);
  });

  it("sends a blank limit as no limit, which lifts one the trunk had", () => {
    const stored: Trunk = { ...storedRegistrar, max_concurrent_calls: 30, max_calls_per_second: null, calls_up: 4 };
    expect(trunkForm(stored).maxConcurrentCalls).toBe("30");
    expect(trunkForm(stored).maxCallsPerSecond).toBe("");
    expect(trunkSettings({ ...trunkForm(stored), maxConcurrentCalls: " " }).max_concurrent_calls).toBeNull();
    expect(trunkSettings(blankTrunkForm()).max_calls_per_second).toBeNull();
    expect(callsAtOnce(stored)).toBe("4 of 30 up");
    expect(callsAtOnce(storedRegistrar)).toBe("no limit");
  });

  it("refuses a call limit the server would, beside the same limit in range", () => {
    expect(trunkProblems({ ...addressForm, maxConcurrentCalls: "1", maxCallsPerSecond: "100000" }, null)).toEqual([]);
    for (const [field, refused] of [
      ["maxConcurrentCalls", "0"],
      ["maxConcurrentCalls", "100001"],
      ["maxConcurrentCalls", "ten"],
      ["maxCallsPerSecond", "0"],
      ["maxCallsPerSecond", "-1"],
    ] as const) {
      const problems = trunkProblems({ ...addressForm, [field]: refused }, null);
      expect(problems.some((problem) => problem.includes("limit of")), `${field} ${refused}`).toBe(true);
    }
  });

  it("sends calls out from the registering node only for a trunk that registers", () => {
    expect(trunkSettings({ ...digestForm, outboundViaOwner: true }).outbound_via_owner).toBe(true);
    expect(trunkSettings({ ...digestForm, outboundViaOwner: false }).outbound_via_owner).toBe(false);
    expect(trunkSettings({ ...digestForm, registers: false, outboundViaOwner: true }).outbound_via_owner).toBe(false);
    expect(trunkForm(storedRegistrar).outboundViaOwner).toBe(true);
    expect(trunkForm({ ...storedRegistrar, outbound_via_owner: false }).outboundViaOwner).toBe(false);
  });

  it("starts a new trunk with calls leaving from the node that registers it, which only a registering trunk sends", () => {
    expect(blankTrunkForm().outboundViaOwner).toBe(true);
    expect(trunkSettings({ ...blankTrunkForm(), authentication: "digest", username: "office-pbx", registers: true }).outbound_via_owner).toBe(true);
    expect(trunkSettings({ ...blankTrunkForm(), authentication: "digest", username: "office-pbx", registers: false }).outbound_via_owner).toBe(false);
  });

  it("sends a preferred node only for a trunk that registers", () => {
    expect(trunkSettings({ ...digestForm, preferredNode: " pbx-node-b " }).preferred_node).toBe("pbx-node-b");
    expect(trunkSettings({ ...digestForm, preferredNode: "" }).preferred_node).toBeNull();
    expect(trunkSettings({ ...digestForm, registers: false, preferredNode: "pbx-node-b" }).preferred_node).toBeNull();
    expect(trunkForm(storedRegistrar).preferredNode).toBe("pbx-node-a");
  });

  it("refuses a preferred node the server would not take as a node id", () => {
    expect(trunkProblems({ ...digestForm, preferredNode: "node ${HOME}" }, null)).toHaveLength(1);
    // The control: a well-formed one is fine.
    expect(trunkProblems({ ...digestForm, preferredNode: "pbx-node-b" }, null)).toEqual([]);
  });

  it("sends what the carrier recognises us by, and the number for a trunk with no account", () => {
    expect(trunkSettings(digestForm).carrier_identifies_us_by).toBe("number");
    expect(trunkSettings(keyedOnTheAccount).carrier_identifies_us_by).toBe("account");
    // A trunk known by its addresses has no account to be recognised by, whatever was chosen before
    // switching to it.
    expect(trunkSettings({ ...keyedOnTheAccount, authentication: "ip" }).carrier_identifies_us_by).toBe("number");
  });

  it("trims names and addresses but sends the password exactly as typed", () => {
    const settings = trunkSettings({
      ...digestForm,
      name: "  Registrar ",
      host: " registrar.example.com ",
      username: " office@pbx.example.com ",
      password: " carrier secret ",
      realm: "   ",
    });
    expect(settings.name).toBe("Registrar");
    expect(settings.host).toBe("registrar.example.com");
    expect(settings.username).toBe("office@pbx.example.com");
    expect(settings.password).toBe(" carrier secret ");
    expect(settings.realm).toBeNull();
  });

  it("sends no password when none is typed, so a change keeps the stored one", () => {
    expect(trunkSettings({ ...digestForm, password: "" }).password).toBeNull();
  });

  it("leaves a blank port to the server, which takes the transport's default", () => {
    expect(trunkSettings({ ...digestForm, port: "" }).port).toBeNull();
    expect(trunkSettings({ ...digestForm, port: " 5080 " }).port).toBe(5080);
  });

  it("reads source networks one per line, dropping blank lines and spaces", () => {
    const settings = trunkSettings({ ...addressForm, sourceNetworks: "198.51.100.0/24\r\n\n  203.0.113.7 \n2001:db8::/32\n" });
    expect(settings.source_networks).toEqual(["198.51.100.0/24", "203.0.113.7", "2001:db8::/32"]);
    expect(trunkSettings({ ...addressForm, sourceNetworks: " \n " }).source_networks).toEqual([]);
  });

  it("sends the registration interval, and keeps it while not registering unless it is out of range", () => {
    expect(trunkSettings({ ...digestForm, registrationInterval: "600" }).registration_interval_secs).toBe(600);
    expect(trunkSettings({ ...digestForm, registers: false, registrationInterval: "600" }).registration_interval_secs).toBe(600);
    expect(trunkSettings({ ...digestForm, registers: false, registrationInterval: "59" }).registration_interval_secs).toBeNull();
    expect(trunkSettings({ ...digestForm, registers: false, registrationInterval: "" }).registration_interval_secs).toBeNull();
  });
});

describe("a stored trunk as a form", () => {
  it("starts from the stored settings with no password, networks one per line", () => {
    expect(trunkForm(storedRegistrar)).toEqual({
      name: "Registrar",
      direction: "outbound",
      host: "registrar.example.com",
      port: "5061",
      transport: "tls",
      authentication: "digest",
      carrierIdentifiesUsBy: "account",
      diversionHeaders: "history_info",
      media: "plain",
      username: "office@pbx.example.com",
      password: "",
      realm: "registrar.example.com",
      registers: true,
      registrationInterval: "600",
      sourceNetworks: "203.0.113.0/24\n2001:db8:10::/48",
      preferredNode: "pbx-node-a",
      outboundViaOwner: true,
      carriesExtensions: true,
      proxy: "",
      registrationUser: "",
      maxConcurrentCalls: "",
      maxCallsPerSecond: "",
    });
  });

  it("keeps the diversion headers the carrier takes, whichever way the trunk authenticates", () => {
    // Which of the two a carrier reads has nothing to do with how it authenticates, and a trunk
    // authenticated by address forwards calls too: sending it back as "both" would undo the setting
    // every time the trunk was saved.
    for (const headers of ["both", "history_info", "diversion", "none"] as const) {
      expect(trunkSettings({ ...digestForm, diversionHeaders: headers }).diversion_headers).toBe(headers);
      expect(
        trunkSettings({ ...digestForm, authentication: "ip", username: "", password: "", registers: false, diversionHeaders: headers })
          .diversion_headers,
      ).toBe(headers);
    }
  });

  it("keeps what the carrier takes for its media, including a TLS trunk that wants plain RTP", () => {
    // The override has to survive a save or it is decorative: a TLS trunk pinned to plain RTP that
    // came back as "auto" would be moved to SRTP by the next save, and the failure mode is one-way
    // audio with a clean SIP ladder. The stored trunk here is on TLS, which is the case where "auto"
    // and "plain" disagree, so the round trip is the one that could actually lose the setting.
    for (const media of ["auto", "plain", "srtp"] as const) {
      expect(trunkSettings({ ...digestForm, media }).media).toBe(media);
    }
    expect(storedRegistrar.transport).toBe("tls");
    expect(trunkForm(storedRegistrar).media).toBe("plain");
    expect(trunkSettings(trunkForm(storedRegistrar)).media).toBe("plain");
  });

  it("shows a stored port whenever there is one and leaves it blank only for none, so editing never switches a trunk to SRV", () => {
    expect(trunkForm({ ...storedRegistrar, transport: "udp", port: 5060 }).port).toBe("5060");
    expect(trunkForm({ ...storedRegistrar, transport: "udp", port: 5061 }).port).toBe("5061");
    expect(trunkForm({ ...storedRegistrar, transport: "tls", port: 5061 }).port).toBe("5061");
    expect(trunkForm({ ...storedRegistrar, port: null }).port).toBe("");
    expect(trunkSettings(trunkForm({ ...storedRegistrar, port: null })).port).toBeNull();
    expect(trunkSettings(trunkForm({ ...storedRegistrar, port: 5060 })).port).toBe(5060);
  });

  it("is sent back unchanged, keeping the stored password", () => {
    expect(trunkSettings(trunkForm(storedRegistrar))).toEqual({
      name: "Registrar",
      direction: "outbound",
      host: "registrar.example.com",
      port: 5061,
      transport: "tls",
      authentication: "digest",
      carrier_identifies_us_by: "account",
      diversion_headers: "history_info",
      media: "plain",
      username: "office@pbx.example.com",
      password: null,
      realm: "registrar.example.com",
      registers: true,
      registration_interval_secs: 600,
      source_networks: ["203.0.113.0/24", "2001:db8:10::/48"],
      preferred_node: "pbx-node-a",
      outbound_via_owner: true,
      carries_extensions: true,
      proxy: null,
      registration_user: null,
      max_concurrent_calls: null,
      max_calls_per_second: null,
    });
  });

  it("shows where the trunk is reached, an IPv6 host in brackets", () => {
    expect(trunkAddress(storedRegistrar)).toBe("registrar.example.com:5061");
    expect(trunkAddress({ ...storedRegistrar, host: "[2001:db8::10]", port: 5080 })).toBe("[2001:db8::10]:5080");
    expect(trunkAddress({ ...storedRegistrar, port: null })).toBe("registrar.example.com");
    expect(trunkAddress({ ...storedRegistrar, host: "[2001:db8::10]", port: null })).toBe("[2001:db8::10]");
  });

  it("says how often a registration is renewed in the largest whole unit", () => {
    expect(renewedEvery(3600)).toBe("every 1 h");
    expect(renewedEvery(86_400)).toBe("every 24 h");
    expect(renewedEvery(600)).toBe("every 10 min");
    expect(renewedEvery(90)).toBe("every 90 s");
  });
});

describe("what keeps a trunk form from being sent", () => {
  it("asks for a SIP URI as the outbound proxy, and accepts one or none", () => {
    const refused = ["sbc.example.com", "tel:+15550100", "sip:", "http://sbc.example.com"];
    for (const proxy of refused) {
      expect(trunkProblems({ ...digestForm, proxy }, null)).toEqual([
        "Give the outbound proxy as a SIP URI, such as sip:sbc.example.com:5060;transport=udp.",
      ]);
    }
    for (const proxy of ["", "sip:sbc.example.com", "SIPS:sbc.example.com:5061", "sip:[2001:db8::1]:5060;transport=tcp"]) {
      expect(trunkProblems({ ...digestForm, proxy }, null)).toEqual([]);
    }
  });

  it("is nothing for a complete trunk of either kind", () => {
    expect(trunkProblems(addressForm, null)).toEqual([]);
    expect(trunkProblems(digestForm, null)).toEqual([]);
  });

  it("asks for a name and a host first", () => {
    expect(trunkProblems(blankTrunkForm(), null)).toEqual(["Give the trunk a name.", "Give the host: a DNS name or an IP address."]);
  });

  it("wants the port in its own field, not after the host", () => {
    for (const host of ["sip.example.com:5060", "192.0.2.10:5060", "[2001:db8::10]:5060"]) {
      expect(trunkProblems({ ...addressForm, host }, null)).toEqual(["Give the port in its own field, not after the host."]);
    }
    for (const host of ["2001:db8::10", "[2001:db8::10]", "192.0.2.10"]) {
      expect(trunkProblems({ ...addressForm, host }, null)).toEqual([]);
    }
  });

  it("takes a port from 1 to 65535, or none", () => {
    for (const port of ["0", "65536", "50.5", "-1", "sip"]) {
      expect(trunkProblems({ ...addressForm, port }, null)).toEqual(["The port is a whole number from 1 to 65535."]);
    }
    for (const port of ["", "1", "65535", " 5080 "]) {
      expect(trunkProblems({ ...addressForm, port }, null)).toEqual([]);
    }
  });

  it("wants a username and a password for digest, unless a change keeps the stored password", () => {
    expect(trunkProblems({ ...digestForm, username: " ", password: "" }, null)).toEqual([
      "A trunk with digest authentication needs a username.",
      "A trunk with digest authentication needs a password.",
    ]);
    expect(trunkProblems({ ...digestForm, password: "" }, storedRegistrar)).toEqual([]);
    expect(trunkProblems({ ...digestForm, password: "" }, { ...storedRegistrar, authentication: "ip", has_password: false })).toEqual([
      "A trunk with digest authentication needs a password.",
    ]);
  });

  it("holds the registration interval to 60 to 86400 seconds only while registering", () => {
    for (const registrationInterval of ["59", "86401", "", "an hour"]) {
      expect(trunkProblems({ ...digestForm, registrationInterval }, null)).toEqual(["A registration is renewed every 60 to 86400 seconds."]);
      expect(trunkProblems({ ...digestForm, registers: false, registrationInterval }, null)).toEqual([]);
    }
    expect(trunkProblems({ ...digestForm, registrationInterval: "86400" }, null)).toEqual([]);
  });

  it("names a source network line that is no address, such as a list on one line", () => {
    expect(trunkProblems({ ...addressForm, sourceNetworks: "198.51.100.0/24, 203.0.113.0/24\nsip.example.com" }, null)).toEqual([
      "“198.51.100.0/24, 203.0.113.0/24” is not a network: give one per line, such as 198.51.100.0/24 or 2001:db8::/32.",
      "“sip.example.com” is not a network: give one per line, such as 198.51.100.0/24 or 2001:db8::/32.",
    ]);
    expect(trunkProblems({ ...addressForm, sourceNetworks: "203.0.113.7\n2001:db8:10::/48" }, null)).toEqual([]);
  });
});

describe("saving and deleting a trunk", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  /** Every request made, as "METHOD path". A read answers the list; anything else answers one trunk. */
  function watched(): string[] {
    const seen: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL, options?: { method?: string }) => {
        const method = options?.method ?? "GET";
        seen.push(`${method} ${String(input)}`);
        const body = method === "GET" ? JSON.stringify([storedRegistrar]) : JSON.stringify(storedRegistrar);
        return new Response(body, { status: 200, headers: { "Content-Type": "application/json" } });
      }),
    );
    return seen;
  }

  // The flow editor reads `directory.trunks`, which is loaded once per session. Without the reload here,
  // a trunk added on the Trunks page is missing from every Dial out and Divert picker until the whole page
  // is reloaded. Asserted as the exact sequence, so a reload that happens before the save, or not at all,
  // both fail.
  it("reads the organisation's trunks again, so the flow editor's pickers have the new one", async () => {
    const seen = watched();
    await saveTrunk(null, trunkSettings(digestForm));
    expect(seen).toEqual(["POST /api/v1/trunks", "GET /api/v1/trunks"]);
  });

  it("reads them again after a change too, since a renamed trunk is named on the canvas", async () => {
    const seen = watched();
    await saveTrunk(storedRegistrar, trunkSettings(digestForm));
    expect(seen).toEqual([`PUT /api/v1/trunks/${storedRegistrar.id}`, "GET /api/v1/trunks"]);
  });

  // The worse half: a deleted trunk left in the directory is still offered by a picker, so a flow can be
  // published naming a trunk that no longer exists.
  it("reads them again after a delete, so a trunk that is gone stops being offered", async () => {
    const seen = watched();
    await removeTrunk(storedRegistrar.id);
    expect(seen).toEqual([`DELETE /api/v1/trunks/${storedRegistrar.id}`, "GET /api/v1/trunks"]);
  });

  it("answers the save back to its caller, which is what the page names in its toast", async () => {
    watched();
    expect((await saveTrunk(null, trunkSettings(digestForm))).name).toBe(storedRegistrar.name);
  });
});

/**
 * A stand-in for the flow editor's Dial out and Divert pickers: it reads the shared directory, which is
 * how those pickers learn what trunks exist.
 */
function TrunkPicker(): ReactElement {
  const directory = useDirectory();
  return createElement(
    "ul",
    null,
    directory.trunks.map((trunk) => createElement("li", { key: trunk.id }, trunk.name)),
  );
}

/** The trunk names that picker would offer right now. */
function offered(): string[] {
  const markup = renderToStaticMarkup(createElement(TrunkPicker));
  return [...markup.matchAll(/<li>([^<]*)<\/li>/g)].map((match) => match[1] ?? "");
}

describe("what the flow editor is offered after a trunk changes", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    clearDirectory();
  });

  const second: Trunk = { ...storedRegistrar, id: "9f2a7b1c-5d3e-4a8b-9c0d-1e2f3a4b5c6d", name: "Second carrier" };

  /**
   * A server that holds the organisation's trunks, so a reload reads back what the save or the delete
   * actually did. The request assertions above are answered from a fixed list, which cannot tell a
   * reload that landed from one that was merely sent.
   */
  function server(held: Trunk[]): void {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL, options?: { method?: string }) => {
        const method = options?.method ?? "GET";
        const answer = (body: unknown) =>
          new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } });
        if (method === "GET") return answer(held);
        if (method === "POST") {
          held.push(second);
          return answer(second);
        }
        const id = String(input).slice("/api/v1/trunks/".length);
        if (method === "DELETE") {
          held.splice(
            held.findIndex((trunk) => trunk.id === id),
            1,
          );
          return new Response(null, { status: 204 });
        }
        return answer(held.find((trunk) => trunk.id === id) ?? storedRegistrar);
      }),
    );
  }

  // The baseline is taken first, so "the picker offers it" is distinguishable from "it was always
  // there". Take the reload out of `saveTrunk` and the second assertion still reads one trunk.
  it("holds a new trunk, so a picker offers it with no page reload", async () => {
    server([storedRegistrar]);
    await refresh("trunks");
    expect(offered()).toEqual(["Registrar"]);
    await saveTrunk(null, trunkSettings(digestForm));
    expect(offered()).toEqual(["Registrar", "Second carrier"]);
  });

  it("holds a renamed trunk under its new name, which is what the canvas draws", async () => {
    const held = [storedRegistrar];
    server(held);
    await refresh("trunks");
    expect(offered()).toEqual(["Registrar"]);
    held[0] = { ...storedRegistrar, name: "Renamed" };
    await saveTrunk(storedRegistrar, trunkSettings(digestForm));
    expect(offered()).toEqual(["Renamed"]);
  });

  // The worse half: a trunk left in the directory goes on being offered, and a flow published naming it
  // is refused by the validator (`UnknownTrunk`), so the picker would be offering a dead end.
  it("loses a deleted trunk, so no picker offers one a publish would refuse", async () => {
    server([storedRegistrar, second]);
    await refresh("trunks");
    expect(offered()).toEqual(["Registrar", "Second carrier"]);
    await removeTrunk(second.id);
    expect(offered()).toEqual(["Registrar"]);
  });
});

describe("the directory with nothing loaded", () => {
  // Written out by hand this was written out twice, and the sign-out copy had no `trunks`: one
  // organisation's carrier names stayed in the flow editor after signing in as another. Take `trunks` out
  // of the loaders and this fails, which is the point.
  it("holds every kind it can hold, each empty", () => {
    const empty = emptyDirectory();
    expect(empty.loaded).toBe(false);
    expect(Object.keys(empty).sort()).toEqual(
      [
        "announcementEndpoints",
        "extensions",
        "featureCodes",
        "flows",
        "loaded",
        "mailboxes",
        "numbers",
        "prompts",
        "providedAnnouncementEndpoint",
        "providedVoiceBot",
        "queues",
        "schedules",
        "toggles",
        "transferDestinations",
        "trunks",
        "voiceBots",
      ].sort(),
    );
    for (const [kind, value] of Object.entries(empty)) {
      if (kind !== "loaded") expect(value, kind).toEqual([]);
    }
  });
});

describe("one registration state per trunk, from every node's report", () => {
  const report = (trunk: string, node: string, state: TrunkRegistration["state"], updated: string): TrunkRegistration => ({
    trunk_id: trunk,
    node,
    state,
    expires_at: state === "registered" ? "2030-01-01T00:00:00Z" : null,
    failure_count: state === "failed" ? 2 : 0,
    status_code: state === "failed" ? 403 : null,
    updated_at: updated,
  });

  it("shows a failure on any node over a registration on another, whichever came last", () => {
    const shown = registrationByTrunk([
      report("t1", "node-a", "failed", "2026-10-21T08:00:00Z"),
      report("t1", "node-b", "registered", "2026-10-21T09:00:00Z"),
    ]);
    expect(shown.get("t1")?.node).toBe("node-a");
    expect(shown.get("t1")?.state).toBe("failed");
  });

  it("shows the owner's report over any other node's, even a newer failure", () => {
    const owners = new Map([["t1", "node-b"]]);
    const shown = registrationByTrunk(
      [
        report("t1", "node-a", "failed", "2026-10-21T10:00:00Z"),
        report("t1", "node-b", "registered", "2026-10-21T09:00:00Z"),
      ],
      owners,
    );
    expect(shown.get("t1")?.node).toBe("node-b");
    // The control: without knowing the owner, the failure wins as before.
    expect(
      registrationByTrunk([
        report("t1", "node-a", "failed", "2026-10-21T10:00:00Z"),
        report("t1", "node-b", "registered", "2026-10-21T09:00:00Z"),
      ]).get("t1")?.node,
    ).toBe("node-a");
  });

  it("otherwise shows the most recent report, and keeps trunks apart", () => {
    const shown = registrationByTrunk([
      report("t1", "node-a", "registered", "2026-10-21T08:00:00Z"),
      report("t1", "node-b", "deregistered", "2026-10-21T09:00:00Z"),
      report("t2", "node-a", "registered", "2026-10-21T07:00:00Z"),
    ]);
    expect(shown.get("t1")?.node).toBe("node-b");
    expect(shown.get("t2")?.state).toBe("registered");
    expect(shown.size).toBe(2);
  });
});

describe("trunk health", () => {
  const health = (overrides: Partial<TrunkHealth>): TrunkHealth => ({
    trunk_id: "t1",
    state: "healthy",
    up: 1,
    total: 1,
    checks_missed: 0,
    failure_threshold: 3,
    ...overrides,
  });
  const read = (value: TrunkHealth[]): Reading<TrunkHealth[]> => ({ configured: true, unavailable: null, value });

  it("shows a healthy trunk as up", () => {
    expect(healthPill("both", health({}))).toEqual({ label: "up", tone: "ok" });
  });

  it("shows a down trunk with how many probes it has missed of the threshold", () => {
    expect(healthPill("outbound", health({ state: "down", up: 0, checks_missed: 2, failure_threshold: 3 }))).toEqual({
      label: "down, 2/3 missed",
      tone: "crit",
    });
    // The numbers come from the data, not a constant.
    expect(healthPill("outbound", health({ state: "down", up: 0, checks_missed: 5, failure_threshold: 5 }))?.label).toBe(
      "down, 5/5 missed",
    );
  });

  it("says checking for a trunk no probe has answered yet, not down", () => {
    expect(healthPill("both", health({ state: "checking", up: 0, checks_missed: 0 }))).toEqual({
      label: "checking",
      tone: "idle",
    });
    // Positive control: the same counts with the trunk down read as down.
    expect(healthPill("both", health({ state: "down", up: 0, checks_missed: 0 }))?.tone).toBe("crit");
  });

  it("says a host that does not resolve, and is silent for a trunk that is not served", () => {
    expect(healthPill("outbound", health({ state: "no_address", up: 0, total: 0 }))).toEqual({
      label: "host does not resolve",
      tone: "warn",
    });
    expect(healthPill("inbound", health({ state: "not_served" }))).toBeNull();
  });

  it("shows unknown for an outbound trunk when siphon-sip could not be read, and nothing for an inbound one", () => {
    const unavailable: Reading<TrunkHealth[]> = { configured: true, unavailable: "no answer", value: null };
    const notConfigured: Reading<TrunkHealth[]> = { configured: false, unavailable: null, value: null };
    for (const reading of [unavailable, notConfigured]) {
      expect(healthPill("both", healthByTrunk(reading).get("t1"))).toEqual({ label: "unknown", tone: "idle" });
      expect(healthPill("inbound", healthByTrunk(reading).get("t1"))).toBeNull();
    }
    // Positive control: a readable list maps each trunk to its own entry.
    expect(healthByTrunk(read([health({ trunk_id: "a" }), health({ trunk_id: "b", state: "down" })])).get("b")?.state).toBe(
      "down",
    );
  });

  it("shows nothing before the first poll, and unknown for an outbound trunk the list leaves out", () => {
    expect(healthPill("both", undefined, false)).toBeNull();
    expect(healthPill("both", undefined, true)).toEqual({ label: "unknown", tone: "idle" });
  });
});
