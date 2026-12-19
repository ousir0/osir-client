//! Windows Codex installs use the signed Microsoft MSIX for the current user.
//! Mirrors are transport only. A pinned package hash and Marketplace
//! signature are verified before Windows package deployment is invoked.
use super::super::osir_tools::{windows, windows_support as support};
use super::InstallSource;
use crate::services::osir::windows_codex_download::{self as transfer, Operation, Operations};
use crate::services::osir::windows_codex_package as package;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::Duration;

const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/Wangnov/codex-app-mirror/releases?per_page=100";
const MAX_API_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Installer {
    checked: Mutex<Option<Plan>>,
    operations: Operations,
}

#[derive(Clone)]
struct Plan {
    release: package::PackageRelease,
    target: String,
    installed: Option<u64>,
    requested_source: String,
    actual_source: package::Source,
}

impl Installer {
    pub fn status(&self) -> Value {
        self.operations.status()
    }

    pub fn cancel(&self, operation_id: &str) -> Value {
        json!(self.operations.cancel(operation_id))
    }

    pub async fn check(
        &self,
        source: InstallSource,
        target: Option<String>,
    ) -> Result<Value, String> {
        let requested_source = source_name(source);
        let (target, installed) = selected(target.as_deref()).await?;
        let (release, actual_source) =
            resolve_release(source, machine_architecture()?, installed).await?;
        *self.checked.lock().map_err(|_| "安装状态不可用")? = Some(Plan {
            release: release.clone(),
            target: target.clone(),
            installed,
            requested_source: requested_source.to_string(),
            actual_source,
        });
        Ok(json!({
            "source":requested_source,
            "actualSource":actual_source.as_str(),
            "githubMirror":release.checksum_url.is_some(),
            "installedBuild":installed,
            "highestDetectedBuild":installed,
            "comparisonComplete":true,
            "release":{
                "build":release.build,
                "version":release.package_version,
                "fullSize":release.size,
                "updateAvailable":release.build>installed.unwrap_or(0)
            },
            "targetPath":target,
            "restorePoints":[],
            "platform":"windows",
            "installMethod":"windows_msix",
            "supportsAppBackup":false
        }))
    }

    pub async fn local(
        &self,
        app: &tauri::AppHandle,
        action: &str,
        target: Option<&str>,
        expected_build: Option<u64>,
    ) -> Result<Value, String> {
        if action == "store" {
            use tauri_plugin_opener::OpenerExt;
            app.opener()
                .open_url(support::STORE_URL, None::<String>)
                .map_err(|_| "无法打开 Microsoft Store，请在商店中搜索 Codex")?;
            return Ok(json!({"step":"system_install_requested","installed":false}));
        }
        if action == "repair" {
            if crate::distribution::is_isolated() {
                return Err("请在正式版中修复 Codex".into());
            }
            return self.repair(target, expected_build).await;
        }
        let current = support::registered_codex().await?;
        let (target, installed) = selection(
            current.as_ref(),
            if action == "inspect" { None } else { target },
        )?;
        match action {
            "inspect" => (),
            "launch" => {
                windows::launch_desktop(app, "codex", false).await?;
            }
            "reveal" => {
                let entries = support::discover("codex").await?;
                let entry = entries.first().ok_or("请先安装 Codex Desktop")?;
                tauri_plugin_opener::reveal_item_in_dir(&entry.executable)
                    .map_err(|_| "无法显示应用安装位置")?;
            }
            _ => return Err("安装器操作无效".into()),
        }
        Ok(json!({
            "targetPath":target,
            "installedBuild":installed,
            "installedVersion":current.as_ref().map(|p| p.version.as_str()),
            "canRepair":current.is_some() && !crate::distribution::is_isolated(),
            "repairRecommended":current.as_ref().is_some_and(|p| p.entry.is_none()),
            "restorePoints":[],
            "recoveryRequired":false,
            "updateBlockedReason":null,
            "platform":"windows",
            "installMethod":"windows_msix",
            "supportsAppBackup":false
        }))
    }

