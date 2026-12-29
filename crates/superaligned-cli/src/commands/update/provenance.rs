use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use superaligned_engine::core::compat::state_dir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    Desktop,
    Homebrew,
    Cargo,
    Standalone,
}

impl Provenance {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Homebrew => "homebrew",
            Self::Cargo => "cargo",
            Self::Standalone => "standalone",
        }
    }

    #[must_use]
    pub const fn update_hint(self) -> &'static str {
        match self {
            Self::Desktop => "managed by Superaligned Desktop",
            Self::Homebrew => "run: brew upgrade superaligned",
            Self::Cargo => "installed via Cargo",
            Self::Standalone => "run: superaligned update",
        }
    }

    #[must_use]
    pub const fn refusal_message(self) -> Option<&'static str> {
        match self {
            Self::Desktop => Some(
                "superaligned is managed by Superaligned Desktop; update from Superaligned Desktop, or pass --force to replace it with a standalone install",
            ),
            Self::Homebrew => {
                Some("superaligned was installed via Homebrew; run: brew upgrade superaligned")
            }
            Self::Cargo => Some(
                "superaligned was installed via Cargo; pass --force to replace it with a release binary",
            ),
            Self::Standalone => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvenanceInfo {
    pub provenance: Provenance,
    pub install_target: PathBuf,
    pub marker_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManagedMarker {
    target: Option<String>,
    pub(crate) app_path: Option<String>,
}

fn marker_file(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("cli-managed.json")
}

pub(crate) fn managed_marker(home: &str) -> Option<ManagedMarker> {
    let raw = fs::read_to_string(marker_file(home)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn slash_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn paths_match(a: &Path, b: &Path) -> bool {
    let na: PathBuf = a.components().collect();
    let nb: PathBuf = b.components().collect();
    if na == nb {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    false
}

#[must_use]
pub fn detect_provenance(exe: &Path, home: &str) -> ProvenanceInfo {
    let canonical = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if let Some(marker) = managed_marker(home)
        && let Some(target) = marker.target.as_deref().filter(|t| !t.is_empty())
    {
        let target_path = Path::new(target);
        if paths_match(target_path, exe) || paths_match(target_path, &canonical) {
            return ProvenanceInfo {
                provenance: Provenance::Desktop,
                install_target: target_path.to_path_buf(),
                marker_path: Some(marker_file(home)),
            };
        }
    }
    let raw_s = slash_path(exe);
    let can_s = slash_path(&canonical);
    let has_any = |needle: &str| raw_s.contains(needle) || can_s.contains(needle);
    let provenance = if has_any(".app/Contents/MacOS/superaligned") {
        Provenance::Desktop
    } else if has_any("/Cellar/superaligned/") || has_any("/homebrew/") {
        Provenance::Homebrew
    } else if has_any("/.cargo/bin/") {
        Provenance::Cargo
    } else {
        Provenance::Standalone
    };
    ProvenanceInfo {
        provenance,
        install_target: exe.to_path_buf(),
        marker_path: None,
    }
}
