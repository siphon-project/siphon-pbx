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
//! - the brand's files (the mark, a full logo and a favicon for each theme, a body and a display font) are
//!   served to browsers, so each one's type is read from its own bytes, never from what the client said it
//!   was, and each kind takes only its own types ([`AssetKind::allowed`]);
//! - the support and documentation links are opened from the app, so they are `https:` (and, for support,
//!   `mailto:`) and nothing that could run or travel in the clear;
//! - the corner preset is one of three, each a fixed set of the stylesheet's radius tokens;
//! - the default theme is one of three, written onto a page's `<html>` as the theme attribute it already
//!   takes, never as text of the operator's.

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
/// The stock accent, the SIPhon family's orange: the brand mark, the call's path on the canvas and the primary
/// button (`--accent` in the stylesheet). Dark text reads on it, not white, so [`check_accent`] takes it as
/// it is and the stylesheet puts the right text on it.
pub const DEFAULT_ACCENT: &str = "#e8541e";
/// Where the stock brand's gradient (`--tube`) starts. The stock brand has no gradient: both ends are the accent.
pub const DEFAULT_GRADIENT_START: &str = "#e8541e";
/// Where the stock brand's gradient ends.
pub const DEFAULT_GRADIENT_END: &str = "#e8541e";
/// What the stock brand calls itself on the wire.
pub const DEFAULT_SIP_PRODUCT: &str = siphon_sip::PRODUCT;

/// The longest product name, in characters.
pub const MAX_PRODUCT_NAME_CHARS: usize = 40;
/// The longest SIP product string, in characters: room for a few products and a comment, short enough
/// that it never dominates a header.
pub const MAX_SIP_PRODUCT_CHARS: usize = 128;
/// The largest mark, in bytes, and the largest of every image the brand holds: a logo or a favicon.
pub const MAX_MARK_BYTES: usize = 256 * 1024;
/// The largest font, in bytes: a variable WOFF2 covering every weight the app uses fits well within it.
pub const MAX_FONT_BYTES: usize = 1024 * 1024;
/// The longest support or documentation link, in characters.
pub const MAX_LINK_CHARS: usize = 512;
/// The contrast white text must reach on the accent: WCAG 2 level AA for normal text.
pub const MINIMUM_ACCENT_CONTRAST: f64 = 4.5;
/// The dark theme's text on the accent (`--on-accent` there), which a dark accent must carry.
pub const DARK_ON_ACCENT: &str = "#11161c";
/// The dark theme's ground and surfaces (`--bg`, `--surface`, `--surface-2`), which a dark accent is read
/// on as link text.
pub const DARK_GROUNDS: [&str; 3] = ["#0c1015", "#11161c", "#171d25"];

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
    #[error("the {} is empty", .0.label())]
    AssetEmpty(AssetKind),
    #[error("the {} is larger than {} KiB", .0.label(), .0.max_bytes() / 1024)]
    AssetTooLarge(AssetKind),
    #[error("the {} is not {}", .0.label(), .0.expected())]
    AssetWrongType(AssetKind),
    #[error("the {field} link is longer than {} characters", MAX_LINK_CHARS)]
    LinkTooLong { field: &'static str },
    #[error("the {field} link must begin with {allowed}")]
    LinkScheme {
        field: &'static str,
        allowed: &'static str,
    },
    #[error(
        "the {field} link is not a link: it names no host or address, or holds a space, a quote, < or >"
    )]
    LinkMalformed { field: &'static str },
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
    /// How round the corners are. Absent, as from a client written before it existed, is the stock corners.
    #[serde(default)]
    pub radius: Radius,
    /// The theme a page opens in for a reader who has not chosen one. Absent, as from a client written
    /// before it existed, is the system's own.
    #[serde(default)]
    pub default_theme: DefaultTheme,
    /// Where an organisation's people find help: `https:` or `mailto:`, or `None` (or empty) for no link.
    #[serde(default)]
    pub support_url: Option<String>,
    /// Where the product's documentation is: `https:`, or `None` (or empty) for no link.
    #[serde(default)]
    pub docs_url: Option<String>,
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
            radius: Radius::Default,
            default_theme: DefaultTheme::System,
            support_url: None,
            docs_url: None,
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
    pub radius: Radius,
    pub default_theme: DefaultTheme,
    pub support_url: Option<String>,
    pub docs_url: Option<String>,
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
        radius: settings.radius,
        default_theme: settings.default_theme,
        support_url: check_support_url(settings.support_url.as_deref())?,
        docs_url: check_docs_url(settings.docs_url.as_deref())?,
    })
}

/// How round the corners are: a preset of the stylesheet's four radius tokens. A circle stays a circle in
/// each, and `Default` is the stylesheet's own values, so a brand that keeps it writes nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Radius {
    /// Roughly half the stock corners, the smallest nearly square.
    Sharp,
    /// The stock corners.
    #[default]
    Default,
    /// Roughly twice the stock corners.
    Round,
}

/// The radius tokens, in the order the stylesheet declares them.
pub const RADIUS_TOKENS: [&str; 4] = ["--radius-xs", "--radius-sm", "--radius-md", "--radius-lg"];

