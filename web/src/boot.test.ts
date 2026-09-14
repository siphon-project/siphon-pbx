import { describe, expect, it } from "vitest";
import type { Status } from "./api/types";
import { startFor } from "./boot";

const operator = (setup_required: boolean): Status => ({
  site: "operator",
  setup_required,
  release: "test",
  schema_version: 6,
});
const organisation: Status = { site: "organisation", release: "test", schema_version: 6 };
const at = (path: string) => new URL(path, "http://pbx.test");

describe("what the UI starts with", () => {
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

  it("opens an invite only from the setup link on an organisation's hostname", () => {
    expect(startFor(organisation, at("/setup?invite=0f3a"))).toEqual({ kind: "invite", token: "0f3a" });
    expect(startFor(organisation, at("/setup?invite=%200f3a%20"))).toEqual({ kind: "invite", token: "0f3a" });
    expect(startFor(organisation, at("/setup"))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/setup?invite="))).toEqual({ kind: "organisation" });
    expect(startFor(organisation, at("/flows?invite=0f3a"))).toEqual({ kind: "organisation" });
  });
});
