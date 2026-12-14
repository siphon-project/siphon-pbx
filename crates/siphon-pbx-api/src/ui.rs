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
//! and leaves it where it is. The brand's corner preset and fonts go into the same style, and its tab icon
//! into the head's icon links, each with the type read from the icon's own bytes. A brand whose default
//! theme is light or dark has it written onto `<html>` as `data-theme`, which `/theme.js` replaces only with
//! a choice the reader stored.
//!
//! `/favicon.svg` and `/favicon.ico`, which browsers and bookmarks ask for by name, are the brand's
//! favicon, else its mark, else the stock arch, served as whatever type each really is. A host that is no
//! site gets the stock page and the stock icon, as its status gets no brand.
//!
//! A binary built before `web/dist` existed has no UI. It still runs (the API is complete without
//! it), says so at startup, and answers UI paths with a page explaining how to build it.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use siphon_pbx_core::branding::{
    self, AssetKind, AssetType, Brand, DefaultTheme, RADIUS_TOKENS, Radius,
};

use crate::AppState;
use crate::forwarded_prefix::{ForwardedPrefix, NamesBase};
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
const FAVICON_ICO: &str = "favicon.ico";

/// What a browser's tab icon is taken from, in order; the stock arch after them.
const ICON_CHAIN: [AssetKind; 2] = [AssetKind::Favicon, AssetKind::Mark];

/// The icon links the page is built with: the stock icon (the SIPhon kit's) and the home screen icon that goes
/// with it, on one line of `index.html`. A brand's own icon replaces both.
const STOCK_ICON_LINK: &str = "<link rel=\"icon\" href=\"/favicon.svg\" type=\"image/svg+xml\" /><link rel=\"apple-touch-icon\" href=\"/brand/apple-touch-icon.png\" />";

/// The stock body typeface stack, as app.css declares `--sans`; an uploaded body font goes in front of it.
const STOCK_SANS: &str =
    "\"Inter\", \"Inter var\", system-ui, -apple-system, \"Segoe UI\", Roboto, sans-serif";

