use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

pub fn program(bin: &Path, text: &str) {
    let draft = bin.with_extension("draft");
    std::fs::write(&draft, text)
        .and_then(|()| std::fs::set_permissions(&draft, std::fs::Permissions::from_mode(0o755)))
        .unwrap_or_else(|e| panic!("{e}"));
    let copied = aclp_hooks::process::command("cp")
        .args([&draft, bin])
        .status();
    assert!(copied.is_ok_and(|s| s.success()));
    std::fs::remove_file(&draft).unwrap_or_else(|e| panic!("{e}"));
}
