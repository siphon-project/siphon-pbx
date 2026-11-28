# Bundled typefaces

The UI ships its own fonts. A PBX has to work on a closed network, and a UI that loses its type
there looks broken, so nothing is fetched from a font service at runtime.

All three families are under the SIL Open Font License 1.1, which allows bundling and redistribution as
part of a larger work. The files here are the released ones, byte for byte: nothing is subset or
otherwise modified, so the reserved font names still hold.

| File | From | Version | SHA-256 |
|---|---|---|---|
| `InterVariable.woff2` | [rsms/inter](https://github.com/rsms/inter/releases) `Inter-4.1.zip`, `web/InterVariable.woff2` | 4.1 | `693b77d4f32ee9b8bfc995589b5fad5e99adf2832738661f5402f9978429a8e3` |
| `JetBrainsMono-Regular.woff2` | [JetBrains/JetBrainsMono](https://github.com/JetBrains/JetBrainsMono/releases) `JetBrainsMono-2.304.zip`, `fonts/webfonts/` | 2.304 | `a9cb1cd82332b23a47e3a1239d25d13c86d16c4220695e34b243effa999f45f2` |
| `JetBrainsMono-Medium.woff2` | same archive | 2.304 | `086c48dfbea9ddaff1320f7e09399b8e2924e88ce67453721255db3bdbb5a353` |
| `SpaceGrotesk-Regular.woff2` | WOFF2 of `fonts/space-grotesk/SpaceGrotesk-Regular.ttf` in [siphon-project/brand](https://github.com/siphon-project/brand) (from [floriankarsten/space-grotesk](https://github.com/floriankarsten/space-grotesk)); TTF SHA-256 `5ede28c4425f3fe4830c8f4754b39e9a87a93d0c3baa5e0a9924532aaa8a98bd` | brand kit 5a0aeed | `bc04ec9b299082e12dfdf1b4ff4d72e5a8cda238b4f43193acca7aba52a3b09f` |
| `SpaceGrotesk-Bold.woff2` | same, `SpaceGrotesk-Bold.ttf`; TTF SHA-256 `7209bbb75fc0f5c546a5f5773b0db74ffc6abf04c2148c1105cace5765a96bdb` | brand kit 5a0aeed | `6555f585cb0547207830d4f7a6863bbc04f28a4a441a4f8e2d3caa038c3b0487` |

The archives they came from:

| Archive | SHA-256 |
|---|---|
| `Inter-4.1.zip` | `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e` |
| `JetBrainsMono-2.304.zip` | `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf` |

Space Grotesk is the brand's display face (wordmark, page titles, card headings), at the two weights the
wordmark uses. The kit ships TTF, so these two are the same fonts compressed to WOFF2 (a container change,
no glyph or name is touched).

Licences: `Inter-LICENSE.txt`, `JetBrainsMono-OFL.txt` and `SpaceGrotesk-OFL.txt`, as published with each release.

Inter is one variable file covering every weight, so the whole family is a single request. Only the
two JetBrains Mono weights the UI uses are here (regular for figures and codes, medium for the ones
that carry emphasis); italics are not used anywhere, so they are not shipped.

To update a font: take the new release archive, check its SHA-256, extract the same paths, and
replace this table.
