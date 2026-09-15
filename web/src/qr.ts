// A QR Code Model 2 encoder for the codes the UI shows: byte mode, error correction level M, and the smallest
// version that holds the text. The tables are those of ISO/IEC 18004. A mistake here draws a code that phones
// misread, or one that enrols the wrong secret so that no code ever matches, which is why the tests hold it to
// the standard's own values and to symbols an independent decoder read back (scripts/verify-qr.mjs).

/** Light modules around a symbol, the least ISO/IEC 18004 asks for. */
export const QUIET_ZONE = 4;

/** A symbol and how it was drawn. `modules[row][column]` is true for a dark module. */
export interface QrCode {
  version: number;
  mask: number;
  modules: boolean[][];
}

/** One block's data codewords and the error correction codewords computed over them. */
export interface Block {
  data: number[];
  errorCorrection: number[];
}

const HIGHEST_VERSION = 40;
const MASKS = 8;
/** Level M's two-bit indicator in the format information. */
const LEVEL_M = 0b00;

/** Per version at level M (ISO/IEC 18004 table 9): error correction codewords per block, then the number of
 *  blocks and the data codewords in each, for the first group and for the second. */
const LEVEL_M_BLOCKS: readonly (readonly [number, number, number, number, number])[] = [
  [10, 1, 16, 0, 0],
  [16, 1, 28, 0, 0],
  [26, 1, 44, 0, 0],
  [18, 2, 32, 0, 0],
  [24, 2, 43, 0, 0],
  [16, 4, 27, 0, 0],
  [18, 4, 31, 0, 0],
  [22, 2, 38, 2, 39],
  [22, 3, 36, 2, 37],
  [26, 4, 43, 1, 44],
  [30, 1, 50, 4, 51],
  [22, 6, 36, 2, 37],
  [22, 8, 37, 1, 38],
  [24, 4, 40, 5, 41],
  [24, 5, 41, 5, 42],
  [28, 7, 45, 3, 46],
  [28, 10, 46, 1, 47],
  [26, 9, 43, 4, 44],
  [26, 3, 44, 11, 45],
  [26, 3, 41, 13, 42],
  [26, 17, 42, 0, 0],
  [28, 17, 46, 0, 0],
  [28, 4, 47, 14, 48],
  [28, 6, 45, 14, 46],
  [28, 8, 47, 13, 48],
  [28, 19, 46, 4, 47],
  [28, 22, 45, 3, 46],
  [28, 3, 45, 23, 46],
  [28, 21, 45, 7, 46],
  [28, 19, 47, 10, 48],
  [28, 2, 46, 29, 47],
  [28, 10, 46, 23, 47],
  [28, 14, 46, 21, 47],
  [28, 14, 46, 23, 47],
  [28, 12, 47, 26, 48],
  [28, 6, 47, 34, 48],
  [28, 29, 46, 14, 47],
  [28, 13, 46, 32, 47],
  [28, 40, 47, 7, 48],
  [28, 18, 47, 31, 48],
];

/** The rows and columns alignment patterns are centred on, per version (ISO/IEC 18004 annex E, table E.1). */
const ALIGNMENT_PATTERN_CENTERS: readonly (readonly number[])[] = [
  [],
  [6, 18],
  [6, 22],
  [6, 26],
  [6, 30],
  [6, 34],
  [6, 22, 38],
  [6, 24, 42],
  [6, 26, 46],
  [6, 28, 50],
  [6, 30, 54],
  [6, 32, 58],
  [6, 34, 62],
  [6, 26, 46, 66],
  [6, 26, 48, 70],
  [6, 26, 50, 74],
  [6, 30, 54, 78],
  [6, 30, 56, 82],
  [6, 30, 58, 86],
  [6, 34, 62, 90],
  [6, 28, 50, 72, 94],
  [6, 26, 50, 74, 98],
  [6, 30, 54, 78, 102],
  [6, 28, 54, 80, 106],
  [6, 32, 58, 84, 110],
  [6, 30, 58, 86, 114],
  [6, 34, 62, 90, 118],
  [6, 26, 50, 74, 98, 122],
  [6, 30, 54, 78, 102, 126],
  [6, 26, 52, 78, 104, 130],
  [6, 30, 56, 82, 108, 134],
  [6, 34, 60, 86, 112, 138],
  [6, 30, 58, 86, 114, 142],
  [6, 34, 62, 90, 118, 146],
  [6, 30, 54, 78, 102, 126, 150],
  [6, 24, 50, 76, 102, 128, 154],
  [6, 28, 54, 80, 106, 132, 158],
  [6, 32, 58, 84, 110, 136, 162],
  [6, 26, 54, 82, 110, 138, 166],
  [6, 30, 58, 86, 114, 142, 170],
];

