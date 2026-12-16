//! Official, fixed, individually verified WorkBuddy packages. No installation URL,
//! program path, arguments, file names or digest are supplied by the renderer.
use super::{detect_desktop, ToolStatus, INVENTORY_CACHE};
use futures::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Mutex, time::Duration};
use tokio::{io::AsyncWriteExt, sync::oneshot};

const VERSION: &str = "5.13.1";
const BUSY: &str = "安装正在进行，请稍后再试";
const NETWORK: &str = "下载失败，请检查网络或代理设置后重试";
const IO: &str = "无法保存安装包，请检查磁盘空间和文件权限";
const VERIFY: &str = "安装包校验失败，请重新下载或使用官网安装";
const CHANGED: &str = "安装状态已变化，请重新检测后再试";
const INCOMPLETE: &str = "没有确认安装完成，请重新检测或使用官网安装";
const CANCELLED: &str = "已取消下载";
static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CANCEL: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuddyPackage {
    version: &'static str,
    platform: &'static str,
    size: u64,
    #[serde(skip)]
    url: &'static str,
    #[serde(skip)]
    digest: &'static str,
}

fn package(os: &str, arch: &str) -> Option<BuddyPackage> {
    let (platform,size,url,digest) = match (os,arch) {
        ("macos","aarch64") => ("macos",385106066,
            "https://download.codebuddy.cn/workbuddy/saas/darwin-arm64/WorkBuddy-darwin-arm64-5.13.1.46203104-61cd03a9.dmg",
            "4e6d04a69411c8b87964b8520c117c06a5a17d8240ffce58aa8895401864a717"),
        ("macos","x86_64") => ("macos",409473848,
            "https://download.codebuddy.cn/workbuddy/saas/darwin-x64/WorkBuddy-darwin-x64-5.13.1.46203104-61cd03a9.dmg",
            "11caab588ac00417cb775db84be98112fbf4655deb3ff08d3f47dfedf0366cac"),
        ("windows","x86_64"|"aarch64") => ("windows",469805736,
            "https://download.codebuddy.cn/workbuddy/saas/win32-x64-user/WorkBuddy-win32-x64-user-5.13.1.46203104-61cd03a9.exe",
            "81de6aa9598cd65f5f3456553d17e80184ed20d0fbd8fb247dace64d967c3131"),
        _=>return None,
    };
    Some(BuddyPackage {
        version: VERSION,
        platform,
        size,
        url,
        digest,
    })
}

#[tauri::command]
pub fn osir_workbuddy_package() -> Option<BuddyPackage> {
    if crate::distribution::is_isolated() {
        return None;
    }
    package(std::env::consts::OS, std::env::consts::ARCH)
}

#[tauri::command]
pub fn osir_workbuddy_cancel_download() -> bool {
    CANCEL
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
        .is_some_and(|tx| tx.send(()).is_ok())
}

#[derive(Serialize)]
pub struct BuddyProgress {
    phase: &'static str,
    bytes: u64,
    total: u64,
}

type Channel = tauri::ipc::Channel<BuddyProgress>;
fn progress(channel: &Channel, phase: &'static str, bytes: u64, total: u64) {
    let _ = channel.send(BuddyProgress {
        phase,
        bytes,
        total,
    });
}

async fn download(pkg: BuddyPackage, path: &Path, channel: &Channel) -> Result<(), String> {
    let mut client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(90))
        .timeout(Duration::from_secs(2700));
    if let Some(proxy) = crate::proxy::http_client::get_current_proxy_url() {
        client = client.proxy(reqwest::Proxy::all(proxy.as_str()).map_err(|_| NETWORK)?);
    }
    progress(channel, "downloading", 0, pkg.size);
    let response = client
        .build()
        .map_err(|_| NETWORK)?
        .get(pkg.url)
        .send()
        .await
        .map_err(|_| NETWORK)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(NETWORK.into());
    }
    if response.content_length().is_some_and(|len| len != pkg.size) {
        return Err(VERIFY.into());
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .await
        .map_err(|_| IO)?;
    let mut hash = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut bytes = 0u64;
    let mut last = std::time::Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| NETWORK)?;
        bytes = bytes
            .checked_add(chunk.len() as u64)
            .filter(|n| *n <= pkg.size)
            .ok_or(VERIFY)?;
        file.write_all(&chunk).await.map_err(|_| IO)?;
        hash.update(&chunk);
        if last.elapsed() >= Duration::from_millis(180) {
            progress(channel, "downloading", bytes, pkg.size);
            last = std::time::Instant::now();
        }
    }
    file.flush().await.map_err(|_| IO)?;
    file.sync_all().await.map_err(|_| IO)?;
    if bytes != pkg.size || format!("{:x}", hash.finalize()) != pkg.digest {
        return Err(VERIFY.into());
    }
    Ok(())
}

