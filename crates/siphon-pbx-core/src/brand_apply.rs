//! Applying the deployment's brand from a directory, for configuration management: `siphon-pbx brand
//! apply <dir> --as <operator>`.
//!
//! The directory holds `brand.yaml` and the files it names. A key the file leaves out keeps the brand's
//! current value, an explicit `null` clears a value that may be empty (the dark accent, the two links, and
//! any of the brand's files), and a value sets it. Everything is checked before anything is written, by the
//! same checks the console's own saves go through ([`branding::check`] and [`branding::sniff_asset`]), so one
//! bad field or file means nothing is written at all; then every change is written in one transaction.
//!
//! Applying is idempotent: the request is compared with the brand as it is (each setting by its checked
//! value, each file by its SHA-256), and when nothing differs nothing is written, the revision is not
//! counted and nothing is recorded. When something does differ, each change is written exactly as the
//! console writes it, so the audit log gains the same entries under the operator named with `--as`, and the
//! revision is counted once per change, as the console counts it.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Deserializer};

use crate::branding::{
    self, AssetKind, AssetType, Brand, BrandError, BrandSettings, DefaultTheme, Radius,
};
use crate::db::Database;
use crate::error::Error;
use crate::operators::SessionOperator;

/// The file in the brand directory that describes the brand.
pub const BRAND_FILE: &str = "brand.yaml";
/// The largest `brand.yaml`, in bytes: a brand described in more than this is not a brand.
pub const MAX_BRAND_FILE_BYTES: usize = 64 * 1024;

/// What a key of `brand.yaml` asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Change<T> {
    /// The key is absent: keep the current value.
    #[default]
    Keep,
    /// The key is `null`: clear the value, where it may be empty.
    Clear,
    /// The key has a value: set it.
    Set(T),
}

/// A key that is present: `null` clears, a value sets. An absent key never reaches this, and is
/// [`Change::Keep`] by its default.
fn present<'de, D, T>(deserializer: D) -> Result<Change<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(match Option::<T>::deserialize(deserializer)? {
        Some(value) => Change::Set(value),
        None => Change::Clear,
    })
}

/// `brand.yaml`: every setting of the brand, each optional, and the brand's files by kind.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrandFile {
    #[serde(default, deserialize_with = "present")]
    pub product_name: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub accent: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub accent_dark: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub gradient_start: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub gradient_end: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub sip_product: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub show_release: Change<bool>,
    #[serde(default, deserialize_with = "present")]
    pub radius: Change<Radius>,
    #[serde(default, deserialize_with = "present")]
    pub default_theme: Change<DefaultTheme>,
    #[serde(default, deserialize_with = "present")]
    pub support_url: Change<String>,
    #[serde(default, deserialize_with = "present")]
    pub docs_url: Change<String>,
    /// Each kind of file, by a path relative to the brand directory, or `null` to remove it. A kind left out
    /// keeps the file it has.
    #[serde(default)]
    pub assets: BTreeMap<AssetKind, Option<String>>,
}

impl BrandFile {
    /// Each setting that has no empty value, and whether the file asks to clear it, which is refused rather
    /// than read as anything.
    fn not_nullable(&self) -> [(&'static str, bool); 8] {
        [
            ("product_name", self.product_name == Change::Clear),
            ("accent", self.accent == Change::Clear),
            ("gradient_start", self.gradient_start == Change::Clear),
            ("gradient_end", self.gradient_end == Change::Clear),
            ("sip_product", self.sip_product == Change::Clear),
            ("show_release", self.show_release == Change::Clear),
            ("radius", self.radius == Change::Clear),
            ("default_theme", self.default_theme == Change::Clear),
        ]
    }
}

/// One reason the brand was not applied, naming the key or file it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The key of `brand.yaml`, or `assets.<kind>`.
    pub what: String,
    pub reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.what, self.reason)
    }
}

fn refusals_text(refusals: &[Refusal]) -> String {
    refusals
        .iter()
        .map(|refusal| format!("\n  {refusal}"))
        .collect()
}

/// Why the brand was not applied. Whatever the reason, nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// `brand.yaml` could not be read, or is not a brand file.
    #[error("{0}")]
    Unusable(String),
    /// A setting or a file was refused.
    #[error("the brand was not applied, and nothing was written:{}", refusals_text(.0))]
    Refused(Vec<Refusal>),
    #[error(transparent)]
    Database(#[from] Error),
}