/// The family names an uploaded body and display font are declared under. `web/src/brand.ts` uses the same.
const BODY_FAMILY: &str = "Brand Body";
const DISPLAY_FAMILY: &str = "Brand Display";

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
    let template = &with_default_theme(&with_icon_links(template, brand), brand.default_theme);
    let Some(head_end) = template.find("</head>") else {
        tracing::warn!("index.html has no </head>; it is served without the brand");
        return template.clone();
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
        "<style>{fonts}:root{{--brand-accent:{};{dark}--tube-start:{start};--tube-end:{end};--tube:linear-gradient(120deg, {start}, {end}){radius}{families}}}</style>",
        brand.accent.as_str(),
        fonts = font_faces(brand),
        radius = radius_tokens(brand.radius),
        families = font_tokens(brand),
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

/// `template` with the brand's default theme on its `<html>` as `data-theme`, the attribute the stylesheet
/// already reads and `/theme.js` already sets: so a page opens in the brand's theme from its very first
/// paint, and `/theme.js` replaces it only with a choice the reader stored. Nothing for `System`, the stock
/// value, which is what no attribute means. A template whose `<html>` already carries a theme, or that has
/// no `<html>` tag, is left as it is: it is not the page this knows how to change.
fn with_default_theme(template: &str, theme: DefaultTheme) -> String {
    if theme == DefaultTheme::System {
        return template.to_owned();
    }
    let opening = template.match_indices("<html").find(|(at, tag)| {
        matches!(
            template.as_bytes().get(at + tag.len()),
            Some(b' ' | b'>' | b'\n' | b'\t' | b'\r')
        )
    });
    let Some((at, tag)) = opening else {
        return template.to_owned();
    };
    let after = at + tag.len();
    let tag_end = template[after..]
        .find('>')
        .map_or(template.len(), |end| after + end);
    if template[after..tag_end].contains("data-theme") {
        return template.to_owned();
    }
    format!(
        "{} data-theme=\"{}\"{}",
        &template[..after],
        theme.as_str(),
        &template[after..]
    )
}

/// The URL a page asks for the brand's file of `kind` by: ours, and the brand's revision in it, so a changed
/// file is fetched anew.
fn asset_url(kind: AssetKind, brand: &Brand) -> String {
    format!("/api/v1/brand/{}?r={}", kind.as_str(), brand.revision)
}

/// The radius tokens a preset other than the stock one sets, each after a `;`; nothing for the stock one,
/// whose values app.css already declares.
fn radius_tokens(radius: Radius) -> String {
    if radius == Radius::Default {
        return String::new();
    }
    RADIUS_TOKENS
        .iter()
        .zip(radius.values())
        .map(|(token, value)| format!(";{token}:{value}"))
        .collect()
}

/// An `@font-face` for each font the brand holds, loaded from our own origin (so the page's `font-src
/// 'self'` holds, and so does a deployment with no way out), shown in the stock face until it arrives.
fn font_faces(brand: &Brand) -> String {
    [
        (AssetKind::FontBody, BODY_FAMILY),
        (AssetKind::FontDisplay, DISPLAY_FAMILY),
    ]
    .into_iter()
    .filter(|(kind, _)| brand.asset(*kind).is_some())
    .map(|(kind, family)| {
        format!(
            "@font-face{{font-family:\"{family}\";src:url(\"{}\") format(\"woff2\");font-weight:100 900;font-style:normal;font-display:swap}}",
            asset_url(kind, brand)
        )
    })
    .collect()
}

/// The typeface tokens the brand's fonts set, each after a `;`: the body font in front of the stock stack,
/// and the display font in front of whatever the body is. Nothing for a font it does not hold.
fn font_tokens(brand: &Brand) -> String {
    let mut tokens = String::new();
    if brand.asset(AssetKind::FontBody).is_some() {
        tokens.push_str(&format!(";--sans:\"{BODY_FAMILY}\", {STOCK_SANS}"));
    }
    if brand.asset(AssetKind::FontDisplay).is_some() {
        tokens.push_str(&format!(";--display:\"{DISPLAY_FAMILY}\", var(--sans)"));
    }
    tokens
}

/// `template` with its icon links for `brand`: the stock link in place while the brand has neither a
/// favicon nor a mark, else a link to the first of them with the type read from its bytes; a second one,
/// for a system that prefers dark, when there is a dark favicon; and an `apple-touch-icon` from the first
/// of them that is a PNG, the one type a home screen takes. A template without the stock link is left as
/// it is: it is not the page this knows how to change.
fn with_icon_links(template: &str, brand: &Brand) -> String {
    let Some(at) = template.find(STOCK_ICON_LINK) else {
        return template.to_owned();
    };
    let link = |kind: AssetKind, content_type: AssetType, media: &str| {
        format!(
            "<link rel=\"icon\" href=\"{}\" type=\"{}\"{media} />",
            asset_url(kind, brand),
            content_type.content_type()
        )
    };
    let mut links = ICON_CHAIN
        .into_iter()
        .find_map(|kind| brand.asset(kind))
        .map_or_else(
            || STOCK_ICON_LINK.to_owned(),
            |icon| link(icon.kind, icon.content_type, ""),
        );
    if let Some(dark) = brand.asset(AssetKind::FaviconDark) {
        links.push_str(&link(
            dark.kind,
            dark.content_type,
            " media=\"(prefers-color-scheme: dark)\"",
        ));
    }
    if let Some(touch) = ICON_CHAIN
        .into_iter()
        .filter_map(|kind| brand.asset(kind))
        .find(|icon| icon.content_type == AssetType::Png)
    {
        links.push_str(&format!(
            "<link rel=\"apple-touch-icon\" href=\"{}\" />",
            asset_url(touch.kind, brand)
        ));
    }
    format!(
        "{}{links}{}",
        &template[..at],
        &template[at + STOCK_ICON_LINK.len()..]
    )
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

/// The built page with its URLs written from the root (`/assets/...`), which is how a page served at `/`
/// names its files. The build writes them relative (`./assets/...`) so that a page under a path prefix can
/// resolve them against its `<base>`; served at the root, that would break a deep link (`/flows/3` would ask
/// for `/flows/assets/...`), so the root page is the one the build would have written for `/`.
fn rooted(template: &str) -> String {
    template
        .replace("src=\"./", "src=\"/")
        .replace("href=\"./", "href=\"/")
}

/// `page` (written from the root) for a deployment served under `prefix` (`/pbx`): its `<base>` named first in
/// the head, and every URL in it relative, which the browser resolves against that base. Where the page has
/// no `<head>` there is nowhere to name a base, and it is returned as it is.
fn under_prefix(page: &str, prefix: &str) -> String {
    let Some(head) = page.find("<head>") else {
        tracing::warn!("index.html has no <head>; it is served without the path prefix");
        return page.to_owned();
    };
    let at = head + "<head>".len();
    let relative = |text: &str| {
        text.replace("src=\"/", "src=\"")
            .replace("href=\"/", "href=\"")
            .replace("url(\"/", "url(\"")
    };
    format!(
        "{}<base href=\"{}/\" />{}",
        &page[..at],
        escape_html(prefix),
        relative(&page[at..])
    )
}

fn index(template: &[u8], brand: Option<&Brand>, prefix: Option<&str>) -> Response {
    let page = match std::str::from_utf8(template) {
        Ok(text) => {
            let page = page_for(&rooted(text), brand);
            match prefix {
                Some(prefix) => under_prefix(&page, prefix),
                None => page,
            }
        }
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
    let mut response = (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        page,
    )
        .into_response();
    // The same path is a different page under a prefix, so a cache must not hand one to the other.
    response.headers_mut().append(
        header::VARY,
        HeaderValue::from_static(crate::forwarded_prefix::HEADER),
    );
    if prefix.is_some() {
        // The policy's `base-uri` must let this page name its base; see `ResponseHeaders`.
        response.extensions_mut().insert(NamesBase);
    }
    response
}

/// Serve a UI file, or the app for any other path.
pub async fn serve(State(state): State<AppState>, request: Request) -> Response {
    // Only the head is needed, and a body is not shared across the awaits below.
    let (parts, _body) = request.into_parts();
    let request = Head::from_parts(parts, ());
    let path = request.uri().path().trim_start_matches('/').to_owned();
    // Single-organisation mode has no operator console and no page a link opens: they are not there.
    if state.single_organisation.is_some() && !crate::single_organisation::ui_is_served(&path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if (path == FAVICON || path == FAVICON_ICO)
        && let Some(brand) = brand_for(&state, &request).await
    {
        for kind in ICON_CHAIN
            .into_iter()
            .filter(|kind| brand.asset(*kind).is_some())
        {
            match branding::asset(&state.database, kind).await {
                Ok(Some(icon)) => return mark_response(icon, request.headers()),
                // Removed between the two reads: the next in the chain is right.
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(%error, kind = kind.as_str(), "the brand's icon could not be read; the stock icon is served");
                    break;
                }
            }
        }
    }
    // A browser asking for the icon by its traditional name gets the stock icon: the kit's ICO when the bundle
    // has it, else the SVG, each as its own type.
    if path == FAVICON_ICO
        && let Some(response) = file(FAVICON_ICO).or_else(|| file(FAVICON))
    {
        return response;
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
            let prefix = request.extensions().get::<ForwardedPrefix>();
            index(
                &asset.data,
                brand.as_ref(),
                prefix.map(|prefix| prefix.0.as_str()),
            )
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
            "<style>:root{--brand-accent:#e8541e;--tube-start:#e8541e;--tube-end:#e8541e;--tube:linear-gradient(120deg, #e8541e, #e8541e)}</style></head>"
        ));
        // Nothing else of the page changed: taking the style out gives the page back.
        let without_style = page.replace(
            "<style>:root{--brand-accent:#e8541e;--tube-start:#e8541e;--tube-end:#e8541e;--tube:linear-gradient(120deg, #e8541e, #e8541e)}</style>",
            "",
        );
        assert_eq!(without_style, SOURCE_INDEX);
    }

    /// The page the build writes: Vite's own, with relative URLs and the bundle's tags in its head.
    const BUILT_INDEX: &str = "<!doctype html>\n<html lang=\"en\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <link rel=\"icon\" href=\"./favicon.svg\" type=\"image/svg+xml\" /><link rel=\"apple-touch-icon\" href=\"./brand/apple-touch-icon.png\" />\n    <title>SIPhon PBX</title>\n    <script src=\"./theme.js\"></script>\n    <script type=\"module\" crossorigin src=\"./assets/index-D1FiuQXT.js\"></script>\n    <link rel=\"stylesheet\" crossorigin href=\"./assets/index-n93xv-Ql.css\">\n  </head>\n  <body>\n    <div id=\"root\"></div>\n  </body>\n</html>\n";

    /// Every URL the page writes in `src`, `href` or `url(...)`.
    fn urls(page: &str) -> Vec<&str> {
        // The base is the one URL that starts at the root: it is what the others are relative to.
        let page = match page.find("<base ") {
            Some(at) => &page[page[at..].find("/>").map_or(at, |end| at + end + 2)..],
            None => page,
        };
        let mut found = Vec::new();
        for marker in ["src=\"", "href=\"", "url(\""] {
            for piece in page.split(marker).skip(1) {
                if let Some(end) = piece.find('"') {
                    found.push(&piece[..end]);
                }
            }
        }
        found
    }

    #[test]
    fn at_the_root_the_built_page_names_its_files_from_the_root_as_a_build_for_the_root_would() {
        let page = page_for(&rooted(BUILT_INDEX), Some(&Brand::stock()));
        assert!(!page.contains("<base"), "{page}");
        for url in urls(&page) {
            assert!(url.starts_with('/') || url.starts_with("data:"), "{url}");
        }
        assert!(page.contains("src=\"/assets/index-D1FiuQXT.js\""));
        assert!(page.contains("href=\"/favicon.svg\""));
        // The stock icon links are the ones the brand replaces: they are still found in the built page.
        let branded = Brand {
            product_name: "Example Voice".to_owned(),
            ..Brand::stock()
        };
        assert!(rooted(BUILT_INDEX).contains(STOCK_ICON_LINK));
        assert_eq!(
            with_icon_links(&rooted(BUILT_INDEX), &branded),
            rooted(BUILT_INDEX)
        );
    }

    #[test]
    fn under_a_prefix_the_page_names_its_base_first_and_no_url_starts_at_the_root() {
        let page = under_prefix(
            &page_for(&rooted(BUILT_INDEX), Some(&Brand::stock())),
            "/pbx",
        );
        let head = page.find("<head>").expect("head") + "<head>".len();
        assert!(
            page[head..].starts_with("<base href=\"/pbx/\" />"),
            "{page}"
        );
        assert_eq!(page.matches("<base").count(), 1);
        for url in urls(&page) {
            assert!(!url.starts_with('/'), "{url}\n{page}");
        }
        assert!(page.contains("src=\"assets/index-D1FiuQXT.js\""));
        assert!(page.contains("src=\"theme.js\""));
        assert!(page.contains("href=\"favicon.svg\""));
    }

    #[test]
    fn the_brand_files_the_page_names_are_relative_under_a_prefix_too() {
        let brand = Brand {
            assets: [
                (AssetKind::FontBody, AssetType::Woff2),
                (AssetKind::Favicon, AssetType::Svg),
            ]
            .into_iter()
            .map(|(kind, content_type)| branding::AssetSummary {
                kind,
                content_type,
                sha256: "0".repeat(64),
                bytes: 1,
            })
            .collect(),
            ..Brand::stock()
        };
        let rooted_page = page_for(&rooted(BUILT_INDEX), Some(&brand));
        assert!(
            rooted_page.contains("url(\"/api/v1/brand/font_body?r="),
            "{rooted_page}"
        );
        let page = under_prefix(&rooted_page, "/api/cores/0f3c/pbx");
        assert!(page.contains("<base href=\"/api/cores/0f3c/pbx/\" />"));
        assert!(page.contains("url(\"api/v1/brand/font_body?r="), "{page}");
        assert!(page.contains("href=\"api/v1/brand/favicon?r="), "{page}");
        for url in urls(&page) {
            assert!(!url.starts_with('/'), "{url}");
        }
    }

    #[test]
    fn a_prefix_is_escaped_where_it_is_written() {
        // The header check keeps quotes out; the page does not rely on it.
        let page = under_prefix(BUILT_INDEX, "/a\"><script>x</script>");
        assert!(!page.contains("<script>x"), "{page}");
        assert!(page.contains("&quot;&gt;&lt;script&gt;"), "{page}");
    }

    #[test]
    fn only_a_page_under_a_prefix_is_marked_as_naming_a_base() {
        let plain = index(BUILT_INDEX.as_bytes(), None, None);
        assert!(plain.extensions().get::<NamesBase>().is_none());
        let prefixed = index(BUILT_INDEX.as_bytes(), None, Some("/pbx"));
        assert!(prefixed.extensions().get::<NamesBase>().is_some());
    }

    #[test]
    fn a_page_with_no_head_has_nowhere_for_a_base() {
        assert_eq!(under_prefix("<p>x</p>", "/pbx"), "<p>x</p>");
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
    /// `brand` holding a file of each of `kinds`, of the type given.
    fn holding(brand: Brand, kinds: &[(AssetKind, AssetType)]) -> Brand {
        use siphon_pbx_core::branding::AssetSummary;
        Brand {
            assets: kinds
                .iter()
                .map(|(kind, content_type)| AssetSummary {
                    kind: *kind,
                    content_type: *content_type,
                    sha256: "0".repeat(64),
                    bytes: 1,
                })
                .collect(),
            revision: 7,
            ..brand
        }
    }

    /// The `<head>` of `page`.
    fn head(page: &str) -> &str {
        page.split("</head>").next().unwrap_or_default()
    }

    #[test]
    fn the_page_is_built_with_the_stock_icon_link_this_rewrites() {
        assert_eq!(SOURCE_INDEX.matches(STOCK_ICON_LINK).count(), 1);
        // And the stock brand, or one with no icon of its own, leaves it exactly as it is.
        for brand in [
            Brand::stock(),
            custom_brand(),
            holding(custom_brand(), &[(AssetKind::LogoLight, AssetType::Png)]),
        ] {
            let page = render_index(SOURCE_INDEX, &brand);
            assert!(page.contains(STOCK_ICON_LINK), "{page}");
            // The kit's home screen icon goes with the stock icon, and with nothing else.
            assert_eq!(
                page.matches("rel=\"apple-touch-icon\"").count(),
                1,
                "{page}"
            );
            assert_eq!(page.matches("rel=\"icon\"").count(), 1);
        }
    }

    #[test]
    fn a_mark_is_the_tab_icon_with_its_true_type_and_a_png_one_is_the_home_screen_icon_too() {
        let png = render_index(
            SOURCE_INDEX,
            &holding(custom_brand(), &[(AssetKind::Mark, AssetType::Png)]),
        );
        assert!(
            head(&png).contains(
                "<link rel=\"icon\" href=\"/api/v1/brand/mark?r=7\" type=\"image/png\" />"
            ),
            "{png}"
        );
        assert!(
            !png.contains("image/svg+xml"),
            "no longer claimed an SVG: {png}"
        );
        assert!(
            head(&png)
                .contains("<link rel=\"apple-touch-icon\" href=\"/api/v1/brand/mark?r=7\" />"),
            "{png}"
        );
        // An SVG mark is an icon but no home screen takes it.
        let svg = render_index(
            SOURCE_INDEX,
            &holding(custom_brand(), &[(AssetKind::Mark, AssetType::Svg)]),
        );
        assert!(svg.contains(
            "<link rel=\"icon\" href=\"/api/v1/brand/mark?r=7\" type=\"image/svg+xml\" />"
        ));
        assert!(!svg.contains("apple-touch-icon"), "{svg}");
    }

    #[test]
    fn a_favicon_comes_before_the_mark_and_a_dark_one_is_offered_to_a_dark_system() {
        let page = render_index(
            SOURCE_INDEX,
            &holding(
                custom_brand(),
                &[
                    (AssetKind::Mark, AssetType::Png),
                    (AssetKind::Favicon, AssetType::Ico),
                    (AssetKind::FaviconDark, AssetType::Svg),
                ],
            ),
        );
        let head = head(&page);
        assert!(
            head.contains(
                "<link rel=\"icon\" href=\"/api/v1/brand/favicon?r=7\" type=\"image/x-icon\" />"
            ),
            "{head}"
        );
        assert!(
            head.contains("<link rel=\"icon\" href=\"/api/v1/brand/favicon_dark?r=7\" type=\"image/svg+xml\" media=\"(prefers-color-scheme: dark)\" />"),
            "{head}"
        );
        // The light one first, so a browser without media queries on icons keeps it.
        assert!(
            head.find("brand/favicon?").unwrap_or(usize::MAX)
                < head.find("favicon_dark").unwrap_or(0)
        );
        assert!(
            !head.contains("<link rel=\"icon\" href=\"/api/v1/brand/mark"),
            "the mark is not the tab icon here: {head}"
        );
        // The ICO is no home screen icon, so the PNG mark is.
        assert!(head.contains("<link rel=\"apple-touch-icon\" href=\"/api/v1/brand/mark?r=7\" />"));
        assert_eq!(head.matches("rel=\"icon\"").count(), 2);
        // A dark favicon alone keeps the stock icon for the light system.
        let dark_only = render_index(
            SOURCE_INDEX,
            &holding(custom_brand(), &[(AssetKind::FaviconDark, AssetType::Png)]),
        );
        assert!(dark_only.contains(STOCK_ICON_LINK), "{dark_only}");
        assert!(dark_only.contains("favicon_dark?r=7\" type=\"image/png\" media="));
        assert_eq!(dark_only.matches("rel=\"apple-touch-icon\"").count(), 1);
    }

    #[test]
    fn a_host_that_is_no_site_keeps_the_stock_icon() {
        let nowhere = page_for(SOURCE_INDEX, None);
        assert!(nowhere.contains(STOCK_ICON_LINK), "{nowhere}");
        assert!(!nowhere.contains("/api/v1/brand/"), "{nowhere}");
        assert!(!nowhere.contains("@font-face"), "{nowhere}");
        // The positive control: the same template on a site with a mark links the mark.
        let site = page_for(
            SOURCE_INDEX,
            Some(&holding(
                custom_brand(),
                &[(AssetKind::Mark, AssetType::Png)],
            )),
        );
        assert!(site.contains("/api/v1/brand/mark?r=7"), "{site}");
    }

    #[test]
    fn a_corner_preset_other_than_the_stock_one_sets_the_radius_tokens() {
        let stock = render_index(SOURCE_INDEX, &custom_brand());
        assert!(!stock.contains("--radius"), "{stock}");
        let round = render_index(
            SOURCE_INDEX,
            &Brand {
                radius: Radius::Round,
                ..custom_brand()
            },
        );
        assert!(
            round.contains("--tube:linear-gradient(120deg, #14b8a6, #0d9488);--radius-xs:6px;--radius-sm:14px;--radius-md:20px;--radius-lg:24px}</style>"),
            "{round}"
        );
        assert!(!round.contains("--radius-round"), "a circle stays a circle");
        let sharp = render_index(
            SOURCE_INDEX,
            &Brand {
                radius: Radius::Sharp,
                ..custom_brand()
            },
        );
        assert!(
            sharp.contains(";--radius-xs:1px;--radius-sm:3px;--radius-md:5px;--radius-lg:6px}")
        );
    }

    /// A brand with a bit of everything, so a change to the page for the default theme has plenty to disturb.
    fn full_brand(default_theme: DefaultTheme) -> Brand {
        Brand {
            radius: Radius::Round,
            accent_dark: Some(colour("#5eead4")),
            default_theme,
            ..holding(
                custom_brand(),
                &[
                    (AssetKind::Mark, AssetType::Png),
                    (AssetKind::FontBody, AssetType::Woff2),
                ],
            )
        }
    }

    #[test]
    fn a_default_theme_of_light_or_dark_is_written_on_the_html_element_before_anything_paints() {
        for (theme, attribute) in [
            (
                DefaultTheme::Light,
                "<html data-theme=\"light\" lang=\"en\">",
            ),
            (DefaultTheme::Dark, "<html data-theme=\"dark\" lang=\"en\">"),
        ] {
            let page = render_index(SOURCE_INDEX, &full_brand(theme));
            assert!(page.contains(attribute), "{page}");
            assert_eq!(page.matches("data-theme").count(), 1, "{page}");
            // On the root element, so before the head, its stylesheet and the theme script.
            assert!(page.find(attribute) < page.find("<head>"), "{page}");
            // And nothing else of the page moved: without the attribute it is the system default's page.
            let without = page.replacen(&format!(" data-theme=\"{}\"", theme.as_str()), "", 1);
            assert_eq!(
                without,
                render_index(SOURCE_INDEX, &full_brand(DefaultTheme::System))
            );
        }
    }

    #[test]
    fn a_default_theme_of_system_leaves_the_page_exactly_as_it_was_rendered_before() {
        for brand in [
            Brand::stock(),
            custom_brand(),
            full_brand(DefaultTheme::System),
        ] {
            let page = render_index(SOURCE_INDEX, &brand);
            assert!(!page.contains("data-theme"), "{page}");
            assert!(page.contains("<html lang=\"en\">"), "{page}");
        }
        // Byte for byte the page main renders for the stock brand: the source with only the brand's style
        // added (the same literal `the_stock_brand_renders_todays_page_with_todays_colours_restated` holds).
        let stock = render_index(SOURCE_INDEX, &Brand::stock());
        assert_eq!(
            stock.replace(
                "<style>:root{--brand-accent:#e8541e;--tube-start:#e8541e;--tube-end:#e8541e;--tube:linear-gradient(120deg, #e8541e, #e8541e)}</style>",
                "",
            ),
            SOURCE_INDEX
        );
        // A host that is no site gets no default of anybody's.
        assert!(!page_for(SOURCE_INDEX, None).contains("data-theme"));
        // The positive control: the same template on a site whose brand defaults to light is marked.
        assert!(
            page_for(SOURCE_INDEX, Some(&full_brand(DefaultTheme::Light)))
                .contains("data-theme=\"light\"")
        );
    }

    #[test]
    fn the_default_theme_goes_only_on_a_real_html_tag_that_carries_none() {
        assert_eq!(
            with_default_theme("<html><head></head></html>", DefaultTheme::Light),
            "<html data-theme=\"light\"><head></head></html>"
        );
        // Not a tag that only begins the same.
        assert_eq!(
            with_default_theme("<htmlx><head></head>", DefaultTheme::Dark),
            "<htmlx><head></head>"
        );
        assert_eq!(
            with_default_theme("<head></head>", DefaultTheme::Dark),
            "<head></head>"
        );
        assert_eq!(
            with_default_theme("<html data-theme=\"dark\">", DefaultTheme::Light),
            "<html data-theme=\"dark\">"
        );
        assert_eq!(
            with_default_theme("<!doctype html>\n<html lang=\"en\">", DefaultTheme::Dark),
            "<!doctype html>\n<html data-theme=\"dark\" lang=\"en\">"
        );
    }

    #[test]
    fn an_uploaded_font_is_declared_from_our_origin_only_when_it_is_set() {
        let none = render_index(SOURCE_INDEX, &custom_brand());
        assert!(!none.contains("@font-face"), "{none}");
        assert!(!none.contains("--sans"), "{none}");
        assert!(!none.contains("--display"), "{none}");

        let body = render_index(
            SOURCE_INDEX,
            &holding(custom_brand(), &[(AssetKind::FontBody, AssetType::Woff2)]),
        );
        assert!(
            body.contains("<style>@font-face{font-family:\"Brand Body\";src:url(\"/api/v1/brand/font_body?r=7\") format(\"woff2\");font-weight:100 900;font-style:normal;font-display:swap}:root{"),
            "{body}"
        );
        assert!(
            body.contains(&format!(";--sans:\"Brand Body\", {STOCK_SANS}}}</style>")),
            "{body}"
        );
        assert!(!body.contains("Brand Display"), "{body}");
        assert_eq!(body.matches("@font-face").count(), 1);

        let both = render_index(
            SOURCE_INDEX,
            &holding(
                custom_brand(),
                &[
                    (AssetKind::FontBody, AssetType::Woff2),
                    (AssetKind::FontDisplay, AssetType::Woff2),
                ],
            ),
        );
        assert_eq!(both.matches("@font-face").count(), 2);
        assert!(both.contains("src:url(\"/api/v1/brand/font_display?r=7\") format(\"woff2\")"));
        assert!(
            both.contains(";--display:\"Brand Display\", var(--sans)}</style>"),
            "{both}"
        );
        // Every URL the page loads a font from is ours: a path on this origin, never a host.
        for source in both.split("src:url(\"").skip(1) {
            assert!(source.starts_with("/api/v1/brand/font_"), "{source}");
        }
        // The style is still one element, after the theme script.
        assert_eq!(both.matches("<style>").count(), 1);
    }

    #[test]
    fn the_stock_typefaces_written_beside_a_brand_font_are_the_stylesheets() {
        let stylesheet = include_str!("../../../web/src/styles/app.css");
        assert!(
            stylesheet.contains(&format!("  --sans: {STOCK_SANS};\n")),
            "app.css declares --sans as {STOCK_SANS}"
        );
        assert!(stylesheet.contains("  --display: \"Space Grotesk\", var(--sans);\n"));
        let web = include_str!("../../../web/src/brand.ts");
        for family in [BODY_FAMILY, DISPLAY_FAMILY] {
            assert!(
                web.contains(&format!("\"{family}\"")),
                "web/src/brand.ts names {family}"
            );
        }
    }
}
