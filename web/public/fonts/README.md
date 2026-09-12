# Bundled typefaces

The UI ships its own fonts. A PBX has to work on a closed network, and a UI that loses its type
there looks broken, so nothing is fetched from a font service at runtime.

Both families are under the SIL Open Font License 1.1, which allows bundling and redistribution as
part of a larger work. The files here are the released ones, byte for byte: nothing is subset or
otherwise modified, so the reserved font names still hold.

| File | From | Version | SHA-256 |
|---|---|---|---|
| `InterVariable.woff2` | [rsms/inter](https://github.com/rsms/inter/releases) `Inter-4.1.zip`, `web/InterVariable.woff2` | 4.1 | `693b77d4f32ee9b8bfc995589b5fad5e99adf2832738661f5402f9978429a8e3` |
| `JetBrainsMono-Regular.woff2` | [JetBrains/JetBrainsMono](https://github.com/JetBrains/JetBrainsMono/releases) `JetBrainsMono-2.304.zip`, `fonts/webfonts/` | 2.304 | `a9cb1cd82332b23a47e3a1239d25d13c86d16c4220695e34b243effa999f45f2` |
| `JetBrainsMono-Medium.woff2` | same archive | 2.304 | `086c48dfbea9ddaff1320f7e09399b8e2924e88ce67453721255db3bdbb5a353` |

The archives they came from:

| Archive | SHA-256 |
|---|---|
| `Inter-4.1.zip` | `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e` |
| `JetBrainsMono-2.304.zip` | `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf` |

Licences: `Inter-LICENSE.txt` and `JetBrainsMono-OFL.txt`, as published with each release.

Inter is one variable file covering every weight, so the whole family is a single request. Only the
two JetBrains Mono weights the UI uses are here (regular for figures and codes, medium for the ones
that carry emphasis); italics are not used anywhere, so they are not shipped.

To update a font: take the new release archive, check its SHA-256, extract the same paths, and
replace this table.
