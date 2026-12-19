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

pub(super) fn system_program(relative: &str) -> PathBuf {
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
    if let Some(prefix) = tool_prefix(tool) {
        push_unique_path(paths, prefix);
    }
}

pub(super) fn append_configured_search_paths(tool: &str, paths: &mut IndexSet<PathBuf>) {
    for name in ["NPM_CONFIG_PREFIX", "CODEX_INSTALL_DIR"] {
        if name == "CODEX_INSTALL_DIR" && tool != "codex" {
            continue;
        }
        if let Some(dir) = configured_directory(name) {
            push_unique_path(paths, dir);
        }
    }
}

fn configured_directory(name: &str) -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let value = std::env::var_os(name).or_else(|| {
        [
            (HKEY_CURRENT_USER, "Environment"),
            (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            ),
        ]
        .into_iter()
        .find_map(|(hive, key)| {
            let value: String = RegKey::predef(hive)
                .open_subkey(key)
                .ok()?
                .get_value(name)
                .ok()?;
            Some(expand_env_chars(&value).into())
        })
    })?;
    let path = PathBuf::from(value);
    (!should_skip_cli_path_env_dir(&path)).then_some(path)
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
    if wsl_distro_for_tool(tool).is_some() {
        return None;
    }
    match (tool, action) {
        ("codex", ToolLifecycleAction::Install) if node_repair || !global_npm_available() => {
            Some(install_codex(label))
        }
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

fn install_codex(label: &str) -> Result<(), String> {
    let dir = configured_directory("CODEX_INSTALL_DIR")
        .or_else(default_codex_bin)
        .ok_or_else(|| Failure::Permission.message())?;
    let install = CodexStandaloneInstall {
        install_dir: dir
            .to_str()
            .ok_or_else(|| Failure::Failed.message())?
            .to_owned(),
        codex_home: configured_directory("CODEX_HOME")
            .and_then(|home| home.into_os_string().into_string().ok()),
    };
    let mut command = Command::new(system_program(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
        ])
        .arg(powershell_encoded_command(&codex_installer_script(
            &install,
        )))
        .env_remove("PSModulePath")
        .env("PATH", effective_path_string())
        .creation_flags(CREATE_NO_WINDOW);
    lifecycle::run_lifecycle(&mut command, label)?;
    verify_tool("codex", &dir.join("codex.exe"))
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
    verify_tool("claude", &entry)?;
    let selection = claude_selection().ok_or_else(|| Failure::Permission.message())?;
    std::fs::create_dir_all(selection.parent().expect("Claude selection has a parent"))
        .map_err(io_message)?;
    std::fs::write(selection, b"1\n").map_err(io_message)
}

fn io_message(error: std::io::Error) -> String {
    lifecycle::io_failure(&error).message()
}

fn verify_tool(tool: &str, entry: &Path) -> Result<(), String> {
    match probe_windows_cli_entry(tool, entry, &effective_path_string()) {
        ShellProbe::Found(_) => Ok(()),
        ShellProbe::FoundButFailed(error) | ShellProbe::NotFound(error) => Err(error),
    }
}

pub(super) fn npm_update_command(tool: &str, inst: &ToolInstallation) -> Option<String> {
    let prefix = npm_owned_prefix(tool, inst)?;
    // Preserve the verified destination even if the runtime lookup fails.
    // cmd will report an unavailable npm under the same effective PATH.
    let npm = npm_for_update(inst).unwrap_or_else(|| PathBuf::from("npm"));
    npm_update_command_for_paths(tool, &npm, &prefix)
}

pub(super) fn npm_owned_prefix(tool: &str, inst: &ToolInstallation) -> Option<PathBuf> {
    if matches!(inst.source.as_str(), "volta" | "pnpm" | "bun" | "scoop") {
        return None;
    }
    tool_uninstall::npm_prefix(tool, inst)
}

pub(super) fn npm_for_update(inst: &ToolInstallation) -> Option<PathBuf> {
    sibling_bin_with_ext(&inst.path, "npm", &["cmd", "exe"])
        .map(PathBuf::from)
        .filter(|path| windows_cli_candidate(path))
        .or_else(|| {
            locate_default_tool(
                "npm",
                CommandDeadline::from_timeout(Some(INSTALL_PROBE_TIMEOUT)),
            )
            .ok()
        })
}

fn npm_update_command_for_paths(tool: &str, npm: &Path, prefix: &Path) -> Option<String> {
    let package = npm_package_for(tool)?;
    let npm = windows_shell_compatible_path(npm);
    let options = if matches!(tool, "codex" | "opencode" | "gemini" | "dsh") {
        " --include=optional"
    } else {
        npm_install_extra_args(tool)
    };
    Some(format!(
        "{} i -g --prefix {} {package}@latest{options}",
        win_quote_path_for_batch(npm.to_str()?),
        win_quote_path_for_batch(prefix.to_str()?),
    ))
}

pub(super) fn execute_cli_action(
    tool: &str,
    command: &str,
    label: &str,
    installs: Option<&[ToolInstallation]>,
) -> Result<(), String> {
    if wsl_distro_for_tool(tool).is_some() {
        return run_tool_lifecycle_silently(command, label);
    }

    let selected = installs.and_then(default_install);
    if let Some(inst) = selected {
        let entry = Path::new(&inst.path);
        if tool_prefix(tool).is_some_and(|prefix| entry.parent() == Some(&prefix)) {
            return install_managed_cli(tool, label);
        }
        let run_and_verify = || {
            run_tool_lifecycle_silently(command, label)?;
            verify_tool(tool, entry)
        };
        if tool == "codex" {
            if let Some(bin) =
                default_codex_bin().filter(|bin| legacy_codex_bin(entry, &inst.real, bin))
            {
                return migrate_legacy_codex(&bin, run_and_verify);
            }
        }
        run_tool_lifecycle_silently(command, label)?;
        let result = verify_tool(tool, entry);
        if tool == "codex"
            && result
                .as_ref()
                .is_err_and(|error| error.starts_with(Failure::NativeIncomplete.code()))
        {
            if let Some(prefix) = npm_owned_prefix(tool, inst) {
                let package = prefix.join("node_modules/@openai/codex");
                if is_plain_directory(&package)
                    && std::fs::canonicalize(&prefix).ok().is_some_and(|root| {
                        std::fs::canonicalize(&package)
                            .is_ok_and(|real| real == root.join("node_modules/@openai/codex"))
                    })
                {
                    // npm may see the broken installed version as already current.
                    // Move only the verified package out of npm's tree before retrying.
                    return with_cli_directory_backup(&package, &prefix, run_and_verify);
                }
            }
        }
        return result;
    }

    run_tool_lifecycle_silently(command, label)?;
    let entry = locate_default_tool(
        tool,
        CommandDeadline::from_timeout(Some(INSTALL_PROBE_TIMEOUT)),
    )
    .map_err(|_| Failure::Failed.message())?;
    verify_tool(tool, &entry)
}

fn default_codex_bin() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("Programs/OpenAI/Codex/bin"))
}

