//! The web UI, built from `web/` by Vite and embedded in the binary.
//!
//! A release build embeds `web/dist` at compile time; a debug build reads it from disk, so a UI
//! rebuild shows up without recompiling. Any path that is not a file is the single-page app's
//! `index.html`, which routes in the browser. Vite names bundled assets by content hash, so those
//! are cached for good; `index.html` is always revalidated.
//!
//! `index.html` carries the deployment's brand, read for each request: its title is the product name and
//! an inline style sets the brand's colours, so the first paint is already the brand's rather than the
//! stock look the app would then replace. Its head also loads `/theme.js`, a file of the bundle like any
//! other, which marks the page with the reader's theme before it paints; the brand is written in after it
//! and leaves it where it is. `/favicon.svg` is the brand's mark when one is set. A host that
//! is no site gets the stock page, as its status gets no brand.
//!
//! A binary built before `web/dist` existed has no UI. It still runs (the API is complete without
//! it), says so at startup, and answers UI paths with a page explaining how to build it.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use siphon_pbx_core::branding::{self, Brand};

use crate::AppState;
use crate::routes::branding::mark_response;
use crate::site::{Site, site_of_request};

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Assets;

/// A request without its body.
type Head = axum::http::Request<()>;

const INDEX: &str = "index.html";
const FAVICON: &str = "favicon.svg";

/// Whether this binary carries the UI.
pub fn ui_is_built() -> bool {
    Assets::get(INDEX).is_some()
}

fn file(path: &str) -> Option<Response> {
    let asset = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let content_type = HeaderValue::from_str(mime.as_ref())
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    Some(
        (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            ],
            Body::from(asset.data.into_owned()),
        )
            .into_response(),
    )
}

/// What a binary without the UI answers a page with. It names no product, stock or branded, so it is the
/// same to every host, a host that is no site among them.
const NOT_BUILT: &str = "<!doctype html><meta charset=utf-8><title>Web UI not built</title>\
<body style=\"font:15px system-ui;margin:3rem;max-width:40rem;color:#101828\">\
<h1 style=\"font-size:20px\">The web UI is not built into this binary</h1>\
<p>Build it with <code>npm ci &amp;&amp; npm run build</code> in <code>web/</code>, then build \
the server again. The API under <code>/api/v1</code> works without it.</p>";

/// The title of the page a host that is no site is served: it names no product, the stock one included,
/// so a host that is no site says nothing about whose deployment answered. The app sets the same words.
const UNKNOWN_SITE_TITLE: &str = "Nothing is set up here";

/// The brand a page sent to this request's host shows: the deployment's on the operator address and an
/// organisation's hostname, `None` on a host that is no site.
///
/// On a site, a brand that cannot be read is logged and answered with the stock brand rather than no
/// page: the app then reports the database itself, which says more than a blank page would. A host whose
/// site cannot be resolved is treated as no site, so it is never shown a name it may not be owed.
async fn brand_for(state: &AppState, request: &Head) -> Option<Brand> {
    match site_of_request(state, request).await {
        Ok(Site::Operator | Site::Tenant(_)) => match branding::get(&state.database).await {
            Ok(brand) => Some(brand),
            Err(error) => {
                tracing::error!(%error, "the brand could not be read; the page shows the stock one");
                Some(Brand::stock())
            }
        },
        Ok(Site::Unknown) => None,
        Err(error) => {
            tracing::error!(%error, "the site of a page could not be resolved; it names no product");
            None
        }
    }
}

/// `text` with every character that means something in HTML written as a reference, so it reads as text
/// in an element or an attribute.
fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// `template` (the built `index.html`) carrying `brand`: the product name as its title, escaped, and an
/// inline style setting the brand's colours, last in the head so it wins over the bundled style sheet.
///
/// The accent is written as `--brand-accent`, which the light theme takes as it is. The dark theme takes
/// `--brand-accent-dark` when the brand gives one and derives its accent from `--brand-accent` when it does
/// not, so a brand without one writes nothing for it: declaring it empty would stop the derivation.
///
/// The colours are written as they are because a [`branding::Colour`] can only hold `#rrggbb`. A page with
/// no `<title>` gets one; a page with no `</head>` is returned as it is, since there is nowhere to put
/// either safely.
fn render_index(template: &str, brand: &Brand) -> String {
    let Some(head_end) = template.find("</head>") else {
        tracing::warn!("index.html has no </head>; it is served without the brand");
        return template.to_owned();
    };
    let title = format!("<title>{}</title>", escape_html(&brand.product_name));
    // The gradient's two ends are tokens of their own, which the style sheet derives other colours from,
    // and `--tube` is restated from them for a style sheet that reads it directly.
    let (start, end) = (brand.gradient_start.as_str(), brand.gradient_end.as_str());
    let dark = brand
        .accent_dark
        .as_ref()
        .map(|accent| format!("--brand-accent-dark:{};", accent.as_str()))
        .unwrap_or_default();
    let style = format!(
        "<style>:root{{--brand-accent:{};{dark}--tube-start:{start};--tube-end:{end};--tube:linear-gradient(120deg, {start}, {end})}}</style>",
        brand.accent.as_str(),
    );
    let existing_title = template[..head_end].find("<title>").and_then(|start| {
        template[start..head_end]
            .find("</title>")
            .map(|end| (start, start + end + "</title>".len()))
    });
    match existing_title {
        Some((start, end)) => format!(
            "{}{title}{}{style}{}",
            &template[..start],
            &template[end..head_end],
            &template[head_end..]
        ),
        None => format!(
            "{}{title}{style}{}",
            &template[..head_end],
            &template[head_end..]
        ),
    }
}

