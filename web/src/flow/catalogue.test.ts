import { describe, expect, it } from "vitest";
import { CATALOGUE } from "./catalogue";
import fixture from "./catalogue.fixture.json";

interface Entry {
  type: string;
  name: string;
  family: string;
  description: string;
}

const summary = ({ type, name, family, description }: Entry): Entry => ({ type, name, family, description });

describe("the block catalogue", () => {
  it("names, groups and describes every block the way the Rust catalogue does, in its order", () => {
    expect(CATALOGUE.map(summary)).toEqual((fixture as Entry[]).map(summary));
  });
});