/** A dark-light-dark-dark-dark-light-dark run, which a reader could take for part of a finder pattern. */
const FINDER_LIKE = [true, false, true, true, true, false, true];

function tableEntry<T>(table: readonly T[], version: number): T {
  const entry = Number.isInteger(version) ? table[version - 1] : undefined;
  if (entry === undefined) throw new RangeError(`QR code versions run from 1 to ${HIGHEST_VERSION}, not ${version}`);
  return entry;
}

function checkMask(mask: number): void {
  if (!Number.isInteger(mask) || mask < 0 || mask >= MASKS) {
    throw new RangeError(`QR code masks run from 0 to ${MASKS - 1}, not ${mask}`);
  }
}

/** Modules along each side of a symbol. */
function sideOf(version: number): number {
  return 17 + 4 * version;
}

/** Bits of the byte count: 8 up to version 9, 16 from version 10. */
function countBits(version: number): number {
  return version <= 9 ? 8 : 16;
}

/** All the codewords a version holds at level M, data and error correction together. */
export function totalCodewords(version: number): number {
  const [errorCorrection, firstBlocks, firstData, secondBlocks, secondData] = tableEntry(LEVEL_M_BLOCKS, version);
  return firstBlocks * (firstData + errorCorrection) + secondBlocks * (secondData + errorCorrection);
}

/** The data codewords a version holds at level M. */
export function dataCodewordCount(version: number): number {
  const [, firstBlocks, firstData, secondBlocks, secondData] = tableEntry(LEVEL_M_BLOCKS, version);
  return firstBlocks * firstData + secondBlocks * secondData;
}

/** The most bytes a version holds in byte mode at level M, after the mode indicator and the count. */
export function byteCapacity(version: number): number {
  return Math.floor((dataCodewordCount(version) * 8 - 4 - countBits(version)) / 8);
}

/** The smallest version that holds this many bytes, or null when not even version 40 does. */
export function smallestVersion(byteCount: number): number | null {
  for (let version = 1; version <= HIGHEST_VERSION; version++) {
    if (byteCount <= byteCapacity(version)) return version;
  }
  return null;
}

export function alignmentPatternCenters(version: number): readonly number[] {
  return tableEntry(ALIGNMENT_PATTERN_CENTERS, version);
}

/** The product of two elements of GF(256), whose field polynomial for QR codes is x^8 + x^4 + x^3 + x^2 + 1. */
function multiply(left: number, right: number): number {
  let product = 0;
  for (let bit = 7; bit >= 0; bit--) {
    product = (product << 1) ^ ((product >>> 7) * 0x11d);
    product ^= ((right >>> bit) & 1) * left;
  }
  return product;
}

/** (x - α^0)(x - α^1)…(x - α^(degree-1)) with α = 2, highest power first and its leading 1 left out. */
function generatorPolynomial(degree: number): number[] {
  const coefficients: number[] = Array.from({ length: degree }, (_, index) => (index === degree - 1 ? 1 : 0));
  let root = 1;
  for (let factor = 0; factor < degree; factor++) {
    for (let index = 0; index < degree; index++) {
      coefficients[index] = multiply(coefficients[index] ?? 0, root) ^ (coefficients[index + 1] ?? 0);
    }
    root = multiply(root, 2);
  }
  return coefficients;
}

/** The Reed-Solomon error correction codewords for a block: the remainder of its data, shifted up by `count`
 *  places, divided by the generator polynomial of degree `count`. */
export function errorCorrectionCodewords(data: readonly number[], count: number): number[] {
  const generator = generatorPolynomial(count);
  const remainder = Array.from({ length: count }, () => 0);
  for (const codeword of data) {
    const factor = codeword ^ (remainder.shift() ?? 0);
    remainder.push(0);
    generator.forEach((coefficient, index) => {
      remainder[index] = (remainder[index] ?? 0) ^ multiply(coefficient, factor);
    });
  }
  return remainder;
}

/** The data codewords of text in byte mode: the mode indicator, the byte count, the bytes, a terminator, and pad
 *  codewords up to the version's capacity. */
