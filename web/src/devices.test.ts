import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "./api/client";
import type { DeviceCredential, ExtensionRegistration } from "./api/types";
import { DeviceList, IssuedDevice } from "./components/Devices";
import { DEVICE_LIFETIMES, deviceRegistered, newDevice } from "./devices";

afterEach(() => {
  vi.unstubAllGlobals();
});

const NOW = Date.parse("2026-12-18T10:00:00Z");

function device(overrides: Partial<DeviceCredential>): DeviceCredential {
  return {
    id: "7f3c1b0e-0000-4000-8000-000000000001",
    username: "201-k3x9p2qa",
    label: "Laptop",
    realm: "office.example.com",
    issued_at: "2026-12-18T09:00:00Z",
    expires_at: null,
    current: true,
    ...overrides,
  };
}

function registration(usernames: (string | null)[]): ExtensionRegistration {
  return {
    number: "201",
    last_seen: "2026-12-18T09:59:00Z",
    contacts: usernames.map((auth_username, index) => ({
      contact: `sip:201@192.0.2.${index + 10}:5060`,
      source: null,
      expires_at: "2026-12-18T11:00:00Z",
      node: "a",
      auth_username,
    })),
  };
}

function list(devices: DeviceCredential[], registered?: ExtensionRegistration): string {
  return renderToStaticMarkup(
    createElement(DeviceList, { devices, registration: registered, onRevoke: () => undefined, now: NOW }),
  );
}

describe("the device list", () => {
  it("shows each device's label, username, issue time and expiry, and 'never' without one", () => {
    const markup = list([
      device({}),
      device({
        id: "7f3c1b0e-0000-4000-8000-000000000002",
        username: "201-zzzzzz2a",
        label: null,
        expires_at: "2026-12-19T10:00:00Z",
      }),
    ]);
    expect(markup).toContain("Laptop");
    expect(markup).toContain("201-k3x9p2qa");
    expect(markup).toContain("never expires");
    expect(markup).toContain("Unnamed device");
    expect(markup).toContain("201-zzzzzz2a");
    expect(markup).toMatch(/expires (in |\d)/);
    expect(markup).toContain("issued");
  });

  it("says when there are none, with no device rows", () => {
    const markup = list([]);
    expect(markup).toContain("No devices");
    expect(markup).not.toContain("Revoke");
  });

  it("marks only the device whose username a binding registered with", () => {
    const markup = list(
      [device({}), device({ id: "7f3c1b0e-0000-4000-8000-000000000002", username: "201-zzzzzz2a" })],
      registration(["201-k3x9p2qa"]),
    );
    expect(markup.match(/pill ok/g)).toHaveLength(1);
    expect(markup.match(/not registered/g)).toHaveLength(1);
  });

  it("does not mark a device for a binding made with the main credential or one that names no username", () => {
    const markup = list([device({})], registration(["201", null]));
    expect(markup).not.toContain("pill ok");
    expect(markup).toContain("not registered");
  });

  it("flags a device whose SIP domain changed instead of calling it registered", () => {
    const markup = list([device({ current: false })], registration(["201-k3x9p2qa"]));
    expect(markup).toContain("needs a new password");
    expect(markup).not.toContain("pill ok");
  });
});

describe("the registered marker", () => {
  it("matches on the digest username, and a positive control proves the matcher can say yes", () => {
    expect(deviceRegistered(device({}), registration(["201-k3x9p2qa"]))).toBe(true);
    expect(deviceRegistered(device({}), registration(["201-other000"]))).toBe(false);
    expect(deviceRegistered(device({}), undefined)).toBe(false);
  });
});

describe("issuing a device", () => {
  it("sends {} for neither a label nor an expiry, and maps the presets to ttl_secs", () => {
    expect(newDevice("", "never")).toEqual({});
    expect(newDevice("  Laptop ", "never")).toEqual({ label: "Laptop" });
    expect(newDevice("", "1d")).toEqual({ ttl_secs: 86_400 });
    expect(newDevice("Phone", "7d")).toEqual({ label: "Phone", ttl_secs: 604_800 });
    expect(newDevice("", "30d")).toEqual({ ttl_secs: 2_592_000 });
    expect(DEVICE_LIFETIMES.map((lifetime) => lifetime.key)).toEqual(["never", "1d", "7d", "30d"]);
  });

  it("posts to the extension's credentials and gets the password back once", async () => {
    const sent: { url: string; method: string; body: unknown }[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init: RequestInit) => {
        sent.push({ url, method: String(init.method), body: JSON.parse(String(init.body)) });
        return new Response(
          JSON.stringify({
            id: "7f3c1b0e-0000-4000-8000-000000000001",
            username: "201-k3x9p2qa",
            realm: "office.example.com",
            password: "Hk7mQ2xRwB9tVn4cYfD3sLpa",
            expires_at: null,
          }),
          { status: 201 },
        );
      }),
    );
    const issued = await api.credentials.devices.issue("201", newDevice("Laptop", "7d"));
    expect(sent).toHaveLength(1);
    expect(sent[0]?.method).toBe("POST");
    expect(sent[0]?.url).toContain("/extensions/201/credentials");
    expect(sent[0]?.body).toEqual({ label: "Laptop", ttl_secs: 604_800 });
    // The reveal shows the password; the list, which is what the page keeps afterwards, has no place for it.
    const reveal = renderToStaticMarkup(createElement(IssuedDevice, { credential: issued, onClose: () => undefined }));
    expect(reveal).toContain("Hk7mQ2xRwB9tVn4cYfD3sLpa");
    expect(reveal).toContain("201-k3x9p2qa");
    expect(reveal).toContain("only here");
    expect(list([device({})])).not.toContain("Hk7mQ2xRwB9tVn4cYfD3sLpa");
  });
});

describe("revoking a device", () => {
  it("sends DELETE for that device and no other", async () => {
    const sent: { url: string; method: string }[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init: RequestInit) => {
        sent.push({ url, method: String(init.method) });
        return new Response(null, { status: 204 });
      }),
    );
    await api.credentials.devices.revoke("201", "7f3c1b0e-0000-4000-8000-000000000001");
    expect(sent).toHaveLength(1);
    expect(sent[0]?.method).toBe("DELETE");
    expect(sent[0]?.url).toContain("/extensions/201/credentials/7f3c1b0e-0000-4000-8000-000000000001");
  });

  it("offers a Revoke button per device", () => {
    const markup = list([device({}), device({ id: "7f3c1b0e-0000-4000-8000-000000000002", username: "201-zzzzzz2a" })]);
    expect(markup.match(/aria-label="Revoke 201-/g)).toHaveLength(2);
  });
});