impl Radius {
    /// What the column and the API call it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sharp => "sharp",
            Self::Default => "default",
            Self::Round => "round",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [Self::Sharp, Self::Default, Self::Round]
            .into_iter()
            .find(|radius| radius.as_str() == value)
    }

    /// The value of each of [`RADIUS_TOKENS`] under this preset. `web/src/brand.ts` writes the same table,
    /// and `Default` is app.css's own; a test holds all three to it.
    pub fn values(self) -> [&'static str; 4] {
        match self {
            Self::Sharp => ["1px", "3px", "5px", "6px"],
            Self::Default => ["3px", "7px", "10px", "12px"],
            Self::Round => ["6px", "14px", "20px", "24px"],
        }
    }
}

/// The theme a page opens in for a reader who has not chosen one. The reader's own choice, kept in their
/// browser, always wins over it; `System` is the stock brand's and writes nothing into the page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultTheme {
    /// Whatever the reader's system prefers, as every page opened before this existed.
    #[default]
    System,
    /// Light, whatever the system prefers.
    Light,
    /// Dark, whatever the system prefers.
    Dark,
}

impl DefaultTheme {
    /// What the column, the API and the page's `data-theme` attribute call it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// `value` as a default theme, or `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        [Self::System, Self::Light, Self::Dark]
            .into_iter()
            .find(|theme| theme.as_str() == value)
    }
}

/// The support link: `https:` with a host, or `mailto:` with an address; `None` for none given.
pub fn check_support_url(value: Option<&str>) -> std::result::Result<Option<String>, BrandError> {
    check_link("support", value, true)
}

/// The documentation link: `https:` with a host; `None` for none given.
pub fn check_docs_url(value: Option<&str>) -> std::result::Result<Option<String>, BrandError> {
    check_link("documentation", value, false)
}

/// A link a reader opens from the app, trimmed. Only a scheme that neither runs anything nor travels in the
/// clear: `https:`, and `mailto:` where `mail` allows it. `javascript:`, `data:` and `http:` are all refused
/// by not being on that list. It must name a host (or an address), and may not hold whitespace, control
/// characters, quotes, angle brackets or a backslash, which no well-formed link needs and every attempt to
/// break out of an attribute does.
fn check_link(
    field: &'static str,
    value: Option<&str>,
    mail: bool,
) -> std::result::Result<Option<String>, BrandError> {
    let Some(link) = value.map(str::trim).filter(|link| !link.is_empty()) else {
        return Ok(None);
    };
    if link.chars().count() > MAX_LINK_CHARS {
        return Err(BrandError::LinkTooLong { field });
    }
    let allowed = if mail {
        "https:// or mailto:"
    } else {
        "https://"
    };
    let lowered = link.to_ascii_lowercase();
    let rest = if let Some(rest) = lowered.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if host.is_empty() {
            return Err(BrandError::LinkMalformed { field });
        }
        rest
    } else if let Some(address) = lowered.strip_prefix("mailto:").filter(|_| mail) {
        if !address.contains('@') || address.starts_with('@') {
            return Err(BrandError::LinkMalformed { field });
        }
        address
    } else {
        return Err(BrandError::LinkScheme { field, allowed });
    };
    if rest.chars().any(|character| {
        character.is_whitespace()
            || character.is_control()
            || matches!(character, '"' | '\'' | '<' | '>' | '\\' | '`')
    }) {
        return Err(BrandError::LinkMalformed { field });
    }
    Ok(Some(link.to_owned()))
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

/// The accent: a colour white text on it can be read on. The stock accent is the one exception, so that a
/// form showing it can be saved as it stands: it carries dark text, which the stylesheet chooses.
pub fn check_accent(value: &str) -> std::result::Result<Colour, BrandError> {
    let accent = check_colour("accent", value)?;
    let ratio = accent.contrast_with_white();
    if ratio < MINIMUM_ACCENT_CONTRAST && accent.as_str() != DEFAULT_ACCENT {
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

/// The kinds of file a brand holds, one of each at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    /// The square logo tile, and the favicon while no favicon of its own is set.
    Mark,
    /// The full logo, shown instead of the tile and the wordmark, in the light theme and wherever no dark
    /// one is set.
    LogoLight,
    /// The full logo in the dark theme.
    LogoDark,
    /// The browser tab's icon, before the mark.
    Favicon,
    /// The browser tab's icon while the reader's system prefers dark.
    FaviconDark,
    /// The typeface of the pages' text.
    FontBody,
    /// The typeface of headings and the wordmark.
    FontDisplay,
}

impl AssetKind {
    /// Every kind, in the order a form shows them.
    pub const ALL: [Self; 7] = [
        Self::Mark,
        Self::LogoLight,
        Self::LogoDark,
        Self::Favicon,
        Self::FaviconDark,
        Self::FontBody,
        Self::FontDisplay,
    ];

    /// What the table, the API and the URL call it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mark => "mark",
            Self::LogoLight => "logo_light",
            Self::LogoDark => "logo_dark",
            Self::Favicon => "favicon",
            Self::FaviconDark => "favicon_dark",
            Self::FontBody => "font_body",
            Self::FontDisplay => "font_display",
        }
    }

    /// The kind `value` names, or `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// What a refusal calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Mark => "mark",
            Self::LogoLight => "light logo",
            Self::LogoDark => "dark logo",
            Self::Favicon => "favicon",
            Self::FaviconDark => "dark favicon",
            Self::FontBody => "body font",
            Self::FontDisplay => "display font",
        }
    }

    /// The types it may be.
    pub fn allowed(self) -> &'static [AssetType] {
        match self {
            Self::Mark | Self::LogoLight | Self::LogoDark => {
                &[AssetType::Png, AssetType::Webp, AssetType::Svg]
            }
            Self::Favicon | Self::FaviconDark => &[AssetType::Ico, AssetType::Png, AssetType::Svg],
            Self::FontBody | Self::FontDisplay => &[AssetType::Woff2],
        }
    }

    /// The largest it may be, in bytes.
    pub fn max_bytes(self) -> usize {
        match self {
            Self::FontBody | Self::FontDisplay => MAX_FONT_BYTES,
            _ => MAX_MARK_BYTES,
        }
    }

    /// What a refusal says it has to be.
    fn expected(self) -> &'static str {
        match self {
            Self::Mark | Self::LogoLight | Self::LogoDark => "a PNG, WebP or SVG image",
            Self::Favicon | Self::FaviconDark => "an ICO, PNG or SVG image",
            Self::FontBody | Self::FontDisplay => "a WOFF2 font",
        }
    }

    /// The action an audit entry records for setting it, and for removing it.
    fn audit_actions(self) -> (&'static str, &'static str) {
        match self {
            Self::Mark => ("branding.mark_set", "branding.mark_removed"),
            Self::LogoLight => ("branding.logo_light_set", "branding.logo_light_removed"),
            Self::LogoDark => ("branding.logo_dark_set", "branding.logo_dark_removed"),
            Self::Favicon => ("branding.favicon_set", "branding.favicon_removed"),
            Self::FaviconDark => ("branding.favicon_dark_set", "branding.favicon_dark_removed"),
            Self::FontBody => ("branding.font_body_set", "branding.font_body_removed"),
            Self::FontDisplay => ("branding.font_display_set", "branding.font_display_removed"),
        }
    }
}

