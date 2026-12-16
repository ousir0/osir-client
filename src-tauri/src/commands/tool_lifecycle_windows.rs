use super::*;
use std::{io::Read, process::Command};

use tool_lifecycle_support::{self as lifecycle, Failure};

const NODE_VERSION: &str = "24.24.0";
// One private prefix per tool. Repairing a missing or incompatible Node must
// not modify the global environment or another tool's known-good runtime.
fn managed_module(tool: &str) -> Option<&'static str> {
    match tool {
        "gemini" => Some("@google/gemini-cli"),
        "opencode" => Some("opencode-ai"),
        "dsh" => Some("@deepseek-ai/dsh"),
        _ => None,
    }
}

fn system_program(relative: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join("System32")
        .join(relative)
}

fn tool_prefix(tool: &str) -> Option<PathBuf> {
    managed_module(tool)?;
    Some(
        dirs::data_local_dir()?
            .join("OSIR")
            .join("cli")
            .join(format!("{tool}-node24")),
    )
}

fn claude_entry() -> Option<PathBuf> {
    Some(
        dirs::home_dir()?
            .join(".local")
            .join("bin")
            .join("claude.exe"),
    )
}

fn claude_selection() -> Option<PathBuf> {
    Some(
        dirs::data_local_dir()?
            .join("OSIR")
            .join("cli")
            .join("claude-native"),
    )
}

pub(super) fn append_search_paths(tool: &str, paths: &mut IndexSet<PathBuf>) {
    if let Some(entry) = preferred_entry(tool) {
        if let Some(directory) = entry.parent() {
            push_unique_path(paths, directory.to_path_buf());
        }
    }
}

pub(super) fn preferred_entry(tool: &str) -> Option<PathBuf> {
    let entry = match tool {
        "claude" if claude_selection()?.is_file() => claude_entry()?,
        "gemini" | "opencode" | "dsh" => {
            let prefix = tool_prefix(tool)?;
            if !prefix.join("node.exe").is_file()
                || !prefix
                    .join("node_modules")
                    .join(managed_module(tool)?)
                    .join("package.json")
                    .is_file()
            {
                return None;
            }
            prefix.join(format!("{tool}.cmd"))
        }
        _ => return None,
    };
    entry.is_file().then_some(entry)
}

pub(super) fn supports_repair(tool: &str) -> bool {
    (tool == "claude" || managed_module(tool).is_some()) && wsl_distro_for_tool(tool).is_none()
}

pub(super) fn run(
    tool: &str,
    action: ToolLifecycleAction,
    node_repair: bool,
    label: &str,
) -> Option<Result<(), String>> {
    if !supports_repair(tool) {
        return None;
    }
    match (tool, action) {
        ("claude", ToolLifecycleAction::Install) => Some(install_claude(label)),
        ("claude", ToolLifecycleAction::Update) if node_repair => Some(install_claude(label)),
        (
            "gemini" | "opencode" | "dsh",
            ToolLifecycleAction::Install | ToolLifecycleAction::Update,
        ) if node_repair
            || preferred_entry(tool).is_some()
            || (matches!(action, ToolLifecycleAction::Install) && !global_npm_available()) =>
        {
            Some(install_managed_cli(tool, label))
        }
        _ => None,
    }
}

