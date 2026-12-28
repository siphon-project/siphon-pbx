//! The rasteriser's server side: the Unix-socket endpoint, and drawing one document with poppler.
//!
//! A document is checked before it is drawn. `pdfinfo` reports whether it opens without a password,
//! whether printing is allowed, how many pages it has and how large each is, so a refusal comes before
//! any drawing is paid for. Then `pdftoppm` draws the pages as bilevel images at fine resolution. Both
//! run as child processes under one deadline, and the child is killed when it passes. Each document gets
//! a directory of its own, readable by this user only, removed when it is done.
//!
//! **What a hostile document cannot do**, and why:
//!
//! - **Draw something larger than was checked.** `pdfinfo` reports a page's crop box, so `pdftoppm` is
//!   told `-cropbox` to draw that box and not the media box, which can be any size (measured: an A4 crop
//!   box over a 14 000 point media box drew 39 667 x 38 112 dots without it). And it is told `-l` the
//!   page count that was checked, so it draws no page beyond.
//! - **Forge pdfinfo's report.** pdfinfo prints the document's own strings (its Title, Author and so on)
//!   verbatim, newlines included (measured on poppler 26.01), so a Title can carry a line reading
//!   `Pages: 1`. Every such string is printed before the page count, so the report is read from the last
//!   `Pages:` line on, which is pdfinfo's own. A report longer than its cap is refused outright: cut
//!   short, its last `Pages:` line could be a forged one, with the real report padded out past the cap.
//! - **Flood memory through a tool's output.** What a tool prints is kept only up to a cap and the rest
//!   is read and dropped, so the tool neither fills memory nor stalls on a full pipe. A drawn page larger
//!   than the limits allow is refused before it is read.
//! - **Hold the server with slow or stalled clients.** At most [`Limits::connections`] connections are
//!   open at once, one request each, a body must arrive within the deadline, and a connection is closed
//!   after [`Limits::connection_lifetime`], so a client that stops reading its answer frees its place.
//!
//! The deadline kills the tool itself. poppler's tools do not fork, so there are no descendants to
//! chase; a compromised one that forked would still meet the container's process limit.

use std::convert::Infallible;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::UnixListener;
use tokio::sync::Semaphore;
use tokio::time::Instant;

use super::pbm;
use super::rasteriser::{Limits, PATH, PBM_CONTENT_TYPE, Refusal, X_DPI, Y_DPI};

/// How much of a tool's standard output is kept: pdfinfo's report, and the document strings in it.
const OUTPUT_CAP: usize = 256 * 1024;
/// How much of its error output is kept: enough to recognise a password prompt and to log a reason.
const ERROR_CAP: usize = 16 * 1024;

/// How poppler is run, and where it works.
#[derive(Debug, Clone)]
pub struct Rasteriser {
    pub pdfinfo: PathBuf,
    pub pdftoppm: PathBuf,
    /// Where each document's own directory is made (a tmpfs in the container).
    pub work_directory: PathBuf,
    pub limits: Limits,
}

impl Rasteriser {
    /// poppler from `PATH`, working under `work_directory`, with the fixed limits.
    pub fn new(work_directory: PathBuf) -> Self {
        Self {
            pdfinfo: PathBuf::from("pdfinfo"),
            pdftoppm: PathBuf::from("pdftoppm"),
            work_directory,
            limits: Limits::DEFAULT,
        }
    }