export function dataCodewords(bytes: Uint8Array, version: number): number[] {
  const capacity = dataCodewordCount(version);
  if (bytes.length > byteCapacity(version)) {
    throw new RangeError(`${bytes.length} bytes do not fit in version ${version}-M, which holds ${byteCapacity(version)}`);
  }
  const bits: number[] = [];
  const append = (value: number, length: number) => {
    for (let bit = length - 1; bit >= 0; bit--) bits.push((value >>> bit) & 1);
  };
  append(0b0100, 4);
  append(bytes.length, countBits(version));
  for (const byte of bytes) append(byte, 8);
  // The terminator is four zero bits, or fewer when the version is full, and zero bits then end the codeword.
  append(0, Math.min(4, capacity * 8 - bits.length));
  append(0, (8 - (bits.length % 8)) % 8);
  const codewords: number[] = [];
  for (let start = 0; start < bits.length; start += 8) {
    codewords.push(bits.slice(start, start + 8).reduce((codeword, bit) => (codeword << 1) | bit, 0));
  }
  for (let pad = 0; codewords.length < capacity; pad++) codewords.push(pad % 2 === 0 ? 0xec : 0x11);
  return codewords;
}

/** The data codewords split into the version's blocks, each with its error correction codewords. */
export function errorCorrectionBlocks(data: readonly number[], version: number): Block[] {
  const [errorCorrection, firstBlocks, firstData, secondBlocks, secondData] = tableEntry(LEVEL_M_BLOCKS, version);
  if (data.length !== dataCodewordCount(version)) {
    throw new RangeError(`version ${version}-M takes ${dataCodewordCount(version)} data codewords, not ${data.length}`);
  }
  const blocks: Block[] = [];
  let start = 0;
  for (const [count, length] of [
    [firstBlocks, firstData],
    [secondBlocks, secondData],
  ] as const) {
    for (let block = 0; block < count; block++) {
      const blockData = data.slice(start, start + length);
      start += length;
      blocks.push({ data: blockData, errorCorrection: errorCorrectionCodewords(blockData, errorCorrection) });
    }
  }
  return blocks;
}

/** The final sequence: the first data codeword of every block, then the second, and so on, and after the data
 *  the error correction codewords the same way. */
export function interleave(blocks: readonly Block[]): number[] {
  const codewords: number[] = [];
  for (const part of ["data", "errorCorrection"] as const) {
    const longest = Math.max(0, ...blocks.map((block) => block[part].length));
    for (let index = 0; index < longest; index++) {
      for (const block of blocks) {
        const codeword = block[part][index];
        if (codeword !== undefined) codewords.push(codeword);
      }
    }
  }
  return codewords;
}

/** The 15 format information bits for level M and a mask: a BCH(15,5) code, XORed with 101010000010010 so that
 *  they are never all light (ISO/IEC 18004 annex C). */
export function formatInformation(mask: number): number {
  checkMask(mask);
  const data = (LEVEL_M << 3) | mask;
  let remainder = data;
  for (let bit = 0; bit < 10; bit++) remainder = (remainder << 1) ^ ((remainder >>> 9) * 0x537);
  return ((data << 10) | remainder) ^ 0x5412;
}

/** The 18 version information bits: the version and a BCH(18,6) remainder (ISO/IEC 18004 annex D). */
export function versionInformation(version: number): number {
  tableEntry(LEVEL_M_BLOCKS, version);
  let remainder = version;
  for (let bit = 0; bit < 12; bit++) remainder = (remainder << 1) ^ ((remainder >>> 11) * 0x1f25);
  return (version << 12) | remainder;
}

/** A symbol being drawn, row by row in one array. */
interface Grid {
  side: number;
  dark: boolean[];
  /** Modules of the function patterns, which codewords and the mask leave alone. */
  reserved: boolean[];
}

function setFunctionModule(grid: Grid, row: number, column: number, dark: boolean): void {
  const index = row * grid.side + column;
  grid.dark[index] = dark;
  grid.reserved[index] = true;
}

/** Where each format information bit goes, least significant first, in each of its two copies. */
function formatInformationPositions(side: number): [row: number, column: number][][] {
  const besideTopLeft: [number, number][] = [];
  const split: [number, number][] = [];
  for (let bit = 0; bit < 15; bit++) {
    // Down column 8 beside the top left finder, over the timing pattern, then left along row 8.
    besideTopLeft.push(bit < 6 ? [bit, 8] : bit < 8 ? [bit + 1, 8] : bit === 8 ? [8, 7] : [8, 14 - bit]);
    // In along row 8 under the top right finder, then down column 8 beside the bottom left one.
    split.push(bit < 8 ? [8, side - 1 - bit] : [side - 15 + bit, 8]);
  }
  return [besideTopLeft, split];
}

