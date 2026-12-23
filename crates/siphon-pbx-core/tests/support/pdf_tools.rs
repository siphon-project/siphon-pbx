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
         /Rows {height} /BlackIs1 false >> /Length {} >>\nstream\n",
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