fn legacy_codex_bin(entry: &Path, real: &Path, default_bin: &Path) -> bool {
    let Some(bin) = entry.parent() else {
        return false;
    };
    bin.components().eq(default_bin.components())
        && entry
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe"))
        && windows_shell_compatible_path(real)
            .components()
            .eq(entry.components())
        && is_native_executable(entry)
        && is_plain_directory(bin)
}

// Match Test-OldStandaloneBinLayout in the official Windows installer.
const LEGACY_CODEX_FILES: [&str; 5] = [
    "codex.exe",
    "rg.exe",
    "codex-command-runner.exe",
    "codex-windows-sandbox.exe",
    "codex-windows-sandbox-setup.exe",
];

fn legacy_codex_files(bin: &Path) -> Result<Vec<std::ffi::OsString>, String> {
    let unrecognized =
        || "安装目录里有无法确认归属的文件，请使用原来的安装方式更新 Codex。".to_string();
    if !is_plain_directory(bin) {
        return Err(unrecognized());
    }
    let mut names = Vec::new();
    for child in std::fs::read_dir(bin).map_err(io_message)? {
        let child = child.map_err(io_message)?;
        let name = child.file_name();
        if !LEGACY_CODEX_FILES
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
            || !std::fs::symlink_metadata(child.path())
                .is_ok_and(|metadata| metadata.is_file() && !is_reparse_point(&metadata))
            || !is_native_executable(&child.path())
        {
            return Err(unrecognized());
        }
        names.push(name);
    }
    if !["codex.exe", "rg.exe"]
        .iter()
        .all(|required| names.iter().any(|name| name.eq_ignore_ascii_case(required)))
    {
        return Err(unrecognized());
    }
    Ok(names)
}