/// The key of `brand.yaml` a refusal from [`branding::check`] or [`branding::sniff_asset`] is about.
fn key_of(error: &BrandError) -> String {
    match error {
        BrandError::ProductNameEmpty
        | BrandError::ProductNameTooLong
        | BrandError::ProductNameControlCharacter => "product_name".to_owned(),
        BrandError::NotAColour { field, .. } => match *field {
            "dark accent" => "accent_dark",
            "gradient start" => "gradient_start",
            "gradient end" => "gradient_end",
            _ => "accent",
        }
        .to_owned(),
        BrandError::AccentTooLight { .. } => "accent".to_owned(),
        BrandError::DarkAccentUnreadable { .. } => "accent_dark".to_owned(),
        BrandError::SipProductEmpty
        | BrandError::SipProductTooLong
        | BrandError::SipProductGrammar(_)
        | BrandError::SipProductScannerSignature(_) => "sip_product".to_owned(),
        BrandError::AssetEmpty(kind)
        | BrandError::AssetTooLarge(kind)
        | BrandError::AssetWrongType(kind) => format!("assets.{}", kind.as_str()),
        BrandError::LinkTooLong { field }
        | BrandError::LinkScheme { field, .. }
        | BrandError::LinkMalformed { field } => match *field {
            "support" => "support_url",
            _ => "docs_url",
        }
        .to_owned(),
    }
}

/// The keys whose value is a colour, which YAML reads as `null` when written unquoted: `#` starts a comment.
const COLOUR_KEYS: [&str; 4] = ["accent", "accent_dark", "gradient_start", "gradient_end"];

/// Read `text` as `brand.yaml`.
///
/// A colour written without quotes is refused before it is read, because YAML takes `accent: #9a3412` as
/// `accent: null` followed by a comment: for the dark accent that would quietly clear it.
pub fn parse(text: &str) -> Result<BrandFile, ApplyError> {
    let unquoted: Vec<Refusal> = text
        .lines()
        .filter_map(|line| {
            let (key, value) = line.trim_start().split_once(':')?;
            (COLOUR_KEYS.contains(&key.trim_end()) && value.trim_start().starts_with('#')).then(
                || Refusal {
                    what: key.trim_end().to_owned(),
                    reason:
                        "write the colour in quotes, such as \"#9a3412\": unquoted, YAML reads \
                             # as the start of a comment and the value as null"
                            .to_owned(),
                },
            )
        })
        .collect();
    if !unquoted.is_empty() {
        return Err(ApplyError::Refused(unquoted));
    }
    // A file holding nothing, or only comments, asks for nothing.
    let file: Option<BrandFile> = crate::config::from_yaml(text).map_err(|error| {
        ApplyError::Unusable(format!("{BRAND_FILE} is not a brand file: {error}"))
    })?;
    Ok(file.unwrap_or_default())
}

/// One of the brand's files, read and its type read from its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedAsset {
    content_type: AssetType,
    sha256: String,
    bytes: Vec<u8>,
}

/// `brand.yaml` and the files it names, read and each file checked: what [`apply`] takes.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    file: BrandFile,
    /// Each kind the file names: its file, or `None` to remove it.
    assets: BTreeMap<AssetKind, Option<PreparedAsset>>,
}

/// Why `relative` may not be read from the brand directory, or `None` when it may be looked at: a
/// relative path that only descends. Where it really leads, through a link, is checked after.
fn lexical_problem(relative: &str) -> Option<&'static str> {
    let path = Path::new(relative);
    if relative.is_empty() {
        return Some("is empty");
    }
    if path.is_absolute() {
        return Some("is absolute; name a file inside the brand directory, relative to it");
    }
    path.components().find_map(|component| match component {
        Component::Normal(_) | Component::CurDir => None,
        Component::ParentDir => Some("leaves the brand directory through .."),
        Component::RootDir | Component::Prefix(_) => {
            Some("is absolute; name a file inside the brand directory, relative to it")
        }
    })
}

