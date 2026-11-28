# Sourced by the e2e scripts that decode a recorded call. Needs the sourcing script's `fail`, and ffmpeg.

# assert_recorded_part <ogg file> <stored duration ms> <channels> <every|some>: a recorded call's part, as
# stored, decoded by ffmpeg, which shares no code with siphon-rtp's Ogg Opus writer or with the reader that
# measured it for the store. What it has to hold up: the channel count is the one the part claims, the length
# the decoder counts is the length the PBX stored (a reader that read the last page wrong would be off by
# more than the tolerance), and the audio is there. `every` wants every channel to carry sound, which is
# what tells a stereo part holding both sides of a conversation from one side written twice or one side and
# silence; `some` wants sound somewhere, for a stretch where one side is a phone SIPp cannot make speak.
assert_recorded_part() {
  local part="$1" stored="$2" channels="$3" which="$4"
  # A second `local`: bash expands every word of one before assigning any, so `$part` is unset there.
  local decoded="$part.decoded.wav"
  command -v ffmpeg >/dev/null 2>&1 ||
    fail "ffmpeg is not installed, and it is what decodes a recorded call's Ogg Opus without trusting the code that wrote and read it"
  ffmpeg -v error -nostdin -y -i "$part" -f wav -acodec pcm_s16le "$decoded" ||
    fail "ffmpeg could not decode the recorded part $part"
  python3 -I - "$decoded" "$stored" "$channels" "$which" <<'PY' || fail "the recorded part $part is not what it claims to be"
import array, sys, wave
path, stored, channels, which = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
with wave.open(path, 'rb') as part:
    assert part.getnchannels() == channels, f"{part.getnchannels()} channels decoded, {channels} stored"
    assert part.getsampwidth() == 2, part.getsampwidth()
    decoded_ms = part.getnframes() * 1000 // part.getframerate()
    assert abs(decoded_ms - stored) <= 20, f"ffmpeg decoded {decoded_ms} ms, the store holds {stored} ms"
    assert decoded_ms > 500, f"only {decoded_ms} ms of audio"
    samples = array.array('h')
    samples.frombytes(part.readframes(part.getnframes()))
    if sys.byteorder == 'big':
        samples.byteswap()
peaks = [max((abs(sample) for sample in samples[channel::channels]), default=0) for channel in range(channels)]
# Opus codes silence as near-silence, not as zeros, so "silent" is a peak far below any speech or tone.
heard = [peak > 500 for peak in peaks]
assert (all(heard) if which == 'every' else any(heard)), f"channel peaks {peaks}"
print(f"   (decoded {decoded_ms} ms, {channels} channels, peaks {peaks})")
PY
}
