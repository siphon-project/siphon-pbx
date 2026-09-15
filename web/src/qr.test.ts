import { describe, expect, it } from "vitest";
import fixture from "./qr.fixture.json";
import {
  alignmentPatternCenters,
  byteCapacity,
  darkModulesPath,
  dataCodewordCount,
  dataCodewords,
  dataModuleCount,
  encodeQr,
  errorCorrectionBlocks,
  errorCorrectionCodewords,
  formatInformation,
  interleave,
  penalty,
  QUIET_ZONE,
  smallestVersion,
  symbol,
  totalCodewords,
  versionInformation,
} from "./qr";

const VERSIONS = Array.from({ length: 40 }, (_, index) => index + 1);
const bits = (value: number, length: number) => value.toString(2).padStart(length, "0");
const bytes = (text: string) => new TextEncoder().encode(text);
const rows = (modules: boolean[][]) => modules.map((row) => row.map((dark) => (dark ? "1" : "0")).join(""));

/** Reads modules as a number, the first position being the most significant bit. */
function read(modules: boolean[][], positions: [row: number, column: number][]): number {
  return positions.reduce((value, [row, column]) => (value << 1) | (modules[row]?.[column] ? 1 : 0), 0);
}

describe("Reed-Solomon error correction", () => {
  it("gives the codewords of the version 1-M example in ISO/IEC 18004 annex I", () => {
    // "01234567" in numeric mode, padded to the sixteen data codewords of 1-M, and the ten error correction
    // codewords the standard lists for them.
    const data = [0x10, 0x20, 0x0c, 0x56, 0x61, 0x80, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11];
    expect(errorCorrectionCodewords(data, 10)).toEqual([0xa5, 0x24, 0xd4, 0xc1, 0xed, 0x36, 0xc7, 0x87, 0x2c, 0x55]);
  });
});

describe("format information", () => {
  it("is the string ISO/IEC 18004 table C.1 gives for level M with each mask", () => {
    // Annex C works mask 101 through by hand to 100000011001110, the sixth entry.
    expect([0, 1, 2, 3, 4, 5, 6, 7].map((mask) => bits(formatInformation(mask), 15))).toEqual([
      "101010000010010",
      "101000100100101",
      "101111001111100",
      "101101101001011",
      "100010111111001",
      "100000011001110",
      "100111110010111",
      "100101010100000",
    ]);
  });

  it("is drawn twice, where the standard puts each copy", () => {
    const code = encodeQr("two-step sign-in");
    const size = code.modules.length;
    const beside: [number, number][] = [
      [8, 0], [8, 1], [8, 2], [8, 3], [8, 4], [8, 5], [8, 7], [8, 8],
      [7, 8], [5, 8], [4, 8], [3, 8], [2, 8], [1, 8], [0, 8],
    ];
    const split: [number, number][] = [
      ...[1, 2, 3, 4, 5, 6, 7].map((fromEdge): [number, number] => [size - fromEdge, 8]),
      ...[8, 7, 6, 5, 4, 3, 2, 1].map((fromEdge): [number, number] => [8, size - fromEdge]),
    ];
    expect(read(code.modules, beside)).toBe(formatInformation(code.mask));
    expect(read(code.modules, split)).toBe(formatInformation(code.mask));
  });
});

