// Checks the QR encoder in src/qr.ts against an independent decoder, zbarimg from zbar, and writes the symbols it
// read back to src/qr.fixture.json, which the unit tests hold the encoder to without needing zbar.
//
// Every symbol is drawn as an image that has to decode to exactly its payload's bytes, both as text and as raw
// bytes. Every symbol is also drawn with as many wrong codewords in each block as a reader is allowed to correct.
// A decoder corrects a few wrong codewords without a word, so error correction codewords that were slightly off
// would still decode from the clean image; with the errors added they push a block past what may be corrected,
// and the decode fails. Besides the fixture's payloads, every version from 1 to 40 is checked full to its
// capacity. The encoder draws only the mask the penalty rules pick, and for text some masks rarely win, so every
// mask is also drawn on purpose: for a short text kept in the fixture, and for a version 8 otpauth link and
// version 7 text checked here. The fixture is written only when every symbol decoded.
//
// Run from web/ with zbarimg installed, after npm ci:
//   node scripts/verify-qr.mjs
// The encoder is loaded through Vite, which already builds it for the UI, so no Node with TypeScript support is
// needed and the code checked is the code the UI runs.

import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";

const { module: encoder } = await runnerImport(fileURLToPath(new URL("../src/qr.ts", import.meta.url)), {
  configFile: false,
  root: fileURLToPath(new URL("..", import.meta.url)),
  logLevel: "error",
});
const { byteCapacity, dataCodewords, encodeQr, errorCorrectionBlocks, interleave, QUIET_ZONE, symbol } = encoder;

const FIXTURE = new URL("../src/qr.fixture.json", import.meta.url);
const PIXELS_PER_MODULE = 4;
const SECRET = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const MASKS = [0, 1, 2, 3, 4, 5, 6, 7];
const SHORT_TEXT = "two-step sign-in";

/** An otpauth link written the way the server writes one, every byte of the issuer and the account but RFC 3986's
 *  unreserved characters percent-encoded. */
function otpauth(issuer, account) {
  const encoded = (text) =>
    Array.from(new TextEncoder().encode(text), (byte) =>
      /[A-Za-z0-9._~-]/.test(String.fromCharCode(byte))
        ? String.fromCharCode(byte)
        : `%${byte.toString(16).toUpperCase().padStart(2, "0")}`,
    ).join("");
  return (
    `otpauth://totp/${encoded(issuer)}:${encoded(account)}?secret=${SECRET}` +
    `&issuer=${encoded(issuer)}&algorithm=SHA1&digits=6&period=30`
  );
}

/** ASCII text of exactly this many bytes. */
function filler(length) {
  const sentence = "Scan the code with an authenticator app, then enter the six digits it shows. ";
  return sentence.repeat(Math.ceil(length / sentence.length)).slice(0, length);
}

/** The payload's symbol drawn with a given mask, rather than the one the penalty rules pick. */
function drawnWith(payload, mask) {
  const bytes = new TextEncoder().encode(payload);
  const { version } = encodeQr(payload);
  const codewords = interleave(errorCorrectionBlocks(dataCodewords(bytes, version), version));
  return { version, mask, modules: symbol(version, codewords, mask) };
}

const chosen = (name, payload) => ({ name, payload, code: encodeQr(payload), fixture: true, maskChosen: true });

const symbols = [
  chosen("short text", SHORT_TEXT),
  chosen("text at the capacity of version 1", filler(byteCapacity(1))),
  chosen("non-ASCII UTF-8", "Grüße aus Zürich · Café · 東京 · Αθήνα · 𝄞"),
  chosen("text for version 5", filler(80)),
  chosen("short otpauth link", otpauth("siphon-pbx", "operator@example.com")),
  chosen("text at the capacity of version 9", filler(byteCapacity(9))),
  chosen(
    "long otpauth link with spaces, @ and escapes",
    otpauth("Example Office B.V. Zürich & Co.", "front desk+night shift@branch.example.com"),
  ),
  chosen("text for version 15", filler(400)),
  chosen("text for version 23", filler(800)),
  chosen("text at the capacity of version 40", filler(byteCapacity(40))),
  ...MASKS.map((mask) => ({
    name: `short text drawn with mask ${mask}`,
    payload: SHORT_TEXT,
    code: drawnWith(SHORT_TEXT, mask),
    fixture: true,
    maskChosen: false,
  })),
  ...Array.from({ length: 40 }, (_, index) => {
    const payload = filler(byteCapacity(index + 1));
    return { name: `sweep: version ${index + 1} at its capacity`, payload, code: encodeQr(payload), fixture: false };
  }),
  ...[
    ["short otpauth link", otpauth("siphon-pbx", "operator@example.com")],
    ["text at the capacity of version 7", filler(byteCapacity(7))],
  ].flatMap(([name, payload]) =>
    MASKS.map((mask) => ({ name: `every mask: ${name}`, payload, code: drawnWith(payload, mask), fixture: false })),
  ),
];

