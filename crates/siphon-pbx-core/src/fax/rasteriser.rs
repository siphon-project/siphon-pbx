//! The fax rasteriser: an uploaded PDF drawn as pages to fax, out of process.
//!
//! Drawing a PDF means parsing a document someone uploaded, which is the riskiest thing a fax does. So it
//! happens in a sidecar, `siphon-pbx fax-rasteriser serve`, which runs poppler in a container with no
//! network, a read-only filesystem and no capabilities, and is reached only through a Unix socket on a
//! volume it shares with siphon-pbx. A document that crashes or hangs poppler takes down one request in
//! that container and nothing else.
//!
//! **The protocol** is one HTTP/1.1 request per document: `POST` [`PATH`] with the PDF as the body. The
//! answer is `200` with every page as a binary PBM (`image/x-portable-bitmap`), one after another, at
//! T.30 fine resolution (204 by 196 dpi) and the page's true size; or a refusal, a status with
//! `{"refusal": "<token>"}`, the token one of [`Refusal`]'s. [`rasterise`] is the client.
//!
//! Every limit is fixed here ([`Limits::DEFAULT`]), not configured: they bound what one request can cost,
//! and a deployment has no reason to choose different bounds.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;

use super::bitmap::Bitmap;
use super::pbm::{self, PbmError};

/// The one request path.
pub const PATH: &str = "/v1/rasterise";
/// The content type of a successful answer.
pub const PBM_CONTENT_TYPE: &str = "image/x-portable-bitmap";
/// The resolution pages are drawn at: T.30 fine.
pub const X_DPI: u32 = 204;
pub const Y_DPI: u32 = 196;

/// What one request may cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// The largest PDF accepted, in bytes.
    pub max_bytes: usize,
    /// The most pages a document may have.
    pub max_pages: usize,
    /// The longest side a page may have, in points. 1300 points (18 inches) takes A3 and every common
    /// paper size, and bounds one drawn page to about 1.6 MB.
    pub max_side_points: f64,
    /// How long one document may take to read and draw, from when it was received.
    pub deadline: Duration,
    /// How many documents are drawn at once; more wait for [`Limits::queue_wait`], then are refused busy.
    pub concurrent: usize,
    pub queue_wait: Duration,
    /// How many connections may be open at once, each carrying one request. With the body and answer
    /// caps, and [`Limits::connection_lifetime`], this bounds what slow or stalled clients can hold.
    pub connections: usize,
    /// How long a client has to send its request line and headers.
    pub header_wait: Duration,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        max_bytes: 20 * 1024 * 1024,
        max_pages: 50,
        max_side_points: 1300.0,
        deadline: Duration::from_secs(30),
        concurrent: 2,
        queue_wait: Duration::from_secs(10),
        connections: 4,
        header_wait: Duration::from_secs(10),
    };

    /// The longest one connection may stay open: its headers, its body (within the deadline), the wait
    /// for a drawing slot, the drawing, and as long again as the deadline to take the answer. A client
    /// that stops reading its answer loses its connection then, and the place it held is freed.
    pub fn connection_lifetime(&self) -> Duration {
        self.header_wait + self.deadline + self.queue_wait + self.deadline + self.deadline
    }

    /// The largest one drawn page can be, as PBM: a page at the largest side, with room for its header.
    pub fn max_page_bytes(&self) -> usize {
        let dots = |dpi: u32| (self.max_side_points / 72.0 * f64::from(dpi)).ceil() as usize + 1;
        dots(X_DPI).div_ceil(8) * dots(Y_DPI) + 64
    }

    /// The largest answer these limits allow: every page at the largest side, as PBM, with room for the
    /// headers.
    pub fn max_answer_bytes(&self) -> usize {
        self.max_page_bytes().saturating_mul(self.max_pages)
    }
}

/// Why a document was not drawn. The token is what crosses the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Larger than [`Limits::max_bytes`].
    TooLarge,
    /// Not a PDF, or one poppler cannot read.
    NotPdf,
    /// Needs a password to open.
    Encrypted,
    /// Opens, but its author has not allowed it to be printed, and faxing it is printing it elsewhere.
    PrintingNotAllowed,
    TooManyPages,
    /// A page with a side longer than [`Limits::max_side_points`].
    PageTooLarge,
    /// Every page drew blank, which in practice means it could not really be drawn (missing fonts or a
    /// broken content stream). One blank page among others is fine: documents have them.
    Blank,
    /// Took longer than [`Limits::deadline`]; the drawing was stopped.
    TimedOut,
    /// Too many documents already being drawn.
    Busy,
    /// The rasteriser itself failed (its log says why).
    Failed,
}

impl Refusal {
    pub const ALL: [Self; 10] = [
        Self::TooLarge,
        Self::NotPdf,
        Self::Encrypted,
        Self::PrintingNotAllowed,
        Self::TooManyPages,
        Self::PageTooLarge,
        Self::Blank,
        Self::TimedOut,
        Self::Busy,
        Self::Failed,
    ];

