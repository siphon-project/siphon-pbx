import { describe, expect, it } from "vitest";
import { toConferenceFactory, toImpi, toImpu } from "./ims";

describe("toImpi", () => {
  it("takes a user at a realm and nothing a document would escape", () => {
    expect(toImpi(" 15550101-desk@ims.example.test ")).toBe("15550101-desk@ims.example.test");
    for (const text of ["", "desk", "@ims.example.test", "desk@", "a@b@c", "de sk@x.test", "<x>@y.test"]) {
      expect(toImpi(text), text).toBeNull();
    }
  });
});

describe("toImpu", () => {
  it("reduces the spellings of one identity to the form the server stores", () => {
    for (const spelling of [
      "sip:+15550100@ims.example.test",
      "<sip:+15550100@IMS.Example.Test>;user=phone",
      "sips:+15550100@ims.example.test:5061;transport=tls",
      " sip:+15550100;npdi@ims.example.test ",
    ]) {
      expect(toImpu(spelling), spelling).toBe("sip:+15550100@ims.example.test");
    }
  });

  it("refuses what is not a SIP identity with a user part", () => {
    for (const text of ["", "tel:+15550100", "sip:ims.example.test", "+15550100", "sip:@ims.example.test"]) {
      expect(toImpu(text), text).toBeNull();
    }
    // The positive control: a name identity is one.
    expect(toImpu("sip:alice@ims.example.test")).toBe("sip:alice@ims.example.test");
  });
});

describe("toConferenceFactory", () => {
  it("reduces the spellings of one factory to the form the server stores, keeping the scheme", () => {
    for (const spelling of [
      "sip:conf-factory@ims.example.test",
      "<SIP:conf-factory@IMS.Example.Test>;user=phone",
      " sip:conf-factory@ims.example.test:5060;transport=tcp ",
    ]) {
      expect(toConferenceFactory(spelling), spelling).toBe("sip:conf-factory@ims.example.test");
    }
    expect(toConferenceFactory("sips:conf-factory@ims.example.test")).toBe("sips:conf-factory@ims.example.test");
  });

  it("refuses what is not a SIP URI with a user part", () => {
    for (const text of ["", "tel:+15550100", "sip:ims.example.test", "conf-factory@ims.example.test", "sip:@ims.example.test"]) {
      expect(toConferenceFactory(text), text).toBeNull();
    }
  });
});
