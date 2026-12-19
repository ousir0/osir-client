//! Private, per-tool runtime for clean Macs. Installed only on explicit install /
//! repair actions. No login shell profile, system Node, or global package changes.
use super::{
    npm_package_for,
    tool_lifecycle_support::{self as lifecycle, Failure},
    ShellProbe, INSTALL_PROBE_TIMEOUT, VERSION_RE,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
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
        && path
            .join(OWNER)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == tool.len() as u64)
        && std::fs::read_to_string(path.join(OWNER)).is_ok_and(|owner| owner == tool)
}
pub(super) fn preferred_entry(tool: &str) -> Option<PathBuf> {
    managed_entry(&prefix(tool)?, tool)
}

fn managed_entry(root: &Path, tool: &str) -> Option<PathBuf> {
    managed(root, tool).then(|| root.join("bin").join(tool))
}

fn private_file(root: &Path, path: &Path) -> bool {
    path.canonicalize().is_ok_and(|real| {
        real.is_file() && root.canonicalize().is_ok_and(|root| real.starts_with(root))
    })
}

const NESTED_CODEX: &str = "Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex";
const LEGACY_CODEX: &str = "Contents/Resources/codex";
const CODEX_WRAPPER: &str = "Contents/Resources/codex-cli/bin/codex";
const DESKTOP_NAMES: &[&str] = &["ChatGPT.app", "Codex.app"];

pub(super) fn bundle_codex_dirs(home: Option<&Path>) -> impl Iterator<Item = PathBuf> {
    crate::services::osir::codex_desktop::codex_roots(home)
        .into_iter()
        .flat_map(|root| DESKTOP_NAMES.iter().map(move |name| root.join(name)))
        .filter(|bundle| bundle.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .flat_map(|bundle| {
            [NESTED_CODEX, LEGACY_CODEX].map(|cli| {
                bundle
                    .join(cli)
                    .parent()
                    .expect("CLI bundle directory")
                    .to_path_buf()
            })
        })
}

fn containing_app(path: &Path) -> Option<&Path> {
    path.ancestors().find_map(|part| {
        let bundle = part.parent()?;
        let contents = part.file_name()?.to_str()?;
        let extension = bundle.extension()?.to_str()?;
        (contents.eq_ignore_ascii_case("Contents") && extension.eq_ignore_ascii_case("app"))
            .then_some(bundle)
    })
}

pub(super) fn bundled_entry(path: &Path) -> bool {
    containing_app(path).is_some()
}

fn verified_codex_in_bundle(
    entry: &Path,
    mut verify: impl FnMut(&Path, &str) -> bool,
) -> Option<PathBuf> {
    // Enclosing applications can be nested (CodexCLI.app is itself a bundle).
    // The outer application owns the resource and must match the known layout.
    let bundle = entry.ancestors().find(|part| {
        part.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| DESKTOP_NAMES.contains(&name))
    })?;
    if !bundle.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let relative = entry.strip_prefix(bundle).ok()?.to_str()?;
    let relative = match relative {
        CODEX_WRAPPER | NESTED_CODEX => NESTED_CODEX,
        LEGACY_CODEX => LEGACY_CODEX,
        _ => return None,
    };
    let bundle = bundle.canonicalize().ok()?;
    let cli = bundle.join(relative);
    if cli.canonicalize().ok()? != cli {
        return None;
    }
    let before = cli.symlink_metadata().ok()?;
    if !before.is_file() || before.permissions().mode() & 0o111 == 0 {
        return None;
    }
    if !verify(&bundle, "com.openai.codex") || !verify(&cli, "codex") {
        return None;
    }
    let after = cli.symlink_metadata().ok()?;
    (after.is_file() && (before.dev(), before.ino()) == (after.dev(), after.ino())).then_some(cli)
}

fn verify_openai_signature(path: &Path, identifier: &str) -> bool {
    let requirement = format!(
        "-R=anchor apple generic and identifier \"{identifier}\" \
         and certificate leaf[subject.OU] = \"2DC432GLL2\" \
         and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
         and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
    );
    let mut command = Command::new("/usr/bin/codesign");
    command
        .env_clear()
        .args(["--verify", "--strict", "--all-architectures"])
        .arg(requirement)
        .arg(path);
    lifecycle::execute(&mut command, Duration::from_secs(3))
        .is_ok_and(|output| output.status.success())
}

pub(super) fn candidate(tool: &str, entry: &Path) -> Option<PathBuf> {
    let metadata = entry.symlink_metadata().ok()?;
    if !metadata.is_file() && !(metadata.is_symlink() && !entry.is_dir()) {
        return None;
    }
    if bundled_entry(entry) {
        return (tool == "codex")
            .then(|| verified_codex_in_bundle(entry, verify_openai_signature))
            .flatten();
    }
    if let Ok(real) = entry.canonicalize() {
        if bundled_entry(&real) {
            return (tool == "codex")
                .then(|| verified_codex_in_bundle(&real, verify_openai_signature))
                .flatten();
        }
    }
    Some(entry.to_path_buf())
}