/// The types a brand's file may be, read from its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AssetType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/svg+xml")]
    Svg,
    #[serde(rename = "image/x-icon")]
    Ico,
    #[serde(rename = "font/woff2")]
    Woff2,
}

/// The name the mark's type had before the brand held other files.
pub type MarkType = AssetType;

impl AssetType {
    const ALL: [Self; 5] = [Self::Png, Self::Webp, Self::Svg, Self::Ico, Self::Woff2];

    /// The media type it is served as.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Svg => "image/svg+xml",
            Self::Ico => "image/x-icon",
            Self::Woff2 => "font/woff2",
        }
    }

    fn from_content_type(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.content_type() == value)
    }
}

/// The PNG signature (ISO/IEC 15948 §5.2).
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The WOFF2 signature (W3C WOFF File Format 2.0 §3, `signature` 0x774F4632).
const WOFF2_SIGNATURE: &[u8] = b"wOF2";
/// A WOFF2 header is 48 bytes; anything shorter is not a font whatever it begins with.
const WOFF2_HEADER_BYTES: usize = 48;

/// What `bytes` are, from the bytes alone, whatever their kind: a PNG by its signature, a WebP by its RIFF
/// header, an ICO by its reserved word, type 1 and a non-zero image count, a WOFF2 by its signature and a
/// whole header, an SVG by beginning, after an optional byte order mark, whitespace and XML declaration,
/// with an `<svg` element.
fn sniff(bytes: &[u8]) -> Option<AssetType> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return Some(AssetType::Png);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some(AssetType::Webp);
    }
    if bytes.len() >= 6 && bytes.starts_with(&[0, 0, 1, 0]) && bytes.get(4..6) != Some(&[0, 0]) {
        return Some(AssetType::Ico);
    }
    if bytes.len() >= WOFF2_HEADER_BYTES && bytes.starts_with(WOFF2_SIGNATURE) {
        return Some(AssetType::Woff2);
    }
    is_svg(bytes).then_some(AssetType::Svg)
}

/// What a file of `kind` is, from its bytes alone, if it is one of the types that kind takes and no larger
/// than it may be. Anything else is refused, an HTML page named `.svg` and a font offered as a logo among
/// it; the content type a client sent is never asked.
pub fn sniff_asset(kind: AssetKind, bytes: &[u8]) -> std::result::Result<AssetType, BrandError> {
    if bytes.is_empty() {
        return Err(BrandError::AssetEmpty(kind));
    }
    if bytes.len() > kind.max_bytes() {
        return Err(BrandError::AssetTooLarge(kind));
    }
    sniff(bytes)
        .filter(|found| kind.allowed().contains(found))
        .ok_or(BrandError::AssetWrongType(kind))
}

/// What a mark is, from its bytes: [`sniff_asset`] for [`AssetKind::Mark`].
pub fn sniff_mark(bytes: &[u8]) -> std::result::Result<AssetType, BrandError> {
    sniff_asset(AssetKind::Mark, bytes)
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
    pub content_type: AssetType,
    /// The SHA-256 of its bytes, in lower-case hex: its entity tag.
    pub sha256: String,
    pub bytes: i64,
}

/// What is known about one of the brand's stored files without reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssetSummary {
    pub kind: AssetKind,
    pub content_type: AssetType,
    /// The SHA-256 of its bytes, in lower-case hex: its entity tag.
    pub sha256: String,
    pub bytes: i64,
}

/// One of the brand's stored files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub kind: AssetKind,
    pub content_type: AssetType,
    pub sha256: String,
    pub data: Vec<u8>,
}

