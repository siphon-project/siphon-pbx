// Getting a prompt's audio into a file the server takes.
//
// The server reads nothing but WAV, which keeps decoding untrusted media out of the siphon-pbx
// process, and converts every uncompressed WAV encoding itself. Any other audio a person picks (MP3,
// OGG, AAC, FLAC, ...) is decoded here by the browser's own audio stack, resampled to 16 kHz, mixed
// down to mono and written as a 16-bit PCM WAV file before it is sent.

/** The rate audio converted in the browser is resampled to: wideband, and small enough to upload. */
export const CONVERTED_SAMPLE_RATE = 16_000;

/** The length of the canonical header in front of the samples. */
const HEADER_LENGTH = 44;

/** Whether a file starts as a WAV file does: `RIFF`, a four-byte size, then the `WAVE` form type. */
export function isWav(bytes: Uint8Array): boolean {
  const tag = (offset: number) => String.fromCharCode(...bytes.subarray(offset, offset + 4));
  return bytes.length >= 12 && tag(0) === "RIFF" && tag(8) === "WAVE";
}

/** Average channels of the same audio into one, frame by frame. */
export function downmix(channels: Float32Array[]): Float32Array {
  const [first] = channels;
  if (!first) return new Float32Array();
  if (channels.length === 1) return first;
  const length = Math.min(...channels.map((channel) => channel.length));
  const mono = new Float32Array(length);
  for (let frame = 0; frame < length; frame++) {
    let sum = 0;
    for (const channel of channels) sum += channel[frame] ?? 0;
    mono[frame] = sum / channels.length;
  }
  return mono;
}

/**
 * A floating-point sample as 16-bit PCM, by the server's convention for floating-point WAV: clipped
 * to ±1.0, multiplied by 32768, rounded to the nearest integer with ties to even (as ffmpeg's `lrint`
 * does) and clipped to the 16-bit range, so 1.0 becomes 32767. A sample that is not a number is
 * silence.
 */
function pcm16(sample: number): number {
  if (Number.isNaN(sample)) return 0;
  const scaled = Math.min(1, Math.max(-1, sample)) * 32768;
  const rounded = Math.round(scaled);
  // Math.round takes a tie up; a tie whose upper neighbour is odd goes down to the even one instead.
  const even = rounded - scaled === 0.5 && rounded % 2 !== 0 ? rounded - 1 : rounded;
  return Math.min(32767, even);
}

/** A whole WAV file of mono samples: the canonical 44-byte header, then 16-bit PCM, little-endian. */
export function wavFromSamples(samples: ArrayLike<number>, sampleRate: number): Uint8Array<ArrayBuffer> {
  const dataLength = samples.length * 2;
  const buffer = new ArrayBuffer(HEADER_LENGTH + dataLength);
  const view = new DataView(buffer);
  const tag = (offset: number, text: string) => {
    for (let index = 0; index < 4; index++) view.setUint8(offset + index, text.charCodeAt(index));
  };
  tag(0, "RIFF");
  // The RIFF size counts everything after its own field: the form type, fmt and data.
  view.setUint32(4, 36 + dataLength, true);
  tag(8, "WAVE");
  tag(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true); // bytes per second
  view.setUint16(32, 2, true); // bytes per frame
  view.setUint16(34, 16, true); // bits per sample
  tag(36, "data");
  view.setUint32(40, dataLength, true);
  for (let index = 0; index < samples.length; index++) {
    view.setInt16(HEADER_LENGTH + index * 2, pcm16(samples[index] ?? 0), true);
  }
  return new Uint8Array(buffer);
}

/** What a prompt is called when named after its file: the name without an audio extension. */
export function withoutAudioExtension(fileName: string): string {
  return fileName.replace(/\.(wav|wave|mp3|ogg|oga|opus|m4a|mp4|aac|flac|webm|weba|aif|aiff|caf|wma|amr)$/i, "");
}

/** Whether a file is a WAV file, from its first bytes. */
export async function isWavFile(file: Blob): Promise<boolean> {
  return isWav(new Uint8Array(await file.slice(0, 12).arrayBuffer()));
}

/** Why a file that is not WAV could not be converted. */
export const UNREADABLE_AUDIO = "this browser could not read the file as audio; save it as WAV or MP3 and try again";

/**
 * What to send for a picked file: a WAV file as it is, for the server to convert; anything else
 * decoded by the browser at 16 kHz, mixed down to mono and written as 16-bit PCM WAV.
 *
 * The decoding is left to `decodeAudioData`, which resamples to its context's rate and cannot run
 * under vitest: the tests put a stand-in context in its place, so what they do not show is a browser
 * actually decoding and resampling a file. Keep this glue thin; what it calls is tested on its own.
 */
export async function prepareUpload(file: Blob): Promise<Blob> {
  if (await isWavFile(file)) return file;
  const bytes = await file.arrayBuffer();
  let decoded: AudioBuffer;
  try {
    // Nothing is rendered: the context is there for decodeAudioData and the rate it resamples to.
    const context = new OfflineAudioContext(1, 1, CONVERTED_SAMPLE_RATE);
    decoded = await context.decodeAudioData(bytes);
  } catch (error) {
    throw new Error(UNREADABLE_AUDIO, { cause: error });
  }
  const channels = Array.from({ length: decoded.numberOfChannels }, (_, channel) => decoded.getChannelData(channel));
  return new Blob([wavFromSamples(downmix(channels), decoded.sampleRate)], { type: "audio/wav" });
}