    async fn repair(
        &self,
        target: Option<&str>,
        expected_build: Option<u64>,
    ) -> Result<Value, String> {
        let _guard = windows::guard()?;
        let operation = self.operations.start()?;
        let current = support::registered_codex()
            .await?
            .ok_or("未检测到已安装的 Codex，请先安装")?;
        current.confirm(target, expected_build)?;
        ensure_closed(&current.root)?;
        *self.checked.lock().map_err(|_| "安装状态不可用")? = None;
        operation.phase("applying")?;
        let script = format!(
            r#"
{registration}
$manifest = Join-Path $target[0].InstallLocation 'AppxManifest.xml'
Add-AppxPackage -Register $manifest -DisableDevelopmentMode -ErrorAction Stop
"#,
            registration = registration_check(&current),
        );
        deploy(&script).await.map_err(DeploymentFailure::message)?;
        let repaired = verified_installation(&current.version).await?;
        repaired.confirm(target, expected_build)?;
        Ok(json!({"step":"completed","installed":true,"build":expected_build}))
    }

    pub async fn install(
        &self,
        source: InstallSource,
        expected_build: u64,
        target: Option<String>,
        expected_installed: Option<u64>,
        expected_source: Option<InstallSource>,
        allow_target_shutdown: bool,
    ) -> Result<Value, String> {
        if crate::distribution::is_isolated() {
            return Err("隔离开发环境不能安装本机 Windows 应用，请在正式版中操作".into());
        }
        let operation = self.operations.start()?;
        tokio::select! {
            biased;
            _ = operation.cancelled() => Err("操作已取消".into()),
            result = self.install_checked(
                source, expected_build, target, expected_installed, expected_source, allow_target_shutdown, &operation,
            ) => result,
        }
    }

    async fn install_checked(
        &self,
        source: InstallSource,
        expected_build: u64,
        target: Option<String>,
        expected_installed: Option<u64>,
        expected_source: Option<InstallSource>,
        allow_target_shutdown: bool,
        operation: &Operation<'_>,
    ) -> Result<Value, String> {
        let _guard = windows::guard()?;
        let requested_source = source_name(source);
        let plan = self
            .checked
            .lock()
            .map_err(|_| "安装状态不可用")?
            .clone()
            .ok_or("请先检查可安装版本")?;
        let (current_target, current_build) = selected(target.as_deref()).await?;
        if plan.requested_source != requested_source
            || plan.actual_source.as_str() != expected_source.map(source_name).unwrap_or_default()
            || plan.release.build != expected_build
            || plan.installed != current_build
            || expected_installed != current_build
            || !support::same_path(&plan.target, &current_target)
            || expected_build <= current_build.unwrap_or(0)
        {
            return Err("版本或安装状态已变化，请重新检查".into());
        }
        if current_build.is_some() {
            ensure_closed(&current_target)?;
        }

        let client = http_client(transfer::transfer_timeout(plan.release.size))?;
        let package_file = transfer::download(&client, &plan.release, operation).await?;
        let expected_architecture = match machine_architecture()? {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            _ => return Err("此 Windows 架构尚未接入 Codex 安装".into()),
        };

        if let (Some(checksum_url), Some(checksum_digest), Some(package_digest)) = (
            plan.release.checksum_url.as_deref(),
            plan.release.checksum_sha256.as_deref(),
            plan.release.sha256.as_deref(),
        ) {
            let checksum_text = fetch_text(checksum_url, 256 * 1024).await?;
            if sha256(checksum_text.as_bytes()) != checksum_digest {
                return Err("Windows 镜像校验文件 SHA-256 不匹配，未安装".into());
            }
            package::verify_mirror_checksum(
                &checksum_text,
                &format_package_name(&plan.release, expected_architecture),
                package_digest,
            )?;
        }
        let package_path = package_file.path().to_path_buf();
        let expected_version = plan.release.package_version.clone();
        let arch = expected_architecture.to_string();
        tokio::task::spawn_blocking(move || {
            package::read_msix_identity(&package_path, &expected_version, &arch)
        })
        .await
        .map_err(|_| "Windows 安装包身份检查未完成")??;

        operation.phase("verifying_application")?;
        verify_authenticode(package_file.path()).await?;

        // A simultaneous Store update may have installed this exact version.
        let current = support::registered_codex().await?;
        let already_installed = current
            .as_ref()
            .is_some_and(|p| p.version == plan.release.package_version && p.entry.is_some());
        if !already_installed {
            let (path, build) = selection(current.as_ref(), Some(&current_target))?;
            if build != current_build {
                return Err("下载期间 Codex 版本已变化，请重新检查更新".into());
            }
            if build.is_some() {
                ensure_closed(&path)?;
            }
            operation.phase("applying")?;
            let package = support::ps_literal(&package_file.path().to_string_lossy());
            let command = format!("Add-AppxPackage -Path {package} -ErrorAction Stop");
            let version = &plan.release.package_version;
            if let Err(failure) = deploy_and_verify(&command, version).await {
                if !failure.can_retry(allow_target_shutdown, current_build) {
                    return Err(failure.message());
                }
                // Recheck the confirmed target after Windows' first attempt. The verified
                // MSIX stays locked through both attempts, including any background shutdown.
                let registered = support::registered_codex()
                    .await?
                    .ok_or("安装状态已变化，请重新检测后重试")?;
                registered.confirm(Some(&current_target), current_build)?;
                ensure_closed(&registered.root)?;
                let retry = confirmed_upgrade_command(&registered, &command)?;
                deploy_and_verify(&retry, version)
                    .await
                    .map_err(DeploymentFailure::message)?;
            }
        }
        *self.checked.lock().map_err(|_| "安装状态不可用")? = None;
        Ok(json!({
            "step":"completed",
            "build":plan.release.build,
            "installed":true,
            "message":"Windows 已确认 Codex 安装完成"
        }))
    }
}