fn install_claude(label: &str) -> Result<(), String> {
    let stage = tempfile::tempdir().map_err(io_message)?;
    let mut command = Command::new(system_program(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"])
        .arg(powershell_encoded_command(
            r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$installer = Join-Path $env:OSIR_CLAUDE_INSTALL_STAGE 'install.ps1'
try {
    Invoke-WebRequest -UseBasicParsing -Uri 'https://claude.ai/install.ps1' -OutFile $installer
} catch [System.Net.WebException] {
    if ($_.Exception.Status -in 'NameResolutionFailure', 'ProxyNameResolutionFailure') {
        [Console]::Error.WriteLine('Could not resolve host')
    } else {
        [Console]::Error.WriteLine('HTTP error downloading Claude Code')
    }
    exit 1
}
# A separate PowerShell invocation preserves the script's actual process exit code.
& (Join-Path $PSHOME 'powershell.exe') -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $installer
exit $LASTEXITCODE
"#,
        ))
        // PowerShell 7's module paths can hide Windows PowerShell's Get-FileHash.
        .env_remove("PSModulePath")
        .env("OSIR_CLAUDE_INSTALL_STAGE", stage.path())
        .env("PATH", effective_path_string())
        .creation_flags(CREATE_NO_WINDOW);
    lifecycle::run_lifecycle(&mut command, label)?;
    let entry = claude_entry().ok_or_else(|| Failure::NativeIncomplete.message())?;
    verify_tool(&entry)?;
    let selection = claude_selection().ok_or_else(|| Failure::Permission.message())?;
    std::fs::create_dir_all(selection.parent().expect("Claude selection has a parent"))
        .map_err(io_message)?;
    std::fs::write(selection, b"1\n").map_err(io_message)
}

fn io_message(error: std::io::Error) -> String {
    lifecycle::io_failure(&error).message()
}

fn verify_tool(entry: &Path) -> Result<(), String> {
    let path = effective_path_string();
    let mut command = build_windows_tool_command(entry, &["--version"], &path);
    let result =
        lifecycle::execute(&mut command, INSTALL_PROBE_TIMEOUT).map_err(Failure::message)?;
    lifecycle::classify(&result).map_err(Failure::message)?;
    let version = decode_command_output(&result.stdout);
    if VERSION_RE.is_match(&version) {
        Ok(())
    } else {
        Err(Failure::NativeIncomplete.message())
    }
}

fn npm_entry(prefix: &Path) -> PathBuf {
    prefix
        .join("node_modules")
        .join("npm")
        .join("bin")
        .join("npm-cli.js")
}

fn global_npm_available() -> bool {
    ["node", "npm"].into_iter().all(|program| {
        resolve_path_default(
            program,
            CommandDeadline::from_timeout(Some(INSTALL_PROBE_TIMEOUT)),
        )
        .is_ok_and(|path| path.is_some())
    })
}

fn managed_runtime_usable(prefix: &Path) -> bool {
    let node = prefix.join("node.exe");
    let npm = npm_entry(prefix);
    if !node.is_file() || !npm.is_file() {
        return false;
    }
    let mut version = Command::new(&node);
    version.arg("--version").creation_flags(CREATE_NO_WINDOW);
    let has_compatible_version = lifecycle::execute(&mut version, INSTALL_PROBE_TIMEOUT)
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            let text = decode_command_output(&output.stdout);
            compare_semver(text.trim().trim_start_matches('v'), NODE_VERSION)
        })
        .is_some_and(|ordering| ordering.is_ge());
    if !has_compatible_version {
        return false;
    }

    let mut command = Command::new(node);
    command
        .arg(npm)
        .arg("--version")
        .current_dir(prefix)
        .creation_flags(CREATE_NO_WINDOW);
    lifecycle::execute(&mut command, INSTALL_PROBE_TIMEOUT)
        .is_ok_and(|output| output.status.success())
}

fn install_managed_cli(tool: &str, label: &str) -> Result<(), String> {
    let prefix = tool_prefix(tool).ok_or_else(|| Failure::Permission.message())?;
    if managed_runtime_usable(&prefix) {
        return install_managed_package(tool, &prefix, label);
    }
    let parent = prefix
        .parent()
        .ok_or_else(|| Failure::Permission.message())?;
    std::fs::create_dir_all(parent).map_err(io_message)?;

    // Place staging on the same volume and expose the new launch entry only
    // after the CLI has successfully run there.
    let stage = tempfile::Builder::new()
        .prefix("node-")
        .tempdir_in(parent)
        .map_err(io_message)?;
    let staged_prefix = unpack_node(stage.path())?;
    install_managed_package(tool, &staged_prefix, label)?;
    if prefix.exists() {
        let previous = stage.path().join("previous");
        std::fs::rename(&prefix, &previous).map_err(io_message)?;
        if let Err(error) = std::fs::rename(&staged_prefix, &prefix) {
            if std::fs::rename(&previous, &prefix).is_err() {
                // Retain the original files if a concurrent filesystem change blocks rollback.
                stage.keep();
            }
            return Err(io_message(error));
        }
    } else {
        std::fs::rename(&staged_prefix, &prefix).map_err(io_message)?;
    }
    Ok(())
}