fn older(version: &str) -> bool {
    fn numbers(value: &str) -> Option<[u32; 3]> {
        let parts = value
            .split('.')
            .map(|p| p.parse::<u32>().ok())
            .collect::<Option<Vec<_>>>()?;
        (3..=4)
            .contains(&parts.len())
            .then(|| [parts[0], parts[1], parts[2]])
    }
    numbers(version)
        .zip(numbers(VERSION))
        .is_some_and(|(a, b)| a < b)
}

async fn checked_target(expected: Option<&str>) -> Result<Option<String>, String> {
    let app = detect_desktop("workbuddy").await;
    match (app.status, app.installed, app.version.as_deref(), expected) {
        (ToolStatus::NotInstalled, false, None, None) => Ok(None),
        (ToolStatus::Installed, true, Some(current), Some(prior))
            if current == prior && older(current) =>
        {
            app.path.map(Some).ok_or_else(|| CHANGED.into())
        }
        _ => Err(CHANGED.into()),
    }
}

#[tauri::command]
pub async fn osir_workbuddy_install(
    app: tauri::AppHandle,
    expected_version: Option<String>,
    on_progress: Channel,
) -> Result<(), String> {
    let pkg = osir_workbuddy_package().ok_or("当前环境请使用官网下载")?;
    let _guard = INSTALL.try_lock().map_err(|_| BUSY)?;
    let target = checked_target(expected_version.as_deref()).await?;
    let dir = tempfile::Builder::new()
        .prefix("osir-workbuddy-")
        .tempdir()
        .map_err(|_| IO)?;
    let file = dir.path().join(if pkg.platform == "windows" {
        "WorkBuddy-setup.exe"
    } else {
        "WorkBuddy.dmg"
    });
    let (tx, rx) = oneshot::channel();
    *CANCEL.lock().map_err(|_| BUSY)? = Some(tx);
    let result = tokio::select! {
        biased;
        _=rx=>Err(CANCELLED.to_string()),
        result=download(pkg,&file,&on_progress)=>result,
    };
    if CANCEL.lock().map_err(|_| BUSY)?.take().is_none() {
        return Err(CANCELLED.into());
    }
    result?;
    progress(&on_progress, "verifying", pkg.size, pkg.size);
    if checked_target(expected_version.as_deref()).await? != target {
        return Err(CHANGED.into());
    }
    let result = install(
        &app,
        &file,
        target.as_deref(),
        expected_version.as_deref(),
        &on_progress,
        pkg,
    )
    .await;
    INVENTORY_CACHE.invalidate().await;
    result?;
    let fresh = detect_desktop("workbuddy").await;
    if !fresh.installed
        || fresh.error.is_some()
        || fresh
            .version
            .as_deref()
            .is_none_or(|v| v != VERSION && !v.starts_with(&format!("{VERSION}.")))
    {
        return Err(INCOMPLETE.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn run_mac(command: &mut tokio::process::Command, seconds: u64) -> Result<(), String> {
    use std::process::Stdio;
    let status = tokio::time::timeout(
        Duration::from_secs(seconds),
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await
    .map_err(|_| INCOMPLETE)?
    .map_err(|_| INCOMPLETE)?;
    if !status.success() {
        return Err(INCOMPLETE.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn signed_bundle(path: &Path, version: &str) -> Result<(), String> {
    use tokio::process::Command;
    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(VERIFY.into());
    }
    run_mac(Command::new("/usr/bin/codesign")
        .args(["--verify","--deep","--strict","-R=anchor apple generic and identifier \"com.tencent.workbuddy.mac\" and certificate leaf[subject.OU] = \"FN2V63AD2J\""])
        .arg(path),120).await.map_err(|_|VERIFY)?;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new("/usr/bin/plutil")
            .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
            .arg(path.join("Contents/Info.plist"))
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| VERIFY)?
    .map_err(|_| VERIFY)?;
    if !result.status.success() || String::from_utf8_lossy(&result.stdout).trim() != version {
        return Err(VERIFY.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn stage_mac(file: &Path, staged: &Path) -> Result<(), String> {
    use tokio::process::Command;
    let mount = tempfile::Builder::new()
        .prefix("workbuddy-volume-")
        .tempdir()
        .map_err(|_| IO)?;
    run_mac(
        Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-readonly",
                "-nobrowse",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(mount.path())
            .arg(file),
        120,
    )
    .await?;
    let result = async {
        let source = mount.path().join("WorkBuddy.app");
        signed_bundle(&source, VERSION).await?;
        run_mac(Command::new("/usr/bin/ditto").arg(&source).arg(staged), 360)
            .await
            .map_err(|_| IO)?;
        Ok::<(), String>(())
    }
    .await;
    if run_mac(
        Command::new("/usr/bin/hdiutil")
            .arg("detach")
            .arg(mount.path()),
        60,
    )
    .await
    .is_err()
    {
        // Do not recurse into a volume that macOS could not unmount.
        let _ = mount.keep();
        return Err("请在访达中推出 WorkBuddy 安装盘后重试".into());
    }
    result?;
    let quarantine = format!(
        "0083;{:x};OSIR Client;{}",
        chrono::Utc::now().timestamp(),
        uuid::Uuid::new_v4()
    );
    run_mac(
        Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", &quarantine])
            .arg(staged),
        10,
    )
    .await?;
    signed_bundle(staged, VERSION).await
}

#[cfg(target_os = "macos")]
fn place_mac(staged: &Path, destination: &Path, replace: bool) -> Result<(), String> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(staged.as_os_str().as_bytes()).map_err(|_| IO)?;
    let to = CString::new(destination.as_os_str().as_bytes()).map_err(|_| IO)?;
    let flags = if replace {
        libc::RENAME_SWAP
    } else {
        libc::RENAME_EXCL
    };
    // SAFETY: Both strings are NUL-terminated and remain alive for the syscall.
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) };
    if result != 0 {
        return Err("无法安装到应用程序目录，请检查权限或使用官网安装".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn install(
    app: &tauri::AppHandle,
    file: &Path,
    target: Option<&str>,
    expected: Option<&str>,
    channel: &Channel,
    pkg: BuddyPackage,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let home = dirs::home_dir().ok_or(IO)?;
    let personal = home.join("Applications");
    let destination = target
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| personal.join("WorkBuddy.app"));
    let parent = destination.parent().ok_or(IO)?;
    if (parent != personal && parent != Path::new("/Applications"))
        || !matches!(
            destination.file_name().and_then(|name| name.to_str()),
            Some("WorkBuddy.app" | "Tencent WorkBuddy.app")
        )
    {
        return Err(CHANGED.into());
    }
    if target.is_none() {
        std::fs::create_dir_all(parent).map_err(|_| IO)?;
    }
    if !parent.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(IO.into());
    }
    let staging = tempfile::Builder::new()
        .prefix(".osir-install-")
        .tempdir_in(parent)
        .map_err(|_| "应用程序目录不可写，请在 WorkBuddy 中检查更新或使用官网安装")?;
    let staged = staging.path().join("WorkBuddy.app");
    stage_mac(file, &staged).await?;
    let _guard = super::macos::workbuddy_install_guard(app).await?;
    let existing = if let Some(version) = expected {
        let id = destination.symlink_metadata().map_err(|_| CHANGED)?;
        signed_bundle(&destination, version).await?;
        Some((id.dev(), id.ino()))
    } else {
        None
    };
    if checked_target(expected).await?.as_deref() != target {
        return Err(CHANGED.into());
    }
    progress(channel, "installing", pkg.size, pkg.size);
    place_mac(&staged, &destination, existing.is_some())?;
    if let Some(id) = existing {
        if !staged
            .symlink_metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == id)
        {
            // Never remove another app that appeared while we were copying.
            if place_mac(&staged, &destination, true).is_err() {
                let _ = staging.keep();
            }
            return Err(CHANGED.into());
        }
    }
    if let Err(err) = signed_bundle(&destination, VERSION).await {
        if existing.is_some() && place_mac(&staged, &destination, true).is_err() {
            let _ = staging.keep();
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(windows)]
async fn install(
    _app: &tauri::AppHandle,
    file: &Path,
    _target: Option<&str>,
    expected: Option<&str>,
    channel: &Channel,
    pkg: BuddyPackage,
) -> Result<(), String> {
    use super::windows_support::{powershell, ps_literal};
    let _guard = super::windows::guard()?;
    if checked_target(expected).await?.as_deref() != _target {
        return Err(CHANGED.into());
    }
    if expected.is_some()
        && super::windows::workbuddy_running()
            .await
            .map_err(|_| CHANGED)?
    {
        return Err("请先保存工作并退出 WorkBuddy，再重试更新".into());
    }
    let path = ps_literal(file.to_str().ok_or(IO)?);
    let script = format!(
        r#"
        $p = {path}
        $signature=Get-AuthenticodeSignature -LiteralPath $p
        $v=(Get-Item -LiteralPath $p).VersionInfo
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.GetNameInfo('SimpleName',$false) -ne 'Tencent Technology (Shenzhen) Company Limited' -or $v.ProductName -ne 'WorkBuddy' -or $v.ProductVersion -ne '{VERSION}') {{ throw 'identity' }}
        if ((Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash -ne '{hash}') {{ throw 'digest' }}
        Set-Content -LiteralPath $p -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3" -Encoding ASCII
        Write-Output 'true'
    "#,
        hash = pkg.digest
    );
    powershell(&script, Duration::from_secs(100))
        .await
        .map_err(|_| VERIFY)?;
    progress(channel, "installing", pkg.size, pkg.size);
    let launch = format!(
        r#"
        $installer=Start-Process -FilePath {path} -PassThru
        if (!$installer.WaitForExit(1200000) -or $installer.ExitCode -ne 0) {{throw 'incomplete'}}
        Write-Output 'true'
    "#
    );
    powershell(&launch, Duration::from_secs(1210))
        .await
        .map_err(|_| INCOMPLETE)?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
async fn install(
    _: &tauri::AppHandle,
    _: &Path,
    _: Option<&str>,
    _: Option<&str>,
    _: &Channel,
    _: BuddyPackage,
) -> Result<(), String> {
    Err(INCOMPLETE.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_packages_are_platform_specific_and_digest_bound() {
        for (os, arch, segment) in [
            ("macos", "aarch64", "darwin-arm64"),
            ("macos", "x86_64", "darwin-x64"),
            ("windows", "x86_64", "win32-x64-user"),
            ("windows", "aarch64", "win32-x64-user"),
        ] {
            let info = package(os, arch).unwrap();
            assert!(info.url.starts_with(&format!("https://download.codebuddy.cn/workbuddy/saas/{segment}/WorkBuddy-{segment}-{VERSION}.")));
            assert_eq!(info.digest.len(), 64);
            assert!(info.digest.bytes().all(|c| c.is_ascii_hexdigit()));
            assert!(info.size > 300_000_000);
            let public = serde_json::to_string(&info).unwrap();
            assert!(!public.contains("url") && !public.contains("digest"));
        }
        assert!(package("windows", "x86").is_none());
        assert!(package("linux", "aarch64").is_none());
    }
    #[test]
    fn do_not_downgrade_or_guess_unknown_versions() {
        assert!(older("5.9.4"));
        assert!(older("5.13.0.999"));
        for version in [
            "",
            "unknown",
            "5.13",
            "5.13.1",
            "5.13.1.1",
            "5.14.2",
            "5.9.0-preview",
        ] {
            assert!(!older(version));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn atomic_install_does_not_overwrite_unexpected_target() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("present");
        let new = dir.path().join("new");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        assert!(place_mac(&new, &old, false).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        place_mac(&new, &old, true).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"new");
        assert_eq!(std::fs::read(&new).unwrap(), b"old");
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "Explicit native acceptance with vendor package in a temporary directory"]
    async fn isolated_mac_package_install() {
        let path = std::path::PathBuf::from(std::env::var_os("OSIR_TEST_WORKBUDDY_DMG").unwrap());
        let pkg = package("macos", std::env::consts::ARCH).unwrap();
        let mut input = std::fs::File::open(&path).unwrap();
        let mut hash = Sha256::new();
        assert_eq!(std::io::copy(&mut input, &mut hash).unwrap(), pkg.size);
        assert_eq!(format!("{:x}", hash.finalize()), pkg.digest);
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("new.app");
        stage_mac(&path, &staged).await.unwrap();
        let dest = dir.path().join("WorkBuddy.app");
        place_mac(&staged, &dest, false).unwrap();
        signed_bundle(&dest, VERSION).await.unwrap();
    }
}