describe("version information", () => {
  it("is the string ISO/IEC 18004 table D.1 gives for versions 7 to 40", () => {
    expect(bits(versionInformation(7), 18)).toBe("000111110010010100");
    expect(bits(versionInformation(40), 18)).toBe("101000110001101001");
    expect(VERSIONS.slice(6).map(versionInformation)).toEqual([
      0x07c94, 0x085bc, 0x09a99, 0x0a4d3, 0x0bbf6, 0x0c762, 0x0d847, 0x0e60d, 0x0f928, 0x10b78, 0x1145d, 0x12a17,
      0x13532, 0x149a6, 0x15683, 0x168c9, 0x177ec, 0x18ec4, 0x191e1, 0x1afab, 0x1b08e, 0x1cc1a, 0x1d33f, 0x1ed75,
      0x1f250, 0x209d5, 0x216f0, 0x228ba, 0x2379f, 0x24b0b, 0x2542e, 0x26a64, 0x27541, 0x28c69,
    ]);
  });

  it("is drawn in both blocks from version 7, where the standard puts them", () => {
    const code = encodeQr("a".repeat(byteCapacity(7)));
    expect(code.version).toBe(7);
    const size = code.modules.length;
    const topRight: [number, number][] = [];
    const bottomLeft: [number, number][] = [];
    for (let across = 5; across >= 0; across--) {
      for (let along = size - 9; along >= size - 11; along--) {
        topRight.push([across, along]);
        bottomLeft.push([along, across]);
      }
    }
    expect(read(code.modules, topRight)).toBe(versionInformation(7));
    expect(read(code.modules, bottomLeft)).toBe(versionInformation(7));
  });
});

describe("the tables at error correction level M", () => {
  it("have the total codewords of ISO/IEC 18004 table 1", () => {
    expect(VERSIONS.map(totalCodewords)).toEqual([
      26, 44, 70, 100, 134, 172, 196, 242, 292, 346, 404, 466, 532, 581, 655, 733, 815, 901, 991, 1085, 1156, 1258, 1364,
      1474, 1588, 1706, 1828, 1921, 2051, 2185, 2323, 2465, 2611, 2761, 2876, 3034, 3196, 3362, 3532, 3706,
    ]);
  });

  it("have the data codewords and byte-mode capacities of table 7", () => {
    expect(VERSIONS.map(dataCodewordCount)).toEqual([
      16, 28, 44, 64, 86, 108, 124, 154, 182, 216, 254, 290, 334, 365, 415, 453, 507, 563, 627, 669, 714, 782, 860, 914,
      1000, 1062, 1128, 1193, 1267, 1373, 1455, 1541, 1631, 1725, 1812, 1914, 1992, 2102, 2216, 2334,
    ]);
    expect(VERSIONS.map(byteCapacity)).toEqual([
      14, 26, 42, 62, 84, 106, 122, 152, 180, 213, 251, 287, 331, 362, 412, 450, 504, 560, 624, 666, 711, 779, 857, 911,
      997, 1059, 1125, 1190, 1264, 1370, 1452, 1538, 1628, 1722, 1809, 1911, 1989, 2099, 2213, 2331,
    ]);
  });

  it("leave room for exactly the codewords and remainder bits of table 1 once the function patterns are drawn", () => {
    const remainderBits = (version: number) =>
      version === 1 ? 0 : version <= 6 ? 7 : version <= 13 ? 0 : version <= 20 ? 3 : version <= 27 ? 4 : version <= 34 ? 3 : 0;
    for (const version of VERSIONS) {
      expect(dataModuleCount(version), `version ${version}`).toBe(totalCodewords(version) * 8 + remainderBits(version));
    }
  });

  it("place the alignment patterns of annex E evenly from 6 to the far timing edge", () => {
    expect(alignmentPatternCenters(1)).toEqual([]);
    expect(alignmentPatternCenters(2)).toEqual([6, 18]);
    expect(alignmentPatternCenters(7)).toEqual([6, 22, 38]);
    expect(alignmentPatternCenters(32)).toEqual([6, 34, 60, 86, 112, 138]);
    expect(alignmentPatternCenters(40)).toEqual([6, 30, 58, 86, 114, 142, 170]);
    for (const version of VERSIONS.slice(1)) {
      const centers = alignmentPatternCenters(version);
      expect(centers.length, `version ${version}`).toBe(Math.floor(version / 7) + 2);
      expect(centers[0]).toBe(6);
      expect(centers.at(-1)).toBe(17 + 4 * version - 7);
      const gaps = centers.slice(2).map((center, index) => center - (centers[index + 1] ?? 0));
      expect(new Set(gaps).size, `version ${version}`).toBeLessThanOrEqual(1);
    }
  });
});