fn migrate_legacy_codex(
    bin: &Path,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let names = legacy_codex_files(bin)?;
    let parent = bin.parent().ok_or_else(|| Failure::Permission.message())?;
    let backup = new_codex_backup(parent)?;
    let mut moved = Vec::new();
    let mut removed_bin = false;
    let result = (|| {
        for name in names {
            rename_without_replacing(&bin.join(&name), &backup.join(&name)).map_err(io_message)?;
            moved.push(name);
        }
        // remove_dir rejects a concurrently added item without moving it.
        std::fs::remove_dir(bin).map_err(io_message)?;
        removed_bin = true;
        install()
    })();
    if result.is_err() {
        if let Err(error) = restore_legacy_codex(bin, &backup, &moved, removed_bin) {
            return Err(format!(
                "{}：旧版文件仍在以下备份目录，请关闭 Codex 后检查并恢复：{}",
                lifecycle::io_failure(&error).code(),
                backup.display(),
            ));
        }
        let _ = std::fs::remove_dir(&backup);
    }
    result
}

fn restore_legacy_codex(
    bin: &Path,
    backup: &Path,
    moved: &[std::ffi::OsString],
    removed_bin: bool,
) -> std::io::Result<()> {
    if moved.is_empty() {
        return Ok(());
    }
    match std::fs::symlink_metadata(bin) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && removed_bin => {
            std::fs::create_dir(bin)?;
        }
        Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => {}
        Ok(metadata)
            if removed_bin
                && metadata.is_dir()
                && is_reparse_point(&metadata)
                && is_codex_release_link(bin) =>
        {
            rename_without_replacing(bin, &backup.join("incomplete-bin"))?;
            std::fs::create_dir(bin)?;
        }
        Err(error) => return Err(error),
        Ok(_) => return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
    }
    let mut restore = Ok(());
    for name in moved {
        if let Err(error) = rename_without_replacing(&backup.join(name), &bin.join(name)) {
            restore = Err(error);
        }
    }
    restore
}

fn is_codex_release_link(bin: &Path) -> bool {
    let Some(home) = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|dir| dir.join(".codex")))
    else {
        return false;
    };
    let Ok(releases) = std::fs::canonicalize(home.join("packages/standalone/releases")) else {
        return false;
    };
    std::fs::canonicalize(bin).is_ok_and(|real| real.starts_with(releases))
}

fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn rename_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let from: Vec<u16> = from
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let to: Vec<u16> = to
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // No replace or copy flags. Both entries are on the same volume.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn is_plain_directory(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .is_ok_and(|metadata| metadata.is_dir() && !is_reparse_point(&metadata))
}

fn new_codex_backup(parent: &Path) -> Result<PathBuf, String> {
    Ok(tempfile::Builder::new()
        .prefix("codex-previous-")
        .tempdir_in(parent)
        .map_err(io_message)?
        .keep())
}

fn with_cli_directory_backup(
    directory: &Path,
    backup_parent: &Path,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let backup = new_codex_backup(backup_parent)?;
    let result = replace_cli_directory(directory, &backup, install);
    // This only succeeds when rollback restored the old directory and the
    // installer left no entry to retain for inspection.
    let _ = std::fs::remove_dir(&backup);
    result
}

