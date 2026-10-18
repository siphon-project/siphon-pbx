//! What the `apply` commands share: a directory a configuration management tool writes, read safely, and
//! the shape of what they report.
//!
//! `siphon-pbx brand apply` ([`crate::brand_apply`]) and `siphon-pbx voice-bot apply`
//! ([`crate::voice_bot_apply`]) each read one YAML file and the files it names from a directory the operator
//! controls. The rules for reading that directory are the same for both, and are kept in one place so the
//! two cannot come to differ on what "inside the directory" means: a path that is relative and only
//! descends, resolved through any link, and a regular file under the directory once it is.

use std::io::Read as _;
use std::path::{Component, Path};

/// Whether to write the changes or only report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Write,
    /// Check everything and report what would change; write nothing.
    Check,
}

/// One reason a directory was not applied, naming the key or file it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The key of the YAML file, or `assets.<kind>`.
    pub what: String,
    pub reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.what, self.reason)
    }
}

/// Every refusal, one to a line, for an error message.
pub(crate) fn refusals_text(refusals: &[Refusal]) -> String {
    refusals
        .iter()
        .map(|refusal| format!("\n  {refusal}"))
        .collect()
}

/// Why `relative` may not be read from the directory called `label`, or `None` when it may be looked at: a
/// relative path that only descends. Where it really leads, through a link, is checked after.
fn lexical_problem(relative: &str, label: &str) -> Option<String> {
    let path = Path::new(relative);
    let absolute = || format!("is absolute; name a file inside the {label}, relative to it");
    if relative.is_empty() {
        return Some("is empty".to_owned());
    }
    if path.is_absolute() {
        return Some(absolute());
    }
    path.components().find_map(|component| match component {
        Component::Normal(_) | Component::CurDir => None,
        Component::ParentDir => Some(format!("leaves the {label} through ..")),
        Component::RootDir | Component::Prefix(_) => Some(absolute()),
    })
}

/// Read `relative` from `directory` (already canonical, and called `label` in a refusal), at most `limit`
/// bytes and one more, so a file too large is known to be without reading all of it. Refused when it is not
/// a regular file inside the directory, whatever link leads there.
pub(crate) fn read_inside(
    directory: &Path,
    label: &str,
    relative: &str,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if let Some(problem) = lexical_problem(relative, label) {
        return Err(format!("{relative:?} {problem}"));
    }
    let resolved = directory
        .join(relative)
        .canonicalize()
        .map_err(|error| format!("cannot read {relative:?}: {error}"))?;
    if !resolved.starts_with(directory) {
        return Err(format!(
            "{relative:?} leads outside the {label} through a link"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_the_directory_it_is_about() {
        assert_eq!(
            lexical_problem("../x", "voice-bot directory").as_deref(),
            Some("leaves the voice-bot directory through ..")
        );
        assert_eq!(
            lexical_problem("/etc/x", "brand directory").as_deref(),
            Some("is absolute; name a file inside the brand directory, relative to it")
        );
        // The positive control: a path that only descends is let through to be resolved.
        assert_eq!(lexical_problem("./a/b", "brand directory"), None);
    }
}
