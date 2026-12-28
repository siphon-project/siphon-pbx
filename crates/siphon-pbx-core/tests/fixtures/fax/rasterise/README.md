# Rasteriser fixtures

PDFs for the fax rasteriser tests (`tests/fax_rasteriser.rs`), written by Ghostscript 10.06.0 from the
PostScript beside them, never by our own code.

```sh
G="gs -q -dNOPAUSE -dBATCH -dSAFER -sDEVICE=pdfwrite -dDeterministic -dCompatibilityLevel=1.4"
for f in document blank-then-ink blank pages-50 pages-51 side-1300 side-1400 cropbox spoofed-info; do
  $G -sOutputFile=- $f.ps > $f.pdf
done
$G -sOwnerPassword=owner -sUserPassword=user -dEncryptionR=3 -dKeyLength=128 -sOutputFile=- document.ps > encrypted-user-password.pdf
$G -sOwnerPassword=owner -dEncryptionR=3 -dKeyLength=128 -dPermissions=-3908 -sOutputFile=- document.ps > encrypted-printable.pdf
$G -sOwnerPassword=owner -dEncryptionR=3 -dKeyLength=128 -dPermissions=-3904 -sOutputFile=- document.ps > encrypted-no-print.pdf
$G -sOwnerPassword=owner -dEncryptionR=3 -dKeyLength=128 -dPermissions=-3904 -sOutputFile=- spoofed-encryption.ps > spoofed-encryption.pdf
```

Write to stdout: Ubuntu's AppArmor profile for `gs` refuses some output paths.

| file | what poppler's `pdfinfo` reports | the test |
|---|---|---|
| `document.pdf` | 2 pages, A4 (595 x 842 pt) | drawn; a filled rectangle on each page at a known place |
| `blank-then-ink.pdf` | 2 pages, the first empty | drawn: one blank page among others is fine |
| `blank.pdf` | 1 empty page | refused `blank` |
| `pages-50.pdf`, `pages-51.pdf` | 50 and 51 pages of 200 x 200 pt | the page limit, at and over |
| `side-1300.pdf`, `side-1400.pdf` | one 1300 and one 1400 pt square page | the page size limit, at and over |
| `encrypted-user-password.pdf` | `Incorrect password` (it needs one to open) | refused `encrypted` |
| `encrypted-no-print.pdf` | `Encrypted: yes (print:no ...)` | refused `printing-not-allowed` |
| `encrypted-printable.pdf` | `Encrypted: yes (print:yes ...)`, owner password only | drawn |
| `cropbox.pdf` | one A4 page: an A4 CropBox over a 14000 pt MediaBox | drawn at the crop box, 1686 x 2293 dots |
| `spoofed-info.pdf` | 51 pages; its Title prints `Pages: 1` and a page size above the real lines | refused `too-many-pages` |
| `spoofed-encryption.pdf` | `Encrypted: yes (print:no ...)`; its Title prints `Encrypted: no` above it | refused `printing-not-allowed` |

`-dPermissions` is the PDF `/P` value: -3904 clears bit 3 (print), -3908 keeps it.
pdfinfo prints document strings verbatim, newlines included, before its own lines: the spoofed fixtures check
that the report is read from its last `Pages:` line.