    /// Draw `pdf`: every page as a binary PBM, one after another.
    pub async fn draw(&self, pdf: &[u8]) -> Result<Vec<u8>, Refusal> {
        let limits = self.limits;
        if pdf.len() > limits.max_bytes {
            return Err(Refusal::TooLarge);
        }
        // A PDF's header may follow up to 1 KiB of other bytes (PDF 1.7, Annex H.3, note 13).
        let head = &pdf[..pdf.len().min(1024)];
        if !head.windows(5).any(|window| window == b"%PDF-") {
            return Err(Refusal::NotPdf);
        }
        let deadline = Instant::now() + limits.deadline;
        let work = WorkDirectory::create(&self.work_directory)?;
        let input = work.path.join("document.pdf");
        std::fs::write(&input, pdf).map_err(|error| {
            tracing::error!(%error, directory = %work.path.display(), "the fax rasteriser could not write a document");
            Refusal::Failed
        })?;

        let last = limits.max_pages.to_string();
        let report = run(
            &self.pdfinfo,
            &["-f", "1", "-l", &last, path(&input)?],
            deadline,
        )
        .await?;
        if !report.stdout_complete {
            tracing::warn!("pdfinfo's report of a document was longer than its cap; refused");
            return Err(Refusal::NotPdf);
        }
        let pages = judge(
            report.status.success(),
            &String::from_utf8_lossy(&report.stdout),
            &String::from_utf8_lossy(&report.stderr),
            &limits,
        )?;

        let prefix = work.path.join("page");
        let pages_text = pages.to_string();
        let drawn = run(
            &self.pdftoppm,
            &[
                "-q",
                "-mono",
                "-cropbox",
                "-rx",
                &X_DPI.to_string(),
                "-ry",
                &Y_DPI.to_string(),
                "-f",
                "1",
                "-l",
                &pages_text,
                path(&input)?,
                path(&prefix)?,
            ],
            deadline,
        )
        .await?;
        if !drawn.status.success() {
            tracing::warn!(status = %drawn.status, "poppler could not draw a document that it could read");
            return Err(Refusal::NotPdf);
        }
        // Reading up to fifty drawn pages is file work, so it runs off the runtime's threads. The work
        // directory goes with it and is removed when the reading is done, even if this request has been
        // abandoned meanwhile. It is bounded work, every page capped at the largest the limits allow, so
        // it is not raced against the deadline: a slot freed while it still ran would not be free.
        let page_cap = limits.max_page_bytes();
        let collected = tokio::task::spawn_blocking(move || {
            let collected = collect(&work.path, pages, page_cap);
            drop(work);
            collected
        })
        .await
        .map_err(|error| {
            tracing::error!(%error, "the fax rasteriser's page reader stopped");
            Refusal::Failed
        })?;
        if Instant::now() > deadline {
            return Err(Refusal::TimedOut);
        }
        collected
    }
}

fn path(path: &Path) -> Result<&str, Refusal> {
    path.to_str().ok_or_else(|| {
        tracing::error!(path = %path.display(), "the fax rasteriser's work directory is not UTF-8");
        Refusal::Failed
    })
}

/// pdfinfo's report, judged: the page count if the document may be drawn.
pub fn judge(
    succeeded: bool,
    stdout: &str,
    stderr: &str,
    limits: &Limits,
) -> Result<usize, Refusal> {
    if !succeeded {
        return Err(if stderr.contains("Incorrect password") {
            Refusal::Encrypted
        } else {
            Refusal::NotPdf
        });
    }
    // From pdfinfo's own page count on: every document string is printed above it.
    let lines: Vec<&str> = stdout.lines().collect();
    let own = lines
        .iter()
        .rposition(|line| line.starts_with("Pages:"))
        .map(|start| &lines[start..])
        .ok_or(Refusal::NotPdf)?;
    let field = |name: &str| {
        own.iter()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
    };
    let pages: usize = field("Pages:")
        .and_then(|value| value.parse().ok())
        .filter(|pages| *pages > 0)
        .ok_or(Refusal::NotPdf)?;
    let encrypted = field("Encrypted:").ok_or(Refusal::NotPdf)?;
    if encrypted.contains("print:no") {
        return Err(Refusal::PrintingNotAllowed);
    }
    if pages > limits.max_pages {
        return Err(Refusal::TooManyPages);
    }
    // `Page    1 size:  595 x 842 pts (A4)`, one per page asked for: the crop box.
    let sizes: Vec<(f64, f64)> = own
        .iter()
        .filter(|line| line.starts_with("Page ") && line.contains(" size:"))
        .filter_map(|line| {
            let mut numbers = line
                .split(" size:")
                .nth(1)?
                .split_whitespace()
                .filter_map(|word| word.parse::<f64>().ok());
            Some((numbers.next()?, numbers.next()?))
        })
        .collect();
    if sizes.len() != pages {
        return Err(Refusal::NotPdf);
    }
    let fits = |side: f64| side.is_finite() && side > 0.0 && side <= limits.max_side_points;
    if sizes
        .iter()
        .any(|(width, height)| !fits(*width) || !fits(*height))
    {
        return Err(Refusal::PageTooLarge);
    }
    Ok(pages)
}