describe("the data codewords", () => {
  it("are the byte mode indicator, an 8-bit count, the bytes, a terminator and the pad codewords", () => {
    expect(dataCodewords(bytes("AB"), 1)).toEqual([
      0x40, 0x24, 0x14, 0x20, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11,
    ]);
  });

  it("count the bytes in 16 bits from version 10", () => {
    const codewords = dataCodewords(bytes("a".repeat(300)), 13);
    expect(codewords.slice(0, 5)).toEqual([0x40, 0x12, 0xc6, 0x16, 0x16]);
    expect(codewords).toHaveLength(dataCodewordCount(13));
  });

  it("fill a version to its last bit when the text is at its capacity", () => {
    const codewords = dataCodewords(bytes("a".repeat(14)), 1);
    expect(codewords).toHaveLength(16);
    expect(codewords.slice(-2)).toEqual([0x16, 0x10]);
  });

  it("split into the blocks of table 9, the shorter blocks first, and interleave column by column", () => {
    const data = dataCodewords(bytes("a".repeat(100)), 8);
    const blocks = errorCorrectionBlocks(data, 8);
    expect(blocks.map((block) => [block.data.length, block.errorCorrection.length])).toEqual([
      [38, 22],
      [38, 22],
      [39, 22],
      [39, 22],
    ]);
    expect(blocks.flatMap((block) => block.data)).toEqual(data);
    expect(
      interleave([
        { data: [1, 2], errorCorrection: [7, 8] },
        { data: [3, 4, 5], errorCorrection: [9, 10] },
      ]),
    ).toEqual([1, 3, 2, 4, 5, 7, 9, 8, 10]);
  });
});

describe("the version", () => {
  it("is the smallest that holds the text", () => {
    for (const version of VERSIONS) {
      expect(smallestVersion(byteCapacity(version))).toBe(version);
      expect(smallestVersion(byteCapacity(version) + 1)).toBe(version === 40 ? null : version + 1);
    }
    expect(encodeQr("a".repeat(14)).version).toBe(1);
    expect(encodeQr("a".repeat(15)).version).toBe(2);
    expect(encodeQr("a".repeat(2331)).version).toBe(40);
  });

  it("counts the bytes of the text in UTF-8, not its characters", () => {
    expect(encodeQr("é".repeat(7)).version).toBe(1);
    expect(encodeQr("é".repeat(8)).version).toBe(2);
  });

  it("gives a symbol of 17 plus four modules a version on each side", () => {
    const code = encodeQr("a".repeat(500));
    expect(code.version).toBe(17);
    expect(code.modules).toHaveLength(85);
    expect(code.modules.every((row) => row.length === 85)).toBe(true);
  });

  it("refuses text longer than version 40-M holds, rather than cutting it short", () => {
    expect(() => encodeQr("a".repeat(2332))).toThrow(RangeError);
    expect(() => encodeQr("é".repeat(1166))).toThrow(RangeError);
  });
});

