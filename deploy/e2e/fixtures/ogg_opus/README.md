# Ogg Opus fixture for the remote announcement end-to-end step

`announcement_4s.opus` is what the Ogg Opus endpoint serves: mono, 48 kHz, 4 s of a 440 Hz tone, written by
ffmpeg with libopus (an encoder that shares nothing with the PBX's decoder).

```text
ffmpeg -f lavfi -i sine=frequency=440:duration=4:sample_rate=48000 -c:a libopus -b:a 24k -ac 1 announcement_4s.opus
```

It is 4 s on purpose: the engine sends packets for a call whether or not audio plays, so the step compares the
call that played it with the call that failed, and 4 s (200 packets at 20 ms) stands well clear of that baseline.
