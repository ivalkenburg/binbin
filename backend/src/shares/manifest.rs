use std::collections::{BTreeMap, HashMap, HashSet};

use caseless::Caseless;
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use crate::{
    config::Config,
    web::error::{ApiError, Result},
};

use super::{Entry, Expiry, title};

pub const MAX_PATH_BYTES: usize = 1024;
// A path's metadata is bounded even when JSON escapes every byte.
pub const ENVELOPE_PER_ENTRY: usize = MAX_PATH_BYTES * 6 + 512;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    expires_in: Expiry,
    entries: Vec<ManifestEntry>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    path: String,
    #[serde(flatten)]
    entry: DraftEntry,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum DraftEntry {
    File { part: String, size: u64 },
    Directory,
}

pub struct Validated {
    pub title: String,
    pub expires_in: Expiry,
    pub total: u64,
    pub entries: Vec<Entry>,
    pub expected: HashMap<String, usize>,
    pub has_folders: bool,
}

pub(crate) fn is_reserved_stem(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES
        && path.split('/').count() <= 64
        && path.split('/').all(|segment| {
            !segment.is_empty()
                && segment.len() <= 255
                && !segment.ends_with(['.', ' '])
                && !segment.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
                && !segment.chars().any(char::is_control)
                && !is_reserved_stem(segment)
        })
}

fn register_portable_path(paths: &mut HashMap<String, String>, path: &str) -> Result<()> {
    let normalized: String = path.chars().nfd().default_case_fold().nfd().collect();
    if let Some(other) = paths.get(&normalized) {
        if other != path {
            return Err(ApiError::invalid(format!(
                "This path conflicts with “{other}” when extracting a ZIP. Rename one of them."
            ))
            .with_path(path));
        }
    } else {
        paths.insert(normalized, path.to_owned());
    }
    Ok(())
}

pub fn validate(config: &Config, bytes: &[u8]) -> Result<Validated> {
    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|_| ApiError::invalid("The file manifest is malformed."))?;
    if manifest.entries.is_empty() {
        return Err(ApiError::invalid("Add a file or folder to create a share."));
    }
    let entry_limit = |path: &str| {
        ApiError::limit(format!(
            "The share exceeds the limit of {} files and folders.",
            config.max_entries
        ))
        .with_path(path)
    };
    let mut paths = BTreeMap::new();
    let mut portable_paths = HashMap::new();
    let mut total = 0u64;
    let mut parts = HashSet::new();
    for ManifestEntry { path, entry } in manifest.entries {
        if !valid_path(&path) {
            return Err(ApiError::invalid(
                "This path is unsafe or too long. Rename the affected item.",
            )
            .with_path(&path));
        }
        if paths.contains_key(&path) {
            return Err(ApiError::invalid("This path is already in use.").with_path(&path));
        }
        register_portable_path(&mut portable_paths, &path)?;
        if let DraftEntry::File { part, size } = &entry {
            if part.is_empty()
                || part.len() > 40
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || part == "manifest"
            {
                return Err(ApiError::invalid("Invalid file part identifier.").with_path(&path));
            }
            if !parts.insert(part.clone()) {
                return Err(ApiError::invalid("Duplicate file part identifier.").with_path(&path));
            }
            total = total
                .checked_add(*size)
                .filter(|sum| *sum <= config.max_file_bytes)
                .ok_or_else(|| {
                    ApiError::limit("The files exceed the configured byte limit.").with_path(&path)
                })?;
        }
        if paths.len() == config.max_entries {
            return Err(entry_limit(&path));
        }
        paths.insert(path, entry);
    }

    // Count and persist implicit parents as well, including from the browser folder picker.
    let declared: Vec<String> = paths.keys().cloned().collect();
    for path in &declared {
        for (index, _) in path.match_indices('/') {
            let parent = &path[..index];
            match paths.get(parent) {
                Some(DraftEntry::File { .. }) => {
                    return Err(
                        ApiError::invalid("A file is blocking this folder path.").with_path(parent)
                    );
                }
                Some(DraftEntry::Directory) => {}
                None => {
                    if paths.len() == config.max_entries {
                        return Err(entry_limit(parent));
                    }
                    register_portable_path(&mut portable_paths, parent)?;
                    paths.insert(parent.to_owned(), DraftEntry::Directory);
                }
            }
        }
    }

    let mut roots = paths.keys().filter(|path| !path.contains('/'));
    let first = roots.next().expect("validated manifest has a root");
    let fallback = if roots.next().is_none() {
        first
    } else {
        "Files"
    };
    let title = title(&manifest.title, fallback)?;
    let mut expected = HashMap::new();
    let mut has_folders = false;
    let entries = paths
        .into_iter()
        .enumerate()
        .map(|(index, (path, entry))| {
            let id = uuid::Uuid::new_v4().simple().to_string();
            let (kind, size, file_key) = match entry {
                DraftEntry::File { part, size } => {
                    expected.insert(part, index);
                    ("file", size, Some(id.clone()))
                }
                DraftEntry::Directory => {
                    has_folders = true;
                    ("directory", 0, None)
                }
            };
            Entry {
                id,
                path,
                kind: kind.to_owned(),
                size: size as i64,
                file_key,
            }
        })
        .collect();
    Ok(Validated {
        title,
        expires_in: manifest.expires_in,
        total,
        entries,
        expected,
        has_folders,
    })
}
