// The organisation's WhatsApp page.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/whatsapp.fixture.json";
import type { WhatsAppConnection } from "../api/types";
import { WhatsAppView } from "./WhatsApp";

const connection = fixture as WhatsAppConnection;

function page(shown: WhatsAppConnection): string {
  return renderToStaticMarkup(
    createElement(WhatsAppView, { connection: shown, onBind: async () => undefined, onUnbind: () => undefined }),
  );
}

describe("the WhatsApp page", () => {
  it("lists each number that takes WhatsApp calls and offers to bind another", () => {
    const html = page(connection);
    expect(html).toContain("+442079460120");
    expect(html).toContain("+442079460121");
    expect(html).toContain("<form");
    expect(html).toContain("Unbind");
  });

  it("says which numbers can place calls and offers a write-only password field", () => {
    const html = page({
      ...connection,
      numbers: [
        { number: "+442079460120", created_at: "2026-11-02T09:00:00Z", has_password: true },
        { number: "+442079460121", created_at: "2026-11-02T09:00:00Z", has_password: false },
      ],
    });
    expect(html).toContain("takes and places calls");
    expect(html).toContain("takes calls only");
    expect(html).toContain('type="password"');
    expect(html).toContain("opt-in rules");
  });

  it("gives the steps on Meta's side with the organisation's own hostname and the TLS port filled in", () => {
    const html = page(connection);
    expect(html).toContain("These steps are Meta&#x27;s");
    expect(html).toContain("Point the number&#x27;s SIP server at office.test");
    expect(html).toContain("port 5061, over TLS");
    expect(html).toContain("Choose SDES keying");
  });

  it("says a PBX that takes no WhatsApp calls is not set up for them, with no form to fill in", () => {
    const html = page({ ...connection, enabled: false, numbers: [] });
    expect(html).toContain("does not take WhatsApp calls");
    expect(html).not.toContain("<form");
    // The positive control: once it does, the form is there.
    expect(page(connection)).toContain("<form");
  });

  it("sends an organisation with no hostname to its operator instead of naming a server", () => {
    const html = page({ ...connection, hostnames: [] });
    expect(html).toContain("no hostname yet");
    expect(html).not.toContain("Point the number");
    expect(html).toContain("<form");
  });
});