fn source_name(source: InstallSource) -> &'static str {
    match source {
        InstallSource::Auto => "auto",
        InstallSource::Official => "official",
        InstallSource::OsirMirror => "osir_mirror",
    }
}

fn machine_architecture() -> Result<&'static str, String> {
    let native = std::env::var("PROCESSOR_ARCHITEW6432")
        .or_else(|_| std::env::var("PROCESSOR_ARCHITECTURE"))
        .ok();
    package::install_architecture(std::env::consts::ARCH, native.as_deref())
}

async fn resolve_release(
    source: InstallSource,
    architecture: &str,
    installed: Option<u64>,
) -> Result<(package::PackageRelease, package::Source), String> {
    match source {
        InstallSource::OsirMirror => Ok((
            mirror_release(architecture, installed).await?,
            package::Source::Mirror,
        )),
        InstallSource::Official => Ok((
            official_release(architecture).await?,
            package::Source::Official,
        )),
        InstallSource::Auto => {
            let (mirror, official) = tokio::join!(
                mirror_release(architecture, installed),
                official_release(architecture)
            );
            match (mirror, official) {
                (Ok(mirror), Ok(official))
                    if mirror.build > official.build
                        || (mirror.build == official.build && mirror.tag == "osir-object") =>
                {
                    Ok((mirror, package::Source::Mirror))
                }
                (Ok(_), Ok(official)) => Ok((official, package::Source::Official)),
                (Ok(mirror), Err(_)) => Ok((mirror, package::Source::Mirror)),
                (Err(_), Ok(official)) => Ok((official, package::Source::Official)),
                (Err(_), Err(_)) => Err("Codex Windows 版本信息暂不可用，请重试".into()),
            }
        }
    }
}

async fn mirror_release(
    architecture: &str,
    installed: Option<u64>,
) -> Result<package::PackageRelease, String> {
    let release = package::object_release(architecture)?;
    let response = http_client(Duration::from_secs(8))?
        .head(&release.url)
        .send()
        .await;
    let available = response.is_ok_and(|r| {
        r.status() == reqwest::StatusCode::OK
            && r.url().as_str() == release.url
            && r.headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                == Some(release.size)
    });
    if available && release.build > installed.unwrap_or(0) {
        return Ok(release);
    }
    let github = tokio::time::timeout(Duration::from_secs(8), async {
        let text = fetch_text(GITHUB_RELEASES_API, MAX_API_BYTES).await?;
        package::parse_mirror_releases(&text, architecture)
    })
    .await;
    match github {
        Ok(Ok(package)) if !available || package.build > release.build => Ok(package),
        _ if available => Ok(release),
        _ => Err("暂时无法访问 Windows 镜像，请切换至官方更新源或稍后重试。".into()),
    }
}

async fn official_release(architecture: &str) -> Result<package::PackageRelease, String> {
    let url = support::package_url(architecture)?;
    let response = http_client(Duration::from_secs(10))?
        .head(url)
        .send()
        .await
        .map_err(|_| "官方版本信息暂不可用，请重试".to_string())?;
    if !response.status().is_success() {
        return Err("官方版本信息暂不可用，请稍后重试".into());
    }
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| "官方安装包信息不完整".to_string())
    };
    if header("x-ms-meta-package_identity")? != package::PACKAGE_IDENTITY
        || header("x-ms-meta-architecture")?
            != if architecture == "aarch64" {
                "arm64"
            } else {
                "x64"
            }
    {
        return Err("官方安装包身份不符".into());
    }
    let version = header("x-ms-meta-package_version")?;
    let size = header("content-length")?
        .parse::<u64>()
        .map_err(|_| "官方安装包大小无效".to_string())?;
    package::official_release(&version, size, url, architecture)
}