    pub fn token(self) -> &'static str {
        match self {
            Self::TooLarge => "too-large",
            Self::NotPdf => "not-pdf",
            Self::Encrypted => "encrypted",
            Self::PrintingNotAllowed => "printing-not-allowed",
            Self::TooManyPages => "too-many-pages",
            Self::PageTooLarge => "page-too-large",
            Self::Blank => "blank",
            Self::TimedOut => "timed-out",
            Self::Busy => "busy",
            Self::Failed => "failed",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|refusal| refusal.token() == token)
    }

    /// The HTTP status a refusal is answered with: the document's fault, the size's, or ours.
    pub fn status(self) -> u16 {
        match self {
            Self::TooLarge => 413,
            Self::Busy => 503,
            Self::Failed => 500,
            Self::NotPdf
            | Self::Encrypted
            | Self::PrintingNotAllowed
            | Self::TooManyPages
            | Self::PageTooLarge
            | Self::Blank
            | Self::TimedOut => 422,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let limits = Limits::DEFAULT;
        match self {
            Self::TooLarge => write!(
                formatter,
                "the document is larger than {} MiB",
                limits.max_bytes / (1024 * 1024)
            ),
            Self::NotPdf => formatter.write_str("the document is not a PDF that can be read"),
            Self::Encrypted => formatter.write_str("the document needs a password to open"),
            Self::PrintingNotAllowed => {
                formatter.write_str("the document does not allow printing, and a fax prints it")
            }
            Self::TooManyPages => write!(
                formatter,
                "the document has more than {} pages",
                limits.max_pages
            ),
            Self::PageTooLarge => write!(
                formatter,
                "a page is larger than {} points on a side",
                limits.max_side_points
            ),
            Self::Blank => formatter.write_str(
                "every page came out blank: the document's fonts or content could not be drawn",
            ),
            Self::TimedOut => write!(
                formatter,
                "the document took longer than {} seconds to draw",
                limits.deadline.as_secs()
            ),
            Self::Busy => formatter.write_str("too many documents are being drawn; try again"),
            Self::Failed => formatter.write_str("the rasteriser failed"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RasteriseError {
    /// The rasteriser drew nothing, for this reason.
    Refused(Refusal),
    /// The rasteriser could not be reached, or did not answer in time.
    Unavailable(String),
    /// It answered something that is not this protocol.
    Protocol(String),
    /// It answered `200` with images that do not parse.
    Image(PbmError),
}

impl fmt::Display for RasteriseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => write!(formatter, "{refusal}"),
            Self::Unavailable(why) => write!(formatter, "the fax rasteriser is unavailable: {why}"),
            Self::Protocol(why) => write!(formatter, "the fax rasteriser answered wrongly: {why}"),
            Self::Image(error) => write!(formatter, "the fax rasteriser sent a bad page: {error}"),
        }
    }
}

impl std::error::Error for RasteriseError {}

/// How long beyond the drawing deadline the client waits: the queue and moving the bytes.
const CLIENT_SLACK: Duration = Duration::from_secs(15);

/// Draw `pdf` through the rasteriser listening on `socket`.
pub async fn rasterise(socket: &Path, pdf: &[u8]) -> Result<Vec<Bitmap>, RasteriseError> {
    rasterise_with(socket, pdf, &Limits::DEFAULT).await
}

/// [`rasterise`] against `limits`, which must be the rasteriser's own: they bound what is sent, how
/// long the answer is waited for and how large it may be.
pub async fn rasterise_with(
    socket: &Path,
    pdf: &[u8],
    limits: &Limits,
) -> Result<Vec<Bitmap>, RasteriseError> {
    if pdf.len() > limits.max_bytes {
        // Refused here, without sending 20 MiB to be told so.
        return Err(RasteriseError::Refused(Refusal::TooLarge));
    }
    let wait = limits.deadline + limits.queue_wait + CLIENT_SLACK;
    tokio::time::timeout(wait, exchange(socket, pdf, limits))
        .await
        .map_err(|_| {
            RasteriseError::Unavailable(format!("no answer in {} seconds", wait.as_secs()))
        })?
}

async fn exchange(
    socket: &Path,
    pdf: &[u8],
    limits: &Limits,
) -> Result<Vec<Bitmap>, RasteriseError> {
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|error| RasteriseError::Unavailable(format!("{}: {error}", socket.display())))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| RasteriseError::Unavailable(error.to_string()))?;
    let driving = tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!(%error, "a fax rasteriser connection ended");
        }
    });
    let outcome = async {
        let request = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(PATH)
            .header(hyper::header::HOST, "fax-rasteriser")
            .header(hyper::header::CONTENT_TYPE, "application/pdf")
            .body(Full::new(Bytes::copy_from_slice(pdf)))
            .map_err(|error| RasteriseError::Protocol(error.to_string()))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|error| RasteriseError::Unavailable(error.to_string()))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = Limited::new(response.into_body(), limits.max_answer_bytes())
            .collect()
            .await
            .map_err(|error| RasteriseError::Protocol(format!("reading the answer: {error}")))?
            .to_bytes();
        answer(status, &content_type, &body, limits)
    }
    .await;
    drop(sender);
    driving.abort();
    outcome
}

