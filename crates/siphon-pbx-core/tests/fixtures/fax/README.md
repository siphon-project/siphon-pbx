# Fax fixtures

Written by Ghostscript 10.06.0 from `pages.ps` (two pages), never by our own writer, so the reader is tested against a third party's TIFF.

```sh
G="gs -q -dNOPAUSE -dBATCH -dSAFER -dMaxStripSize=0"
$G -sDEVICE=tiffg4   -r204x196 -g1728x2292               -sOutputFile=g4-fine.tif            pages.ps
$G -sDEVICE=tiffg4   -r204x196 -g1728x2292 -dFillOrder=2 -sOutputFile=g4-fine-fillorder2.tif pages.ps
$G -sDEVICE=tiffg3   -r204x98  -g1728x1146               -sOutputFile=g3-mh-standard.tif     pages.ps
$G -sDEVICE=tiffg32d -r204x196 -g1728x2292               -sOutputFile=g3-mr-fine.tif         pages.ps
```

`-dMaxStripSize=0` writes one strip per page, which is what the media engine writes and what the reader accepts.

| file | compression | T4Options | FillOrder | resolution |
|---|---|---|---|---|
| `g4-fine.tif` | 4 (T.6) | none (T6Options 0) | 1 | 204x196 |
| `g4-fine-fillorder2.tif` | 4 (T.6) | none (T6Options 0) | 2 | 204x196 |
| `g3-mh-standard.tif` | 3 (T.4 1D) | 4 (EOLs byte-aligned) | 1 | 204x98 |
| `g3-mr-fine.tif` | 3 (T.4 2D) | 5 (2D, EOLs byte-aligned) | 1 | 204x196 |

## Reference pixels

The tests require each page, decoded by poppler and by MuPDF, to hash to the SHA-256 of Ghostscript's own rendering of the same page. That is the packed PBM raster, `1` black, MSB first, with no padding since 1728 is a multiple of 8:

```sh
gs -q -dNOPAUSE -dBATCH -dSAFER -sDEVICE=pbmraw -r204x196 -g1728x2292 -sOutputFile=- pages.ps > fine.pbm
gs -q -dNOPAUSE -dBATCH -dSAFER -sDEVICE=pbmraw -r204x98  -g1728x1146 -sOutputFile=- pages.ps > standard.pbm
```

Write to stdout: Ubuntu's AppArmor profile for `gs` refuses `%d` output names outside its allowed paths.

| rendering | page | sha256 of the raster |
|---|---|---|
| fine 1728x2292 | 1 | `96bd87a97169b97cb29d2d00db038fdcd9cc4c287f3517e7be56023eddbc3390` |
| fine 1728x2292 | 2 | `3ca5d756d2ed106df86f6497af6eb09028bdc4f94e996203315db9f186d4b559` |
| standard 1728x1146 | 1 | `c213fe237381ecca553e746e694bca56e13a561260db7846bcb42413eff7d998` |
| standard 1728x1146 | 2 | `4e7580e0874ad847864a6ec4adc86b087906701249c9410c2b37064d33f85f41` |
