//! The deployment's brand: what its pages call the product, the colours and mark they show, and the
//! product string siphon-sip carries on the wire.
//!
//! One brand per deployment, set by an operator at runtime. It is a single row; while there is none the
//! stock brand applies, and the stock brand is today's look exactly, so a deployment nobody branded is
//! unchanged.
//!
//! Everything an operator gives is checked here before it is stored, because each value ends up somewhere
//! that trusts it:
//!
//! - the product name goes into every page's `<title>` (escaped when it is written there, but it must
//!   still be a name: no control characters, at most [`MAX_PRODUCT_NAME_CHARS`]);
//! - the colours go into an inline style, so they are strictly `#rrggbb`, and the accent is the
//!   background of the primary button's white text, so it must reach WCAG's 4.5:1 against white;
//! - the dark theme's accent, when one is given, is both the dark text's ground on the primary button and
//!   the colour of links on the dark surfaces, so it must reach 4.5:1 against each of them. While none is
//!   given the stylesheet derives one from the accent (mixed with 65% white in OKLab), which reaches that
//!   for every accent this module takes;
//! - the SIP product string goes into `Server` and `User-Agent`, so it follows RFC 3261's `server-val`
//!   grammar and must not carry a scanner signature siphon-sip drops requests on;
//! - the mark is served to browsers, so its type is read from its own bytes, never from what the client
//!   said it was, and only PNG, WebP and SVG are taken.

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::password::to_hex;
use crate::siphon_sip;

/// What the stock brand calls the product.
pub const DEFAULT_PRODUCT_NAME: &str = "SIPhon PBX";
/// The stock accent: the primary button, links and selection (`--accent` in the stylesheet).
pub const DEFAULT_ACCENT: &str = "#4f46e5";
/// Where the stock brand's gradient (`--tube`) starts.
pub const DEFAULT_GRADIENT_START: &str = "#0ea5e9";
/// Where the stock brand's gradient ends.
pub const DEFAULT_GRADIENT_END: &str = "#6366f1";
/// What the stock brand calls itself on the wire.
pub const DEFAULT_SIP_PRODUCT: &str = siphon_sip::PRODUCT;

/// The longest product name, in characters.
pub const MAX_PRODUCT_NAME_CHARS: usize = 40;
/// The longest SIP product string, in characters: room for a few products and a comment, short enough
/// that it never dominates a header.
pub const MAX_SIP_PRODUCT_CHARS: usize = 128;
/// The largest mark, in bytes.
pub const MAX_MARK_BYTES: usize = 256 * 1024;
/// The contrast white text must reach on the accent: WCAG 2 level AA for normal text.
pub const MINIMUM_ACCENT_CONTRAST: f64 = 4.5;
/// The dark theme's text on the accent (`--on-accent` there), which a dark accent must carry.
pub const DARK_ON_ACCENT: &str = "#0a0f1e";
/// The dark theme's ground and surfaces (`--bg`, `--surface`, `--surface-2`), which a dark accent is read
/// on as link text.
pub const DARK_GROUNDS: [&str; 3] = ["#0a0f1e", "#111a2e", "#16203a"];

/// Why a brand was refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BrandError {
    #[error("the product name is empty")]
    ProductNameEmpty,
    #[error(
        "the product name is longer than {} characters",
        MAX_PRODUCT_NAME_CHARS
    )]
    ProductNameTooLong,
    #[error("the product name contains a control character")]
    ProductNameControlCharacter,
    #[error("the {field} colour {value:?} is not a colour written as #rrggbb")]
    NotAColour { field: &'static str, value: String },
    #[error(
        "white text on the accent {accent} reaches only {ratio:.2}:1, and it needs {}:1 to be readable on the primary button; choose a darker accent",
        MINIMUM_ACCENT_CONTRAST
    )]
    AccentTooLight { accent: String, ratio: f64 },
    #[error(
        "the dark accent {accent} reaches only {ratio:.2}:1 against the dark theme's text and surfaces, and it needs {}:1 to be read on them; choose a lighter dark accent, or leave it empty to derive one",
        MINIMUM_ACCENT_CONTRAST
    )]
    DarkAccentUnreadable { accent: String, ratio: f64 },
    #[error("the SIP product is empty")]
    SipProductEmpty,
    #[error("the SIP product is longer than {} characters", MAX_SIP_PRODUCT_CHARS)]
    SipProductTooLong,
    #[error(
        "the SIP product is not a product list as SIP writes one (such as `Example-PBX/2.1 (office)`): {0}"
    )]
    SipProductGrammar(&'static str),
    #[error(
        "the SIP product contains {0:?}, which is the signature of a SIP scanner: requests carrying it are dropped"
    )]
    SipProductScannerSignature(&'static str),
    #[error("the mark is empty")]
    MarkEmpty,
    #[error("the mark is larger than {} KiB", MAX_MARK_BYTES / 1024)]
    MarkTooLarge,
    #[error("the mark is not a PNG, WebP or SVG image")]
    MarkNotAnImage,
}