/// The name a stored mark had before the brand held other files.
pub type Mark = Asset;

impl Asset {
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
    pub radius: Radius,
    /// The theme a page opens in for a reader who has not chosen one.
    pub default_theme: DefaultTheme,
    pub support_url: Option<String>,
    pub docs_url: Option<String>,
    /// The logo tile and favicon, or `None` for the stock one. The same as the `mark` among `assets`, kept
    /// for a client written before the brand held other files.
    pub mark: Option<MarkSummary>,
    /// Every file the brand holds, in the order of [`AssetKind::ALL`].
    pub assets: Vec<AssetSummary>,
    /// Counts every change, 0 for a brand never set; a page asks for each file by it.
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
            radius: Radius::Default,
            default_theme: DefaultTheme::System,
            support_url: None,
            docs_url: None,
            mark: None,
            assets: Vec::new(),
            revision: 0,
        }
    }

    /// The stored file of `kind`, if there is one.
    pub fn asset(&self, kind: AssetKind) -> Option<&AssetSummary> {
        self.assets.iter().find(|asset| asset.kind == kind)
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
            assets: self.assets.iter().map(|asset| asset.kind).collect(),
            radius: self.radius,
            support_url: self.support_url.clone(),
            docs_url: self.docs_url.clone(),
            revision: self.revision,
            show_release: self.show_release,
        }
    }
}

/// The brand as the status every page reads shows it: no SIP product, and of its files only which are set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PublicBrand {
    pub product_name: String,
    pub accent: Colour,
    pub accent_dark: Option<Colour>,
    pub gradient_start: Colour,
    pub gradient_end: Colour,
    /// Whether `assets` holds a mark, kept for a client written before it existed; it goes in a later
    /// release.
    pub has_mark: bool,
    /// Which files `/api/v1/brand/{kind}` serves.
    pub assets: Vec<AssetKind>,
    pub radius: Radius,
    pub support_url: Option<String>,
    pub docs_url: Option<String>,
    pub revision: i64,
    pub show_release: bool,
}

const COLUMNS: &str =
    "product_name, accent, gradient_start, gradient_end, sip_product, show_release,
    revision, accent_dark, radius, support_url, docs_url, default_theme";

fn stored_colour(value: String) -> Result<Colour> {
    Colour::parse(&value).ok_or_else(|| Error::Corrupt {
        what: "brand colour",
        reason: format!("{value:?} is not #rrggbb"),
    })
}

fn stored_kind(value: &str) -> Result<AssetKind> {
    AssetKind::parse(value).ok_or_else(|| Error::Corrupt {
        what: "brand asset",
        reason: format!("unknown kind {value:?}"),
    })
}

fn stored_type(value: &str) -> Result<AssetType> {
    AssetType::from_content_type(value).ok_or_else(|| Error::Corrupt {
        what: "brand asset",
        reason: format!("unknown content type {value:?}"),
    })
}

/// The brand in `row` (of [`COLUMNS`]), holding `assets`.
fn from_row(row: &tokio_postgres::Row, mut assets: Vec<AssetSummary>) -> Result<Brand> {
    let radius: String = row.get(8);
    let default_theme: String = row.get(11);
    assets.sort_by_key(|asset| asset.kind);
    Ok(Brand {
        product_name: row.get(0),
        accent: stored_colour(row.get(1))?,
        accent_dark: row
            .get::<_, Option<String>>(7)
            .map(stored_colour)
            .transpose()?,
        gradient_start: stored_colour(row.get(2))?,
        gradient_end: stored_colour(row.get(3))?,
        sip_product: row.get(4),
        show_release: row.get(5),
        radius: Radius::parse(&radius).ok_or_else(|| Error::Corrupt {
            what: "brand radius",
            reason: format!("unknown preset {radius:?}"),
        })?,
        default_theme: DefaultTheme::parse(&default_theme).ok_or_else(|| Error::Corrupt {
            what: "brand default theme",
            reason: format!("unknown theme {default_theme:?}"),
        })?,
        support_url: row.get(9),
        docs_url: row.get(10),
        mark: assets
            .iter()
            .find(|asset| asset.kind == AssetKind::Mark)
            .map(|mark| MarkSummary {
                content_type: mark.content_type,
                sha256: mark.sha256.clone(),
                bytes: mark.bytes,
            }),
        assets,
        revision: row.get(6),
    })
}

/// What `client` holds of the brand's files, without their bytes.
async fn asset_summaries(client: &impl GenericClient) -> Result<Vec<AssetSummary>> {
    client
        .query(
            "SELECT kind, content_type, sha256, octet_length(data)::bigint FROM brand_assets",
            &[],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(AssetSummary {
                kind: stored_kind(row.get(0))?,
                content_type: stored_type(row.get(1))?,
                sha256: row.get(2),
                bytes: row.get(3),
            })
        })
        .collect()
}

/// The brand as `client` reads it, so a caller already holding a connection or a transaction reads it
/// there rather than taking a second connection.
pub(crate) async fn fetch(client: &impl GenericClient) -> Result<Brand> {
    let Some(row) = client
        .query_opt(&format!("SELECT {COLUMNS} FROM branding"), &[])
        .await?
    else {
        return Ok(Brand::stock());
    };
    from_row(&row, asset_summaries(client).await?)
}

