import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { EnrolmentRequired } from "./EnrolmentRequired";

const api = { status: vi.fn(), enrol: vi.fn(), confirm: vi.fn(), disable: vi.fn(), regenerate: vi.fn() };
const passkeys = { list: vi.fn(), registrationOptions: vi.fn(), add: vi.fn(), rename: vi.fn(), remove: vi.fn() };

describe("the enrolment screen", () => {
  const render = (subject: "organisation" | "operator") =>
    renderToStaticMarkup(
      createElement(EnrolmentRequired, {
        subject,
        name: "Sam Carter",
        email: "sam@example.com",
        secondFactor: api as never,
        passkeys: passkeys as never,
        signOut: vi.fn(),
        onSignedOut: vi.fn(),
        onChecked: vi.fn(),
      }),
    );

  it("offers an authenticator app, a passkey and signing out, and says who is signed in", () => {
    const markup = render("organisation");
    expect(markup).toContain("Set up an authenticator app");
    expect(markup).toContain("Add a passkey");
    expect(markup).toContain("Sign out");
    expect(markup).toContain("sam@example.com");
    expect(markup).toContain("Your organisation requires");
  });

  it("says the PBX requires it of an operator", () => {
    expect(render("operator")).toContain("This PBX requires every operator");
  });

  it("calls nothing until a dialog is opened", () => {
    render("organisation");
    for (const call of [...Object.values(api), ...Object.values(passkeys)]) expect(call).not.toHaveBeenCalled();
  });
});