/// Read `relative` from `directory` (already canonical), at most `limit` bytes and one more, so a file
/// too large is known to be without reading all of it. Refused when it is not a regular file inside the
/// directory, whatever link leads there.
fn read_inside(directory: &Path, relative: &str, limit: usize) -> Result<Vec<u8>, String> {
    if let Some(problem) = lexical_problem(relative) {
        return Err(format!("{relative:?} {problem}"));
    }
    let resolved = directory
        .join(relative)
        .canonicalize()
        .map_err(|error| format!("cannot read {relative:?}: {error}"))?;
    if !resolved.starts_with(directory) {
        return Err(format!(
            "{relative:?} leads outside the brand directory through a link"
        ));
    }
    if !resolved.is_file() {
        return Err(format!("{relative:?} is not a file"));
    }
    let file = std::fs::File::open(&resolved)
        .map_err(|error| format!("cannot read {relative:?}: {error}"))?;
    let mut bytes = Vec::new();
    file.take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {relative:?}: {error}"))?;
    Ok(bytes)
}

/// Read the brand directory: `brand.yaml`, then every file it names, each checked for its kind. Every
/// refusal is gathered, so one run names all of them.
pub fn prepare(directory: &Path) -> Result<Prepared, ApplyError> {
    let directory: PathBuf = directory.canonicalize().map_err(|error| {
        ApplyError::Unusable(format!(
            "cannot open the brand directory {}: {error}",
            directory.display()
        ))
    })?;
    let text =
        read_inside(&directory, BRAND_FILE, MAX_BRAND_FILE_BYTES).map_err(ApplyError::Unusable)?;
    if text.len() > MAX_BRAND_FILE_BYTES {
        return Err(ApplyError::Unusable(format!(
            "{BRAND_FILE} is larger than {} KiB",
            MAX_BRAND_FILE_BYTES / 1024
        )));
    }
    let text = String::from_utf8(text)
        .map_err(|_| ApplyError::Unusable(format!("{BRAND_FILE} is not UTF-8 text")))?;
    let file = parse(&text)?;

    let mut refusals: Vec<Refusal> = file
        .not_nullable()
        .into_iter()
        .filter(|(_, cleared)| *cleared)
        .map(|(key, _)| Refusal {
            what: key.to_owned(),
            reason: "cannot be null: it has no empty value; leave the key out to keep the current \
                     value"
                .to_owned(),
        })
        .collect();
    let mut assets = BTreeMap::new();
    for (kind, relative) in &file.assets {
        let what = format!("assets.{}", kind.as_str());
        let Some(relative) = relative else {
            assets.insert(*kind, None);
            continue;
        };
        let read = read_inside(&directory, relative, kind.max_bytes()).and_then(|bytes| {
            branding::sniff_asset(*kind, &bytes)
                .map(|content_type| PreparedAsset {
                    content_type,
                    sha256: branding::digest(&bytes),
                    bytes,
                })
                .map_err(|error| format!("{relative:?}: {error}"))
        });
        match read {
            Ok(asset) => {
                assets.insert(*kind, Some(asset));
            }
            Err(reason) => refusals.push(Refusal { what, reason }),
        }
    }
    if !refusals.is_empty() {
        return Err(ApplyError::Refused(refusals));
    }
    Ok(Prepared { file, assets })
}

/// What applying would change, worked out against the brand as it is.
struct Plan<'a> {
    /// The checked settings, when any of them differs from the brand's.
    settings: Option<branding::CheckedSettings>,
    /// Each file that differs: its new file, or `None` to remove it.
    assets: Vec<(AssetKind, Option<&'a PreparedAsset>)>,
    /// What differs, settings in the order of [`BrandSettings`] and then files in the order of
    /// [`AssetKind::ALL`], each by its `brand.yaml` key or its kind.
    changed: Vec<&'static str>,
    sip_product_changed: bool,
}

/// `change` applied to a value that has no empty value. [`prepare`] refused `null` for every such key, so a
/// [`Change::Clear`] cannot reach here; were one to, it keeps the value rather than inventing one.
fn kept<T: Clone>(change: &Change<T>, current: T) -> T {
    match change {
        Change::Set(value) => value.clone(),
        Change::Keep | Change::Clear => current,
    }
}

/// `change` applied to a value that may be empty.
fn cleared<T: Clone>(change: &Change<T>, current: Option<T>) -> Option<T> {
    match change {
        Change::Keep => current,
        Change::Clear => None,
        Change::Set(value) => Some(value.clone()),
    }
}

