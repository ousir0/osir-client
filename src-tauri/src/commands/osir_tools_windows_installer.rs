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
    ) -> Result<Value, String> {
        let (target, installed) = selected(target).await?;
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
            "restorePoints":[],
            "recoveryRequired":false,
            "updateBlockedReason":null,
            "platform":"windows",
            "installMethod":"windows_msix",
            "supportsAppBackup":false
        }))
    }

    pub async fn install(
        &self,
        _app: &tauri::AppHandle,
        source: InstallSource,
        expected_build: u64,
        target: Option<String>,
        expected_installed: Option<u64>,
        expected_source: Option<InstallSource>,
    ) -> Result<Value, String> {
        if crate::distribution::is_isolated() {
            return Err("隔离开发环境不能安装本机 Windows 应用，请在正式版中操作".into());
        }
        let operation = self.operations.start()?;
        tokio::select! {
            biased;
            _ = operation.cancelled() => Err("操作已取消".into()),
            result = self.install_checked(
                source,expected_build,target,expected_installed,expected_source,&operation,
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
        if windows::codex_running().await? {
            return Err("请先退出 Codex，再执行安装或更新".into());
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

        operation.phase("applying")?;
        install_msix(package_file.path(), &plan.release.package_version).await?;
        let entries = support::discover("codex").await?;
        if entries.len() != 1 || entries[0].version != plan.release.package_version {
            return Err("Windows 未确认已安装目标 Codex 版本，请重新检测安装状态".into());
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

async fn install_msix(path: &std::path::Path, expected_version: &str) -> Result<(), String> {
    let path = support::ps_literal(&path.to_string_lossy());
    let version = support::ps_literal(expected_version);
    let publisher = support::ps_literal(package::PACKAGE_PUBLISHER);
    let script = format!(
        r#"
Add-AppxPackage -Path {path} -ErrorAction Stop
$matches = @(Get-AppxPackage -Name '{identity}' -ErrorAction Stop | Where-Object {{ [string]$_.Version -eq {version} -and [string]$_.Publisher -eq {publisher} }})
if ($matches.Count -ne 1) {{ throw 'installed package identity mismatch' }}
@{{ name = [string]$matches[0].Name; version = [string]$matches[0].Version; publisher = [string]$matches[0].Publisher }} | ConvertTo-Json -Compress
"#,
        identity = package::PACKAGE_IDENTITY,
    );
    let result = support::powershell(&script, Duration::from_secs(10 * 60)).await?;
    if result.get("name").and_then(Value::as_str) != Some(package::PACKAGE_IDENTITY)
        || result.get("version").and_then(Value::as_str) != Some(expected_version)
        || result.get("publisher").and_then(Value::as_str) != Some(package::PACKAGE_PUBLISHER)
    {
        return Err("Windows 未确认已安装目标 Codex 版本，请重新检测安装状态".into());
    }
    Ok(())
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
    let entries = support::discover("codex").await?;
    if entries.len() > 1 {
        return Err("检测到多个 Codex 注册版本，请先在 Windows 应用设置中确认安装".into());
    }
    let entry = entries.first();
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
