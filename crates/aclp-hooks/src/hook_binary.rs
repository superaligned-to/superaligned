use std::fs;
use std::path::{Path, PathBuf};

use crate::error::HookError;
use crate::files::{is_executable, write_atomic_bytes};
use crate::paths::HookEnv;

const HOOK_BINARY: &str = "aclp-hook";

pub fn ensure_hook_binary(env: &HookEnv) -> Result<PathBuf, HookError> {
    let exe = std::env::current_exe()?;
    let source = if is_hook_binary(&exe) {
        exe
    } else {
        sibling_hook_binary(&exe, env)
    };
    install_hook_binary(&source, env)
}

pub fn install_hook_binary(source: &Path, env: &HookEnv) -> Result<PathBuf, HookError> {
    let bytes = fs::read(source).map_err(|err| {
        HookError::Io(std::io::Error::new(
            err.kind(),
            format!("cannot read {}: {err}", source.display()),
        ))
    })?;
    let stable = env.hook_binary_path();
    let current = fs::read(&stable).ok();
    if current.as_deref() != Some(bytes.as_slice()) || !is_executable(&stable) {
        write_atomic_bytes(&stable, &bytes, 0o755)?;
    }
    Ok(stable)
}

pub fn sibling_hook_binary(exe: &Path, env: &HookEnv) -> PathBuf {
    let name = env
        .hook_binary_path()
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(HOOK_BINARY));
    exe.with_file_name(name)
}

pub(crate) fn is_hook_binary(exe: &Path) -> bool {
    exe.file_stem().is_some_and(|stem| stem == HOOK_BINARY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_env(tag: &str) -> (PathBuf, HookEnv) {
        let root = std::env::temp_dir().join(format!(
            "aclp-hook-binary-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
        let env = HookEnv::with_paths(&home, &home);
        (root, env)
    }

    #[test]
    fn install_copies_atomically_then_skips_identical_and_replaces_changed() {
        let (root, env) = temp_env("copy");
        let source = root.join("aclp-hook");
        fs::write(&source, b"v1").unwrap_or_else(|e| panic!("{e}"));

        let stable = install_hook_binary(&source, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(stable, env.hook_binary_path());
        assert_eq!(fs::read(&stable).unwrap_or_default(), b"v1");
        assert!(is_executable(&stable));

        let before = fs::metadata(&stable)
            .and_then(|m| m.modified())
            .unwrap_or_else(|e| panic!("{e}"));
        install_hook_binary(&source, &env).unwrap_or_else(|e| panic!("{e}"));
        let after = fs::metadata(&stable)
            .and_then(|m| m.modified())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(before, after);

        fs::write(&source, b"v2").unwrap_or_else(|e| panic!("{e}"));
        install_hook_binary(&source, &env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fs::read(&stable).unwrap_or_default(), b"v2");

        let leftovers: Vec<_> = fs::read_dir(stable.parent().unwrap_or(&root))
            .unwrap_or_else(|e| panic!("{e}"))
            .filter_map(Result::ok)
            .collect();
        assert_eq!(leftovers.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_source_is_an_error_and_leaves_nothing_installed() {
        let (root, env) = temp_env("missing");
        assert!(install_hook_binary(&root.join("nope"), &env).is_err());
        assert!(!env.hook_binary_path().exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sibling_lookup_uses_the_platform_binary_name() {
        let (root, env) = temp_env("sibling");
        let sibling = sibling_hook_binary(&root.join("bin").join("superaligned"), &env);
        assert_eq!(sibling.parent(), Some(root.join("bin").as_path()));
        assert_eq!(sibling.file_name(), env.hook_binary_path().file_name());
        let _ = fs::remove_dir_all(&root);
    }
}