fn replace_cli_directory(
    directory: &Path,
    backup: &Path,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let previous = backup.join("previous");
    rename_without_replacing(directory, &previous).map_err(io_message)?;
    if let Err(error) = install() {
        // Move the failed entry without following a junction. The backup
        // survives if an external process holds either entry open.
        match std::fs::symlink_metadata(directory) {
            Ok(_) => rename_without_replacing(directory, &backup.join("incomplete")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
        .and_then(|()| rename_without_replacing(&previous, directory))
        .map_err(io_message)?;
        return Err(error);
    }
    Ok(())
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
        .args([
            "--engine-strict",
            "--include=optional",
            "--no-audit",
            "--no-fund",
        ])
        .arg(format!("{module}@latest"))
        .env(
            "PATH",
            format!("{};{}", prefix.display(), effective_path_string()),
        )
        .creation_flags(CREATE_NO_WINDOW);
    lifecycle::run_lifecycle(&mut command, label)?;
    verify_tool(tool, &prefix.join(format!("{tool}.cmd")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cli_npm_upgrade_pins_owned_prefix_and_includes_platform_dependencies() {
        let root = tempfile::tempdir().unwrap();
        let prefix = root.path().join("旧 npm 目录");
        let package = prefix.join("node_modules/@openai/codex");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("package.json"), br#"{"name":"@openai/codex"}"#).unwrap();
        let cli = prefix.join("codex.cmd");
        std::fs::write(
            &cli,
            r#"@"%~dp0node_modules\@openai\codex\bin\codex.js" %*"#,
        )
        .unwrap();
        let inst = ToolInstallation {
            path: cli.to_str().unwrap().to_owned(),
            version: Some("0.120.0".into()),
            runnable: true,
            error: None,
            exited_with_error: false,
            source: "system".into(),
            is_path_default: true,
            real: std::fs::canonicalize(&cli).unwrap(),
        };
        assert_eq!(npm_owned_prefix("codex", &inst), Some(prefix.clone()));
        assert_eq!(npm_owned_prefix("claude", &inst), None);

        let runtime = root.path().join("Node runtime");
        std::fs::create_dir(&runtime).unwrap();
        let npm = runtime.join("npm.cmd");
        let resolved = Command::new("node.exe")
            .args(["-p", "process.execPath"])
            .output()
            .expect("Node.js is required for the Windows npm argument test");
        assert!(resolved.status.success());
        let node = PathBuf::from(String::from_utf8(resolved.stdout).unwrap().trim());
        assert!(node.is_absolute() && node.is_file());
        std::fs::write(
            runtime.join("argv.cjs"),
            "process.stdout.write(JSON.stringify(process.argv.slice(2)));",
        )
        .unwrap();
        std::fs::write(
            &npm,
            format!(
                "@echo off\r\n{} \"%~dp0argv.cjs\" %*\r\n",
                win_quote_path_for_batch(node.to_str().unwrap()),
            ),
        )
        .unwrap();
        let command = npm_update_command_for_paths("codex", &npm, &prefix).unwrap();
        let script = root.path().join("update.bat");
        std::fs::write(
            &script,
            format!("@chcp 65001>nul\r\n@echo off\r\ncall {command}\r\n"),
        )
        .unwrap();
        let system_cmd = system_program("cmd.exe");
        let system_path = system_cmd.parent().unwrap().to_str().unwrap();
        let output = windows_lifecycle_command(&script, system_path)
            .env("NPM_CONFIG_PREFIX", root.path().join("wrong-prefix"))
            .env("NPM_CONFIG_OMIT", "optional")
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = decode_command_output(&output.stdout);
        let args: Vec<String> = serde_json::from_str(&output).unwrap();
        assert_eq!(
            args,
            [
                "i",
                "-g",
                "--prefix",
                prefix.to_str().unwrap(),
                "@openai/codex@latest",
                "--include=optional",
            ],
        );
    }

    fn legacy_fixture(parent: &Path) -> PathBuf {
        let bin = parent.join("bin");
        std::fs::create_dir(&bin).unwrap();
        for name in ["codex.exe", "rg.exe"] {
            std::fs::write(bin.join(name), b"MZ\0\0").unwrap();
        }
        bin
    }

    #[test]
    fn windows_cli_legacy_migration_leaves_unrelated_files_in_place() {
        let root = tempfile::tempdir().unwrap();
        let bin = legacy_fixture(root.path());
        std::fs::write(bin.join("notes.txt"), "keep").unwrap();

        assert!(migrate_legacy_codex(&bin, || panic!("unexpected installer invocation")).is_err());
        assert!(bin.join("codex.exe").is_file());
        assert_eq!(
            std::fs::read_to_string(bin.join("notes.txt")).unwrap(),
            "keep"
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn windows_cli_legacy_migration_restores_after_install_failure() {
        let root = tempfile::tempdir().unwrap();
        let bin = legacy_fixture(root.path());
        assert_eq!(
            migrate_legacy_codex(&bin, || {
                assert!(!bin.exists());
                Err("fixture download failed".into())
            }),
            Err("fixture download failed".into()),
        );
        for name in ["codex.exe", "rg.exe"] {
            assert_eq!(std::fs::read(bin.join(name)).unwrap(), b"MZ\0\0");
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn windows_cli_legacy_rollback_preserves_new_file_and_existing_backup() {
        let root = tempfile::tempdir().unwrap();
        let bin = legacy_fixture(root.path());
        let existing_backup = root.path().join("codex-previous-existing");
        std::fs::create_dir(&existing_backup).unwrap();
        std::fs::write(existing_backup.join("codex.exe"), "existing").unwrap();

        assert!(migrate_legacy_codex(&bin, || {
            std::fs::create_dir(&bin).unwrap();
            std::fs::write(bin.join("codex.exe"), "concurrent file").unwrap();
            Err("fixture failure".into())
        })
        .is_err());
        assert_eq!(
            std::fs::read_to_string(bin.join("codex.exe")).unwrap(),
            "concurrent file"
        );
        assert!(bin.join("rg.exe").is_file());
        assert_eq!(
            std::fs::read_to_string(existing_backup.join("codex.exe")).unwrap(),
            "existing"
        );
        assert!(std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .any(|entry| {
                entry.path() != existing_backup
                    && entry.path() != bin
                    && std::fs::read(entry.path().join("codex.exe"))
                        .is_ok_and(|bytes| bytes == b"MZ\0\0")
            }));
    }

    #[test]
    fn windows_cli_legacy_success_retains_previous_binary() {
        let root = tempfile::tempdir().unwrap();
        let bin = legacy_fixture(root.path());
        migrate_legacy_codex(&bin, || {
            std::fs::create_dir(&bin).unwrap();
            std::fs::write(bin.join("codex.exe"), "new version").unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(bin.join("codex.exe")).unwrap(),
            "new version"
        );
        assert!(std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .any(|entry| {
                entry.path() != bin
                    && std::fs::read(entry.path().join("codex.exe"))
                        .is_ok_and(|bytes| bytes == b"MZ\0\0")
            }));
    }

    #[test]
    fn windows_cli_npm_repair_rolls_back_the_package_without_moving_siblings() {
        let root = tempfile::tempdir().unwrap();
        let modules = root.path().join("node_modules/@openai");
        let package = modules.join("codex");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("keep"), "original package").unwrap();
        std::fs::write(modules.join("other"), "other package").unwrap();
        let backup = root.path().join("backup");
        std::fs::create_dir(&backup).unwrap();

        assert_eq!(
            replace_cli_directory(&package, &backup, || {
                assert!(!package.exists());
                std::fs::create_dir(&package).unwrap();
                std::fs::write(package.join("keep"), "incomplete replacement").unwrap();
                Err("verification failed".into())
            }),
            Err("verification failed".into()),
        );
        assert_eq!(
            std::fs::read_to_string(package.join("keep")).unwrap(),
            "original package"
        );
        assert_eq!(
            std::fs::read_to_string(modules.join("other")).unwrap(),
            "other package"
        );
        assert_eq!(
            std::fs::read_to_string(backup.join("incomplete/keep")).unwrap(),
            "incomplete replacement"
        );
    }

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