fn plan<'a>(current: &Brand, prepared: &'a Prepared) -> Result<Plan<'a>, ApplyError> {
    let file = &prepared.file;
    let wanted = BrandSettings {
        product_name: kept(&file.product_name, current.product_name.clone()),
        accent: kept(&file.accent, current.accent.as_str().to_owned()),
        accent_dark: cleared(
            &file.accent_dark,
            current
                .accent_dark
                .as_ref()
                .map(|colour| colour.as_str().to_owned()),
        ),
        gradient_start: kept(
            &file.gradient_start,
            current.gradient_start.as_str().to_owned(),
        ),
        gradient_end: kept(&file.gradient_end, current.gradient_end.as_str().to_owned()),
        sip_product: kept(&file.sip_product, current.sip_product.clone()),
        show_release: kept(&file.show_release, current.show_release),
        radius: kept(&file.radius, current.radius),
        default_theme: kept(&file.default_theme, current.default_theme),
        support_url: cleared(&file.support_url, current.support_url.clone()),
        docs_url: cleared(&file.docs_url, current.docs_url.clone()),
    };
    let checked = branding::check(&wanted).map_err(|error| {
        ApplyError::Refused(vec![Refusal {
            what: key_of(&error),
            reason: error.to_string(),
        }])
    })?;
    let differing = [
        ("product_name", checked.product_name != current.product_name),
        ("accent", checked.accent != current.accent),
        ("accent_dark", checked.accent_dark != current.accent_dark),
        (
            "gradient_start",
            checked.gradient_start != current.gradient_start,
        ),
        ("gradient_end", checked.gradient_end != current.gradient_end),
        ("sip_product", checked.sip_product != current.sip_product),
        ("show_release", checked.show_release != current.show_release),
        ("radius", checked.radius != current.radius),
        (
            "default_theme",
            checked.default_theme != current.default_theme,
        ),
        ("support_url", checked.support_url != current.support_url),
        ("docs_url", checked.docs_url != current.docs_url),
    ];
    let mut changed: Vec<&'static str> = differing
        .iter()
        .filter(|(_, differs)| *differs)
        .map(|(key, _)| *key)
        .collect();
    let sip_product_changed = changed.contains(&"sip_product");
    let settings = (!changed.is_empty()).then_some(checked);

    let mut assets = Vec::new();
    for (kind, wanted) in &prepared.assets {
        let stored = current.asset(*kind).map(|asset| asset.sha256.as_str());
        let differs = match wanted {
            Some(asset) => stored != Some(asset.sha256.as_str()),
            None => stored.is_some(),
        };
        if differs {
            changed.push(kind.as_str());
            assets.push((*kind, wanted.as_ref()));
        }
    }
    Ok(Plan {
        settings,
        assets,
        changed,
        sip_product_changed,
    })
}

/// Whether to write the changes or only report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Write,
    /// Check everything and report what would change; write nothing.
    Check,
}

/// What applying did, or with [`Mode::Check`] would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Each setting and file that differed, by its `brand.yaml` key or its kind; empty when the brand
    /// already was what the directory describes.
    pub changed: Vec<&'static str>,
    /// Whether the SIP product differed. siphon-sip reads it only when it starts, so a change needs its
    /// configuration rendered again and a restart before the wire carries it.
    pub sip_product_changed: bool,
    /// Whether anything was written: false when nothing differed, and always false with [`Mode::Check`].
    pub written: bool,
    /// The brand's revision afterwards.
    pub revision: i64,
}