/// What an answer means: pages on `200`, otherwise the refusal it names.
fn answer(
    status: u16,
    content_type: &str,
    body: &[u8],
    limits: &Limits,
) -> Result<Vec<Bitmap>, RasteriseError> {
    if status == 200 {
        if content_type != PBM_CONTENT_TYPE {
            return Err(RasteriseError::Protocol(format!(
                "200 with content type {content_type:?}"
            )));
        }
        let pages = pbm::parse_all(body).map_err(RasteriseError::Image)?;
        if pages.len() > limits.max_pages {
            return Err(RasteriseError::Protocol(format!("{} pages", pages.len())));
        }
        return Ok(pages);
    }
    #[derive(serde::Deserialize)]
    struct Refused {
        refusal: String,
    }
    let refusal = serde_json::from_slice::<Refused>(body)
        .ok()
        .and_then(|refused| Refusal::from_token(&refused.refusal))
        .filter(|refusal| refusal.status() == status)
        .ok_or_else(|| {
            RasteriseError::Protocol(format!("status {status} without a known refusal"))
        })?;
    Err(RasteriseError::Refused(refusal))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn every_refusal_token_reads_back_as_itself() {
        for refusal in Refusal::ALL {
            assert_eq!(Refusal::from_token(refusal.token()), Some(refusal));
        }
        assert_eq!(Refusal::from_token("no-such-refusal"), None);
    }

    #[test]
    fn a_refusal_answer_names_its_refusal() {
        let limits = Limits::DEFAULT;
        assert_eq!(
            answer(
                422,
                "application/json",
                br#"{"refusal":"encrypted"}"#,
                &limits
            ),
            Err(RasteriseError::Refused(Refusal::Encrypted))
        );
        // A status that does not belong to the token, or a token nobody knows, is not this protocol.
        assert!(matches!(
            answer(
                500,
                "application/json",
                br#"{"refusal":"encrypted"}"#,
                &limits
            ),
            Err(RasteriseError::Protocol(_))
        ));
        assert!(matches!(
            answer(422, "application/json", br#"{"refusal":"tired"}"#, &limits),
            Err(RasteriseError::Protocol(_))
        ));
        assert!(matches!(
            answer(404, "text/plain", b"not found", &limits),
            Err(RasteriseError::Protocol(_))
        ));
    }

    #[test]
    fn a_page_answer_is_parsed_and_must_say_it_is_pbm() {
        let limits = Limits::DEFAULT;
        let body = b"P4\n8 1\n\xF0";
        let pages = answer(200, PBM_CONTENT_TYPE, body, &limits).unwrap();
        assert_eq!(pages[0].packed(), [0xF0]);
        assert!(matches!(
            answer(200, "application/octet-stream", body, &limits),
            Err(RasteriseError::Protocol(_))
        ));
        assert!(matches!(
            answer(200, PBM_CONTENT_TYPE, b"P4\n8 2\n\xF0", &limits),
            Err(RasteriseError::Image(PbmError::Truncated))
        ));
    }

    #[test]
    fn more_pages_than_the_limit_is_not_this_protocol() {
        let limits = Limits {
            max_pages: 1,
            ..Limits::DEFAULT
        };
        let two = b"P4\n8 1\n\xF0P4\n8 1\n\x0F";
        assert!(matches!(
            answer(200, PBM_CONTENT_TYPE, two, &limits),
            Err(RasteriseError::Protocol(_))
        ));
        assert!(answer(200, PBM_CONTENT_TYPE, &two[..8], &limits).is_ok());
    }

    #[test]
    fn the_answer_ceiling_holds_the_largest_document_the_limits_allow() {
        let limits = Limits::DEFAULT;
        // 1300 points at 204 x 196 dpi is 3684 x 3539 dots: 461 bytes a row.
        let page = 461 * 3539;
        assert!(limits.max_answer_bytes() >= page * limits.max_pages);
        assert!(limits.max_answer_bytes() < 2 * page * limits.max_pages);
        assert!(limits.max_page_bytes() >= page && limits.max_page_bytes() < page + 1024);
    }

    #[tokio::test]
    async fn a_document_over_the_size_limit_is_refused_without_connecting() {
        let pdf = vec![0_u8; Limits::DEFAULT.max_bytes + 1];
        // The socket does not exist: a refusal rather than Unavailable shows nothing was attempted.
        assert_eq!(
            rasterise(Path::new("/nonexistent/fax-rasteriser.socket"), &pdf).await,
            Err(RasteriseError::Refused(Refusal::TooLarge))
        );
        assert!(matches!(
            rasterise(Path::new("/nonexistent/fax-rasteriser.socket"), b"%PDF-1.4").await,
            Err(RasteriseError::Unavailable(_))
        ));
    }
}
