import { describe, expect, it } from "vitest";
import { match } from "./router";

describe("route matching", () => {
  it("captures parameters and refuses other shapes", () => {
    expect(match("/flows/:id", "/flows/0b6c")).toEqual({ id: "0b6c" });
    expect(match("/flows/:id", "/flows/0b6c/")).toEqual({ id: "0b6c" });
    expect(match("/flows/:id", "/flows")).toBeNull();
    expect(match("/flows", "/queues")).toBeNull();
    expect(match("/extensions/:number", "/extensions/20%31")).toEqual({ number: "201" });
  });
});
