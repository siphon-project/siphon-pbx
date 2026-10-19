import { describe, expect, it } from "vitest";
import type { ImsDevice, ImsLineRegistrations } from "./api/types";
import { accessLabel, deviceLabel, registeredDevices } from "./imsRegistration";

const device = (overrides: Partial<ImsDevice>): ImsDevice => ({
  device: "urn:gsma:imei:35-209900-176148-1",
  contact: "sip:001010000000001@192.0.2.10:6886",
  kind: "mobile",
  access: "3GPP-E-UTRAN-FDD",
  state: "registered",
  expires_at: "2026-10-19T12:00:00Z",
  updated_at: "2026-10-19T11:00:00Z",
  ...overrides,
});

const line = (devices: ImsDevice[]): ImsLineRegistrations => ({
  extension: "201",
  impu: "sip:+15550101@ims.example.test",
  registered: devices.some((each) => each.state === "registered"),
  devices,
});

describe("an IMS line's devices", () => {
  it("names the mobile and the desk phone by what they are, mobile first", () => {
    const shown = registeredDevices(
      line([device({ kind: "desk", device: "urn:uuid:desk", access: null }), device({})]),
    );
    expect(shown).toEqual(["Mobile", "Desk phone"]);
  });

  it("leaves out a device that deregistered or whose registration lapsed", () => {
    // The positive control first: registered, it is named.
    expect(registeredDevices(line([device({})]))).toEqual(["Mobile"]);
    expect(registeredDevices(line([device({ state: "deregistered" })]))).toEqual([]);
    expect(registeredDevices(line([device({ state: "expired" })]))).toEqual([]);
  });

  it("calls a device whose identity was not said a device", () => {
    expect(deviceLabel(device({ kind: null }))).toBe("Device");
  });
});

describe("an access type", () => {
  it("reads as the network a person knows it by, and an unknown one as it came", () => {
    expect(accessLabel("3GPP-E-UTRAN-FDD")).toBe("4G");
    expect(accessLabel("3GPP-E-UTRAN-TDD")).toBe("4G");
    expect(accessLabel("3GPP-NR-FDD")).toBe("5G");
    expect(accessLabel("3GPP-UTRAN-FDD")).toBe("3G");
    expect(accessLabel("IEEE-802.11")).toBe("Wi-Fi");
    expect(accessLabel("IEEE-802.11ax")).toBe("Wi-Fi");
    expect(accessLabel("DOCSIS")).toBe("DOCSIS");
    expect(accessLabel(null)).toBeNull();
  });
});