impl From<BrandError> for Error {
    fn from(error: BrandError) -> Self {
        Error::Invalid(error.to_string())
    }
}

/// A colour written as `#rrggbb`, in lower case. The only way to make one is [`Colour::parse`], so a
/// colour can be written into a style sheet as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Colour(String);

impl Colour {
    /// `value` as a colour: `#` and exactly six hex digits, either case.
    pub fn parse(value: &str) -> Option<Self> {
        let digits = value.strip_prefix('#')?;
        (digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| Self(format!("#{}", digits.to_ascii_lowercase())))
    }

    /// The colour as `#rrggbb`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn channels(&self) -> [u8; 3] {
        let channel = |at: usize| {
            self.0
                .get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .unwrap_or(0)
        };
        [channel(1), channel(3), channel(5)]
    }

    /// The relative luminance WCAG 2 defines: each sRGB channel linearised, then weighted.
    pub fn relative_luminance(&self) -> f64 {
        let [red, green, blue] = self.channels().map(|channel| {
            let value = f64::from(channel) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    }

    /// The WCAG 2 contrast ratio of white text on this colour, from 1 to 21.
    pub fn contrast_with_white(&self) -> f64 {
        1.05 / (self.relative_luminance() + 0.05)
    }

    /// The WCAG 2 contrast ratio of this colour and `other`, either on the other, from 1 to 21.
    pub fn contrast_with(&self, other: &Colour) -> f64 {
        let (first, second) = (self.relative_luminance(), other.relative_luminance());
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }
}

impl TryFrom<String> for Colour {
    type Error = String;

    fn try_from(value: String) -> std::result::Result<Self, String> {
        Self::parse(&value).ok_or_else(|| format!("{value:?} is not a colour written as #rrggbb"))
    }
}

impl From<Colour> for String {
    fn from(colour: Colour) -> Self {
        colour.0
    }
}

/// What an operator sets: everything about the brand but its mark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrandSettings {
    /// What the pages call the product: the wordmark, the page title.
    pub product_name: String,
    /// The primary button, links and selection.
    pub accent: String,
    /// The same in the dark theme, or `None` (or empty) to derive it from `accent`.
    #[serde(default)]
    pub accent_dark: Option<String>,
    /// The gradient of the logo tile and the brand's lines.
    pub gradient_start: String,
    pub gradient_end: String,
    /// What siphon-sip calls itself in `Server` and `User-Agent`.
    pub sip_product: String,
    /// Whether an organisation's pages show which release is running.
    pub show_release: bool,
}

impl BrandSettings {
    /// The stock brand.
    pub fn stock() -> Self {
        Self {
            product_name: DEFAULT_PRODUCT_NAME.to_owned(),
            accent: DEFAULT_ACCENT.to_owned(),
            accent_dark: None,
            gradient_start: DEFAULT_GRADIENT_START.to_owned(),
            gradient_end: DEFAULT_GRADIENT_END.to_owned(),
            sip_product: DEFAULT_SIP_PRODUCT.to_owned(),
            show_release: true,
        }
    }
}

/// Brand settings that passed every check, ready to store.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedSettings {
    pub product_name: String,
    pub accent: Colour,
    pub accent_dark: Option<Colour>,
    pub gradient_start: Colour,
    pub gradient_end: Colour,
    pub sip_product: String,
    pub show_release: bool,
}

/// Check every setting, in the order a form shows them; the first one wrong is the answer.
pub fn check(settings: &BrandSettings) -> std::result::Result<CheckedSettings, BrandError> {
    Ok(CheckedSettings {
        product_name: check_product_name(&settings.product_name)?,
        accent: check_accent(&settings.accent)?,
        accent_dark: check_accent_dark(settings.accent_dark.as_deref())?,
        gradient_start: check_colour("gradient start", &settings.gradient_start)?,
        gradient_end: check_colour("gradient end", &settings.gradient_end)?,
        sip_product: check_sip_product(&settings.sip_product)?,
        show_release: settings.show_release,
    })
}

/// The product name, trimmed.
pub fn check_product_name(value: &str) -> std::result::Result<String, BrandError> {
    let name = value.trim();
    if name.is_empty() {
        return Err(BrandError::ProductNameEmpty);
    }
    if name.chars().count() > MAX_PRODUCT_NAME_CHARS {
        return Err(BrandError::ProductNameTooLong);
    }
    if name.chars().any(char::is_control) {
        return Err(BrandError::ProductNameControlCharacter);
    }
    Ok(name.to_owned())
}

/// A colour named `field` in the error.
pub fn check_colour(field: &'static str, value: &str) -> std::result::Result<Colour, BrandError> {
    Colour::parse(value.trim()).ok_or_else(|| BrandError::NotAColour {
        field,
        value: value.to_owned(),
    })
}