pub(super) fn private_entry_ready(entry: &Path) -> bool {
    let Some(bin) = entry.parent() else {
        return false;
    };
    let Some(root) = bin.parent() else {
        return false;
    };
    private_file(root, entry) && private_file(root, &bin.join("node"))
}

pub(super) fn probe_entry(
    tool: &str,
    entry: &Path,
    path: &std::ffi::OsStr,
    private: bool,
    timeout: Duration,
) -> (ShellProbe, bool) {
    if private && !private_entry_ready(entry) {
        return (
            ShellProbe::FoundButFailed(Failure::NativeIncomplete.message()),
            false,
        );
    }
    let mut command = Command::new(entry);
    command.arg("--version").env("PATH", path);
    match lifecycle::execute(&mut command, timeout) {
        Err(error) => {
            let message = if tool == "claude" {
                super::claude_launcher_error(entry, &error.message())
            } else {
                error.message()
            };
            (ShellProbe::FoundButFailed(message), false)
        }
        Ok(output) => {
            let success = output.status.success();
            let stdout = super::decode_command_output(&output.stdout);
            let stderr = super::decode_command_output(&output.stderr);
            let probe = if tool == "claude" {
                super::claude_version_probe(success, &stdout, &stderr)
            } else {
                version_probe(success, &stdout, &stderr)
            };
            (probe, !success)
        }
    }
}

fn version_probe(success: bool, stdout: &str, stderr: &str) -> ShellProbe {
    let diagnostic = format!("{stdout}\n{stderr}");
    if !success || lifecycle::native_incomplete(&diagnostic) {
        return ShellProbe::FoundButFailed(lifecycle::classify_diagnostic(&diagnostic).message());
    }
    for text in [stdout, stderr] {
        if let Some(version) = VERSION_RE.find(text) {
            return ShellProbe::Found(version.as_str().to_owned());
        }
    }
    ShellProbe::FoundButFailed(Failure::Failed.message())
}