/** A version's function patterns: finders with their separators, timing, alignment, version information, the
 *  dark module, and the format information's modules kept free until the mask is known. */
function functionPatterns(version: number): Grid {
  const side = sideOf(version);
  const grid: Grid = {
    side,
    dark: new Array<boolean>(side * side).fill(false),
    reserved: new Array<boolean>(side * side).fill(false),
  };
  for (let index = 0; index < side; index++) {
    setFunctionModule(grid, 6, index, index % 2 === 0);
    setFunctionModule(grid, index, 6, index % 2 === 0);
  }
  for (const [centerRow, centerColumn] of [
    [3, 3],
    [3, side - 4],
    [side - 4, 3],
  ] as const) {
    // Rings from the centre out: a dark 3 by 3, light, dark, then the light separator.
    for (let rowOffset = -4; rowOffset <= 4; rowOffset++) {
      for (let columnOffset = -4; columnOffset <= 4; columnOffset++) {
        const row = centerRow + rowOffset;
        const column = centerColumn + columnOffset;
        if (row < 0 || row >= side || column < 0 || column >= side) continue;
        const ring = Math.max(Math.abs(rowOffset), Math.abs(columnOffset));
        setFunctionModule(grid, row, column, ring !== 2 && ring !== 4);
      }
    }
  }
  const centers = alignmentPatternCenters(version);
  const last = centers.length - 1;
  centers.forEach((centerRow, rowIndex) => {
    centers.forEach((centerColumn, columnIndex) => {
      // The three corners with a finder pattern have no alignment pattern.
      if ((rowIndex === 0 && (columnIndex === 0 || columnIndex === last)) || (rowIndex === last && columnIndex === 0)) {
        return;
      }
      for (let rowOffset = -2; rowOffset <= 2; rowOffset++) {
        for (let columnOffset = -2; columnOffset <= 2; columnOffset++) {
          const ring = Math.max(Math.abs(rowOffset), Math.abs(columnOffset));
          setFunctionModule(grid, centerRow + rowOffset, centerColumn + columnOffset, ring !== 1);
        }
      }
    });
  });
  for (const copy of formatInformationPositions(side)) {
    for (const [row, column] of copy) setFunctionModule(grid, row, column, false);
  }
  if (version >= 7) {
    const information = versionInformation(version);
    for (let bit = 0; bit < 18; bit++) {
      const dark = ((information >>> bit) & 1) === 1;
      const across = Math.floor(bit / 3);
      const along = side - 11 + (bit % 3);
      setFunctionModule(grid, across, along, dark);
      setFunctionModule(grid, along, across, dark);
    }
  }
  setFunctionModule(grid, side - 8, 8, true);
  return grid;
}

/** How many modules a version leaves for codewords and remainder bits. */
export function dataModuleCount(version: number): number {
  return functionPatterns(version).reserved.filter((reserved) => !reserved).length;
}

/** Whether a mask inverts the module at this row and column (ISO/IEC 18004 table 10). */
function inverts(mask: number, row: number, column: number): boolean {
  switch (mask) {
    case 0:
      return (row + column) % 2 === 0;
    case 1:
      return row % 2 === 0;
    case 2:
      return column % 3 === 0;
    case 3:
      return (row + column) % 3 === 0;
    case 4:
      return (Math.floor(row / 2) + Math.floor(column / 3)) % 2 === 0;
    case 5:
      return ((row * column) % 2) + ((row * column) % 3) === 0;
    case 6:
      return (((row * column) % 2) + ((row * column) % 3)) % 2 === 0;
    default:
      return (((row + column) % 2) + ((row * column) % 3)) % 2 === 0;
  }
}

/** The symbol of a version holding these codewords, drawn with a mask. */
export function symbol(version: number, codewords: readonly number[], mask: number): boolean[][] {
  checkMask(mask);
  if (codewords.length !== totalCodewords(version)) {
    throw new RangeError(`version ${version}-M takes ${totalCodewords(version)} codewords, not ${codewords.length}`);
  }
  const grid = functionPatterns(version);
  const { side } = grid;
  const bitCount = codewords.length * 8;
  let bitIndex = 0;
  // Two columns at a time from the bottom right corner, up and then down, stepping over the vertical timing
  // pattern. Modules left after the last codeword are remainder bits, which are zero and masked like the rest.
  for (let right = side - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    const upward = ((right + 1) & 2) === 0;
    for (let step = 0; step < side; step++) {
      const row = upward ? side - 1 - step : step;
      for (const column of [right, right - 1]) {
        const index = row * side + column;
        if (grid.reserved[index]) continue;
        const dark = bitIndex < bitCount && (((codewords[bitIndex >>> 3] ?? 0) >>> (7 - (bitIndex % 8))) & 1) === 1;
        bitIndex++;
        grid.dark[index] = dark !== inverts(mask, row, column);
      }
    }
  }
  const information = formatInformation(mask);
  for (const copy of formatInformationPositions(side)) {
    copy.forEach(([row, column], bit) => setFunctionModule(grid, row, column, ((information >>> bit) & 1) === 1));
  }
  return Array.from({ length: side }, (_, row) => grid.dark.slice(row * side, (row + 1) * side));
}

