//! The independent decoders every fax test shares: poppler and MuPDF, two PDF and CCITT implementations
//! that share no code with ours or with each other.
//!
//! **A missing decoder FAILS the test, it never skips it**, for the reason `wireshark.rs` gives: a test
//! that returns early when the tool is absent reports `ok` for a check it did not make. There is
//! deliberately no environment variable to switch this off.
//!
//! Shared between test files by `#[path]`, so there is one copy of the rule.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// How to get the tools, named in every failure.
pub const INSTALL: &str = "install them with: sudo DEBIAN_FRONTEND=noninteractive apt-get install -y \
     --no-install-recommends poppler-utils mupdf-tools";

/// Panic, naming the tool and how to install it, unless `tool -v` runs and prints a version. The output is
/// checked rather than the exit status: current poppler and MuPDF exit 0, but older poppler releases exit
/// non-zero after printing the version.
pub fn require(tool: &str) {
    match Command::new(tool).arg("-v").output() {
        Ok(output)
            if String::from_utf8_lossy(&output.stdout).contains("version")
                || String::from_utf8_lossy(&output.stderr).contains("version") => {}
        Ok(output) => panic!(
            "`{tool} -v` exited {} without printing a version, so the independent decode cannot run and \
             this test does not pass without it; {INSTALL}. stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => panic!(
            "`{tool}` is not runnable ({error}), so the independent decode cannot run and this test does \
             not pass without it; {INSTALL}"
        ),
    }
}

/// A fresh, empty directory for one test's files, under cargo's own temporary directory (on the target
/// disk, not a RAM-backed `/tmp`).
pub fn scratch(name: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("create the scratch directory");
    directory
}

/// Run a tool, panicking with its stderr unless it exits 0.
pub fn run(tool: &str, arguments: &[&str]) {
    run_output(tool, arguments);
}

/// [`run`], returning what the tool printed on stdout.
pub fn run_output(tool: &str, arguments: &[&str]) -> String {
    let output = Command::new(tool)
        .args(arguments)
        .output()
        .unwrap_or_else(|error| panic!("`{tool}` did not start ({error}); {INSTALL}"));
    assert!(
        output.status.success(),
        "`{tool} {}` exited {}: {}",
        arguments.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A decoded bilevel image: width, height and rows packed most significant bit first, `1` black.
#[derive(Debug, PartialEq, Eq)]
pub struct Pbm {
    pub width: u32,
    pub height: u32,
    pub rows: Vec<u8>,
}

/// Parse a binary PBM (P4), the format both decoders write for a bilevel image. Comments are skipped.
pub fn read_pbm(path: &Path) -> Pbm {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let mut position = 0;
    let mut token = || {
        loop {
            while bytes[position].is_ascii_whitespace() {
                position += 1;
            }
            if bytes[position] == b'#' {
                while bytes[position] != b'\n' {
                    position += 1;
                }
                continue;
            }
            break;
        }
        let start = position;
        while !bytes[position].is_ascii_whitespace() {
            position += 1;
        }
        String::from_utf8_lossy(&bytes[start..position]).into_owned()
    };
    assert_eq!(token(), "P4", "{} is not a binary PBM", path.display());
    let width: u32 = token().parse().expect("PBM width");
    let height: u32 = token().parse().expect("PBM height");
    // Exactly one whitespace byte separates the header from the raster.
    let mut rows = bytes[position + 1..].to_vec();
    let stride = width.div_ceil(8) as usize;
    assert_eq!(
        rows.len(),
        stride * height as usize,
        "{} raster length",
        path.display()
    );
    // The bits padding each row to a whole byte are unspecified in PBM (poppler writes them as 1), so
    // they are cleared to compare pixels only.
    let used = width % 8;
    if used != 0 {
        for row in rows.chunks_mut(stride) {
            if let Some(last) = row.last_mut() {
                *last &= 0xFF_u8 << (8 - used);
            }
        }
    }
    Pbm {
        width,
        height,
        rows,
    }
}

/// A one-page PDF holding a single CCITT image of `width` x `height` drawn at one point per pixel, so a
/// 72 dpi render maps pixels one to one. `k` is the `/K` parameter: -1 for T.6.
///
/// Test-only scaffolding: the production wrapper is `fax::pdf`. This one is kept minimal so it can be
/// read whole: catalog, page tree, page, image, contents, cross-reference table.
pub fn ccitt_pdf(data: &[u8], width: u32, height: u32, k: i32) -> Vec<u8> {
    ccitt_pdf_aligned(data, width, height, k, false)
}

/// [`ccitt_pdf`] for data out of a TIFF. T.4 (`k` >= 0) from TIFF always carries EOL codes, so it is
/// described with `/EndOfLine true`, and `byte_aligned` (`T4Options` bit 2) becomes `/EncodedByteAlign`.
/// `/EndOfBlock false` for every strip: `/Rows` is exact, and a TIFF strip need not end in RTC or EOFB
/// (RFC 2306 section 3.8.5), where the default `true` would promise one.
///
/// The PDF reference says a decoder accepts EOLs even with `/EndOfLine false`, but decoders differ in
/// practice. Measured on Ghostscript's T.4 fixtures: with `/EncodedByteAlign true` alone, MuPDF aligns the
/// start of each line's data as if there were no EOLs and decodes the wrong pixels, while poppler decodes
/// them correctly. With `/EndOfLine true` added, both match Ghostscript.
pub fn ccitt_pdf_aligned(
    data: &[u8],
    width: u32,
    height: u32,
    k: i32,
    byte_aligned: bool,
) -> Vec<u8> {
    let end_of_line = k >= 0;
    let contents = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q");
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>"
        )
        .into_bytes(),
    ];
    let mut image = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray \
         /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K {k} /Columns {width} \
         /Rows {height} /BlackIs1 false /EndOfLine {end_of_line} /EncodedByteAlign {byte_aligned} /EndOfBlock false >> /Length {} >>\nstream\n",
        data.len()
    )
    .into_bytes();
    image.extend_from_slice(data);
    image.extend_from_slice(b"\nendstream");
    objects.push(image);
    objects.push(
        format!(
            "<< /Length {} >>\nstream\n{contents}\nendstream",
            contents.len()
        )
        .into_bytes(),
    );

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// Decode the PDF's only image with poppler's `pdfimages`, which writes a 1-bit image as PBM straight
/// from the decoded samples, with no rendering in between.
pub fn poppler_image(directory: &Path, pdf: &Path) -> Pbm {
    require("pdfimages");
    let prefix = directory.join("poppler");
    run("pdfimages", &[path(pdf), path(&prefix)]);
    read_pbm(&directory.join("poppler-000.pbm"))
}

