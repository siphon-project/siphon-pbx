import { describe, expect, it } from "vitest";
import { CALL_VARIABLES, CATALOGUE, type CallVariable } from "./catalogue";
import fixture from "./catalogue.fixture.json";

interface Entry {
  type: string;
  name: string;
  family: string;
  description: string;
}

const catalogue = fixture as { blocks: Entry[]; variables: CallVariable[] };

const summary = ({ type, name, family, description }: Entry): Entry => ({ type, name, family, description });

describe("the block catalogue", () => {
  it("names, groups and describes every block the way the Rust catalogue does, in its order", () => {
    expect(CATALOGUE.map(summary)).toEqual(catalogue.blocks.map(summary));
  });

  it("names and describes the call's own variables the way the Rust catalogue does, in its order", () => {
    expect(catalogue.variables.length).toBeGreaterThan(0);
    expect(CALL_VARIABLES).toEqual(catalogue.variables);
  });
});
