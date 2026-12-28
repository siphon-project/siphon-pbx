//! The fax rasteriser end to end: our client, our server on a real Unix socket, real poppler, and PDFs
//! that Ghostscript wrote (`tests/fixtures/fax/rasterise/`, commands in the README there).
//!
//! Every refusal is shown beside a positive control just inside the same limit, and the deadline is
//! shown killing the drawing process, not merely answering late.
//!
//! **A missing poppler FAILS these tests**, as the decoder tests do (`support/pdf_tools.rs`).

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "support/pdf_tools.rs"]
mod pdf_tools;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pdf_tools::{require, scratch};
use siphon_pbx_core::fax::Bitmap;
use siphon_pbx_core::fax::rasteriser::{
    Limits, PBM_CONTENT_TYPE, RasteriseError, Refusal, rasterise, rasterise_with,
};
use siphon_pbx_core::fax::rasteriser_server::{Rasteriser, serve};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/fax/rasterise/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// A rasteriser on a fresh socket under `name`'s scratch directory; returns the socket.
async fn start(name: &str, configure: impl FnOnce(&mut Rasteriser)) -> PathBuf {
    require("pdfinfo");
    require("pdftoppm");
    let directory = scratch(name);
    let work = directory.join("work");
    std::fs::create_dir(&work).unwrap();
    let mut rasteriser = Rasteriser::new(work);
    configure(&mut rasteriser);
    let socket = directory.join("socket");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        let _ = serve(listener, rasteriser).await;
    });
    socket
}

async fn draw(socket: &Path, name: &str) -> Result<Vec<Bitmap>, RasteriseError> {
    rasterise(socket, &fixture(name)).await
}

fn all(page: &Bitmap, xs: std::ops::Range<u32>, ys: std::ops::Range<u32>, black: bool) -> bool {
    ys.clone()
        .all(|y| xs.clone().all(|x| page.is_black(x, y) == black))
}

#[tokio::test]
async fn a_document_is_drawn_page_by_page_at_fine_resolution_and_true_size() {
    let socket = start("raster-document", |_| {}).await;
    let pages = draw(&socket, "document.pdf").await.unwrap();
    assert_eq!(pages.len(), 2);
    for page in &pages {
        // A4, 595 x 842 points, at 204 x 196 dpi.
        assert_eq!((page.width(), page.height()), (1686, 2293));
    }
    // Page one's rectangle is 72..216 x 600..700 points from the bottom left: dots 204..612 across and
    // 387..659 down. Its inside is black and the margin left of it white.
    assert!(
        all(&pages[0], 210..606, 393..653, true),
        "page one's rectangle"
    );
    assert!(
        all(&pages[0], 0..190, 0..2293, false),
        "page one's left margin"
    );
    // "Page one" is set in Helvetica, which the PDF does not embed: it draws only if poppler finds a
    // substitute font, so ink here proves the machine (or the container) has one. Its baseline is 500
    // points up, so the letters sit in dots 925..985 down, from 204 across.
    assert!(
        !all(&pages[0], 204..500, 925..985, false),
        "page one's text: no font to draw Helvetica with"
    );
    assert!(
        all(&pages[0], 204..500, 1100..1200, false),
        "below the text is white"
    );
    // Page two's is 300..500 x 100..250 points: dots 850..1417 across and 1612..2020 down.
    assert!(
        all(&pages[1], 856..1411, 1618..2014, true),
        "page two's rectangle"
    );
    assert!(
        all(&pages[1], 210..606, 393..653, false),
        "page two is not page one"
    );
}

#[tokio::test]
async fn a_document_where_every_page_is_blank_is_refused_and_one_blank_page_is_not() {
    let socket = start("raster-blank", |_| {}).await;
    assert_eq!(
        draw(&socket, "blank.pdf").await,
        Err(RasteriseError::Refused(Refusal::Blank))
    );
    let pages = draw(&socket, "blank-then-ink.pdf").await.unwrap();
    assert_eq!(
        pages.len(),
        2,
        "positive control: a blank page among others"
    );
    assert!(pages[0].packed().iter().all(|byte| *byte == 0));
}

#[tokio::test]
async fn more_pages_than_the_limit_is_refused_and_the_limit_itself_is_drawn() {
    let socket = start("raster-pages", |_| {}).await;
    assert_eq!(
        draw(&socket, "pages-51.pdf").await,
        Err(RasteriseError::Refused(Refusal::TooManyPages))
    );
    assert_eq!(draw(&socket, "pages-50.pdf").await.unwrap().len(), 50);
}

