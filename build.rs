use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let host_arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        "x64"
    };

    let pf86 = env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let kits_bin = pf86.join("Windows Kits").join("10").join("bin");
    let entries = fs::read_dir(&kits_bin).ok()?;

    let mut versions: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();

    for ver_dir in versions.into_iter().rev() {
        let preferred = ver_dir.join(host_arch).join("rc.exe");
        if preferred.is_file() {
            return Some(preferred);
        }
        let fallback = ver_dir.join("x64").join("rc.exe");
        if fallback.is_file() {
            return Some(fallback);
        }
    }

    None
}

fn parse_version_tuple(version: &str) -> (u16, u16, u16, u16) {
    let mut parts = version
        .split('.')
        .map(|s| s.split('-').next().unwrap_or(s).parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    (major, minor, patch, build)
}

fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn compile_windows_resources(out_dir: &Path) {
    let manifest_dir = match env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => return,
    };
    let icon_path = manifest_dir.join("assets").join("app.ico");
    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_string());
    let (v1, v2, v3, v4) = parse_version_tuple(&pkg_version);
    let icon_line = if icon_path.is_file() {
        let escaped = icon_path.to_string_lossy().replace('\\', "/");
        format!("1 ICON \"{escaped}\"\r\n")
    } else {
        println!("cargo:warning=assets/app.ico not found; embedding VERSIONINFO only");
        String::new()
    };

    let rc_content = format!(
        "{icon_line}\
1 VERSIONINFO\r\n\
FILEVERSION {v1},{v2},{v3},{v4}\r\n\
PRODUCTVERSION {v1},{v2},{v3},{v4}\r\n\
FILEFLAGSMASK 0x3fL\r\n\
FILEFLAGS 0x0L\r\n\
FILEOS 0x40004L\r\n\
FILETYPE 0x1L\r\n\
FILESUBTYPE 0x0L\r\n\
BEGIN\r\n\
    BLOCK \"StringFileInfo\"\r\n\
    BEGIN\r\n\
        BLOCK \"040904B0\"\r\n\
        BEGIN\r\n\
            VALUE \"CompanyName\", \"GodGenius-afk\\0\"\r\n\
            VALUE \"FileDescription\", \"QuickZhEn 快捷雙向中英翻譯\\0\"\r\n\
            VALUE \"FileVersion\", \"{pkg_version}\\0\"\r\n\
            VALUE \"InternalName\", \"quick-zh-en\\0\"\r\n\
            VALUE \"OriginalFilename\", \"quick-zh-en.exe\\0\"\r\n\
            VALUE \"ProductName\", \"QuickZhEn\\0\"\r\n\
            VALUE \"ProductVersion\", \"{pkg_version}\\0\"\r\n\
        END\r\n\
    END\r\n\
    BLOCK \"VarFileInfo\"\r\n\
    BEGIN\r\n\
        VALUE \"Translation\", 0x0409, 1200\r\n\
    END\r\n\
END\r\n"
    );

    let rc_path = out_dir.join("quick_zh_en.rc");
    let res_path = out_dir.join("quick_zh_en.res");
    if let Err(e) = fs::write(&rc_path, encode_utf16le_bom(&rc_content)) {
        println!("cargo:warning=failed to write Windows resource script: {e}");
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=rc.exe not found; skipping Windows VERSIONINFO and icon resource");
        return;
    };

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe failed with status {s}; skipping Windows resource");
        }
        Err(e) => {
            println!("cargo:warning=failed to invoke rc.exe ({}): {e}", rc_exe.display());
        }
    }
}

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
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    if let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) {
        if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            compile_windows_resources(&out_dir);
        }

        // OUT_DIR is target/<profile>/build/<pkg>-<hash>/out
        if let Some(dll_src) = find_webview2_loader(arch) {
            if let Some(profile_dir) = out_dir.ancestors().nth(3) {
                copy_if_needed(&dll_src, &profile_dir.join("WebView2Loader.dll"));
                copy_if_needed(
                    &dll_src,
                    &profile_dir.join("deps").join("WebView2Loader.dll"),
                );
            }
        } else {
            println!("cargo:warning=WebView2Loader.dll not found in cargo registry cache");
        }
    }
}
