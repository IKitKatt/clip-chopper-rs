use std::path::PathBuf;
use std::process::Command;

fn main() {
    // Windows targets only (including GNU cross-compiles from Linux).
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV")
        .unwrap_or_else(|_| panic!("CARGO_CFG_TARGET_ENV not set for Windows target"));
    match target_env.as_str() {
        "gnu" => embed_gnu(),
        "msvc" => embed_msvc(),
        other => panic!("unsupported Windows target_env {other:?}; resource embedding requires gnu or msvc"),
    }
}

fn embed_msvc() {
    let mut res = winres::WindowsResource::new();
    // No local manifest: GPUI (via gpui_platform on Windows) already embeds
    // one as RT_MANIFEST ID 1; a second one here duplicates ID 1.
    res.set_icon("icon.ico");
    res.set_version_info(winres::VersionInfo::FILETYPE, 1);
    if let Err(e) = res.compile() {
        panic!("winres MSVC resource embedding failed: {e}");
    }
}

fn embed_gnu() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let mut res = winres::WindowsResource::new();
    res.set_icon("icon.ico");
    res.set_version_info(winres::VersionInfo::FILETYPE, 1);
    res.set_output_directory(&out_dir.to_string_lossy());
    let rc = out_dir.join("resource.rc");
    res.write_resource_file(&rc).expect("failed to write resource.rc");
    let obj = out_dir.join("resource.o");
    // GNU cross builds usually ship the prefixed windres (e.g.
    // x86_64-w64-mingw32-windres); fall back to plain windres.
    let candidates: &[&str] = if cfg!(windows) {
        &["windres.exe"]
    } else {
        &["x86_64-w64-mingw32-windres", "i686-w64-mingw32-windres", "windres"]
    };
    let mut status = None;
    for candidate in candidates {
        match Command::new(candidate)
            .arg(format!("-I{manifest_dir}"))
            .arg(&rc)
            .arg(&obj)
            .status()
        {
            Ok(s) => {
                status = Some(s);
                break;
            }
            Err(_) => continue,
        }
    }
    let status = status.expect("no windres executable found");
    if !status.success() {
        panic!("windres failed with exit status {status}");
    }
    // Link the object directly: a static archive of a symbol-less resource
    // object can be dropped by the linker, losing the icon/manifest.
    println!("cargo:rustc-link-arg={}", obj.display());
}
