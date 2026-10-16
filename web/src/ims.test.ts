import { describe, expect, it } from "vitest";
import { toImpu } from "./ims";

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