/// The accent: a colour white text on it can be read on.
pub fn check_accent(value: &str) -> std::result::Result<Colour, BrandError> {
    let accent = check_colour("accent", value)?;
    let ratio = accent.contrast_with_white();
    if ratio < MINIMUM_ACCENT_CONTRAST {
        return Err(BrandError::AccentTooLight {
            accent: accent.as_str().to_owned(),
            ratio,
        });
    }
    Ok(accent)
}

/// The dark theme's accent: `None` for none given (absent, or nothing but spaces), so the stylesheet derives
/// one; otherwise a colour that reaches [`MINIMUM_ACCENT_CONTRAST`] against the dark theme's text on the
/// accent and against each of its grounds, where it is read as link text.
pub fn check_accent_dark(value: Option<&str>) -> std::result::Result<Option<Colour>, BrandError> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    let accent = check_colour("dark accent", value)?;
    let ratio = std::iter::once(DARK_ON_ACCENT)
        .chain(DARK_GROUNDS)
        .filter_map(Colour::parse)
        .map(|other| accent.contrast_with(&other))
        .fold(f64::INFINITY, f64::min);
    if ratio < MINIMUM_ACCENT_CONTRAST {
        return Err(BrandError::DarkAccentUnreadable {
            accent: accent.as_str().to_owned(),
            ratio,
        });
    }
    Ok(Some(accent))
}

/// The SIP product string, trimmed: RFC 3261's `server-val *(LWS server-val)`, where a `server-val` is a
/// `product` (`token ["/" token]`) or a parenthesised `comment`, and the values are separated by spaces.
///
/// A subset of the grammar, deliberately: no whitespace around the slash and no line folding or tabs, since
/// a header siphon-sip writes has no reason to need them. Then the scanner signatures siphon-sip drops
/// requests on, compared as siphon-sip compares them: a case-insensitive substring.
pub fn check_sip_product(value: &str) -> std::result::Result<String, BrandError> {
    let product = value.trim();
    if product.is_empty() {
        return Err(BrandError::SipProductEmpty);
    }
    if product.chars().count() > MAX_SIP_PRODUCT_CHARS {
        return Err(BrandError::SipProductTooLong);
    }
    server_values(product).map_err(BrandError::SipProductGrammar)?;
    let lowered = product.to_lowercase();
    if let Some(signature) = siphon_sip::SCANNER_USER_AGENTS
        .iter()
        .find(|signature| lowered.contains(&signature.to_lowercase()))
    {
        return Err(BrandError::SipProductScannerSignature(signature));
    }
    Ok(product.to_owned())
}

/// Whether `character` may appear in an RFC 3261 `token`.
fn is_token_character(character: char) -> bool {
    character.is_ascii_alphanumeric()
        || matches!(
            character,
            '-' | '.' | '!' | '%' | '*' | '_' | '+' | '`' | '\'' | '~'
        )
}

/// Parse `server-val *(SP server-val)`, saying what is wrong when it does not parse.
fn server_values(text: &str) -> std::result::Result<(), &'static str> {
    let mut rest = text;
    loop {
        rest = if rest.starts_with('(') {
            comment(rest)?
        } else {
            product(rest)?
        };
        if rest.is_empty() {
            return Ok(());
        }
        let separated = rest.trim_start_matches(' ');
        if separated.len() == rest.len() {
            return Err("products and comments are separated by a space");
        }
        if separated.is_empty() {
            return Ok(());
        }
        rest = separated;
    }
}

/// `token ["/" token]`; what follows it.
fn product(text: &str) -> std::result::Result<&str, &'static str> {
    let rest = token(text)
        .ok_or("a product is letters, digits and - . ! % * _ + ` ' ~, with an optional /version")?;
    match rest.strip_prefix('/') {
        Some(version) => {
            token(version).ok_or("a version after / is letters, digits and - . ! % * _ + ` ' ~")
        }
        None => Ok(rest),
    }
}

/// One or more token characters; what follows them.
fn token(text: &str) -> Option<&str> {
    let end = text
        .char_indices()
        .find(|(_, character)| !is_token_character(*character))
        .map_or(text.len(), |(at, _)| at);
    (end > 0).then(|| &text[end..])
}

/// `"(" *(ctext / quoted-pair / comment) ")"`, nested comments included; what follows it.
fn comment(text: &str) -> std::result::Result<&str, &'static str> {
    let mut depth = 0usize;
    let mut characters = text.char_indices();
    while let Some((at, character)) = characters.next() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(&text[at + 1..]);
                }
            }
            '\\' => match characters.next() {
                Some((_, quoted)) if quoted.is_ascii() && !quoted.is_ascii_control() => {}
                _ => return Err("a backslash in a comment quotes one printable character"),
            },
            _ if character.is_control() => {
                return Err("a comment contains a control character");
            }
            _ => {}
        }
    }
    Err("a comment opened with ( is not closed with )")
}

/// The image types a mark may be, read from its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MarkType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/svg+xml")]
    Svg,
}

impl MarkType {
    /// The media type it is served as.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Svg => "image/svg+xml",
        }
    }

    fn from_content_type(value: &str) -> Option<Self> {
        [Self::Png, Self::Webp, Self::Svg]
            .into_iter()
            .find(|kind| kind.content_type() == value)
    }
}