async fn verify_authenticode(path: &std::path::Path) -> Result<(), String> {
    let path = support::ps_literal(&path.to_string_lossy());
    let script = format!(
        r#"
$securityModule = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1'
Import-Module $securityModule -ErrorAction Stop
$sig = Get-AuthenticodeSignature -LiteralPath {path}
@{{ status = [string]$sig.Status; subject = if ($sig.SignerCertificate) {{ [string]$sig.SignerCertificate.Subject }} else {{ '' }}; issuer = if ($sig.SignerCertificate) {{ [string]$sig.SignerCertificate.Issuer }} else {{ '' }} }} | ConvertTo-Json -Compress
"#
    );
    let report = support::powershell(&script, Duration::from_secs(120))
        .await
        .map_err(|_| "Windows 未能验证 Codex 安装包签名，请检查网络和系统时间后重试")?;
    let status = report
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let subject = report
        .get("subject")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let issuer = report
        .get("issuer")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if package::is_valid_marketplace_signature(status, subject, issuer) {
        Ok(())
    } else {
        Err("安装包的 Microsoft Marketplace / OpenAI 签名验证失败，未安装".into())
    }
}

fn ensure_closed(root: &str) -> Result<(), String> {
    if windows::codex_running(root)? {
        return Err("请保存工作并退出 Codex，再重试安装或修复".into());
    }
    Ok(())
}

// Read the Store registration again inside the deployment process. Never
// register a manifest or select an application from a renderer-supplied path.
fn registration_check(registered: &support::CodexRegistration) -> String {
    format!(
        r#"
$target = @(Get-AppxPackage -Name '{identity}' -ErrorAction Stop | Where-Object {{
    $_.PackageFamilyName -eq '{family}' -and $_.Publisher -eq '{publisher}' -and
    $_.SignatureKind -eq 'Store' -and [string]$_.Version -eq {version} -and
    $_.InstallLocation -eq {root}
}})
if ($target.Count -ne 1) {{ throw 'registration changed' }}
"#,
        identity = package::PACKAGE_IDENTITY,
        family = package::PACKAGE_FAMILY,
        publisher = package::PACKAGE_PUBLISHER,
        version = support::ps_literal(&registered.version),
        root = support::ps_literal(&registered.root),
    )
}