#[tokio::test]
async fn a_page_larger_than_the_limit_is_refused_and_one_inside_it_is_drawn() {
    let socket = start("raster-side", |_| {}).await;
    assert_eq!(
        draw(&socket, "side-1400.pdf").await,
        Err(RasteriseError::Refused(Refusal::PageTooLarge))
    );
    let pages = draw(&socket, "side-1300.pdf").await.unwrap();
    // 1300 points at 204 x 196 dpi.
    assert_eq!((pages[0].width(), pages[0].height()), (3684, 3539));
}

#[tokio::test]
async fn a_password_or_a_ban_on_printing_is_refused_and_owner_locked_printing_is_drawn() {
    let socket = start("raster-encrypted", |_| {}).await;
    assert_eq!(
        draw(&socket, "encrypted-user-password.pdf").await,
        Err(RasteriseError::Refused(Refusal::Encrypted))
    );
    assert_eq!(
        draw(&socket, "encrypted-no-print.pdf").await,
        Err(RasteriseError::Refused(Refusal::PrintingNotAllowed))
    );
    assert_eq!(
        draw(&socket, "encrypted-printable.pdf")
            .await
            .unwrap()
            .len(),
        2,
        "positive control: encrypted, but printing allowed"
    );
}

#[tokio::test]
async fn something_that_is_not_a_pdf_is_refused() {
    let socket = start("raster-not-pdf", |_| {}).await;
    for bytes in [&b"hello"[..], b"%PDF-1.4 rubbish", b""] {
        assert_eq!(
            rasterise(&socket, bytes).await,
            Err(RasteriseError::Refused(Refusal::NotPdf)),
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[tokio::test]
async fn a_body_over_the_size_limit_is_refused_by_the_server_and_one_at_it_is_drawn() {
    let document = fixture("document.pdf");
    let size = document.len();
    let socket = start("raster-size", |rasteriser| {
        rasteriser.limits.max_bytes = size;
    })
    .await;
    assert_eq!(rasterise(&socket, &document).await.unwrap().len(), 2);
    // One byte more: a trailing newline, still a readable PDF, so only the size can refuse it.
    let mut longer = document.clone();
    longer.push(b'\n');
    assert_eq!(
        rasterise(&socket, &longer).await,
        Err(RasteriseError::Refused(Refusal::TooLarge))
    );
}

/// A stand-in for `pdftoppm` that records its process id and then hangs.
fn hanging_tool(directory: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let script = directory.join("hanging-pdftoppm");
    let pid_file = directory.join("hanging.pid");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > {}\nexec sleep 600\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, pid_file)
}

fn alive(pid: &str) -> bool {
    // A process that has been killed but not yet reaped is a zombie: it is not running.
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|stat| {
            !stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z'))
        })
        .unwrap_or(false)
}

#[tokio::test]
async fn a_document_past_its_deadline_is_refused_and_its_drawing_process_is_killed() {
    let directory = scratch("raster-deadline-tool");
    let (script, pid_file) = hanging_tool(&directory);
    let socket = start("raster-deadline", |rasteriser| {
        rasteriser.pdftoppm = script;
        rasteriser.limits.deadline = Duration::from_secs(2);
    })
    .await;
    let started = Instant::now();
    assert_eq!(
        draw(&socket, "document.pdf").await,
        Err(RasteriseError::Refused(Refusal::TimedOut))
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(10),
        "{took:?}"
    );
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let pid = pid.trim();
    let gone_by = Instant::now() + Duration::from_secs(5);
    while alive(pid) && Instant::now() < gone_by {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive(pid), "the hanging tool {pid} is still running");
    let work = socket.with_file_name("work");
    assert_eq!(
        std::fs::read_dir(&work).unwrap().count(),
        0,
        "the stopped document's work directory is gone"
    );
    // Positive control for the check itself: this test's own process is alive.
    assert!(alive(&std::process::id().to_string()));
}

#[tokio::test]
async fn a_document_beyond_the_ones_being_drawn_waits_then_is_refused_busy() {
    let directory = scratch("raster-busy-tool");
    let (script, pid_file) = hanging_tool(&directory);
    let socket = start("raster-busy", |rasteriser| {
        rasteriser.pdftoppm = script;
        rasteriser.limits.concurrent = 1;
        rasteriser.limits.deadline = Duration::from_secs(5);
        rasteriser.limits.queue_wait = Duration::from_secs(1);
    })
    .await;
    let first = {
        let socket = socket.clone();
        tokio::spawn(async move { draw(&socket, "document.pdf").await })
    };
    // The first holds the only slot once its drawing tool has started.
    let started_by = Instant::now() + Duration::from_secs(5);
    while !pid_file.exists() && Instant::now() < started_by {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        pid_file.exists(),
        "the first document's drawing never started"
    );
    let asked = Instant::now();
    assert_eq!(
        draw(&socket, "document.pdf").await,
        Err(RasteriseError::Refused(Refusal::Busy))
    );
    let waited = asked.elapsed();
    assert!(
        waited >= Duration::from_secs(1) && waited < Duration::from_secs(4),
        "the second waited {waited:?}, not the queue wait"
    );
    assert_eq!(
        first.await.unwrap(),
        Err(RasteriseError::Refused(Refusal::TimedOut)),
        "the first held the slot until its deadline"
    );
}

#[tokio::test]
async fn work_directories_are_removed_after_each_document() {
    let socket = start("raster-cleanup", |_| {}).await;
    let work = socket.with_file_name("work");
    draw(&socket, "document.pdf").await.unwrap();
    let _ = draw(&socket, "blank.pdf").await;
    let _ = draw(&socket, "pages-51.pdf").await;
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[tokio::test]
async fn a_missing_rasteriser_is_unavailable_not_a_refusal() {
    let socket = scratch("raster-missing").join("socket");
    assert!(matches!(
        draw(&socket, "document.pdf").await,
        Err(RasteriseError::Unavailable(_))
    ));
}

#[test]
fn the_default_limits_are_the_documented_ones() {
    let limits = Limits::DEFAULT;
    assert_eq!(limits.max_bytes, 20 * 1024 * 1024);
    assert_eq!(limits.max_pages, 50);
    assert_eq!(limits.deadline, Duration::from_secs(30));
    assert_eq!(limits.connections, 4);
    // Headers 10 s, body 30, queue 10, drawing 30, taking the answer 30.
    assert_eq!(limits.connection_lifetime(), Duration::from_secs(110));
}

#[tokio::test]
async fn a_page_is_drawn_at_its_crop_box_not_its_media_box() {
    // An A4 crop box over a 14 000 point media box: the page a viewer shows, and the size pdfinfo
    // checked, is A4. Without `-cropbox` poppler draws the media box, 39 667 x 38 112 dots.
    let socket = start("raster-cropbox", |_| {}).await;
    let pages = draw(&socket, "cropbox.pdf").await.unwrap();
    assert_eq!((pages[0].width(), pages[0].height()), (1686, 2293));
}

#[tokio::test]
async fn a_document_string_forging_pdfinfos_report_does_not_fool_the_checks() {
    let socket = start("raster-spoofed", |_| {}).await;
    // 51 pages, its Title claiming one.
    assert_eq!(
        draw(&socket, "spoofed-info.pdf").await,
        Err(RasteriseError::Refused(Refusal::TooManyPages))
    );
    // Printing not allowed, its Title claiming no encryption.
    assert_eq!(
        draw(&socket, "spoofed-encryption.pdf").await,
        Err(RasteriseError::Refused(Refusal::PrintingNotAllowed))
    );
}

#[tokio::test]
async fn a_tool_flooding_its_error_output_is_drained_and_answered_not_stalled() {
    use std::os::unix::fs::PermissionsExt;
    let directory = scratch("raster-flood-tool");
    let script = directory.join("flooding-pdftoppm");
    // 64 MiB on stderr, then failure. Unread, the pipe would fill and the tool would hang to the
    // deadline; read without a cap, it would all be held in memory.
    std::fs::write(
        &script,
        "#!/bin/sh
head -c 67108864 /dev/zero >&2
exit 1
",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let socket = start("raster-flood", |rasteriser| {
        rasteriser.pdftoppm = script;
        rasteriser.limits.deadline = Duration::from_secs(20);
    })
    .await;
    let started = Instant::now();
    assert_eq!(
        draw(&socket, "document.pdf").await,
        Err(RasteriseError::Refused(Refusal::NotPdf))
    );
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn the_client_refuses_an_answer_over_its_ceiling() {
    use http_body_util::Full;
    use hyper::body::Bytes;
    // A stand-in rasteriser that answers 200 with more than the limits allow.
    let limits = Limits {
        max_pages: 1,
        max_side_points: 10.0,
        ..Limits::DEFAULT
    };
    let ceiling = limits.max_answer_bytes();
    let socket = scratch("raster-ceiling").join("socket");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let service = hyper::service::service_fn(move |_request| async move {
            let mut body = format!("P4\n8 {}\n", ceiling * 2).into_bytes();
            body.resize(body.len() + ceiling * 2, 0xFF);
            Ok::<_, std::convert::Infallible>(
                hyper::Response::builder()
                    .header(hyper::header::CONTENT_TYPE, PBM_CONTENT_TYPE)
                    .body(Full::new(Bytes::from(body)))
                    .unwrap(),
            )
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
            .await;
    });
    assert!(matches!(
        rasterise_with(&socket, &fixture("document.pdf"), &limits).await,
        Err(RasteriseError::Protocol(why)) if why.contains("reading the answer")
    ));
}

/// The start of a request for `length` bytes, written by hand so a test can misbehave after it.
fn request_head(length: usize) -> Vec<u8> {
    format!(
        "POST /v1/rasterise HTTP/1.1\r\nhost: fax-rasteriser\r\ncontent-length: {length}\r\n\r\n"
    )
    .into_bytes()
}

#[tokio::test]
async fn a_report_padded_past_its_cap_is_refused_not_read_from_its_forged_start() {
    use std::os::unix::fs::PermissionsExt;
    // A stand-in pdfinfo printing what a hostile Title makes poppler print: a forged report, padding,
    // then the real one, which says 60 pages.
    let directory = scratch("raster-padded-tool");
    let tool = |name: &str, padding: usize| {
        let script = directory.join(name);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf 'Title:           x\\nPages:           1\\nEncrypted:       no\\n\
                 Page    1 size:  10 x 10 pts\\n'\nhead -c {padding} /dev/zero | tr '\\0' x\n\
                 printf '\\nPages:           60\\nEncrypted:       no\\n'\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    };
    let padded = tool("padded-pdfinfo", 1024 * 1024);
    let socket = start("raster-padded", |rasteriser| rasteriser.pdfinfo = padded).await;
    assert_eq!(
        draw(&socket, "document.pdf").await,
        Err(RasteriseError::Refused(Refusal::NotPdf))
    );
    // Positive control: under the cap the same report is read from its real page count.
    let short = tool("short-pdfinfo", 1024);
    let socket = start("raster-padded-short", |rasteriser| {
        rasteriser.pdfinfo = short
    })
    .await;
    assert_eq!(
        draw(&socket, "document.pdf").await,
        Err(RasteriseError::Refused(Refusal::TooManyPages))
    );
}

#[tokio::test]
async fn a_client_that_stops_reading_its_answer_loses_its_connection_and_frees_its_place() {
    use tokio::io::AsyncWriteExt;
    let socket = start("raster-stalled", |rasteriser| {
        rasteriser.limits.connections = 1;
        rasteriser.limits.header_wait = Duration::from_secs(1);
        rasteriser.limits.deadline = Duration::from_secs(2);
        rasteriser.limits.queue_wait = Duration::from_millis(500);
    })
    .await;
    // The only place: a two-page answer, about a megabyte, far more than the socket buffers, never read.
    let pdf = fixture("document.pdf");
    let mut stalled = tokio::net::UnixStream::connect(&socket).await.unwrap();
    stalled.write_all(&request_head(pdf.len())).await.unwrap();
    stalled.write_all(&pdf).await.unwrap();
    // The next client waits in the backlog until the stalled one's lifetime (5.5 s) is up.
    let next = tokio::time::timeout(Duration::from_secs(12), rasterise(&socket, &pdf)).await;
    let pages = next
        .expect("the stalled client still holds the only place")
        .unwrap();
    assert_eq!(pages.len(), 2);
    drop(stalled);
}

#[tokio::test]
async fn an_upload_past_the_size_limit_is_cut_off_as_it_arrives() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let socket = start("raster-endless", |rasteriser| {
        rasteriser.limits.max_bytes = 1000;
        // Far longer than the test waits: an upload collected whole would sit here until then.
        rasteriser.limits.deadline = Duration::from_secs(60);
    })
    .await;
    let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    // A body announced at 100 MB, of which 2000 bytes arrive and then nothing more.
    stream.write_all(&request_head(100_000_000)).await.unwrap();
    stream.write_all(&[b'%'; 2000]).await.unwrap();
    let mut answer = vec![0_u8; 256];
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut answer))
        .await
        .expect("the server waited for the rest of the upload")
        .unwrap();
    let answer = String::from_utf8_lossy(&answer[..read]);
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
    assert!(answer.contains("too-large"), "{answer}");
}
