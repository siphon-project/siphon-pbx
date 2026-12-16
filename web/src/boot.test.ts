import { describe, expect, it } from "vitest";
import { organisationBrand } from "./api/brandingFixture";
import type { Status } from "./api/types";
import { ApiError } from "./api/client";
import { brandTokens, STOCK_BRAND } from "./brand";
import { startFailure, startFor } from "./boot";

const brand = organisationBrand;
const operator = (setup_required: boolean): Extract<Status, { site: "operator" }> => ({
  site: "operator",
  setup_required,
  release: "test",
  schema_version: 6,
  brand,
  access_refused: false,
});
const organisation: Status = { site: "organisation", release: "test", schema_version: 6, brand, disabled: false, access_refused: false, refused_by_deployment: false };
const at = (path: string) => new URL(path, "http://pbx.test");

describe("what the UI starts with", () => {
  it("says a disabled organisation is disabled, whatever link opened it", () => {
    const disabled: Status = { ...organisation, disabled: true };
    for (const path of ["/", "/flows", "/setup?invite=0f3a", "/join?invite=0f3a", "/view?token=0f3a"]) {
      expect(startFor(disabled, at(path))).toEqual({ kind: "organisation-disabled" });
    }
    // The control: the same links on the same organisation enabled open as they always did.
    expect(startFor(organisation, at("/flows"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/view?token=0f3a"))).toEqual({ kind: "view", token: "0f3a" });
  });

  it("says an address the organisation's own rules refuse is refused, whatever link opened it", () => {
    const refused: Status = { ...organisation, access_refused: true };
    for (const path of ["/", "/flows", "/setup?invite=0f3a", "/join?invite=0f3a", "/view?token=0f3a"]) {
      expect(startFor(refused, at(path))).toEqual({ kind: "access-refused", byDeployment: false });
    }
    // The control: the same links, with the address allowed, open as they always did.
    expect(startFor(organisation, at("/flows"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/join?invite=0f3a"))).toEqual({ kind: "join", token: "0f3a" });
    // A disabled organisation says it is disabled first, which is the more useful thing to know.
    expect(startFor({ ...refused, disabled: true }, at("/"))).toEqual({ kind: "organisation-disabled" });
  });

  it("says an address the deployment's geo rules refuse is refused, at the console and on every organisation", () => {
    const geoRefused: Status = { ...organisation, access_refused: true, refused_by_deployment: true };
    expect(startFor(geoRefused, at("/flows"))).toEqual({ kind: "access-refused", byDeployment: true });
    for (const path of ["/", "/setup?code=0123456789abcdef", "/join?invite=0f3a"]) {
      expect(startFor({ ...operator(true), access_refused: true }, at(path))).toEqual({
        kind: "access-refused",
        byDeployment: true,
      });
    }
    // The control: the console with the address allowed opens as it always did.
    expect(startFor(operator(false), at("/organisations"))).toEqual({ kind: "operator" });
  });

  it("tells a host siphon-pbx does not serve so, whatever the link", () => {
    expect(startFor({ site: "unknown" }, at("/setup?invite=0f3a"))).toEqual({ kind: "unknown-site" });
    expect(startFor({ site: "unknown" }, at("/setup?code=0123456789abcdef"))).toEqual({ kind: "unknown-site" });
  });

  it("creates the first operator at the operator address, with the code from the link", () => {
    expect(startFor(operator(true), at("/setup?code=0123456789abcdef"))).toEqual({
      kind: "operator-setup",
      code: "0123456789abcdef",
    });
    expect(startFor(operator(true), at("/"))).toEqual({ kind: "operator-setup", code: "" });
  });

  it("goes to the operator's session once an operator exists", () => {
    expect(startFor(operator(false), at("/setup?code=0123456789abcdef"))).toEqual({ kind: "operator" });
    expect(startFor(operator(false), at("/organisations"))).toEqual({ kind: "operator" });
  });

  it("opens an invite to become an operator only from /join at the operator address, once an operator exists", () => {
    expect(startFor(operator(false), at("/join?invite=0f3a"))).toEqual({ kind: "operator-join", token: "0f3a" });
    expect(startFor(operator(false), at("/join?invite=%200f3a%20"))).toEqual({ kind: "operator-join", token: "0f3a" });
    expect(startFor(operator(false), at("/join"))).toEqual({ kind: "operator" });
    expect(startFor(operator(false), at("/join?invite="))).toEqual({ kind: "operator" });
    expect(startFor(operator(false), at("/join?token=0f3a"))).toEqual({ kind: "operator" });
    expect(startFor(operator(false), at("/organisations?invite=0f3a"))).toEqual({ kind: "operator" });
    // Before any operator exists there is nobody who could have invited anyone: setup comes first.
    expect(startFor(operator(true), at("/join?invite=0f3a"))).toEqual({ kind: "operator-setup", code: "" });
    // Never on an organisation's hostname, where /join is the organisation's own invite to join it, and never
    // at a host siphon-pbx serves nothing at.
    expect(startFor(organisation, at("/join?invite=0f3a"))).toEqual({ kind: "join", token: "0f3a" });
    expect(startFor({ site: "unknown" }, at("/join?invite=0f3a"))).toEqual({ kind: "unknown-site" });
  });

  it("opens an operator's one-time link only from /view on an organisation's hostname", () => {
    expect(startFor(organisation, at("/view?token=0f3a"))).toEqual({ kind: "view", token: "0f3a" });
    expect(startFor(organisation, at("/view?token=%200f3a%20"))).toEqual({ kind: "view", token: "0f3a" });
    expect(startFor(organisation, at("/view"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/view?token="))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/flows?token=0f3a"))).toEqual({ kind: "organisation" });
    // Never at the operator address, and never at a host siphon-pbx serves nothing at.
    expect(startFor(operator(false), at("/view?token=0f3a"))).toEqual({ kind: "operator" });
    expect(startFor({ site: "unknown" }, at("/view?token=0f3a"))).toEqual({ kind: "unknown-site" });
  });

  it("keeps the two tokened links apart: one onboards an organisation, the other enters it", () => {
    expect(startFor(organisation, at("/setup?token=0f3a"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/view?invite=0f3a"))).toEqual({ kind: "organisation" });
  });

  it("opens an invite to join an organisation only from /join on its hostname", () => {
    expect(startFor(organisation, at("/join?invite=0f3a"))).toEqual({ kind: "join", token: "0f3a" });
    expect(startFor(organisation, at("/join?invite=%200f3a%20"))).toEqual({ kind: "join", token: "0f3a" });
    expect(startFor(organisation, at("/join"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/join?invite="))).toEqual({ kind: "organisation" });
    // Neither the first administrator's link nor an operator's is taken for it, nor it for them.
    expect(startFor(organisation, at("/join?token=0f3a"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/setup?invite=0f3a"))).toEqual({ kind: "invite", token: "0f3a" });
    expect(startFor(organisation, at("/view?invite=0f3a"))).toEqual({ kind: "organisation" });
  });

  it("opens an invite only from the setup link on an organisation's hostname", () => {
    expect(startFor(organisation, at("/setup?invite=0f3a"))).toEqual({ kind: "invite", token: "0f3a" });
    expect(startFor(organisation, at("/setup?invite=%200f3a%20"))).toEqual({ kind: "invite", token: "0f3a" });
    expect(startFor(organisation, at("/setup"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/setup?invite="))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/flows?invite=0f3a"))).toEqual({ kind: "organisation" });
  });
});

describe("when the app cannot start", () => {
  it("says the PBX cannot be reached only when the request got no answer", () => {
    const network = new ApiError(0, "network", "The PBX cannot be reached", new TypeError("Failed to fetch"));
    expect(startFailure(network).title).toBe("The PBX cannot be reached");
    // A fault in the app itself is not the server being down.
    const fault = new TypeError("Cannot read properties of undefined (reading 'radius')");
    expect(startFailure(fault)).toEqual({ title: "The console could not start", message: fault.message });
    expect(startFailure(new ApiError(500, "internal", "boom", null)).title).toBe("The console could not start");
  });

  it("shows the stock brand for a status without one instead of failing", () => {
    expect(brandTokens(undefined)).toEqual(brandTokens(STOCK_BRAND));
    expect(brandTokens(undefined)["--radius-md"]).toBe("10px");
  });
});