/// The deployment's brand: the stored one, or the stock one while none is stored.
pub async fn get(database: &Database) -> Result<Brand> {
    let connection = database.get().await?;
    fetch(&*connection).await
}

/// The stored file of `kind`, or `None` while there is none.
pub async fn asset(database: &Database, kind: AssetKind) -> Result<Option<Asset>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT content_type, sha256, data FROM brand_assets WHERE kind = $1",
            &[&kind.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let content_type: String = row.get(0);
    Ok(Some(Asset {
        kind,
        content_type: stored_type(&content_type)?,
        sha256: row.get(1),
        data: row.get(2),
    }))
}

/// The stored mark, or `None` while the stock one applies.
pub async fn mark(database: &Database) -> Result<Option<Mark>> {
    asset(database, AssetKind::Mark).await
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

/// Count a change of the brand's files, so a page asks for them anew; the brand as it is afterwards.
async fn bump_revision(client: &impl GenericClient) -> Result<Brand> {
    let row = client
        .query_one(
            &format!(
                "UPDATE branding SET revision = revision + 1, updated_at = now() RETURNING {COLUMNS}"
            ),
            &[],
        )
        .await?;
    from_row(&row, asset_summaries(client).await?)
}

/// Set the brand's name, colours, SIP product, whether the release shows, its corners, its default theme
/// and its links. Its files are left as they are.
pub async fn save(
    database: &Database,
    by: &SessionOperator,
    settings: &BrandSettings,
) -> Result<Brand> {
    let checked = check(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let brand = store_settings(&transaction, by, &checked).await?;
    transaction.commit().await?;
    Ok(brand)
}

/// Store `checked` through `client`, a transaction the caller commits, counting the change and recording
/// it against `by`; the brand as it is afterwards.
pub(crate) async fn store_settings(
    client: &impl GenericClient,
    by: &SessionOperator,
    checked: &CheckedSettings,
) -> Result<Brand> {
    ensure_row(client).await?;
    let row = client
        .query_one(
            &format!(
                "UPDATE branding SET product_name = $1, accent = $2, gradient_start = $3,
                     gradient_end = $4, sip_product = $5, show_release = $6, accent_dark = $7,
                     radius = $8, support_url = $9, docs_url = $10, default_theme = $11,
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
                &checked.radius.as_str(),
                &checked.support_url,
                &checked.docs_url,
                &checked.default_theme.as_str(),
            ],
        )
        .await?;
    let brand = from_row(&row, asset_summaries(client).await?)?;
    audit::record(
        client,
        None,
        Actor::Operator(by),
        "branding.set",
        &brand.product_name,
    )
    .await?;
    Ok(brand)
}

/// The SHA-256 of `bytes` in lower-case hex, as a stored file's digest is written.
pub fn digest(bytes: &[u8]) -> String {
    to_hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// Set the file of `kind`, whatever type the client said it was: the type is read from `bytes`, and must be
/// one that kind takes.
pub async fn set_asset(
    database: &Database,
    by: &SessionOperator,
    kind: AssetKind,
    bytes: &[u8],
) -> Result<Brand> {
    let content_type = sniff_asset(kind, bytes)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let brand = store_asset(&transaction, by, kind, content_type, bytes).await?;
    transaction.commit().await?;
    Ok(brand)
}

/// Store `bytes` as the file of `kind`, already sniffed as `content_type`, through `client`, a transaction
/// the caller commits, counting the change and recording it against `by`; the brand as it is afterwards.
pub(crate) async fn store_asset(
    client: &impl GenericClient,
    by: &SessionOperator,
    kind: AssetKind,
    content_type: AssetType,
    bytes: &[u8],
) -> Result<Brand> {
    ensure_row(client).await?;
    client
        .execute(
            "INSERT INTO brand_assets (kind, data, content_type, sha256)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (kind) DO UPDATE SET data = EXCLUDED.data,
                 content_type = EXCLUDED.content_type, sha256 = EXCLUDED.sha256, updated_at = now()",
            &[
                &kind.as_str(),
                &bytes,
                &content_type.content_type(),
                &digest(bytes),
            ],
        )
        .await?;
    let brand = bump_revision(client).await?;
    audit::record(
        client,
        None,
        Actor::Operator(by),
        kind.audit_actions().0,
        content_type.content_type(),
    )
    .await?;
    Ok(brand)
}

/// Set the mark: [`set_asset`] for [`AssetKind::Mark`].
pub async fn set_mark(database: &Database, by: &SessionOperator, bytes: &[u8]) -> Result<Brand> {
    set_asset(database, by, AssetKind::Mark, bytes).await
}

/// Remove the file of `kind`, so the stock look (or the next file in its place) applies. Removing one that
/// is not set changes nothing and records nothing.
pub async fn clear_asset(
    database: &Database,
    by: &SessionOperator,
    kind: AssetKind,
) -> Result<Brand> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let brand = match remove_asset(&transaction, by, kind).await? {
        Some(brand) => brand,
        None => fetch(&transaction).await?,
    };
    transaction.commit().await?;
    Ok(brand)
}

/// Remove the file of `kind` through `client`, a transaction the caller commits, counting the change and
/// recording it against `by`: the brand as it is afterwards, or `None` when there was no such file, which is
/// no change and records nothing.
pub(crate) async fn remove_asset(
    client: &impl GenericClient,
    by: &SessionOperator,
    kind: AssetKind,
) -> Result<Option<Brand>> {
    let removed = client
        .execute(
            "DELETE FROM brand_assets WHERE kind = $1",
            &[&kind.as_str()],
        )
        .await?;
    if removed == 0 {
        return Ok(None);
    }
    ensure_row(client).await?;
    let brand = bump_revision(client).await?;
    audit::record(
        client,
        None,
        Actor::Operator(by),
        kind.audit_actions().1,
        kind.as_str(),
    )
    .await?;
    Ok(Some(brand))
}

/// Go back to the stock mark: [`clear_asset`] for [`AssetKind::Mark`].
pub async fn clear_mark(database: &Database, by: &SessionOperator) -> Result<Brand> {
    clear_asset(database, by, AssetKind::Mark).await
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
                Err(BrandError::AssetWrongType(AssetKind::Mark)),
                "{not_an_image}"
            );
        }
        assert_eq!(
            sniff_mark(&[0xff, 0xd8, 0xff, 0xe0]),
            Err(BrandError::AssetWrongType(AssetKind::Mark))
        );
        assert_eq!(
            sniff_mark(b""),
            Err(BrandError::AssetEmpty(AssetKind::Mark))
        );
        let largest = [
            PNG_SIGNATURE.to_vec(),
            vec![0; MAX_MARK_BYTES - PNG_SIGNATURE.len()],
        ]
        .concat();
        assert_eq!(sniff_mark(&largest), Ok(MarkType::Png));
        let larger = [largest, vec![0]].concat();
        assert_eq!(
            sniff_mark(&larger),
            Err(BrandError::AssetTooLarge(AssetKind::Mark))
        );
    }

    #[test]
    fn settings_are_checked_field_by_field_and_a_refusal_is_an_invalid_request() {
        let mut settings = BrandSettings::stock();
        settings.accent = "#fbbf24".to_owned();
        let refused = check(&settings);
        assert!(matches!(refused, Err(BrandError::AccentTooLight { .. })));
        assert!(matches!(
            Error::from(BrandError::AssetWrongType(AssetKind::Mark)),
            Error::Invalid(message) if message == "the mark is not a PNG, WebP or SVG image"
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
    /// The smallest WOFF2 header the sniffer takes: the signature and the rest of a 48-byte header.
    fn woff2() -> Vec<u8> {
        [WOFF2_SIGNATURE.to_vec(), vec![0; WOFF2_HEADER_BYTES - 4]].concat()
    }

    /// An ICO directory of one 16 by 16 image: reserved 0, type 1, count 1, then its entry.
    fn ico() -> Vec<u8> {
        [
            vec![0, 0, 1, 0, 1, 0],
            vec![16, 16, 0, 0, 1, 0, 32, 0],
            vec![0; 8],
        ]
        .concat()
    }

    #[test]
    fn each_kind_takes_its_own_types_by_their_bytes_and_refuses_the_others() {
        use AssetType::{Ico, Png, Svg, Webp, Woff2};
        let png = [PNG_SIGNATURE, &b"\0\0\0\rIHDR"[..]].concat();
        let webp = b"RIFF\x24\0\0\0WEBPVP8 ".to_vec();
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
        let html = b"<!doctype html><html><svg></svg><script>alert(1)</script></html>".to_vec();
        let (icon, font) = (ico(), woff2());
        let samples: [(AssetType, &[u8]); 5] = [
            (Png, &png),
            (Webp, &webp),
            (Svg, &svg),
            (Ico, &icon),
            (Woff2, &font),
        ];
        let take = |kind: AssetKind, accepted: &[AssetType]| {
            for (found, bytes) in &samples {
                let answer = sniff_asset(kind, bytes);
                if accepted.contains(found) {
                    assert_eq!(answer, Ok(*found), "{kind:?} takes {found:?}");
                } else {
                    assert_eq!(
                        answer,
                        Err(BrandError::AssetWrongType(kind)),
                        "{kind:?} refuses {found:?}"
                    );
                }
            }
            assert_eq!(
                sniff_asset(kind, &html),
                Err(BrandError::AssetWrongType(kind)),
                "{kind:?} refuses HTML"
            );
            assert_eq!(sniff_asset(kind, b""), Err(BrandError::AssetEmpty(kind)));
        };
        for logo in [AssetKind::Mark, AssetKind::LogoLight, AssetKind::LogoDark] {
            take(logo, &[Png, Webp, Svg]);
        }
        for favicon in [AssetKind::Favicon, AssetKind::FaviconDark] {
            take(favicon, &[Ico, Png, Svg]);
        }
        for font in [AssetKind::FontBody, AssetKind::FontDisplay] {
            take(font, &[Woff2]);
        }
        // A font offered as a logo says what a logo has to be, and a logo offered as a font what a font is.
        assert_eq!(
            sniff_asset(AssetKind::LogoLight, &woff2()).map_err(|error| error.to_string()),
            Err("the light logo is not a PNG, WebP or SVG image".to_owned())
        );
        assert_eq!(
            sniff_asset(AssetKind::FontBody, &png).map_err(|error| error.to_string()),
            Err("the body font is not a WOFF2 font".to_owned())
        );
    }

    #[test]
    fn an_ico_and_a_woff2_are_read_from_whole_headers_not_from_a_prefix() {
        // An ICO's reserved word and type with no images, or cut short, is no icon.
        assert_eq!(
            sniff_asset(AssetKind::Favicon, &[0, 0, 1, 0, 0, 0]),
            Err(BrandError::AssetWrongType(AssetKind::Favicon))
        );
        assert_eq!(
            sniff_asset(AssetKind::Favicon, &[0, 0, 1, 0]),
            Err(BrandError::AssetWrongType(AssetKind::Favicon))
        );
        // A cursor (type 2) is not an icon.
        assert_eq!(
            sniff_asset(AssetKind::Favicon, &[0, 0, 2, 0, 1, 0]),
            Err(BrandError::AssetWrongType(AssetKind::Favicon))
        );
        // A WOFF2 signature without a whole header, and a WOFF 1 file, are not fonts this takes.
        assert_eq!(
            sniff_asset(AssetKind::FontBody, &woff2()[..WOFF2_HEADER_BYTES - 1]),
            Err(BrandError::AssetWrongType(AssetKind::FontBody))
        );
        let woff1 = [b"wOFF".to_vec(), vec![0; 44]].concat();
        assert_eq!(
            sniff_asset(AssetKind::FontBody, &woff1),
            Err(BrandError::AssetWrongType(AssetKind::FontBody))
        );
        // The positive controls.
        assert_eq!(
            sniff_asset(AssetKind::Favicon, &[0, 0, 1, 0, 1, 0]),
            Ok(AssetType::Ico)
        );
        assert_eq!(
            sniff_asset(AssetKind::FontDisplay, &woff2()),
            Ok(AssetType::Woff2)
        );
    }

    #[test]
    fn a_font_may_be_a_mebibyte_and_an_image_a_quarter_of_one() {
        let font = [woff2(), vec![0; MAX_FONT_BYTES - WOFF2_HEADER_BYTES]].concat();
        assert_eq!(
            sniff_asset(AssetKind::FontBody, &font),
            Ok(AssetType::Woff2)
        );
        let larger = [font, vec![0]].concat();
        assert_eq!(
            sniff_asset(AssetKind::FontBody, &larger),
            Err(BrandError::AssetTooLarge(AssetKind::FontBody))
        );
        assert!(
            BrandError::AssetTooLarge(AssetKind::FontBody)
                .to_string()
                .contains("1024 KiB")
        );
        let icon = [ico(), vec![0; MAX_MARK_BYTES + 1 - ico().len()]].concat();
        assert_eq!(
            sniff_asset(AssetKind::Favicon, &icon),
            Err(BrandError::AssetTooLarge(AssetKind::Favicon))
        );
        assert_eq!(
            sniff_asset(AssetKind::Favicon, &icon[..MAX_MARK_BYTES]),
            Ok(AssetType::Ico)
        );
    }

    #[test]
    fn every_kind_is_named_and_read_back_by_the_same_word() {
        for kind in AssetKind::ALL {
            assert_eq!(AssetKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap_or_default(),
                serde_json::json!(kind.as_str())
            );
            let (set, removed) = kind.audit_actions();
            assert_eq!(set, format!("branding.{}_set", kind.as_str()));
            assert_eq!(removed, format!("branding.{}_removed", kind.as_str()));
        }
        assert_eq!(AssetKind::parse("Mark"), None);
        assert_eq!(AssetKind::parse("../mark"), None);
        // The migration's lists are these.
        let migration = include_str!("../migrations/0051_brand_assets.sql");
        for kind in AssetKind::ALL {
            assert!(
                migration.contains(&format!("'{}'", kind.as_str())),
                "{kind:?}"
            );
        }
        for found in AssetType::ALL {
            assert_eq!(
                AssetType::from_content_type(found.content_type()),
                Some(found)
            );
            assert!(
                migration.contains(&format!("'{}'", found.content_type())),
                "{found:?}"
            );
        }
    }

    #[test]
    fn a_link_is_https_or_for_support_mailto_and_nothing_that_runs_or_travels_in_the_clear() {
        // The positive controls.
        assert_eq!(
            check_docs_url(Some(" https://docs.example.com/pbx ")),
            Ok(Some("https://docs.example.com/pbx".to_owned()))
        );
        assert_eq!(
            check_support_url(Some("HTTPS://help.example.com")),
            Ok(Some("HTTPS://help.example.com".to_owned()))
        );
        assert_eq!(
            check_support_url(Some("mailto:support@example.com")),
            Ok(Some("mailto:support@example.com".to_owned()))
        );
        assert_eq!(check_support_url(None), Ok(None));
        assert_eq!(check_docs_url(Some("  ")), Ok(None));
        for refused in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "http://help.example.com",
            "//help.example.com",
            "help.example.com",
            "ftp://files.example.com",
        ] {
            assert!(
                matches!(
                    check_support_url(Some(refused)),
                    Err(BrandError::LinkScheme { .. })
                ),
                "{refused}"
            );
            assert!(
                matches!(
                    check_docs_url(Some(refused)),
                    Err(BrandError::LinkScheme { .. })
                ),
                "{refused}"
            );
        }
        // Documentation is never an e-mail.
        assert_eq!(
            check_docs_url(Some("mailto:docs@example.com")),
            Err(BrandError::LinkScheme {
                field: "documentation",
                allowed: "https://"
            })
        );
        for malformed in [
            "https://",
            "https:///path",
            "https://example.com/a b",
            "https://example.com/\"onclick=\"x",
            "https://example.com/<script>",
            "https://example.com/\\x",
            "https://example.com/\u{7}",
            "mailto:",
            "mailto:@example.com",
            "mailto:nobody",
        ] {
            assert_eq!(
                check_support_url(Some(malformed)),
                Err(BrandError::LinkMalformed { field: "support" }),
                "{malformed:?}"
            );
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_LINK_CHARS));
        assert_eq!(
            check_docs_url(Some(&long)),
            Err(BrandError::LinkTooLong {
                field: "documentation"
            })
        );
        let longest = format!("https://example.com/{}", "a".repeat(MAX_LINK_CHARS - 20));
        assert_eq!(longest.chars().count(), MAX_LINK_CHARS);
        assert!(check_docs_url(Some(&longest)).is_ok());
        // And `check` reads them, so a settings body cannot carry one past it.
        let settings = BrandSettings {
            support_url: Some("javascript:alert(1)".to_owned()),
            ..BrandSettings::stock()
        };
        assert!(matches!(
            check(&settings),
            Err(BrandError::LinkScheme { .. })
        ));
    }

    #[test]
    fn the_default_corners_are_the_stylesheets_and_the_presets_halve_and_double_them() {
        let stylesheet = include_str!("../../../web/src/styles/app.css");
        let root = stylesheet
            .split(":root {")
            .nth(1)
            .and_then(|block| block.split('}').next())
            .unwrap_or_else(|| panic!("app.css has a :root block"));
        for (token, value) in RADIUS_TOKENS.iter().zip(Radius::Default.values()) {
            assert!(
                root.contains(&format!("{token}: {value};")),
                "{token} in {root}"
            );
        }
        assert!(root.contains("--radius-round: 50%;"));
        let pixels = |radius: Radius| {
            radius
                .values()
                .map(|value| value.trim_end_matches("px").parse::<u32>().unwrap_or(0))
        };
        for ((sharp, stock), round) in pixels(Radius::Sharp)
            .into_iter()
            .zip(pixels(Radius::Default))
            .zip(pixels(Radius::Round))
        {
            assert!(sharp < stock && stock < round, "{sharp} {stock} {round}");
            assert!(
                sharp * 2 <= stock + 1 && round >= stock * 2,
                "{sharp} {stock} {round}"
            );
        }
        assert!(pixels(Radius::Sharp)[0] <= 2);
        // The web app writes the same table for its preview and for a brand saved without a reload.
        let web = include_str!("../../../web/src/brand.ts");
        for radius in [Radius::Sharp, Radius::Default, Radius::Round] {
            let values: Vec<String> = radius
                .values()
                .iter()
                .map(|value| format!("\"{value}\""))
                .collect();
            let row = format!("{}: [{}]", radius.as_str(), values.join(", "));
            assert!(web.contains(&row), "web/src/brand.ts lacks {row}");
        }
        // And a body without the field, as from an older client, is the stock corners.
        let body: BrandSettings = serde_json::from_value(serde_json::json!({
            "product_name": "Example Voice",
            "accent": "#0f766e",
            "gradient_start": "#14b8a6",
            "gradient_end": "#0f766e",
            "sip_product": "Example-Voice/1.0",
            "show_release": true,
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(body.radius, Radius::Default);
        assert_eq!(body.support_url, None);
        assert!(
            serde_json::from_value::<Radius>(serde_json::json!("pill")).is_err(),
            "only the three presets"
        );
    }

    #[test]
    fn a_default_theme_is_one_of_three_and_absent_is_the_systems() {
        let body: BrandSettings = serde_json::from_value(serde_json::json!({
            "product_name": "Example Voice",
            "accent": "#0f766e",
            "gradient_start": "#14b8a6",
            "gradient_end": "#0f766e",
            "sip_product": "Example-Voice/1.0",
            "show_release": true,
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(body.default_theme, DefaultTheme::System);
        assert_eq!(BrandSettings::stock().default_theme, DefaultTheme::System);
        assert_eq!(Brand::stock().default_theme, DefaultTheme::System);
        // The positive control: a body naming light reads as light, and survives the check.
        let light: BrandSettings = serde_json::from_value(serde_json::json!({
            "product_name": "Example Voice",
            "accent": "#0f766e",
            "gradient_start": "#14b8a6",
            "gradient_end": "#0f766e",
            "sip_product": "Example-Voice/1.0",
            "show_release": true,
            "default_theme": "light",
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(light.default_theme, DefaultTheme::Light);
        assert_eq!(
            check(&light).map(|checked| checked.default_theme),
            Ok(DefaultTheme::Light)
        );
        for theme in [
            DefaultTheme::System,
            DefaultTheme::Light,
            DefaultTheme::Dark,
        ] {
            assert_eq!(DefaultTheme::parse(theme.as_str()), Some(theme));
            assert_eq!(
                serde_json::to_value(theme).unwrap_or_default(),
                serde_json::json!(theme.as_str())
            );
        }
        for refused in ["auto", "Light", "", "\"><script>"] {
            assert_eq!(DefaultTheme::parse(refused), None, "{refused}");
            assert!(
                serde_json::from_value::<DefaultTheme>(serde_json::json!(refused)).is_err(),
                "{refused}"
            );
        }
    }
}