describe("the symbol", () => {
  it("has the finder patterns in three corners, the timing patterns between them and the dark module", () => {
    const { modules } = encodeQr("two-step sign-in");
    const size = modules.length;
    const finder = ["1111111", "1000001", "1011101", "1011101", "1011101", "1000001", "1111111"];
    const corner = (top: number, left: number) =>
      modules.slice(top, top + 7).map((row) => rows([row.slice(left, left + 7)])[0]);
    expect(corner(0, 0)).toEqual(finder);
    expect(corner(0, size - 7)).toEqual(finder);
    expect(corner(size - 7, 0)).toEqual(finder);
    const timing = Array.from({ length: size - 16 }, (_, index) => (index % 2 === 0 ? "1" : "0")).join("");
    expect(rows([modules[6]?.slice(8, size - 8) ?? []])[0]).toBe(timing);
    expect(rows([modules.slice(8, size - 8).map((row) => row[6] ?? false)])[0]).toBe(timing);
    expect(modules[size - 8]?.[8]).toBe(true);
  });

  it("is drawn with the mask the penalty rules score lowest", () => {
    const text = "otpauth://totp/Example%20Office:admin%40example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    const code = encodeQr(text);
    const codewords = interleave(errorCorrectionBlocks(dataCodewords(bytes(text), code.version), code.version));
    const scores = [0, 1, 2, 3, 4, 5, 6, 7].map((mask) => penalty(symbol(code.version, codewords, mask)));
    expect(code.mask).toBe(scores.indexOf(Math.min(...scores)));
    expect(code.modules).toEqual(symbol(code.version, codewords, code.mask));
  });
});

describe("the penalty rules", () => {
  const line = (modules: string) => [[...modules].map((module) => module === "1")];

  it("score a run of five or more modules of one colour 3, and 1 for each module past five", () => {
    expect(penalty(line("11111010000"))).toBe(3);
    // Seven dark of eleven is 64%, which also scores two full steps of 5% away from half.
    expect(penalty(line("11111110000"))).toBe(5 + 20);
  });

  it("score every two-by-two block of one colour 3", () => {
    // Four dark of four also scores the ten steps of 5% away from half.
    expect(penalty([[true, true], [true, true]])).toBe(3 + 100);
  });

  it("score a finder-like 1:1:3:1:1 run with four light modules on either side 40", () => {
    expect(penalty(line("00001011101"))).toBe(40);
    // Beyond the edge of the symbol is the light quiet zone. Five dark of seven is 71%: four steps of 5%.
    expect(penalty(line("1011101"))).toBe(40 + 40);
    expect(penalty(line("0001011101"))).toBe(40);
  });

  it("score 10 for each full step of 5% the dark modules are away from half", () => {
    const checkerboard = Array.from({ length: 21 }, (_, row) =>
      Array.from({ length: 21 }, (_, column) => (row + column) % 2 === 0),
    );
    expect(penalty(checkerboard)).toBe(0);
    // An all-light 21 by 21: runs of 21 in 42 lines, 400 blocks, and no dark module at all.
    expect(penalty(Array.from({ length: 21 }, () => Array.from({ length: 21 }, () => false)))).toBe(
      42 * (3 + 16) + 400 * 3 + 100,
    );
  });
});

describe("the SVG path", () => {
  it("draws each run of dark modules in a row as one rectangle, inside a quiet zone of four modules", () => {
    expect(QUIET_ZONE).toBe(4);
    expect(
      darkModulesPath([
        [true, true, false],
        [false, true, true],
        [false, false, false],
      ]),
    ).toBe("M4 4h2v1h-2zM5 5h2v1h-2z");
  });
});

describe("the encoder against symbols an independent decoder read back", () => {
  it("has a symbol drawn with each of the eight masks", () => {
    expect(new Set(fixture.payloads.map((entry) => entry.mask))).toEqual(new Set([0, 1, 2, 3, 4, 5, 6, 7]));
  });

  it.each(fixture.payloads)("draws $name exactly as zbar read it", (entry) => {
    const data = bytes(entry.payload);
    expect(smallestVersion(data.length)).toBe(entry.version);
    const codewords = interleave(errorCorrectionBlocks(dataCodewords(data, entry.version), entry.version));
    expect(rows(symbol(entry.version, codewords, entry.mask))).toEqual(entry.modules);
    if (entry.maskChosen) {
      const code = encodeQr(entry.payload);
      expect({ version: code.version, mask: code.mask, modules: rows(code.modules) }).toEqual({
        version: entry.version,
        mask: entry.mask,
        modules: entry.modules,
      });
    }
  });
});