/// The drawn pages, in page order, one after another; refused when every one is blank, or when one is
/// larger than `page_cap`.
fn collect(directory: &Path, pages: usize, page_cap: usize) -> Result<Vec<u8>, Refusal> {
    let failed = |error: io::Error| {
        tracing::error!(%error, directory = %directory.display(), "the fax rasteriser could not read what poppler drew");
        Refusal::Failed
    };
    let mut names = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(failed)? {
        let name = entry
            .map_err(failed)?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with("page-") && name.ends_with(".pbm") {
            names.push(name);
        }
    }
    // pdftoppm pads every page number to the same width, so name order is page order.
    names.sort();
    if names.len() != pages {
        tracing::warn!(
            drawn = names.len(),
            pages,
            "poppler drew a different number of pages than it reported"
        );
        return Err(Refusal::NotPdf);
    }
    let mut out = Vec::new();
    let mut inked = false;
    for name in names {
        let file = std::fs::File::open(directory.join(&name)).map_err(failed)?;
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut io::Read::take(file, page_cap as u64 + 1), &mut bytes)
            .map_err(failed)?;
        if bytes.len() > page_cap {
            tracing::warn!(page = %name, "poppler drew a page larger than the limits allow");
            return Err(Refusal::PageTooLarge);
        }
        let image = pbm::parse_all(&bytes).map_err(|error| {
            tracing::error!(%error, page = %name, "poppler drew a page that does not parse");
            Refusal::Failed
        })?;
        inked |= image
            .iter()
            .any(|page| page.packed().iter().any(|byte| *byte != 0));
        out.extend_from_slice(&bytes);
    }
    if !inked {
        return Err(Refusal::Blank);
    }
    Ok(out)
}

/// What a tool printed, each stream cut at its cap.
struct Ran {
    status: ExitStatus,
    stdout: Vec<u8>,
    /// Whether all of stdout fitted under its cap.
    stdout_complete: bool,
    stderr: Vec<u8>,
}

/// Run `program` to completion before `deadline`, or kill it.
async fn run(program: &Path, arguments: &[&str], deadline: Instant) -> Result<Ran, Refusal> {
    let mut child = tokio::process::Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Dropped on the deadline, or with an abandoned request, the child is killed.
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            tracing::error!(%error, program = %program.display(), "the fax rasteriser could not run poppler");
            Refusal::Failed
        })?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let finished = async {
        let (stdout, stderr, status) = tokio::join!(
            read_capped(stdout, OUTPUT_CAP),
            read_capped(stderr, ERROR_CAP),
            child.wait()
        );
        let (stdout, stdout_complete) = stdout?;
        Ok::<_, io::Error>(Ran {
            status: status?,
            stdout,
            stdout_complete,
            stderr: stderr?.0,
        })
    };
    match tokio::time::timeout_at(deadline, finished).await {
        Ok(Ok(ran)) => Ok(ran),
        Ok(Err(error)) => {
            tracing::error!(%error, program = %program.display(), "the fax rasteriser lost track of poppler");
            Err(Refusal::Failed)
        }
        Err(_) => {
            tracing::warn!(program = %program.display(), "a document took too long to draw and was stopped");
            Err(Refusal::TimedOut)
        }
    }
}

/// Read `reader` to its end, keeping at most `cap` bytes and dropping the rest, so the writer is never
/// stalled and memory never grows past the cap. The flag says whether everything was kept.
pub async fn read_capped<R: AsyncRead + Unpin>(
    reader: Option<R>,
    cap: usize,
) -> io::Result<(Vec<u8>, bool)> {
    let mut kept = Vec::new();
    let mut complete = true;
    let Some(mut reader) = reader else {
        return Ok((kept, complete));
    };
    let mut buffer = [0_u8; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok((kept, complete));
        }
        let room = cap.saturating_sub(kept.len()).min(read);
        complete &= room == read;
        kept.extend_from_slice(&buffer[..room]);
    }
}