fn confirmed_upgrade_command(
    registered: &support::CodexRegistration,
    command: &str,
) -> Result<String, String> {
    if registered.entry.is_none() {
        return Err("无法确认 Codex 启动位置，请修复后再更新".into());
    }
    // AppX may close package processes from other sessions. Check the manifest's
    // applications across sessions immediately before asking Windows to retry.
    Ok(format!(
        r#"
{registration}
$manifest = Get-AppxPackageManifest -Package $target[0].PackageFullName -ErrorAction Stop
$apps = @($manifest.Package.Applications.Application | ForEach-Object {{
    [IO.Path]::GetFileNameWithoutExtension([string]$_.Executable)
}} | Where-Object {{ $_ }})
if (!$apps.Count) {{ throw 'missing application entry' }}
$active = @(Get-Process -ErrorAction Stop | Where-Object {{
    $_.ProcessName -in $apps -and (!$_.Path -or $_.Path.StartsWith({root} + '\', [StringComparison]::OrdinalIgnoreCase))
}})
if ($active.Count) {{ throw '0x80073D02' }}
{command} -ForceTargetApplicationShutdown
"#,
        registration = registration_check(registered),
        root = support::ps_literal(&registered.root),
    ))
}

#[derive(Debug)]
enum DeploymentFailure {
    PackageInUse,
    Other(String),
}

impl DeploymentFailure {
    fn can_retry(&self, confirmed: bool, installed: Option<u64>) -> bool {
        confirmed && installed.is_some() && matches!(self, Self::PackageInUse)
    }

    fn message(self) -> String {
        match self {
            Self::PackageInUse => {
                "请保存工作并退出 Codex，等待后台任务结束后重试。若仍被占用，请重启 Windows 后重试"
                    .into()
            }
            Self::Other(message) => message,
        }
    }
}

async fn deploy_and_verify(command: &str, version: &str) -> Result<(), DeploymentFailure> {
    let deployment = deploy(command).await;
    // A concurrent Store deployment may have completed even if our command failed.
    verified_installation(version)
        .await
        .map(|_| ())
        .map_err(|error| deployment.err().unwrap_or(DeploymentFailure::Other(error)))
}

async fn deploy(command: &str) -> Result<(), DeploymentFailure> {
    // Only return a known error code. Deployment diagnostics can contain
    // user paths, account identifiers and unrelated package names.
    let script = format!(
        r#"
try {{
    {command}
    'true'
}} catch {{
    $detail = [string]$_.Exception.Message + ' ' + [string]$_.FullyQualifiedErrorId
    $code = [regex]::Match($detail, '(?i)0x(80073D02|80073D06|80073CFB|80073CF3|80073CFD|80073CF4|80070070|80070005|80073CFF|80073D01|80070020)\b')
    if ($detail -match '0x80070020\b') {{ '0x80070020' | ConvertTo-Json -Compress }}
    elseif ($code.Success) {{ $code.Value | ConvertTo-Json -Compress }} else {{ 'false' }}
}}
"#
    );
    let report = support::powershell(&script, Duration::from_secs(600))
        .await
        .map_err(DeploymentFailure::Other)?;
    if report == true {
        return Ok(());
    }
    let message = match report
        .as_str()
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "0X80073D02" => return Err(DeploymentFailure::PackageInUse),
        "0X80070020" => "Codex 文件正在使用，请保存工作、退出 Codex 后重试",
        "0X80073D06" | "0X80073CFB" => "已存在相同或更新版本，请重新检测。如仍无法打开，请选择修复",
        "0X80073CF3" | "0X80073CFD" => {
            "请通过 Microsoft Store 更新 Codex 和所需组件，并检查 Windows 更新"
        }
        "0X80073CF4" | "0X80070070" => "磁盘空间不足，请清理系统盘和应用所在磁盘后重试",
        "0X80070005" | "0X80073CFF" | "0X80073D01" => {
            "Windows 限制了安装，请尝试 Microsoft Store 或联系设备管理员"
        }
        _ => "Windows 未完成安装，请重新检测后重试，或通过 Microsoft Store 更新 Codex",
    };
    Err(DeploymentFailure::Other(message.into()))
}

async fn verified_installation(version: &str) -> Result<support::CodexRegistration, String> {
    for delay in [0, 400, 1200] {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if let Ok(Some(current)) = support::registered_codex().await {
            if current.version == version && current.entry.is_some() {
                return Ok(current);
            }
        }
    }
    Err("暂时无法确认 Codex 安装结果，请重新检测。若仍无法打开，请在 Microsoft Store 中更新".into())
}

async fn fetch_text(url: &str, max_bytes: usize) -> Result<String, String> {
    if !url.starts_with("https://") {
        return Err("版本信息地址无效".into());
    }
    let response = http_client(Duration::from_secs(30))?
        .get(url)
        .header(reqwest::header::USER_AGENT, "OSIR-Client")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| "Windows 版本信息暂不可用，请重试".to_string())?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("Windows 版本信息暂不可用，请重试".into());
    }
    if response
        .content_length()
        .is_some_and(|size| size > max_bytes as u64)
    {
        return Err("Windows 版本信息过大".into());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "无法读取 Windows 版本信息".to_string())?;
    if bytes.len() > max_bytes {
        return Err("Windows 版本信息过大".into());
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| "Windows 版本信息编码无效".into())
}

fn http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let github =
                attempt.previous().first().and_then(|url| url.host_str()) == Some("github.com");
            let url = attempt.url();
            if github
                && attempt.previous().len() == 1
                && url.scheme() == "https"
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && matches!(
                    url.host_str(),
                    Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
                )
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(timeout);
    if let Some(proxy) = crate::proxy::http_client::get_current_proxy_url() {
        builder =
            builder.proxy(reqwest::Proxy::all(proxy.as_str()).map_err(|_| "请检查网络代理设置")?);
    }
    builder
        .build()
        .map_err(|_| "无法准备 Windows 版本检查".into())
}

async fn selected(target: Option<&str>) -> Result<(String, Option<u64>), String> {
    let registration = support::registered_codex().await?;
    selection(registration.as_ref(), target)
}