/// The PNG signature (ISO/IEC 15948 §5.2).
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// What image `bytes` are, from the bytes alone: a PNG by its signature, a WebP by its RIFF header, an SVG
/// by beginning, after an optional byte order mark, whitespace and XML declaration, with an `<svg` element.
/// Anything else is refused, an HTML page named `.svg` among it; the content type a client sent is never
/// asked.
pub fn sniff_mark(bytes: &[u8]) -> std::result::Result<MarkType, BrandError> {
    if bytes.is_empty() {
        return Err(BrandError::MarkEmpty);
    }
    if bytes.len() > MAX_MARK_BYTES {
        return Err(BrandError::MarkTooLarge);
    }
    if bytes.starts_with(PNG_SIGNATURE) {
        return Ok(MarkType::Png);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Ok(MarkType::Webp);
    }
    if is_svg(bytes) {
        return Ok(MarkType::Svg);
    }
    Err(BrandError::MarkNotAnImage)
}

fn is_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text).trim_start();
    if let Some(declaration) = rest.strip_prefix("<?xml") {
        let Some(end) = declaration.find("?>") else {
            return false;
        };
        rest = declaration[end + 2..].trim_start();
    }
    rest.strip_prefix("<svg").is_some_and(|after| {
        after
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_whitespace() || next == '>' || next == '/')
    })
}

/// What is known about a stored mark without reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MarkSummary {
    pub content_type: MarkType,
    /// The SHA-256 of its bytes, in lower-case hex: its entity tag.
    pub sha256: String,
    pub bytes: i64,
}

/// A stored mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub content_type: MarkType,
    pub sha256: String,
    pub data: Vec<u8>,
}

impl Mark {
    /// A strong HTTP entity tag for these bytes: the digest, quoted (RFC 9110 §8.8.3).
    pub fn entity_tag(&self) -> String {
        format!("\"{}\"", self.sha256)
    }
}

/// The deployment's brand, as an operator sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Brand {
    pub product_name: String,
    pub accent: Colour,
    /// The dark theme's accent, or `None` to derive it from `accent`.
    pub accent_dark: Option<Colour>,
    pub gradient_start: Colour,
    pub gradient_end: Colour,
    pub sip_product: String,
    pub show_release: bool,
    /// The logo tile and favicon, or `None` for the stock one.
    pub mark: Option<MarkSummary>,
    /// Counts every change, 0 for a brand never set; a page asks for the mark by it.
    pub revision: i64,
}

impl Brand {
    /// The stock brand, which applies while no operator has set one.
    pub fn stock() -> Self {
        Self {
            product_name: DEFAULT_PRODUCT_NAME.to_owned(),
            accent: Colour(DEFAULT_ACCENT.to_owned()),
            accent_dark: None,
            gradient_start: Colour(DEFAULT_GRADIENT_START.to_owned()),
            gradient_end: Colour(DEFAULT_GRADIENT_END.to_owned()),
            sip_product: DEFAULT_SIP_PRODUCT.to_owned(),
            show_release: true,
            mark: None,
            revision: 0,
        }
    }

    /// What any page of an operator's or an organisation's site may know before anyone signs in.
    pub fn public(&self) -> PublicBrand {
        PublicBrand {
            product_name: self.product_name.clone(),
            accent: self.accent.clone(),
            accent_dark: self.accent_dark.clone(),
            gradient_start: self.gradient_start.clone(),
            gradient_end: self.gradient_end.clone(),
            has_mark: self.mark.is_some(),
            revision: self.revision,
            show_release: self.show_release,
        }
    }
}

/// The brand as the status every page reads shows it: no SIP product, and of the mark only whether there
/// is one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PublicBrand {
    pub product_name: String,
    pub accent: Colour,
    pub accent_dark: Option<Colour>,
    pub gradient_start: Colour,
    pub gradient_end: Colour,
    pub has_mark: bool,
    pub revision: i64,
    pub show_release: bool,
}

const COLUMNS: &str =
    "product_name, accent, gradient_start, gradient_end, sip_product, show_release,
    mark_content_type, mark_sha256, octet_length(mark)::bigint, revision, accent_dark";

fn stored_colour(value: String) -> Result<Colour> {
    Colour::parse(&value).ok_or_else(|| Error::Corrupt {
        what: "brand colour",
        reason: format!("{value:?} is not #rrggbb"),
    })
}

fn from_row(row: &tokio_postgres::Row) -> Result<Brand> {
    let content_type: Option<String> = row.get(6);
    let sha256: Option<String> = row.get(7);
    let bytes: Option<i64> = row.get(8);
    let mark = match (content_type, sha256, bytes) {
        (Some(content_type), Some(sha256), Some(bytes)) => Some(MarkSummary {
            content_type: MarkType::from_content_type(&content_type).ok_or_else(|| {
                Error::Corrupt {
                    what: "brand mark",
                    reason: format!("unknown content type {content_type:?}"),
                }
            })?,
            sha256,
            bytes,
        }),
        _ => None,
    };
    Ok(Brand {
        product_name: row.get(0),
        accent: stored_colour(row.get(1))?,
        accent_dark: row
            .get::<_, Option<String>>(10)
            .map(stored_colour)
            .transpose()?,
        gradient_start: stored_colour(row.get(2))?,
        gradient_end: stored_colour(row.get(3))?,
        sip_product: row.get(4),
        show_release: row.get(5),
        mark,
        revision: row.get(9),
    })
}