/// The page for a site's `brand`, or for a host that is no site when there is none: the stock colours,
/// and a title that names no product.
fn page_for(template: &str, brand: Option<&Brand>) -> String {
    match brand {
        Some(brand) => render_index(template, brand),
        None => render_index(
            template,
            &Brand {
                product_name: UNKNOWN_SITE_TITLE.to_owned(),
                ..Brand::stock()
            },
        ),
    }
}

fn index(template: &[u8], brand: Option<&Brand>) -> Response {
    let page = match std::str::from_utf8(template) {
        Ok(text) => page_for(text, brand),
        Err(error) => {
            tracing::error!(%error, "the built index.html is not UTF-8; it is served without the brand");
            return (
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/html; charset=utf-8"),
                    ),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
                ],
                template.to_vec(),
            )
                .into_response();
        }
    };
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        page,
    )
        .into_response()
}

/// Serve a UI file, or the app for any other path.
pub async fn serve(State(state): State<AppState>, request: Request) -> Response {
    // Only the head is needed, and a body is not shared across the awaits below.
    let (parts, _body) = request.into_parts();
    let request = Head::from_parts(parts, ());
    let path = request.uri().path().trim_start_matches('/').to_owned();
    if path == FAVICON
        && let Some(brand) = brand_for(&state, &request).await
        && brand.mark.is_some()
    {
        match branding::mark(&state.database).await {
            Ok(Some(mark)) => return mark_response(mark, request.headers()),
            // Cleared between the two reads: the stock icon below is right.
            Ok(None) => {}
            Err(error) => {
                tracing::error!(%error, "the brand mark could not be read; the stock icon is served");
            }
        }
    }
    if path != INDEX
        && let Some(response) = file(&path)
    {
        return response;
    }
    // Missing bundled assets are real 404s: answering them with the app would hide a stale page.
    if path.starts_with("assets/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match Assets::get(INDEX) {
        Some(asset) => {
            let brand = brand_for(&state, &request).await;
            index(&asset.data, brand.as_ref())
        }
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            )],
            NOT_BUILT,
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::branding::Colour;

    /// The page the UI is built from; Vite keeps its head as it is and adds the bundle's tags to it.
    const SOURCE_INDEX: &str = include_str!("../../../web/index.html");

    fn colour(value: &str) -> Colour {
        Colour::parse(value).unwrap_or_else(|| panic!("{value} is a colour"))
    }

    #[test]
    fn the_stock_brand_renders_todays_page_with_todays_colours_restated() {
        let page = render_index(SOURCE_INDEX, &Brand::stock());
        assert!(page.contains("<title>SIPhon PBX</title>"), "{page}");
        assert_eq!(page.matches("<title>").count(), 1);
        assert!(page.contains(
            "<style>:root{--brand-accent:#4f46e5;--tube-start:#0ea5e9;--tube-end:#6366f1;--tube:linear-gradient(120deg, #0ea5e9, #6366f1)}</style></head>"
        ));
        // Nothing else of the page changed: taking the style out gives the page back.
        let without_style = page.replace(
            "<style>:root{--brand-accent:#4f46e5;--tube-start:#0ea5e9;--tube-end:#6366f1;--tube:linear-gradient(120deg, #0ea5e9, #6366f1)}</style>",
            "",
        );
        assert_eq!(without_style, SOURCE_INDEX);
    }

    #[test]
    fn a_brand_names_the_page_and_sets_its_colours() {
        let brand = Brand {
            product_name: "Example Voice".to_owned(),
            accent: colour("#0f766e"),
            gradient_start: colour("#14b8a6"),
            gradient_end: colour("#0f766e"),
            ..Brand::stock()
        };
        let page = render_index(SOURCE_INDEX, &brand);
        assert!(page.contains("<title>Example Voice</title>"));
        assert!(!page.contains("SIPhon"));
        assert!(page.contains(
            "<style>:root{--brand-accent:#0f766e;--tube-start:#14b8a6;--tube-end:#0f766e;--tube:linear-gradient(120deg, #14b8a6, #0f766e)}</style>"
        ));
    }

    fn custom_brand() -> Brand {
        Brand {
            product_name: "Example Voice".to_owned(),
            accent: colour("#0f766e"),
            gradient_start: colour("#14b8a6"),
            gradient_end: colour("#0d9488"),
            ..Brand::stock()
        }
    }

    #[test]
    fn the_gradient_ends_are_set_as_tokens_of_their_own_beside_the_gradient() {
        let page = render_index(SOURCE_INDEX, &custom_brand());
        assert!(
            page.contains("--tube-start:#14b8a6;--tube-end:#0d9488;"),
            "{page}"
        );
        assert!(page.contains("--tube:linear-gradient(120deg, #14b8a6, #0d9488)"));
        assert!(page.contains(":root{--brand-accent:#0f766e;--tube-start"));
    }

    #[test]
    fn a_dark_accent_is_written_only_when_the_brand_gives_one() {
        let without = render_index(SOURCE_INDEX, &custom_brand());
        assert!(!without.contains("--brand-accent-dark"), "{without}");
        let with = render_index(
            SOURCE_INDEX,
            &Brand {
                accent_dark: Some(colour("#5eead4")),
                ..custom_brand()
            },
        );
        assert!(
            with.contains(
                ":root{--brand-accent:#0f766e;--brand-accent-dark:#5eead4;--tube-start:#14b8a6;"
            ),
            "{with}"
        );
    }

    #[test]
    fn the_script_that_sets_the_theme_survives_in_the_head_before_the_brand() {
        // The source page loads it, and the built page Vite writes keeps the tag as it is.
        let tag = "<script src=\"/theme.js\"></script>";
        assert!(SOURCE_INDEX.contains(tag), "{SOURCE_INDEX}");
        for page in [
            render_index(SOURCE_INDEX, &custom_brand()),
            page_for(SOURCE_INDEX, None),
        ] {
            let head_end = page.find("</head>").unwrap_or(page.len());
            let at = page.find(tag).unwrap_or_else(|| panic!("{page}"));
            assert!(at < head_end, "in the head: {page}");
            assert!(
                at < page.find("<style>:root").unwrap_or(0),
                "before the brand's style: {page}"
            );
            assert_eq!(page.matches(tag).count(), 1);
        }
    }

    #[test]
    fn a_host_that_is_no_site_gets_a_page_naming_no_product() {
        let nowhere = page_for(SOURCE_INDEX, None);
        assert!(
            nowhere.contains("<title>Nothing is set up here</title>"),
            "{nowhere}"
        );
        assert!(!nowhere.contains("SIPhon"), "{nowhere}");
        assert!(!nowhere.contains("Example Voice"), "{nowhere}");
        assert_eq!(nowhere.matches("<title>").count(), 1);
        // The positive control: a site's page with the same template names its brand, and the stock
        // brand's page names the stock product.
        let site = page_for(SOURCE_INDEX, Some(&custom_brand()));
        assert!(site.contains("<title>Example Voice</title>"), "{site}");
        let stock = page_for(SOURCE_INDEX, Some(&Brand::stock()));
        assert!(stock.contains("<title>SIPhon PBX</title>"), "{stock}");
    }

    #[test]
    fn a_product_name_written_as_markup_renders_as_inert_text() {
        let brand = Brand {
            product_name: "</title><script>alert(1)</script>".to_owned(),
            ..Brand::stock()
        };
        let page = render_index(SOURCE_INDEX, &brand);
        assert!(
            page.contains("<title>&lt;/title&gt;&lt;script&gt;alert(1)&lt;/script&gt;</title>"),
            "{page}"
        );
        assert!(!page.contains("<script>alert"), "{page}");
        assert_eq!(page.matches("</title>").count(), 1);
        assert_eq!(
            page.matches("<script").count(),
            SOURCE_INDEX.matches("<script").count(),
            "no script beyond the page's own"
        );
        assert_eq!(
            escape_html("\"Q&A\" 'x'"),
            "&quot;Q&amp;A&quot; &#39;x&#39;"
        );
    }

    #[test]
    fn a_page_without_a_title_gets_one_and_without_a_head_is_left_alone() {
        let page = render_index("<html><head></head><body></body></html>", &Brand::stock());
        assert!(page.starts_with("<html><head><title>SIPhon PBX</title><style>"));
        assert!(page.ends_with("</style></head><body></body></html>"));
        assert_eq!(
            render_index("<p>no head</p>", &Brand::stock()),
            "<p>no head</p>"
        );
        // A title only in the body is not the page's title.
        let page = render_index(
            "<head></head><body><title>x</title></body>",
            &Brand::stock(),
        );
        assert!(
            page.starts_with("<head><title>SIPhon PBX</title>"),
            "{page}"
        );
    }
}
