//! Locators and derived paths: where a record lands, which path segments are
//! safe to build, and the raw digests the store derives file names from.
//!
//! Ported from `apps/server/src/storage.ts` (`memoryLocatorFor`,
//! `assertSafeSegment`, `assertNamespaceDirsStable`, `#locatorFor`,
//! `#absoluteFor`) and the `createHash("sha256")` derivations in
//! `src/persistence/{idempotency,pending}.ts`.

use std::path::{Component, Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::namespaces::encode_namespace;
use memory_core::types::MemoryFrontmatter;

use crate::port::StoreError;

pub const MEMORIES_DIR: &str = "memories";

/// The id shape a locator may carry: `/^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/`
/// plus the explicit `..` refusal.
#[must_use]
pub fn is_safe_segment(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    let mut length = 1;
    for character in characters {
        if !(character.is_ascii_alphanumeric()
            || character == '.'
            || character == '_'
            || character == '-')
        {
            return false;
        }
        length += 1;
    }
    length <= 128 && !value.contains("..")
}

/// `assertSafeSegment`: refuses before any path is built.
pub fn assert_safe_segment(value: &str, what: &str) -> Result<(), StoreError> {
    if !is_safe_segment(value) {
        return Err(StoreError::unsafe_segment(what, value));
    }
    Ok(())
}

/// The day directory of a record: the first ten characters of `created`, which
/// must spell `YYYY-MM-DD`.
#[must_use]
pub fn day_of(iso: &str) -> Option<String> {
    let day: String = iso.chars().take(10).collect();
    let mut characters = day.chars();
    let mut digits = 0_u32;
    for (index, character) in characters.by_ref().enumerate() {
        match index {
            4 | 7 => {
                if character != '-' {
                    return None;
                }
            }
            _ => {
                if !character.is_ascii_digit() {
                    return None;
                }
                digits += 1;
            }
        }
    }
    if digits == 8 && day.chars().count() == 10 {
        Some(day)
    } else {
        None
    }
}

/// The locator a record lands at, so a caller can ask for a file the cache no
/// longer names. Relative, forward slashes, always.
pub fn memory_locator_for(frontmatter: &MemoryFrontmatter) -> Result<String, StoreError> {
    let id = frontmatter
        .id()
        .ok_or_else(|| StoreError::message("memory \"id\" is not a string"))?;
    assert_safe_segment(id, "memory id")?;
    let namespace = frontmatter
        .get("namespace")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| StoreError::message("memory \"namespace\" is not a string"))?;
    let created = frontmatter
        .created()
        .ok_or_else(|| StoreError::message("memory \"created\" is not a string"))?;
    let day = day_of(created).ok_or_else(|| StoreError::not_iso_timestamp(created))?;
    Ok(format!(
        "{}/{MEMORIES_DIR}/{day}/{id}.md",
        encode_namespace(namespace)
    ))
}

/// A configured namespace the encoding would rewrite is refused at startup,
/// with both spellings, because a rewritten namespace would split its records
/// across two trees.
pub fn assert_namespace_dirs_stable(namespaces: &[String]) -> Result<(), StoreError> {
    let rewritten: Vec<String> = namespaces
        .iter()
        .filter(|namespace| encode_namespace(namespace) != **namespace)
        .map(|namespace| {
            format!(
                "{} would be stored as {}",
                JsonValue::from(namespace.as_str()).to_json_string(),
                encode_namespace(namespace)
            )
        })
        .collect();
    if rewritten.is_empty() {
        return Ok(());
    }
    Err(StoreError::message(format!(
        "configured namespace names must use only letters, digits, _ and -: {}; rename the namespace in the config and its directory under the data directory",
        rewritten.join("; ")
    )))
}