/// A directory for one document, readable by this user only, removed when dropped.
struct WorkDirectory {
    path: PathBuf,
}

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

impl WorkDirectory {
    fn create(parent: &Path) -> Result<Self, Refusal> {
        let number = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("fax-{}-{number}", std::process::id()));
        // Not `create_dir_all`: a directory already there is someone else's.
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|error| {
                tracing::error!(%error, directory = %path.display(), "the fax rasteriser could not make a work directory");
                Refusal::Failed
            })?;
        Ok(Self { path })
    }
}

impl Drop for WorkDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            tracing::error!(%error, directory = %self.path.display(), "the fax rasteriser could not remove a work directory");
        }
    }
}

/// Answer requests on `listener` until it fails.
pub async fn serve(listener: UnixListener, rasteriser: Rasteriser) -> io::Result<()> {
    let limits = rasteriser.limits;
    let rasteriser = Arc::new(rasteriser);
    let drawing = Arc::new(Semaphore::new(limits.concurrent));
    let connections = Arc::new(Semaphore::new(limits.connections));
    loop {
        // Past the connection limit, new connections wait in the socket's backlog.
        let place = connections
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| io::Error::other("the connection limit was closed"))?;
        let (stream, _) = listener.accept().await?;
        let (rasteriser, drawing) = (rasteriser.clone(), drawing.clone());
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let (rasteriser, drawing) = (rasteriser.clone(), drawing.clone());
                async move { Ok::<_, Infallible>(answer(request, &rasteriser, &drawing).await) }
            });
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits.header_wait)
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service);
            match tokio::time::timeout(limits.connection_lifetime(), connection).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::debug!(%error, "a fax rasteriser connection ended"),
                Err(_) => tracing::warn!(
                    "a fax rasteriser client did not take its answer in time; closed"
                ),
            }
            // Held until the answer has been written, or the connection outlived its lifetime.
            drop(place);
        });
    }
}

type Answer = hyper::Response<Full<Bytes>>;

async fn answer(
    request: hyper::Request<Incoming>,
    rasteriser: &Rasteriser,
    drawing: &Semaphore,
) -> Answer {
    if request.uri().path() != PATH {
        return plain(404, "not found");
    }
    if request.method() != hyper::Method::POST {
        return plain(405, "POST only");
    }
    let limits = &rasteriser.limits;
    let upload = Limited::new(request.into_body(), limits.max_bytes).collect();
    let body = match tokio::time::timeout(limits.deadline, upload).await {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(error)) if error.downcast_ref::<LengthLimitError>().is_some() => {
            return refused(Refusal::TooLarge);
        }
        Ok(Err(error)) => {
            tracing::debug!(%error, "a fax rasteriser request body did not arrive");
            return plain(400, "the body did not arrive");
        }
        Err(_) => return plain(408, "the body did not arrive in time"),
    };
    let Ok(Ok(_slot)) = tokio::time::timeout(limits.queue_wait, drawing.acquire()).await else {
        return refused(Refusal::Busy);
    };
    match rasteriser.draw(&body).await {
        Ok(pages) => hyper::Response::builder()
            .status(200)
            .header(hyper::header::CONTENT_TYPE, PBM_CONTENT_TYPE)
            .body(Full::new(Bytes::from(pages)))
            .unwrap_or_else(|_| plain(500, "")),
        Err(refusal) => {
            tracing::info!(refusal = refusal.token(), "a fax document was refused");
            refused(refusal)
        }
    }
}

fn refused(refusal: Refusal) -> Answer {
    let body = serde_json::json!({ "refusal": refusal.token() }).to_string();
    hyper::Response::builder()
        .status(refusal.status())
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap_or_else(|_| plain(500, ""))
}

fn plain(status: u16, text: &'static str) -> Answer {
    let mut response = hyper::Response::new(Full::new(Bytes::from_static(text.as_bytes())));
    *response.status_mut() =
        hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::INTERNAL_SERVER_ERROR);
    response
}

#[cfg(test)]
#[path = "rasteriser_server_tests.rs"]
mod tests;
