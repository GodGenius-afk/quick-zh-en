use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn find_webview2_loader(arch: &str) -> Option<PathBuf> {
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".cargo")))?;

    let registry_src = cargo_home.join("registry").join("src");
    let entries = fs::read_dir(&registry_src).ok()?;

    let mut matches: Vec<PathBuf> = Vec::new();
    for index_entry in entries.flatten() {
        let index_path = index_entry.path();
        if !index_path.is_dir() {
            continue;
        }
        let Ok(crates) = fs::read_dir(&index_path) else {
            continue;
        };
        for crate_entry in crates.flatten() {
            let name = crate_entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("webview2-com-sys-") {
                let candidate = crate_entry
                    .path()
                    .join(arch)
                    .join("WebView2Loader.dll");
                if candidate.is_file() {
                    matches.push(candidate);
                }
            }
        }
    }

    matches.sort();
    matches.pop()
}

fn copy_if_needed(src: &Path, dst: &Path) {
    if let Some(parent) = dst.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let should_copy = match (fs::metadata(src), fs::metadata(dst)) {
        (Ok(sm), Ok(dm)) => sm.len() != dm.len(),
        (Ok(_), Err(_)) => true,
        _ => false,
    };
    if should_copy {
        fs::copy(src, dst).unwrap_or_else(|e| {
            panic!("failed to copy {} to {}: {e}", src.display(), dst.display())
        });
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    let Some(dll_src) = find_webview2_loader(arch) else {
        println!("cargo:warning=WebView2Loader.dll not found in cargo registry cache");
        return;
    };

    if let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) {
        // OUT_DIR is target/<profile>/build/<pkg>-<hash>/out
        if let Some(profile_dir) = out_dir.ancestors().nth(3) {
            copy_if_needed(&dll_src, &profile_dir.join("WebView2Loader.dll"));
            copy_if_needed(
                &dll_src,
                &profile_dir.join("deps").join("WebView2Loader.dll"),
            );
        }
    }
}