/// The brand as `client` reads it, so a caller already holding a connection or a transaction reads it
/// there rather than taking a second connection.
pub(crate) async fn fetch(client: &impl GenericClient) -> Result<Brand> {
    client
        .query_opt(&format!("SELECT {COLUMNS} FROM branding"), &[])
        .await?
        .as_ref()
        .map_or_else(|| Ok(Brand::stock()), from_row)
}

/// The deployment's brand: the stored one, or the stock one while none is stored.
pub async fn get(database: &Database) -> Result<Brand> {
    let connection = database.get().await?;
    fetch(&*connection).await
}

/// The stored mark, or `None` while the stock one applies.
pub async fn mark(database: &Database) -> Result<Option<Mark>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT mark_content_type, mark_sha256, mark FROM branding WHERE mark IS NOT NULL",
            &[],
        )
        .await?
    else {
        return Ok(None);
    };
    let content_type: String = row.get(0);
    Ok(Some(Mark {
        content_type: MarkType::from_content_type(&content_type).ok_or_else(|| Error::Corrupt {
            what: "brand mark",
            reason: format!("unknown content type {content_type:?}"),
        })?,
        sha256: row.get(1),
        data: row.get(2),
    }))
}

/// Make sure the one row exists, holding the stock brand if it did not, so every write below is an update
/// of it. Two first writes racing both find it there afterwards.
async fn ensure_row(client: &impl GenericClient) -> Result<()> {
    let stock = BrandSettings::stock();
    client
        .execute(
            "INSERT INTO branding
                 (product_name, accent, gradient_start, gradient_end, sip_product, show_release)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (id) DO NOTHING",
            &[
                &stock.product_name,
                &stock.accent,
                &stock.gradient_start,
                &stock.gradient_end,
                &stock.sip_product,
                &stock.show_release,
            ],
        )
        .await?;
    Ok(())
}

/// Set the brand's name, colours, SIP product and whether the release shows. The mark is left as it is.
pub async fn save(
    database: &Database,
    by: &SessionOperator,
    settings: &BrandSettings,
) -> Result<Brand> {
    let checked = check(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_row(&transaction).await?;
    let row = transaction
        .query_one(
            &format!(
                "UPDATE branding SET product_name = $1, accent = $2, gradient_start = $3,
                     gradient_end = $4, sip_product = $5, show_release = $6, accent_dark = $7,
                     revision = revision + 1, updated_at = now()
                 RETURNING {COLUMNS}"
            ),
            &[
                &checked.product_name,
                &checked.accent.as_str(),
                &checked.gradient_start.as_str(),
                &checked.gradient_end.as_str(),
                &checked.sip_product,
                &checked.show_release,
                &checked.accent_dark.as_ref().map(Colour::as_str),
            ],
        )
        .await?;
    let brand = from_row(&row)?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "branding.set",
        &brand.product_name,
    )
    .await?;
    transaction.commit().await?;
    Ok(brand)
}

/// Set the mark, whatever type the client said it was: the type is read from `bytes`.
pub async fn set_mark(database: &Database, by: &SessionOperator, bytes: &[u8]) -> Result<Brand> {
    let kind = sniff_mark(bytes)?;
    let sha256 = to_hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref());
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_row(&transaction).await?;
    let row = transaction
        .query_one(
            &format!(
                "UPDATE branding SET mark = $1, mark_content_type = $2, mark_sha256 = $3,
                     revision = revision + 1, updated_at = now()
                 RETURNING {COLUMNS}"
            ),
            &[&bytes, &kind.content_type(), &sha256],
        )
        .await?;
    let brand = from_row(&row)?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "branding.mark_set",
        kind.content_type(),
    )
    .await?;
    transaction.commit().await?;
    Ok(brand)
}