fn selection(
    entry: Option<&support::CodexRegistration>,
    target: Option<&str>,
) -> Result<(String, Option<u64>), String> {
    let actual = entry
        .map(|entry| entry.root.clone())
        .unwrap_or_else(|| "Windows 当前用户应用包".into());
    if target.is_some_and(|path| !support::same_path(path, &actual)) {
        return Err("Windows 应用安装状态已变化，请重新检测".into());
    }
    Ok((
        actual,
        entry
            .map(|entry| support::version_number(&entry.version))
            .transpose()?,
    ))
}

fn format_package_name(release: &package::PackageRelease, architecture: &str) -> String {
    format!(
        "OpenAI.Codex_{}_{}__2p2nqsd0c76g0.Msix",
        release.package_version, architecture
    )
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deployment_errors_are_actionable_and_exclude_diagnostics() {
        for (code, advice) in [
            ("0x80073D02", "退出"),
            ("0x80070020", "正在使用"),
            ("0x80073D02 0x80070020", "正在使用"),
            ("0x80073d06", "重新检测"),
            ("0x80073cf3", "所需组件"),
            ("0x80070070", "磁盘空间"),
            ("0x80070005", "管理员"),
            ("0xFFFFFFFF", "Microsoft Store"),
        ] {
            let error = deploy(&format!("throw 'private-fixture {code}'"))
                .await
                .unwrap_err();
            assert!(!error.can_retry(false, Some(100)));
            assert!(!error.can_retry(true, None));
            assert_eq!(error.can_retry(true, Some(100)), code == "0x80073D02");
            let error = error.message();
            assert!(error.contains(advice), "{error}");
            assert!(!error.contains("private-fixture"));
        }
    }

    #[tokio::test]
    #[ignore = "Only on a newly provisioned GitHub-hosted Windows runner with explicit opt-in"]
    async fn disposable_codex_install_repair_upgrade() {
        assert_eq!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("github-hosted")
        );
        assert_eq!(
            std::env::var("GITHUB_REPOSITORY").as_deref(),
            Ok("ousir0/osir-client")
        );
        assert_eq!(
            std::env::var("OSIR_DISPOSABLE_CODEX_QA").as_deref(),
            Ok("1")
        );
        assert!(support::registered_codex().await.unwrap().is_none());
        let installer = Installer::default();
        let config_home = tempfile::tempdir().unwrap();
        std::env::set_var("CC_SWITCH_TEST_HOME", config_home.path());
        let codex_home = config_home.path().join(".codex");
        std::fs::create_dir(&codex_home).unwrap();
        std::env::set_var("CODEX_HOME", &codex_home);
        let config = codex_home.join("config.toml");
        assert_eq!(crate::codex_config::get_codex_config_path(), config);
        let old_config = b"model = 'legacy'\r\n[mcp_servers.test]\r\ncommand = 'fixture'\r\n";
        std::fs::write(&config, old_config).unwrap();

        for source in [InstallSource::OsirMirror, InstallSource::Official] {
            let check = installer.check(source, None).await.unwrap();
            let target = check["targetPath"].as_str().unwrap().to_owned();
            let build = check["release"]["build"].as_u64().unwrap();
            let previous = check["installedBuild"].as_u64();
            assert!(build > previous.unwrap_or(0));
            let op = installer.operations.start().unwrap();
            let result = installer
                .install_checked(
                    source,
                    build,
                    Some(target),
                    previous,
                    Some(source),
                    previous.is_some(),
                    &op,
                )
                .await
                .unwrap();
            assert_eq!(result["installed"], true);
            drop(op);
            let detected = support::registered_codex().await.unwrap().unwrap();
            assert!(detected.entry.is_some());
            assert_eq!(
                detected.version,
                check["release"]["version"].as_str().unwrap()
            );
            assert_eq!(
                windows::desktop_detection()
                    .await
                    .unwrap()
                    .installations
                    .len(),
                1
            );
            assert_eq!(std::fs::read(&config).unwrap(), old_config);
            eprintln!(
                "Verified registered Codex {} after deployment, previous build {previous:?}",
                detected.version
            );
            if previous.is_none() {
                assert!(installer
                    .repair(Some(&detected.root), Some(build - 1))
                    .await
                    .is_err());
                let repair = installer
                    .repair(Some(&detected.root), Some(build))
                    .await
                    .unwrap();
                assert_eq!(repair["installed"], true);
                assert_eq!(std::fs::read(&config).unwrap(), old_config);
                eprintln!("Verified same-version repair and stale target rejection");
            }
        }
    }
}