/// Render the PDF's first page with MuPDF at 72 dpi with anti-aliasing off, as a bilevel PBM.
pub fn mupdf_render(directory: &Path, pdf: &Path) -> Pbm {
    require("mutool");
    let output = directory.join("mupdf.pbm");
    run(
        "mutool",
        &[
            "draw",
            "-q",
            "-A",
            "0",
            "-r",
            "72",
            "-o",
            path(&output),
            path(pdf),
            "1",
        ],
    );
    read_pbm(&output)
}

fn path(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 scratch path")
}

/// A small deterministic generator (xorshift64), so a failing image can be reproduced from its seed.
pub struct Noise(u64);

impl Noise {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, limit: u32) -> u32 {
        (self.next() % u64::from(limit)) as u32
    }
}

/// A page that exercises all three modes: filled rectangles (vertical and pass between lines), sparse
/// noise (horizontal with short runs) and a few long runs (make-up codes).
pub fn busy_page(width: u32, height: u32, seed: u64) -> siphon_pbx_core::fax::Bitmap {
    let mut noise = Noise(seed);
    let mut page = siphon_pbx_core::fax::Bitmap::white(width, height).unwrap();
    for _ in 0..12 {
        let (x, y) = (noise.below(width), noise.below(height));
        let (w, h) = (
            noise.below(width / 3 + 1) + 1,
            noise.below(height / 3 + 1) + 1,
        );
        for yy in y..(y + h).min(height) {
            // Ragged edges, so neighbouring lines differ by a pixel or two.
            let shift = noise.below(3);
            for xx in (x + shift)..(x + w).min(width) {
                page.set(xx, yy, true);
            }
        }
    }
    for _ in 0..(width * height / 40) {
        let (x, y) = (noise.below(width), noise.below(height));
        let black = !page.is_black(x, y);
        page.set(x, y, black);
    }
    page
}