fn node_archive() -> (&'static str, &'static str) {
    if cfg!(target_arch = "aarch64") {
        (
            "arm64",
            "e182bd1026a6811c5ef22d8380dcc0bbb78006f752ee911f830f9b418e0da22f",
        )
    } else {
        (
            "x64",
            "97cde0e6f2bfc44422cdb37ea507ca06f257b8bd70852ee532d44684e46561fc",
        )
    }
}

fn unpack_node(stage: &Path) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};

    let (arch, checksum) = node_archive();
    let distribution = format!("node-v{NODE_VERSION}-win-{arch}");
    let archive = stage.join("node.zip");
    let url = format!("https://nodejs.org/dist/v{NODE_VERSION}/{distribution}.zip");
    let mut download = Command::new(system_program("curl.exe"));
    download
        .current_dir(stage)
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--max-redirs",
            "0",
            "--connect-timeout",
            "20",
            "--max-time",
            "300",
            "--max-filesize",
            "67108864",
            "--output",
            "node.zip",
            &url,
        ])
        .creation_flags(CREATE_NO_WINDOW);
    lifecycle::run_lifecycle(&mut download, "cli_node_download")?;
    let mut zip_file = std::fs::File::open(&archive).map_err(io_message)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = zip_file.read(&mut buffer).map_err(io_message)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    if format!("{:x}", digest.finalize()) != checksum {
        return Err(Failure::NativeIncomplete.message());
    }
    let zip_file = std::fs::File::open(archive).map_err(io_message)?;
    zip::ZipArchive::new(zip_file)
        .and_then(|mut zip| zip.extract(stage))
        .map_err(|error| match error {
            zip::result::ZipError::Io(error) => io_message(error),
            _ => Failure::NativeIncomplete.message(),
        })?;
    Ok(stage.join(distribution))
}

fn install_managed_package(tool: &str, prefix: &Path, label: &str) -> Result<(), String> {
    let module = managed_module(tool).ok_or_else(|| Failure::Failed.message())?;
    let mut command = Command::new(prefix.join("node.exe"));
    command
        .arg(npm_entry(prefix))
        .current_dir(prefix)
        .args(["install", "--global", "--prefix"])
        .arg(prefix)
        .args(["--engine-strict", "--no-audit", "--no-fund"])
        .arg(format!("{module}@latest"))
        .env(
            "PATH",
            format!("{};{}", prefix.display(), effective_path_string()),
        )
        .creation_flags(CREATE_NO_WINDOW);
    lifecycle::run_lifecycle(&mut command, label)?;
    verify_tool(&prefix.join(format!("{tool}.cmd")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_node_is_limited_to_approved_packages_with_distinct_paths() {
        for (tool, package) in [
            ("gemini", "@google/gemini-cli"),
            ("opencode", "opencode-ai"),
            ("dsh", "@deepseek-ai/dsh"),
        ] {
            assert_eq!(managed_module(tool), Some(package));
            assert_eq!(managed_module(tool), super::super::npm_package_for(tool));
            assert!(tool_prefix(tool)
                .unwrap()
                .ends_with(format!("{tool}-node24")));
        }
        assert!(tool_prefix("../cli").is_none());
        assert!(tool_prefix("claude").is_none());
    }
    #[test]
    fn corrupt_local_node_is_not_reused() {
        let directory = tempfile::tempdir().unwrap();
        let prefix = directory.path().join("修复 Node");
        let npm = npm_entry(&prefix);
        std::fs::create_dir_all(npm.parent().unwrap()).unwrap();
        std::fs::write(&npm, "").unwrap();
        assert!(!managed_runtime_usable(&prefix));
        std::fs::write(prefix.join("node.exe"), "incomplete download").unwrap();
        assert!(!managed_runtime_usable(&prefix));
    }
}