/** A binary PBM image of the modules, scaled up, with the quiet zone around them. */
function pbm(modules) {
  const side = (modules.length + 2 * QUIET_ZONE) * PIXELS_PER_MODULE;
  const bytesPerRow = Math.ceil(side / 8);
  const raster = Buffer.alloc(bytesPerRow * side);
  for (let y = 0; y < side; y++) {
    for (let x = 0; x < side; x++) {
      const row = Math.floor(y / PIXELS_PER_MODULE) - QUIET_ZONE;
      const column = Math.floor(x / PIXELS_PER_MODULE) - QUIET_ZONE;
      if (modules[row]?.[column]) raster[y * bytesPerRow + (x >> 3)] |= 0x80 >> (x & 7);
    }
  }
  return Buffer.concat([Buffer.from(`P4\n${side} ${side}\n`, "ascii"), raster]);
}

/** The symbol with the most wrong codewords in every block that a reader may still correct: half the block's
 *  error correction codewords, less the two that version 1-M keeps for detecting a misread (ISO/IEC 18004
 *  table 9). */
function withCorrectableErrors(code, bytes) {
  const blocks = errorCorrectionBlocks(dataCodewords(bytes, code.version), code.version).map((block) => {
    const correctable = code.version === 1 ? 4 : block.errorCorrection.length / 2;
    return {
      data: block.data.map((codeword, index) => (index < correctable ? codeword ^ 0xff : codeword)),
      errorCorrection: block.errorCorrection,
    };
  });
  return symbol(code.version, interleave(blocks), code.mask);
}

/** What zbarimg read from the image, or null when it read nothing. As text it ends a symbol with a newline, which
 *  is taken off; as raw bytes it prints the symbol's bytes and nothing else. */
function decode(file, binary) {
  const result = spawnSync("zbarimg", ["--raw", "-q", ...(binary ? ["-Sbinary"] : []), file]);
  if (result.error) throw new Error(`zbarimg could not be run: ${result.error.message}`);
  if (result.status !== 0) return null;
  if (binary) return result.stdout;
  const newline = result.stdout.length - 1;
  return result.stdout[newline] === 0x0a ? result.stdout.subarray(0, newline) : result.stdout;
}

/** Whether zbarimg read exactly the payload's bytes. */
function readExactly(output, bytes) {
  return output !== null && output.equals(Buffer.from(bytes));
}

const zbarVersion = spawnSync("zbarimg", ["--version"], { encoding: "utf8" });
if (zbarVersion.error || zbarVersion.status !== 0) {
  console.error("zbarimg is not installed or does not run; install zbar to verify the encoder.");
  process.exit(2);
}
const decoder = `zbarimg ${zbarVersion.stdout.trim()}`;
const directory = mkdtempSync(join(tmpdir(), "verify-qr-"));
let failures = 0;
try {
  for (const { name, payload, code } of symbols) {
    const bytes = new TextEncoder().encode(payload);
    const problems = [];
    for (const [drawing, modules] of [
      ["clean", code.modules],
      ["with correctable errors", withCorrectableErrors(code, bytes)],
    ]) {
      const file = join(directory, "symbol.pbm");
      writeFileSync(file, pbm(modules));
      for (const binary of [false, true]) {
        const output = decode(file, binary);
        if (!readExactly(output, bytes)) {
          const read = output === null ? "nothing" : JSON.stringify(output.toString("utf8"));
          problems.push(`${drawing}, ${binary ? "raw bytes" : "text"}: read ${read}`);
        }
      }
    }
    if (problems.length > 0) failures++;
    const status = problems.length === 0 ? "ok  " : "FAIL";
    const version = String(code.version).padStart(2);
    console.log(`${status} version ${version}  mask ${code.mask}  ${String(bytes.length).padStart(4)} bytes  ${name}`);
    for (const problem of problems) console.log(`       ${problem}`);
  }
} finally {
  rmSync(directory, { recursive: true, force: true });
}

const fixture = symbols.filter((entry) => entry.fixture);
const listed = (values) => [...new Set(values)].sort((left, right) => left - right).join(", ");
console.log("");
console.log(`decoder: ${decoder}`);
console.log(`fixture: ${fixture.length} symbols, versions ${listed(fixture.map(({ code }) => code.version))}`);
console.log(`fixture masks: ${listed(fixture.map(({ code }) => code.mask))}`);
console.log("sweep: versions 1 to 40, each full to its capacity");
console.log("every mask: masks 0 to 7 drawn for a version 8 otpauth link and for version 7 text");
console.log(
  `${symbols.length - failures} of ${symbols.length} symbols read back exactly, clean and with correctable errors, as text and as raw bytes`,
);
if (failures > 0) {
  console.log("not writing the fixture: every symbol has to decode first");
  process.exit(1);
}
const entries = fixture.map(({ name, payload, code, maskChosen }) => ({
  name,
  payload,
  version: code.version,
  mask: code.mask,
  maskChosen,
  modules: code.modules.map((row) => row.map((dark) => (dark ? "1" : "0")).join("")),
}));
const about =
  `Symbols ${decoder} decoded back to their payloads byte for byte, written by scripts/verify-qr.mjs. ` +
  "maskChosen is true where the encoder picked the mask, false where the symbol was drawn with the mask given.";
writeFileSync(FIXTURE, `${JSON.stringify({ about, payloads: entries }, null, 2)}\n`);
console.log("wrote src/qr.fixture.json");
