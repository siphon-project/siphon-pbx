import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { rules } from "./css";

const app = readFileSync(new URL("./app.css", import.meta.url), "utf8");

function declared(selector: string, property: string): string | undefined {
  return rules(app)
    .filter((rule) => rule.selector === selector)
    .flatMap((rule) => rule.declarations)
    .filter((declaration) => declaration.property === property)
    .pop()?.value;
}

describe("a page of stacked cards scrolls instead of clipping", () => {
  it("makes .page the scroll container and .stack a column, which is what puts the children at risk", () => {
    expect(declared(".page", "overflow")).toBe("auto");
    expect(declared(".stack", "flex-direction")).toBe("column");
  });

  it("clips a table card, which would let a flex child shrink below its content", () => {
    expect(declared(".table-card", "overflow")).toBe("hidden");
  });

  it("keeps the children of a stacked page at their natural height", () => {
    expect(declared(".page.stack > *", "flex-shrink")).toBe("0");
  });
});
