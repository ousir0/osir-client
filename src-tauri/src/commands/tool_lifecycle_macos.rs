//! Private, per-tool runtime for clean Macs. Installed only on explicit install /
//! repair actions. No login shell profile, system Node, or global package changes.
use super::{
    npm_package_for,
    tool_lifecycle_support::{self as lifecycle, Failure},
    INSTALL_PROBE_TIMEOUT, VERSION_RE,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};
const NODE_VERSION: &str = "24.24.0";
const OWNER: &str = ".osir-cli-v1";

fn archive(arch: &str) -> Option<(&'static str, &'static str)> {
    match arch {
        "aarch64" => Some((
            "arm64",
            "a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14",
        )),
        "x86_64" => Some((
            "x64",
            "584e8ea7a28ae61bd74d550c23883026b6febf7c0def35588a0ff62128875272",
        )),
        _ => None,
    }
}
pub(super) fn supports_repair(tool: &str) -> bool {
    matches!(tool, "gemini" | "dsh" | "opencode") && archive(std::env::consts::ARCH).is_some()
}
fn prefix(tool: &str) -> Option<PathBuf> {
    supports_repair(tool).then(|| {
        crate::config::get_home_dir()
            .join("Library/Application Support/OSIR/cli")
            .join(tool)
    })
}
fn managed(path: &Path, tool: &str) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
        && std::fs::read_to_string(path.join(OWNER)).is_ok_and(|owner| owner == tool)
}
pub(super) fn preferred_entry(tool: &str) -> Option<PathBuf> {
    let root = prefix(tool)?;
    let entry = root.join("bin").join(tool);
    (managed(&root, tool) && root.join("bin/node").is_file() && entry.is_file()).then_some(entry)
}
fn io_failure(e: std::io::Error) -> String {
    lifecycle::io_failure(&e).message()
}
fn install_to(tool: &str, target: &Path, label: &str) -> Result<(), String> {
    if !supports_repair(tool) {
        return Err(Failure::Failed.message());
    }
    let module = npm_package_for(tool).ok_or_else(|| Failure::Failed.message())?;
    let parent = target
        .parent()
        .ok_or_else(|| Failure::Permission.message())?;
    std::fs::create_dir_all(parent).map_err(io_failure)?;
    let prior = match target.symlink_metadata() {
        Ok(_) if managed(target, tool) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        _ => return Err(Failure::Permission.message()),
    };
    let staging = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(parent)
        .map_err(io_failure)?;
    let (arch, digest) =
        archive(std::env::consts::ARCH).ok_or_else(|| Failure::Failed.message())?;
    let dir = format!("node-v{NODE_VERSION}-darwin-{arch}");
    let root = staging.path().join(&dir);
    let file = staging.path().join("node.tar.gz");
    let url = format!("https://nodejs.org/dist/v{NODE_VERSION}/{dir}.tar.gz");
    let mut download = Command::new("/usr/bin/curl");
    download
        .args([
            "-fsS",
            "--proto",
            "=https",
            "--retry",
            "2",
            "--connect-timeout",
            "12",
            "--speed-time",
            "90",
            "--speed-limit",
            "1024",
            "--max-time",
            "600",
            "--max-filesize",
            "75000000",
            "-o",
        ])
        .arg(&file)
        .arg(url);
    lifecycle::run_lifecycle(&mut download, "cli_node_download")?;
    let mut input = std::fs::File::open(&file).map_err(io_failure)?;
    let mut hash = Sha256::new();
    let mut data = [0u8; 65536];
    loop {
        let n = input.read(&mut data).map_err(io_failure)?;
        if n == 0 {
            break;
        }
        hash.update(&data[..n]);
    }
    if format!("{:x}", hash.finalize()) != digest {
        return Err(Failure::NativeIncomplete.message());
    }
    let mut tar = Command::new("/usr/bin/tar");
    tar.current_dir(staging.path()).arg("-xzf").arg(&file);
    lifecycle::run_lifecycle(&mut tar, "cli_runtime_unpack")?;
    let bin = root.join("bin");
    let path = std::env::join_paths([
        bin.as_path(),
        Path::new("/usr/bin"),
        Path::new("/bin"),
        Path::new("/usr/sbin"),
        Path::new("/sbin"),
    ])
    .map_err(|_| Failure::Permission.message())?;
    let mut npm = Command::new(bin.join("node"));
    npm.arg(root.join("lib/node_modules/npm/bin/npm-cli.js"))
        .args(["install", "--global", "--prefix"])
        .arg(&root)
        .args(["--engine-strict", "--no-audit", "--no-fund"])
        .arg(format!("{module}@latest"))
        .env("PATH", &path)
        .current_dir(&root);
    lifecycle::run_lifecycle(&mut npm, label)?;
    let mut probe = Command::new(bin.join(tool));
    probe.env("PATH", &path).current_dir(&root).arg("--version");
    let out = lifecycle::execute(&mut probe, INSTALL_PROBE_TIMEOUT).map_err(Failure::message)?;
    lifecycle::classify(&out).map_err(Failure::message)?;
    if !VERSION_RE.is_match(&String::from_utf8_lossy(&out.stdout)) {
        return Err(Failure::NativeIncomplete.message());
    }
    std::fs::write(root.join(OWNER), tool).map_err(io_failure)?;
    if prior && !managed(target, tool) {
        return Err(Failure::Permission.message());
    }
    let from =
        CString::new(root.as_os_str().as_bytes()).map_err(|_| Failure::Permission.message())?;
    let to =
        CString::new(target.as_os_str().as_bytes()).map_err(|_| Failure::Permission.message())?;
    let mode = if prior {
        libc::RENAME_SWAP
    } else {
        libc::RENAME_EXCL
    };
    // SAFETY: Both NUL-terminated paths are owned until renamex_np returns.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), mode) } != 0 {
        return Err(io_failure(std::io::Error::last_os_error()));
    }
    Ok(())
}
pub(super) fn run(tool: &str, label: &str) -> Result<(), String> {
    let target = prefix(tool).ok_or_else(|| Failure::Failed.message())?;
    install_to(tool, &target, label)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_install_never_replaces_an_unrelated_directory_or_package() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("dsh");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("keep"), "data").unwrap();
        assert!(install_to("dsh", &dir, "fixture").is_err());
        assert!(install_to("unknown", &dir, "fixture").is_err());
        assert_eq!(std::fs::read_to_string(dir.join("keep")).unwrap(), "data");
        assert!(!managed(&dir, "dsh"));
        assert!(prefix("../dsh").is_none());
        assert_ne!(archive("aarch64"), archive("x86_64"));
    }
    #[test]
    #[ignore = "Runs an isolated verified public npm installation with no system Node"]
    fn isolated_mac_without_node() {
        assert_eq!(
            std::env::var("OSIR_TOOL_INSTALL_ACCEPTANCE").as_deref(),
            Ok("1")
        );
        let dir = tempfile::tempdir().unwrap();
        for tool in ["opencode", "dsh", "gemini"] {
            let target = dir.path().join(tool);
            install_to(tool, &target, "fixture").unwrap();
            assert!(managed(&target, tool));
            let path = target.join("bin");
            let version = Command::new(path.join(tool))
                .arg("--version")
                .env(
                    "PATH",
                    std::env::join_paths([
                        path.as_path(),
                        Path::new("/usr/bin"),
                        Path::new("/bin"),
                    ])
                    .unwrap(),
                )
                .output()
                .unwrap();
            assert!(version.status.success());
            let text = String::from_utf8_lossy(&version.stdout);
            println!(
                "isolated mac tool={} version={}",
                tool,
                VERSION_RE.find(&text).unwrap().as_str()
            );
        }
    }
}