pub(super) fn npm_update_command(tool: &str, install: &super::ToolInstallation) -> Option<String> {
    let package = npm_package_for(tool)?;
    let prefix = super::tool_uninstall::npm_prefix(tool, install)?;
    let bin = super::shell_single_quote(prefix.join("bin").to_str()?);
    let prefix = super::shell_single_quote(prefix.to_str()?);
    let launcher = super::shell_single_quote(&install.path);
    let extra = super::npm_install_extra_args(tool);
    // An explicit prefix takes precedence over an inherited npmrc/NPM_CONFIG_PREFIX.
    // Prefer the prefix's runtime, then use the login PATH supplied by lifecycle.
    Some(format!(
        "(export PATH={bin}:\"$PATH\"; \
         npm install --global --prefix {prefix} --include=optional {package}@latest{extra} && \
         {launcher} --version)"
    ))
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
    match probe_entry(tool, &bin.join(tool), &path, true, INSTALL_PROBE_TIMEOUT).0 {
        ShellProbe::Found(_) => {}
        ShellProbe::FoundButFailed(error) | ShellProbe::NotFound(error) => return Err(error),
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
    fn executable(path: &Path, script: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn macos_cli_bundled_codex_requires_identity_scope_and_both_signatures() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        for (name, relative) in [("ChatGPT.app", NESTED_CODEX), ("Codex.app", LEGACY_CODEX)] {
            let bundle = home.join("Applications/OSIR Codex").join(name);
            let entry = bundle.join(relative);
            executable(&entry, "#!/bin/sh\nexit 1\n");
            assert!(bundle_codex_dirs(Some(&home)).any(|dir| entry.parent() == Some(&dir)));
            let mut calls = Vec::new();
            assert_eq!(
                verified_codex_in_bundle(&entry, |path, identity| {
                    calls.push((path.to_path_buf(), identity.to_owned()));
                    true
                }),
                Some(entry.clone())
            );
            assert_eq!(
                calls,
                [
                    (bundle.clone(), "com.openai.codex".to_owned()),
                    (entry.clone(), "codex".to_owned())
                ]
            );
            assert!(verified_codex_in_bundle(&entry, |_, id| id == "com.openai.codex").is_none());
            assert!(candidate("codex", &entry).is_none(), "unsigned fixture");
            let foreign = home.join("Other.app").join(relative);
            executable(&foreign, "#!/bin/sh\nexit 1\n");
            assert!(candidate("codex", &foreign).is_none());
            std::fs::remove_file(&entry).unwrap();
            std::os::unix::fs::symlink(&foreign, &entry).unwrap();
            assert!(verified_codex_in_bundle(&entry, |_, _| panic!("escaped entry")).is_none());
        }
    }

    #[test]
    fn macos_cli_custom_npm_prefix_updates_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("user's npm prefix");
        let package = prefix.join("lib/node_modules/@google/gemini-cli");
        let entry = prefix.join("bin/gemini");
        let real = package.join("cli");
        executable(
            &real,
            "#!/bin/sh\n[ -f \"$OSIR_TEST_UPDATED\" ] || exit 1\nprintf '1.2.3\\n'\n",
        );
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"@google/gemini-cli"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &entry).unwrap();
        executable(
            &prefix.join("bin/npm"),
            r#"#!/bin/sh
[ "$1 $2 $3" = "install --global --prefix" ] &&
[ "$4" = "$OSIR_TEST_PREFIX" ] &&
[ "$5 $6" = "--include=optional @google/gemini-cli@latest" ] &&
: > "$OSIR_TEST_UPDATED"
"#,
        );
        let keep = prefix.join("bin/keep");
        std::fs::write(&keep, "unrelated").unwrap();
        let install = super::super::ToolInstallation {
            path: entry.to_string_lossy().into_owned(),
            real: real.canonicalize().unwrap(),
            version: Some("1.0.0".into()),
            runnable: true,
            error: None,
            exited_with_error: false,
            source: "system".into(),
            is_path_default: true,
        };
        let command = match super::super::resolve_update_command("gemini", &[install]) {
            super::super::UpdateCommand::Anchored(command) => command,
            update => panic!("unexpected plan: {update:?}"),
        };
        let run = |expected_prefix: &Path| {
            Command::new("/bin/bash")
                .arg("-c")
                .arg(&command)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("OSIR_TEST_PREFIX", expected_prefix)
                .env("OSIR_TEST_UPDATED", dir.path().join("updated"))
                .env("npm_config_prefix", dir.path().join("other-prefix"))
                .output()
                .unwrap()
        };
        let failed = run(&dir.path().join("different-prefix"));
        assert!(!failed.status.success());
        assert!(!dir.path().join("updated").exists());
        assert_eq!(std::fs::read_link(&entry).unwrap(), real);
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "unrelated");

        let output = run(&prefix);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"1.2.3\n");
        assert_eq!(std::fs::read_to_string(keep).unwrap(), "unrelated");
        assert!(!dir.path().join("other-prefix").exists());
    }

    #[test]
    fn macos_cli_incomplete_private_entry_stays_selected_without_running_old_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("gemini");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join(OWNER), "gemini").unwrap();
        let owned = managed_entry(&root, "gemini").unwrap();
        let other_bin = dir.path().join("older");
        executable(&other_bin.join("gemini"), "#!/bin/sh\nprintf '1.2.3\\n'\n");
        let dirs = indexmap::IndexSet::from([other_bin]);
        let path = std::ffi::OsStr::new("/usr/bin:/bin");
        let broken = super::super::probe_macos_cli_candidates(
            "gemini",
            Some(&owned),
            &dirs,
            path,
            Some(&owned),
            None,
        );
        assert!(matches!(broken, ShellProbe::FoundButFailed(message)
            if message.starts_with(Failure::NativeIncomplete.code())));
        let recovered =
            super::super::probe_macos_cli_candidates("gemini", None, &dirs, path, None, None);
        assert!(matches!(recovered, ShellProbe::Found(version) if version == "1.2.3"));
    }

    #[test]
    fn macos_cli_fallback_keeps_evidence_across_probe_failures() {
        let temp = tempfile::tempdir().unwrap();
        let broken = temp.path().join("broken");
        let old = temp.path().join("old");
        executable(&broken.join("codex"), "#!/missing/interpreter\n");
        executable(
            &old.join("codex"),
            "#!/bin/sh\nprintf 'codex-cli 1.2.3\\n'\n",
        );
        let path = std::ffi::OsStr::new("/usr/bin:/bin");
        let dirs = indexmap::IndexSet::from([broken.clone(), old]);
        let probe =
            super::super::probe_macos_cli_candidates("codex", None, &dirs, path, None, None);
        assert!(matches!(probe, ShellProbe::Found(version) if version == "1.2.3"));
        let dirs = indexmap::IndexSet::from([broken]);
        let probe =
            super::super::probe_macos_cli_candidates("codex", None, &dirs, path, None, None);
        assert!(matches!(probe, ShellProbe::FoundButFailed(_)));
        let probe = super::super::probe_macos_cli_candidates(
            "codex",
            None,
            &indexmap::IndexSet::new(),
            path,
            None,
            None,
        );
        assert!(matches!(probe, ShellProbe::NotFound(_)));
    }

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