/// `path.resolve`: absolute against the current directory and lexically clean.
/// Symlinks are deliberately not resolved, exactly as `path.resolve` leaves
/// them.
#[must_use]
pub fn resolve_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    normalize_lexically(&absolute)
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// The absolute path behind a locator, refused when it leaves the root. The
/// locator may be relative to the root or an absolute path inside it.
pub fn locator_to_absolute(base: &Path, locator: &Path) -> Result<PathBuf, StoreError> {
    let joined = if locator.is_absolute() {
        locator.to_path_buf()
    } else {
        base.join(locator)
    };
    let resolved = normalize_lexically(&joined);
    if !resolved.starts_with(base) {
        return Err(StoreError::locator_escapes(&locator.to_string_lossy()));
    }
    Ok(resolved)
}

/// The relative, forward-slashed handle for an absolute path under the root.
#[must_use]
pub fn path_to_locator(base: &Path, absolute: &Path) -> String {
    let relative = absolute.strip_prefix(base).unwrap_or(absolute);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Node's default `Array.prototype.sort` order: UTF-16 code units, which
/// differs from Rust's byte order for characters above U+FFFF. The filesystem
/// backend sorts file paths this way so a duplicate id resolves to the same
/// file in both engines.
#[must_use]
pub fn js_path_cmp(left: &Path, right: &Path) -> std::cmp::Ordering {
    let left = left.to_string_lossy();
    let right = right.to_string_lossy();
    left.encode_utf16().cmp(right.encode_utf16())
}

/// The raw SHA-256 hex the Node implementation uses for derived file names and
/// keys — deliberately not `memory_core::content_hash::compute_hash`, which
/// normalizes its input first.
#[must_use]
pub fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(text.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter};

    fn ok<T>(result: Result<T, StoreError>, what: &str) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("{what}: {error}"),
        }
    }

    fn refused<T>(result: Result<T, StoreError>, what: &str) -> StoreError {
        match result {
            Ok(_) => panic!("{what}: expected a refusal"),
            Err(error) => error,
        }
    }

    fn frontmatter(id: &str, namespace: &str) -> MemoryFrontmatter {
        MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            namespace,
        )
    }

    #[test]
    fn safe_segments_are_the_node_character_class_plus_no_dotdot() {
        for id in ["mem-1", "a", "A9._-z", &"x".repeat(128)] {
            assert!(is_safe_segment(id), "{id} should be safe");
        }
        for id in [
            "",
            "../../escape",
            "a..b",
            "-leading",
            ".leading",
            "has space",
            "slash/id",
            "back\\slash",
            &"x".repeat(129),
        ] {
            assert!(!is_safe_segment(id), "{id:?} should be unsafe");
        }
    }

    #[test]
    fn unsafe_ids_are_refused_with_the_json_quoted_value() {
        let error = refused(
            assert_safe_segment("../../escape", "memory id"),
            "unsafe id",
        );
        assert_eq!(error.to_string(), "unsafe memory id: \"../../escape\"");
        assert!(assert_safe_segment("mem-1", "memory id").is_ok());
    }

    #[test]
    fn day_of_takes_the_first_ten_characters_when_they_are_a_date() {
        assert_eq!(
            day_of("2026-03-01T00:00:00.000Z"),
            Some("2026-03-01".to_owned())
        );
        assert_eq!(day_of("2026-03-01"), Some("2026-03-01".to_owned()));
        for iso in [
            "yesterday",
            "2026-3-01T00:00:00Z",
            "2026/03/01T00:00:00Z",
            "",
            "2026-03-0",
        ] {
            assert_eq!(day_of(iso), None, "{iso:?} is not an ISO date prefix");
        }
    }

    #[test]
    fn a_locator_names_the_file_a_write_lands_at() {
        assert_eq!(
            ok(
                memory_locator_for(&frontmatter("mem-1", "default")),
                "locator"
            ),
            "default/memories/2026-03-01/mem-1.md"
        );
        assert_eq!(
            ok(
                memory_locator_for(&frontmatter("mem-1", "private:bob")),
                "locator"
            ),
            "private~003abob/memories/2026-03-01/mem-1.md"
        );
        let error = refused(
            memory_locator_for(&frontmatter("../escape", "default")),
            "unsafe id",
        );
        assert_eq!(error.to_string(), "unsafe memory id: \"../escape\"");
    }

    #[test]
    fn a_non_iso_created_timestamp_is_refused() {
        let mut fm = frontmatter("mem-1", "default");
        fm.set("created", "yesterday");
        let error = refused(memory_locator_for(&fm), "non-ISO created");
        assert_eq!(
            error.to_string(),
            "memory \"created\" is not an ISO timestamp: yesterday"
        );
    }

    #[test]
    fn configured_namespaces_the_encoding_would_rewrite_are_refused_with_both_spellings() {
        assert!(
            assert_namespace_dirs_stable(&["default".to_owned(), "team_eu-1".to_owned()]).is_ok()
        );
        let error = refused(
            assert_namespace_dirs_stable(&["default".to_owned(), "team.eu".to_owned()]),
            "rewritten namespace",
        )
        .to_string();
        assert!(error.contains("\"team.eu\""), "{error}");
        assert!(error.contains("team~002eeu"), "{error}");
        assert!(error.contains("rename the namespace"), "{error}");
    }

    #[test]
    fn locators_resolve_relative_to_the_root_and_escapes_are_refused() {
        let base = resolve_path(Path::new("/tmp/nevermem-locator-tests"));
        assert_eq!(
            ok(
                locator_to_absolute(&base, Path::new("default/memories/2026-03-01/mem-1.md")),
                "relative locator"
            ),
            base.join("default")
                .join("memories")
                .join("2026-03-01")
                .join("mem-1.md")
        );
        assert_eq!(
            ok(
                locator_to_absolute(&base, &base.join("x").join("y.md")),
                "absolute locator"
            ),
            base.join("x").join("y.md")
        );
        // The root itself resolves; everything above it does not.
        assert!(locator_to_absolute(&base, Path::new(".")).is_ok());
        for escape in [
            "../outside.md",
            "../../etc/passwd",
            "default/../../../etc/passwd",
        ] {
            let error = refused(
                locator_to_absolute(&base, Path::new(escape)),
                "escaping locator",
            );
            assert_eq!(
                error.to_string(),
                format!("locator escapes the storage root: {escape}")
            );
        }
    }

    #[test]
    fn a_locator_round_trips_back_to_the_same_relative_handle() {
        let base = resolve_path(Path::new("/tmp/nevermem-locator-round-trip"));
        let absolute = base
            .join("default")
            .join("memories")
            .join("2026-03-01")
            .join("mem-1.md");
        let locator = path_to_locator(&base, &absolute);
        assert_eq!(locator, "default/memories/2026-03-01/mem-1.md");
        assert_eq!(
            ok(
                locator_to_absolute(&base, Path::new(&locator)),
                "round trip"
            ),
            absolute
        );
    }

    #[test]
    fn resolve_path_is_absolute_and_lexical() {
        let resolved = resolve_path(Path::new("a/./b/../c"));
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with(Path::new("a").join("c")));
        assert_eq!(resolve_path(Path::new("/x/y/../z")), PathBuf::from("/x/z"));
        assert_eq!(resolve_path(Path::new("/x/../../y")), PathBuf::from("/y"));
    }

    #[test]
    fn the_path_order_is_node_utf16_order() {
        let mut paths = vec![
            PathBuf::from("/root/\u{10000}.md"),
            PathBuf::from("/root/\u{e000}.md"),
            PathBuf::from("/root/b.md"),
        ];
        paths.sort_by(|a, b| js_path_cmp(a, b));
        // U+E000 sorts after the surrogate pair U+10000 in UTF-16 order, the
        // opposite of code-point order.
        assert_eq!(
            paths,
            [
                PathBuf::from("/root/b.md"),
                PathBuf::from("/root/\u{10000}.md"),
                PathBuf::from("/root/\u{e000}.md"),
            ]
        );
    }

    #[test]
    fn sha256_hex_is_the_raw_digest_in_lowercase_hex() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha256_hex("").len(), 64);
    }
}
