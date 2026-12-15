#![forbid(unsafe_code)]

use std::env;
use std::io;
use std::path::Path;

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").map_err(io::Error::other)?;
    let repo_root = Path::new(&manifest_dir)
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("unable to resolve repository root"))?;
    let icon_path = repo_root.join("packaging").join("windows").join("icon.ico");
    if !icon_path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing Windows icon: {}", icon_path.display()),
        ));
    }
    let icon = icon_path
        .to_str()
        .ok_or_else(|| io::Error::other("Windows icon path is not valid UTF-8"))?;

    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed={icon}");

    let binaries = [
        ("superaligned", "Superaligned CLI", "superaligned.exe"),
        ("aclp-hook", "Superaligned ACLP Hook", "aclp-hook.exe"),
        (
            "superaligned-server",
            "Superaligned Memory Engine Server",
            "superaligned-server.exe",
        ),
    ];

    for (bin, description, original_filename) in binaries {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon)
            .set_language(0x0409)
            .set("CompanyName", "Superaligned S.r.l.")
            .set("ProductName", "Superaligned CLI")
            .set("LegalCopyright", "Copyright (c) Superaligned S.r.l.")
            .set("FileDescription", description)
            .set("InternalName", bin)
            .set("OriginalFilename", original_filename);
        res.compile_for(bin)?;
    }

    Ok(())
}