/// Go back to the stock mark. Clearing a mark that is not set changes nothing and records nothing.
pub async fn clear_mark(database: &Database, by: &SessionOperator) -> Result<Brand> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let cleared = transaction
        .query_opt(
            &format!(
                "UPDATE branding SET mark = NULL, mark_content_type = NULL, mark_sha256 = NULL,
                     revision = revision + 1, updated_at = now()
                 WHERE mark IS NOT NULL
                 RETURNING {COLUMNS}"
            ),
            &[],
        )
        .await?;
    let brand = match cleared {
        Some(row) => {
            audit::record(
                &transaction,
                None,
                Actor::Operator(by),
                "branding.mark_removed",
                "mark",
            )
            .await?;
            from_row(&row)?
        }
        None => fetch(&transaction).await?,
    };
    transaction.commit().await?;
    Ok(brand)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colour(value: &str) -> Colour {
        Colour::parse(value).unwrap_or_else(|| panic!("{value} is a colour"))
    }

    fn rounded(ratio: f64) -> f64 {
        (ratio * 100.0).round() / 100.0
    }

    #[test]
    fn the_stock_brand_is_todays_look_as_the_stylesheet_and_page_write_it() {
        // The sources the UI is built from, read here as text, so the stock brand cannot drift from them.
        let stylesheet = include_str!("../../../web/src/styles/app.css");
        let root = stylesheet
            .split(":root {")
            .nth(1)
            .and_then(|block| block.split('}').next())
            .unwrap_or_else(|| panic!("app.css has a :root block"));
        assert!(
            root.contains(&format!("--brand-accent: {DEFAULT_ACCENT};")),
            "{root}"
        );
        assert!(
            root.contains(&format!("--tube-start: {DEFAULT_GRADIENT_START};")),
            "{root}"
        );
        assert!(
            root.contains(&format!("--tube-end: {DEFAULT_GRADIENT_END};")),
            "{root}"
        );
        // The tube is built from those two, in the block that derives every brand colour, so it is the
        // stock gradient exactly when they are.
        let derived = stylesheet
            .split(":root,\n[data-theme] {")
            .nth(1)
            .and_then(|block| block.split('}').next())
            .unwrap_or_else(|| {
                panic!("app.css derives the brand colours under :root and every themed element")
            });
        assert!(
            derived
                .contains("--tube: linear-gradient(120deg, var(--tube-start), var(--tube-end));"),
            "{derived}"
        );
        // The web app's own stock brand, which it shows before and unless the status says otherwise.
        let web = include_str!("../../../web/src/brand.ts");
        for field in [
            format!("product_name: \"{DEFAULT_PRODUCT_NAME}\","),
            format!("accent: \"{DEFAULT_ACCENT}\","),
            format!("gradient_start: \"{DEFAULT_GRADIENT_START}\","),
            format!("gradient_end: \"{DEFAULT_GRADIENT_END}\","),
        ] {
            assert!(web.contains(&field), "web/src/brand.ts lacks {field}");
        }
        let page = include_str!("../../../web/index.html");
        assert!(page.contains(&format!("<title>{DEFAULT_PRODUCT_NAME}</title>")));
        assert_eq!(DEFAULT_SIP_PRODUCT, siphon_sip::PRODUCT);
        // And the stock brand passes its own checks.
        let stock = BrandSettings::stock();
        let checked = check(&stock).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(checked.product_name, DEFAULT_PRODUCT_NAME);
        assert_eq!(checked.accent.as_str(), DEFAULT_ACCENT);
        assert!(checked.show_release);
        assert_eq!(
            checked.accent_dark, None,
            "the stock brand derives its dark accent"
        );
        assert_eq!(Brand::stock().accent_dark, None);
        assert_eq!(Brand::stock().mark, None);
        assert_eq!(Brand::stock().revision, 0);
    }

    /// The value `token` has in the dark theme's block of app.css.
    fn dark_token(token: &str) -> String {
        let stylesheet = include_str!("../../../web/src/styles/app.css");
        let block = stylesheet
            .split(":root[data-theme=\"dark\"],\n[data-theme=\"dark\"] {")
            .nth(1)
            .and_then(|block| block.split('}').next())
            .unwrap_or_else(|| panic!("app.css has a dark theme block"));
        block
            .lines()
            .find_map(|line| line.trim().strip_prefix(&format!("{token}: ")))
            .and_then(|value| value.strip_suffix(';'))
            .unwrap_or_else(|| panic!("the dark theme declares {token}"))
            .to_owned()
    }

    #[test]
    fn the_dark_colours_a_dark_accent_is_checked_against_are_the_stylesheets() {
        assert_eq!(dark_token("--on-accent"), DARK_ON_ACCENT);
        assert_eq!(
            [
                dark_token("--bg"),
                dark_token("--surface"),
                dark_token("--surface-2")
            ],
            DARK_GROUNDS
        );
    }

    #[test]
    fn a_dark_accent_is_taken_only_when_it_reads_on_the_dark_surfaces_and_under_dark_text() {
        // None given, or an empty field, derives one.
        assert_eq!(check_accent_dark(None), Ok(None));
        assert_eq!(check_accent_dark(Some("")), Ok(None));
        assert_eq!(check_accent_dark(Some("  ")), Ok(None));
        // A light indigo and a light teal read on both; written in either case.
        assert_eq!(
            check_accent_dark(Some("#A5B4FC")),
            Ok(Some(colour("#a5b4fc")))
        );
        assert_eq!(
            check_accent_dark(Some("#5eead4")),
            Ok(Some(colour("#5eead4")))
        );
        // The light theme's own accent is too dark for the dark theme, and so is mid grey.
        for dark in ["#4f46e5", "#767676", "#0f766e"] {
            assert!(
                matches!(
                    check_accent_dark(Some(dark)),
                    Err(BrandError::DarkAccentUnreadable { .. })
                ),
                "{dark}"
            );
        }
        let refusal = check_accent_dark(Some("#4f46e5")).map_err(|error| error.to_string());
        assert!(
            refusal
                .as_ref()
                .is_err_and(|message| message.contains("lighter dark accent")),
            "{refusal:?}"
        );
        assert!(matches!(
            check_accent_dark(Some("indigo")),
            Err(BrandError::NotAColour {
                field: "dark accent",
                ..
            })
        ));
        // And a settings body without the field at all reads as none given.
        let body: BrandSettings = serde_json::from_value(serde_json::json!({
            "product_name": "Example Voice",
            "accent": "#0f766e",
            "gradient_start": "#14b8a6",
            "gradient_end": "#0f766e",
            "sip_product": "Example-Voice/1.0",
            "show_release": true,
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(body.accent_dark, None);
    }

    #[test]
    fn contrast_is_the_published_wcag_ratio() {
        // WCAG's own extremes, and #767676, the grey every accessibility guide quotes at 4.54:1 on white.
        assert_eq!(rounded(colour("#000000").contrast_with_white()), 21.0);
        assert_eq!(rounded(colour("#ffffff").contrast_with_white()), 1.0);
        assert_eq!(rounded(colour("#767676").contrast_with_white()), 4.54);
        assert_eq!(rounded(colour("#777777").contrast_with_white()), 4.48);
        // Either way round, and against white the same as the white-text ratio.
        assert_eq!(
            rounded(colour("#000000").contrast_with(&colour("#ffffff"))),
            21.0
        );
        assert_eq!(
            rounded(colour("#ffffff").contrast_with(&colour("#767676"))),
            4.54
        );
        assert_eq!(
            rounded(colour("#767676").contrast_with(&colour("#ffffff"))),
            4.54
        );
        // Relative luminance of pure red, green and blue is the channel weight itself.
        assert!((colour("#ff0000").relative_luminance() - 0.2126).abs() < 1e-9);
        assert!((colour("#00ff00").relative_luminance() - 0.7152).abs() < 1e-9);
        assert!((colour("#0000ff").relative_luminance() - 0.0722).abs() < 1e-9);
    }

    #[test]
    fn an_accent_white_text_cannot_be_read_on_is_refused_and_a_readable_one_is_taken() {
        assert_eq!(check_accent("#4f46e5"), Ok(colour("#4f46e5")));
        assert_eq!(check_accent("#767676"), Ok(colour("#767676")));
        assert_eq!(check_accent("#4F46E5"), Ok(colour("#4f46e5")));
        for light in ["#fbbf24", "#777777", "#ffffff", "#0ea5e9"] {
            assert!(
                matches!(check_accent(light), Err(BrandError::AccentTooLight { .. })),
                "{light}"
            );
        }
        let refusal = check_accent("#fbbf24").map_err(|error| error.to_string());
        assert!(
            refusal.as_ref().is_err_and(|text| text.contains("1.67:1")),
            "{refusal:?}"
        );
    }

    #[test]
    fn a_colour_is_hash_and_six_hex_digits_and_nothing_else() {
        for good in ["#000000", "#abcdef", "#ABCDEF", " #0ea5e9 "] {
            assert!(check_colour("gradient start", good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "#fff",
            "0ea5e9",
            "#0ea5e9ff",
            "#0ea5eg",
            "red",
            "#0ea5e9;}</style><script>",
            "rgb(0,0,0)",
        ] {
            assert_eq!(
                check_colour("gradient start", bad),
                Err(BrandError::NotAColour {
                    field: "gradient start",
                    value: bad.to_owned()
                }),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_product_name_is_one_to_forty_characters_without_control_characters() {
        assert_eq!(
            check_product_name("  Example PBX "),
            Ok("Example PBX".to_owned())
        );
        assert_eq!(
            check_product_name(&"é".repeat(40)),
            Ok("é".repeat(40)),
            "forty characters, not forty bytes"
        );
        assert_eq!(check_product_name("   "), Err(BrandError::ProductNameEmpty));
        assert_eq!(
            check_product_name(&"x".repeat(41)),
            Err(BrandError::ProductNameTooLong)
        );
        for control in ["Example\nPBX", "Example\u{7}", "Example\tPBX"] {
            assert_eq!(
                check_product_name(control),
                Err(BrandError::ProductNameControlCharacter),
                "{control:?}"
            );
        }
    }

    #[test]
    fn a_sip_product_follows_the_server_val_grammar() {
        for good in [
            "SIPhon PBX",
            "Example-PBX",
            "Example-PBX/2.1",
            "Example-PBX/2.1 (office)",
            "Example-PBX/2.1 (office (nested) \\) quoted) Engine/7",
            "(only a comment)",
            "Example  PBX",
            "a.b!c%d*e_f+g`h'i~j/1",
        ] {
            assert_eq!(check_sip_product(good), Ok(good.to_owned()), "{good}");
        }
        for (bad, reason) in [
            ("Example PBX/", "a version after /"),
            ("Example / 2.1", "a product is"),
            ("Example:PBX", "separated by a space"),
            ("Example@PBX", "separated by a space"),
            ("Example (unclosed", "not closed"),
            ("Example) PBX", "separated by a space"),
            ("Example(office)", "separated by a space"),
            ("Exämple", "separated by a space"),
            ("Example\tPBX", "separated by a space"),
            ("Example (bad\rcomment)", "control character"),
            ("Example (bad \\\n quote)", "backslash"),
        ] {
            let refusal = check_sip_product(bad);
            assert!(
                matches!(&refusal, Err(BrandError::SipProductGrammar(text)) if text.contains(reason)),
                "{bad:?}: {refusal:?}"
            );
        }
        assert_eq!(check_sip_product(" "), Err(BrandError::SipProductEmpty));
        assert_eq!(
            check_sip_product(&"x".repeat(129)),
            Err(BrandError::SipProductTooLong)
        );
    }

    #[test]
    fn a_sip_product_carrying_a_scanner_signature_is_refused_whatever_its_case() {
        assert_eq!(
            check_sip_product("Example/1 (friendly-scanner)"),
            Err(BrandError::SipProductScannerSignature("friendly-scanner"))
        );
        assert_eq!(
            check_sip_product("SIPVicious-Office/2"),
            Err(BrandError::SipProductScannerSignature("sipvicious"))
        );
        // Every signature siphon-sip blocks on, not a copy of the list.
        for signature in siphon_sip::SCANNER_USER_AGENTS {
            assert!(
                matches!(
                    check_sip_product(&format!("Office/1 ({signature})")),
                    Err(BrandError::SipProductScannerSignature(found)) if found == signature
                ),
                "{signature}"
            );
        }
        // The positive control: the same shape without a signature is taken.
        assert!(check_sip_product("Office/1 (scanner-free)").is_ok());
    }

    #[test]
    fn a_mark_is_a_png_webp_or_svg_by_its_own_bytes_and_nothing_else() {
        let png = [PNG_SIGNATURE, &b"\0\0\0\rIHDR"[..]].concat();
        assert_eq!(sniff_mark(&png), Ok(MarkType::Png));
        assert_eq!(sniff_mark(b"RIFF\x24\0\0\0WEBPVP8 "), Ok(MarkType::Webp));
        for svg in [
            "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            "<svg>",
            "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n  <svg viewBox=\"0 0 1 1\"></svg>",
            "\n\t <svg\nwidth=\"1\"/>",
        ] {
            assert_eq!(sniff_mark(svg.as_bytes()), Ok(MarkType::Svg), "{svg}");
        }
        for not_an_image in [
            "<!doctype html><html><svg></svg></html>",
            "<html><body><script>alert(1)</script></body></html>",
            "<svgfoo>",
            "<?xml version=\"1.0\"?><html/>",
            "<?xml version=\"1.0\"<svg>",
            "<!-- a comment --><svg/>",
            "GIF89a",
            "\u{ff}\u{d8}\u{ff}",
            "RIFF\0\0\0\0WAVEfmt ",
        ] {
            assert_eq!(
                sniff_mark(not_an_image.as_bytes()),
                Err(BrandError::MarkNotAnImage),
                "{not_an_image}"
            );
        }
        assert_eq!(
            sniff_mark(&[0xff, 0xd8, 0xff, 0xe0]),
            Err(BrandError::MarkNotAnImage)
        );
        assert_eq!(sniff_mark(b""), Err(BrandError::MarkEmpty));
        let largest = [
            PNG_SIGNATURE.to_vec(),
            vec![0; MAX_MARK_BYTES - PNG_SIGNATURE.len()],
        ]
        .concat();
        assert_eq!(sniff_mark(&largest), Ok(MarkType::Png));
        let larger = [largest, vec![0]].concat();
        assert_eq!(sniff_mark(&larger), Err(BrandError::MarkTooLarge));
    }

    #[test]
    fn settings_are_checked_field_by_field_and_a_refusal_is_an_invalid_request() {
        let mut settings = BrandSettings::stock();
        settings.accent = "#fbbf24".to_owned();
        let refused = check(&settings);
        assert!(matches!(refused, Err(BrandError::AccentTooLight { .. })));
        assert!(matches!(
            Error::from(BrandError::MarkNotAnImage),
            Error::Invalid(message) if message.contains("PNG, WebP or SVG")
        ));
    }

    #[test]
    fn a_colour_round_trips_through_json_and_refuses_anything_else() {
        let parsed: Colour =
            serde_json::from_str("\"#0EA5E9\"").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(parsed.as_str(), "#0ea5e9");
        assert_eq!(
            serde_json::to_string(&parsed).unwrap_or_default(),
            "\"#0ea5e9\""
        );
        assert!(serde_json::from_str::<Colour>("\"red\"").is_err());
    }
}