/// Apply `prepared` to the deployment's brand, recording each change against `by`, in one transaction: all
/// of it or, when anything is refused, none of it. Nothing differing writes nothing.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    prepared: &Prepared,
    mode: Mode,
) -> Result<Applied, ApplyError> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await.map_err(Error::from)?;
    // Hold the brand while it is compared and written, so a save in the console in between waits rather
    // than being written over by a comparison made before it.
    transaction
        .execute("SELECT id FROM branding FOR UPDATE", &[])
        .await
        .map_err(Error::from)?;
    let current = branding::fetch(&transaction).await?;
    let plan = plan(&current, prepared)?;
    if plan.changed.is_empty() || mode == Mode::Check {
        // Dropping the transaction rolls it back: nothing was written to roll back.
        return Ok(Applied {
            changed: plan.changed,
            sip_product_changed: plan.sip_product_changed,
            written: false,
            revision: current.revision,
        });
    }
    if let Some(checked) = &plan.settings {
        branding::store_settings(&transaction, by, checked).await?;
    }
    for (kind, wanted) in &plan.assets {
        match wanted {
            Some(asset) => {
                branding::store_asset(&transaction, by, *kind, asset.content_type, &asset.bytes)
                    .await?;
            }
            None => {
                branding::remove_asset(&transaction, by, *kind).await?;
            }
        }
    }
    let brand = branding::fetch(&transaction).await?;
    transaction.commit().await.map_err(Error::from)?;
    Ok(Applied {
        changed: plan.changed,
        sip_product_changed: plan.sip_product_changed,
        written: true,
        revision: brand.revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory of its own under the system's temporary directory.
    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-brand-apply-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    fn write(directory: &Path, name: &str, bytes: &[u8]) {
        std::fs::write(directory.join(name), bytes).expect("write");
    }

    const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";

    fn refusals(result: Result<Prepared, ApplyError>) -> Vec<Refusal> {
        match result {
            Err(ApplyError::Refused(refusals)) => refusals,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The `brand.yaml` the architecture document shows, which is what an operator copies.
    fn documented_brand_file() -> &'static str {
        let document = include_str!("../../../docs/architecture.md");
        document
            .split("```yaml\n")
            .skip(1)
            .filter_map(|block| block.split_once("```").map(|(body, _)| body))
            .find(|body| body.starts_with("product_name:"))
            .unwrap_or_else(|| panic!("docs/architecture.md shows no brand.yaml"))
    }

    #[test]
    fn the_documented_brand_file_reads_as_written() {
        let file = parse(documented_brand_file()).expect("the documented brand file");
        assert_eq!(file.product_name, Change::Set("Example Voice".to_owned()));
        assert_eq!(file.accent, Change::Set("#9a3412".to_owned()));
        assert_eq!(file.accent_dark, Change::Set("#fdba74".to_owned()));
        assert_eq!(file.gradient_start, Change::Set("#f97316".to_owned()));
        assert_eq!(file.gradient_end, Change::Set("#9a3412".to_owned()));
        assert_eq!(
            file.sip_product,
            Change::Set("Example-Voice/2.1 (office)".to_owned())
        );
        assert_eq!(file.show_release, Change::Set(false));
        assert_eq!(file.radius, Change::Set(Radius::Round));
        assert_eq!(file.default_theme, Change::Set(DefaultTheme::Light));
        assert_eq!(
            file.support_url,
            Change::Set("mailto:help@example.com".to_owned())
        );
        assert_eq!(
            file.docs_url,
            Change::Set("https://docs.example.com/".to_owned())
        );
        assert_eq!(
            file.assets,
            BTreeMap::from([
                (AssetKind::Mark, Some("mark.svg".to_owned())),
                (AssetKind::LogoLight, Some("logo-light.svg".to_owned())),
                (AssetKind::LogoDark, Some("logo-dark.svg".to_owned())),
                (AssetKind::Favicon, Some("favicon.ico".to_owned())),
                (AssetKind::FontBody, Some("fonts/body.woff2".to_owned())),
            ])
        );
    }

    #[test]
    fn a_bad_value_is_reported_by_its_key_path() {
        match parse("product_name: Example Voice\nassets:\n  mark: [mark.svg]\n") {
            Err(ApplyError::Unusable(message)) => {
                // The kind is an enum, which the key path cannot spell, so it names the section.
                assert!(message.contains(": assets: "), "{message}");
                assert!(message.contains("line 3"), "{message}");
            }
            other => panic!("a list for a file was taken: {other:?}"),
        }
        // The positive control: a path for the file is read.
        assert_eq!(
            parse("product_name: Example Voice\nassets:\n  mark: mark.svg\n")
                .expect("a brand file")
                .assets,
            BTreeMap::from([(AssetKind::Mark, Some("mark.svg".to_owned()))])
        );
    }

    #[test]
    fn only_true_and_false_are_booleans() {
        for word in ["yes", "no", "on", "off", "y", "n"] {
            let text = format!("show_release: {word}\n");
            assert!(
                matches!(parse(&text), Err(ApplyError::Unusable(_))),
                "{text:?} was read as a boolean"
            );
        }
        // The positive control: the YAML 1.2 spellings are read.
        for (word, value) in [
            ("true", true),
            ("false", false),
            ("True", true),
            ("FALSE", false),
        ] {
            let text = format!("show_release: {word}\n");
            assert_eq!(
                parse(&text).expect("a boolean").show_release,
                Change::Set(value),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_merge_key_or_a_repeated_key_is_refused() {
        for text in [
            "<<: {product_name: Example Voice}\n",
            "assets:\n  <<: {mark: mark.svg}\n",
            "product_name: Example Voice\nproduct_name: Other Voice\n",
            "assets:\n  mark: mark.svg\n  mark: other.svg\n",
        ] {
            assert!(
                matches!(parse(text), Err(ApplyError::Unusable(_))),
                "{text:?} was taken"
            );
        }
        // The positive control: an anchor and an alias are plain YAML and are read.
        let file =
            parse("product_name: &name Example Voice\nsip_product: *name\n").expect("an alias");
        assert_eq!(file.sip_product, Change::Set("Example Voice".to_owned()));
    }

    #[test]
    fn an_absent_key_keeps_a_null_clears_and_a_value_sets() {
        let file = parse(
            "product_name: Example Voice\naccent_dark: null\nsupport_url: ~\nshow_release: false\n\
             radius: round\nassets:\n  mark: mark.svg\n  logo_dark: null\n",
        )
        .expect("a brand file");
        assert_eq!(file.product_name, Change::Set("Example Voice".to_owned()));
        assert_eq!(file.accent, Change::Keep);
        assert_eq!(file.accent_dark, Change::Clear);
        assert_eq!(file.support_url, Change::Clear);
        assert_eq!(file.docs_url, Change::Keep);
        assert_eq!(file.show_release, Change::Set(false));
        assert_eq!(file.radius, Change::Set(Radius::Round));
        assert_eq!(
            file.assets,
            BTreeMap::from([
                (AssetKind::Mark, Some("mark.svg".to_owned())),
                (AssetKind::LogoDark, None),
            ])
        );
        // An empty file, or one of comments only, asks for nothing.
        assert_eq!(parse("").expect("empty"), BrandFile::default());
        assert_eq!(
            parse("# nothing yet\n").expect("comments"),
            BrandFile::default()
        );
    }

    #[test]
    fn an_unknown_key_or_kind_is_refused_by_name() {
        for (text, named) in [
            (
                "product_name: Example Voice\ncolour: \"#9a3412\"\n",
                "colour",
            ),
            ("assets:\n  banner: banner.png\n", "banner"),
            ("radius: pointy\n", "pointy"),
            ("default_theme: auto\n", "auto"),
        ] {
            match parse(text) {
                Err(ApplyError::Unusable(message)) => {
                    assert!(message.contains(named), "{message}");
                }
                other => panic!("{text:?} was not refused: {other:?}"),
            }
        }
    }

    #[test]
    fn an_unquoted_colour_is_refused_rather_than_read_as_null() {
        let refused = match parse("accent_dark: #fdba74\n") {
            Err(ApplyError::Refused(refusals)) => refusals,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].what, "accent_dark");
        assert!(refused[0].reason.contains("quotes"), "{}", refused[0]);
        // Quoted, it is a colour; a comment after a quoted one is a comment.
        assert_eq!(
            parse("accent_dark: \"#fdba74\" # the dark theme's\n")
                .expect("a brand file")
                .accent_dark,
            Change::Set("#fdba74".to_owned())
        );
    }

    #[test]
    fn null_is_refused_for_a_setting_that_has_no_empty_value() {
        let directory = scratch("null");
        write(
            &directory,
            BRAND_FILE,
            b"product_name: null\nsip_product:\nshow_release: ~\naccent_dark: null\n",
        );
        let refused = refusals(prepare(&directory));
        let named: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.what.as_str())
            .collect();
        assert_eq!(named, ["product_name", "sip_product", "show_release"]);
        // The positive control: clearing the dark accent alone is taken.
        write(&directory, BRAND_FILE, b"accent_dark: null\n");
        assert!(prepare(&directory).is_ok());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_file_is_read_only_from_inside_the_brand_directory() {
        let root = scratch("escape");
        let directory = root.join("brand");
        std::fs::create_dir_all(directory.join("images")).expect("directory");
        write(&root, "outside.svg", SVG);
        write(&directory.join("images"), "mark.svg", SVG);
        std::os::unix::fs::symlink(root.join("outside.svg"), directory.join("link.svg"))
            .expect("link");
        std::os::unix::fs::symlink(
            directory.join("images/mark.svg"),
            directory.join("inside.svg"),
        )
        .expect("link");

        // The positive control: a file in a subdirectory, and a link that stays inside, are read.
        write(
            &directory,
            BRAND_FILE,
            b"assets:\n  mark: images/mark.svg\n  logo_light: ./inside.svg\n",
        );
        assert!(prepare(&directory).is_ok());

        let outside = root.join("outside.svg");
        for (path, reason) in [
            ("../outside.svg", "leaves the brand directory"),
            ("images/../../outside.svg", "leaves the brand directory"),
            (outside.to_str().expect("UTF-8"), "is absolute"),
            ("link.svg", "through a link"),
            ("images", "is not a file"),
            ("missing.svg", "cannot read"),
        ] {
            write(
                &directory,
                BRAND_FILE,
                format!("assets:\n  mark: {path}\n").as_bytes(),
            );
            let refused = refusals(prepare(&directory));
            assert_eq!(refused.len(), 1, "{path}: {refused:?}");
            assert_eq!(refused[0].what, "assets.mark");
            assert!(refused[0].reason.contains(reason), "{path}: {}", refused[0]);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn brand_yaml_itself_must_be_inside_the_directory() {
        let root = scratch("brand-file-link");
        let directory = root.join("brand");
        std::fs::create_dir_all(&directory).expect("directory");
        write(&root, "elsewhere.yaml", b"product_name: Example Voice\n");
        std::os::unix::fs::symlink(root.join("elsewhere.yaml"), directory.join(BRAND_FILE))
            .expect("link");
        assert!(matches!(
            prepare(&directory),
            Err(ApplyError::Unusable(message)) if message.contains("through a link")
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_bad_file_is_named_at_once_with_its_kind_and_reason() {
        let directory = scratch("bad-files");
        write(
            &directory,
            "font.woff2",
            &[b"wOF2".to_vec(), vec![0; 44]].concat(),
        );
        write(
            &directory,
            "page.svg",
            b"<html><script>alert(1)</script></html>",
        );
        write(
            &directory,
            "huge.png",
            &vec![0; branding::MAX_MARK_BYTES + 10],
        );
        write(
            &directory,
            BRAND_FILE,
            b"assets:\n  logo_light: font.woff2\n  favicon: page.svg\n  mark: huge.png\n  font_body: font.woff2\n",
        );
        let refused = refusals(prepare(&directory));
        let named: Vec<String> = refused.iter().map(ToString::to_string).collect();
        assert_eq!(named.len(), 3, "{named:?}");
        assert!(
            named[0].starts_with("assets.mark: \"huge.png\": the mark is larger than 256 KiB"),
            "{named:?}"
        );
        assert!(
            named[1].starts_with("assets.logo_light: \"font.woff2\": the light logo is not"),
            "{named:?}"
        );
        assert!(
            named[2].starts_with("assets.favicon: \"page.svg\": the favicon is not"),
            "{named:?}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn every_refusal_from_the_checks_names_the_key_of_brand_yaml() {
        let stock = BrandSettings::stock;
        let cases: Vec<(BrandSettings, &str)> = vec![
            (
                BrandSettings {
                    product_name: " ".to_owned(),
                    ..stock()
                },
                "product_name",
            ),
            (
                BrandSettings {
                    accent: "#fbbf24".to_owned(),
                    ..stock()
                },
                "accent",
            ),
            (
                BrandSettings {
                    accent: "teal".to_owned(),
                    ..stock()
                },
                "accent",
            ),
            (
                BrandSettings {
                    accent_dark: Some("#4f46e5".to_owned()),
                    ..stock()
                },
                "accent_dark",
            ),
            (
                BrandSettings {
                    accent_dark: Some("teal".to_owned()),
                    ..stock()
                },
                "accent_dark",
            ),
            (
                BrandSettings {
                    gradient_start: "teal".to_owned(),
                    ..stock()
                },
                "gradient_start",
            ),
            (
                BrandSettings {
                    gradient_end: "teal".to_owned(),
                    ..stock()
                },
                "gradient_end",
            ),
            (
                BrandSettings {
                    sip_product: "a b/".to_owned(),
                    ..stock()
                },
                "sip_product",
            ),
            (
                BrandSettings {
                    support_url: Some("http://example.com".to_owned()),
                    ..stock()
                },
                "support_url",
            ),
            (
                BrandSettings {
                    docs_url: Some("mailto:help@example.com".to_owned()),
                    ..stock()
                },
                "docs_url",
            ),
        ];
        for (settings, key) in cases {
            let error = branding::check(&settings).expect_err("refused");
            assert_eq!(key_of(&error), key, "{error}");
        }
        assert_eq!(
            key_of(&BrandError::AssetWrongType(AssetKind::FaviconDark)),
            "assets.favicon_dark"
        );
    }

    fn prepared(text: &str) -> Prepared {
        Prepared {
            file: parse(text).expect("a brand file"),
            assets: BTreeMap::new(),
        }
    }

    #[test]
    fn the_plan_names_only_what_differs_from_the_brand_as_it_is() {
        let stock = Brand::stock();
        let empty = prepared("");
        let nothing = plan(&stock, &empty).expect("a plan");
        assert!(nothing.changed.is_empty());
        assert!(nothing.settings.is_none());
        // Restating the stock values is no change; colours compare as checked, whatever their case.
        let restating =
            prepared("product_name: SIPhon PBX\naccent: \"#4F46E5\"\nshow_release: true\n");
        let restated = plan(&stock, &restating).expect("a plan");
        assert!(restated.changed.is_empty(), "{:?}", restated.changed);

        let changing = prepared(
            "docs_url: https://docs.example.com\naccent: \"#9a3412\"\nsip_product: Example-Voice/1.0\n",
        );
        let changed = plan(&stock, &changing).expect("a plan");
        assert_eq!(changed.changed, ["accent", "sip_product", "docs_url"]);
        assert!(changed.sip_product_changed);
        assert!(changed.settings.is_some());

        // A default theme is a setting like the rest, and restating the stock one is no change.
        let theme_file = prepared("default_theme: light\n");
        let themed = plan(&stock, &theme_file).expect("a plan");
        assert_eq!(themed.changed, ["default_theme"]);
        assert!(!themed.sip_product_changed);
        assert!(
            plan(&stock, &prepared("default_theme: system\n"))
                .expect("a plan")
                .changed
                .is_empty()
        );

        let light = prepared("accent: \"#fbbf24\"\n");
        let refused = plan(&stock, &light);
        assert!(matches!(
            refused,
            Err(ApplyError::Refused(refusals)) if refusals[0].what == "accent"
        ));
    }

    #[test]
    fn the_plan_compares_files_by_their_digest() {
        let mut current = Brand::stock();
        current.assets.push(branding::AssetSummary {
            kind: AssetKind::Mark,
            content_type: AssetType::Svg,
            sha256: branding::digest(SVG),
            bytes: 0,
        });
        let asset = |bytes: &[u8]| PreparedAsset {
            content_type: AssetType::Svg,
            sha256: branding::digest(bytes),
            bytes: bytes.to_vec(),
        };
        let with = |assets: Vec<(AssetKind, Option<PreparedAsset>)>| Prepared {
            file: BrandFile::default(),
            assets: assets.into_iter().collect(),
        };
        let other: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\"/>";
        let changed = |request: Prepared| plan(&current, &request).expect("a plan").changed;
        assert!(changed(with(vec![(AssetKind::Mark, Some(asset(SVG)))])).is_empty());
        assert_eq!(
            changed(with(vec![(AssetKind::Mark, Some(asset(other)))])),
            ["mark"]
        );
        assert_eq!(changed(with(vec![(AssetKind::Mark, None)])), ["mark"]);
        // Removing a file that is not there is no change.
        assert!(changed(with(vec![(AssetKind::LogoDark, None)])).is_empty());
    }
}