/** The penalty score of ISO/IEC 18004's four rules; the mask with the lowest score is the one drawn. */
export function penalty(modules: readonly (readonly boolean[])[]): number {
  const height = modules.length;
  const width = modules[0]?.length ?? 0;
  const lines: (readonly boolean[])[] = [
    ...modules,
    ...Array.from({ length: width }, (_, column) => modules.map((row) => row[column] === true)),
  ];
  let score = 0;
  for (const line of lines) {
    // Rule 1: 3 for a run of five modules of one colour along a row or column, and 1 for each past five.
    let runStart = 0;
    for (let index = 1; index <= line.length; index++) {
      if (index === line.length || line[index] !== line[runStart]) {
        const length = index - runStart;
        if (length >= 5) score += 3 + (length - 5);
        runStart = index;
      }
    }
    // Rule 3: 40 for a finder-like run with four light modules before or after it. Beyond the edge is the quiet
    // zone, which is light.
    const lightFrom = (start: number) => [0, 1, 2, 3].every((offset) => line[start + offset] !== true);
    for (let start = 0; start + FINDER_LIKE.length <= line.length; start++) {
      const finderLike = FINDER_LIKE.every((dark, offset) => line[start + offset] === dark);
      if (finderLike && (lightFrom(start - 4) || lightFrom(start + FINDER_LIKE.length))) score += 40;
    }
  }
  let darkModules = 0;
  for (let row = 0; row < height; row++) {
    for (let column = 0; column < width; column++) {
      const dark = modules[row]?.[column] === true;
      if (dark) darkModules++;
      // Rule 2: 3 for every 2 by 2 block of one colour, overlapping blocks counted each.
      if (
        row + 1 < height &&
        column + 1 < width &&
        (modules[row]?.[column + 1] === true) === dark &&
        (modules[row + 1]?.[column] === true) === dark &&
        (modules[row + 1]?.[column + 1] === true) === dark
      ) {
        score += 3;
      }
    }
  }
  // Rule 4: 10 for each full step of 5% that the share of dark modules is away from half.
  const total = height * width;
  if (total > 0) score += 10 * Math.floor(Math.abs(darkModules * 20 - total * 10) / total);
  return score;
}

/** The text as a QR code at level M: UTF-8 in byte mode, the smallest version that holds it, and the mask the
 *  penalty rules score lowest. Text longer than version 40-M holds is refused, never cut short. */
export function encodeQr(text: string): QrCode {
  const bytes = new TextEncoder().encode(text);
  const version = smallestVersion(bytes.length);
  if (version === null) {
    throw new RangeError(
      `The text is ${bytes.length} bytes, more than the ${byteCapacity(HIGHEST_VERSION)} a QR code holds at level M`,
    );
  }
  const codewords = interleave(errorCorrectionBlocks(dataCodewords(bytes, version), version));
  let chosen: QrCode = { version, mask: 0, modules: symbol(version, codewords, 0) };
  let lowest = penalty(chosen.modules);
  for (let mask = 1; mask < MASKS; mask++) {
    const modules = symbol(version, codewords, mask);
    const score = penalty(modules);
    if (score < lowest) {
      chosen = { version, mask, modules };
      lowest = score;
    }
  }
  return chosen;
}

/** An SVG path of the dark modules, one rectangle for each run along a row, offset by the quiet zone. */
export function darkModulesPath(modules: readonly (readonly boolean[])[]): string {
  let path = "";
  modules.forEach((row, rowIndex) => {
    let column = 0;
    while (column < row.length) {
      if (!row[column]) {
        column++;
        continue;
      }
      const start = column;
      while (row[column]) column++;
      const length = column - start;
      path += `M${start + QUIET_ZONE} ${rowIndex + QUIET_ZONE}h${length}v1h-${length}z`;
    }
  });
  return path;
}
