//! Windows Codex download and operation state. This code is exercised on
//! loopback in tests; the production caller fixes the HTTPS URL and redirects.
use super::desktop_install::DownloadProgress;
use super::windows_codex_package::PackageRelease;
use super::windows_msix::StagedMsix;
use reqwest::{header, Client, Response, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::SeekFrom, sync::Mutex, time::Duration};
use tokio::{
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::watch,
};

const CANCELLED: &str = "操作已取消";
const NETWORK: &str = "Windows 安装包下载中断，请检查网络或切换下载源后重试";
const INVALID: &str = "Windows 安装包与版本信息不符，请重新检查更新";
const STORAGE: &str = "无法保存 Windows 安装包，请检查磁盘空间后重试";
const STATE: &str = "无法确认安装状态，请重新检测";
const MAX_PACKAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Operations(Mutex<Option<Active>>);

struct Active {
    id: String,
    phase: &'static str,
    transfer: Option<DownloadProgress>,
    cancel: watch::Sender<bool>,
}

pub(crate) struct Operation<'a> {
    owner: &'a Operations,
    id: String,
    cancelled: watch::Receiver<bool>,
}

impl Operations {
    pub(crate) fn start(&self) -> Result<Operation<'_>, String> {
        let mut current = self.0.lock().map_err(|_| STATE)?;
        if current.is_some() {
            return Err("Codex 正在安装或更新，请等待当前操作完成".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (cancel, cancelled) = watch::channel(false);
        *current = Some(Active {
            id: id.clone(),
            phase: "checking",
            transfer: None,
            cancel,
        });
        Ok(Operation {
            owner: self,
            id,
            cancelled,
        })
    }

    pub(crate) fn status(&self) -> Value {
        let state = self.0.lock().ok();
        let current = state.as_deref().and_then(Option::as_ref);
        json!({
            "operationId":current.map(|op| &op.id),
            "phase":current.map(|op| op.phase),
            "download":current.and_then(|op| op.transfer),
        })
    }

    pub(crate) fn cancel(&self, id: &str) -> bool {
        let Ok(state) = self.0.lock() else {
            return false;
        };
        let Some(op) = state
            .as_ref()
            .filter(|op| op.id == id && op.phase != "applying")
        else {
            return false;
        };
        op.cancel.send_replace(true);
        true
    }
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.owner.0.lock() {
            if state.as_ref().is_some_and(|op| op.id == self.id) {
                *state = None;
            }
        }
    }
}

impl Operation<'_> {
    pub(crate) async fn cancelled(&self) {
        let mut rx = self.cancelled.clone();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }

    // Cancellation and the move to "applying" use one mutex. A successful
    // cancellation cannot race through to Add-AppxPackage.
    pub(crate) fn phase(&self, phase: &'static str) -> Result<(), String> {
        self.update(phase, None)
    }
    fn update(
        &self,
        phase: &'static str,
        transfer: Option<DownloadProgress>,
    ) -> Result<(), String> {
        let mut state = self.owner.0.lock().map_err(|_| STATE)?;
        let op = state
            .as_mut()
            .filter(|op| op.id == self.id && op.phase != "applying")
            .ok_or(STATE)?;
        if *op.cancel.borrow() {
            return Err(CANCELLED.into());
        }
        op.phase = phase;
        op.transfer = transfer;
        Ok(())
    }
}

fn validate_response(response: &Response, offset: u64, total: u64) -> Result<u64, String> {
    let headers = response.headers();
    if headers.get_all(header::CONTENT_ENCODING).iter().count() > 1
        || headers
            .get(header::CONTENT_ENCODING)
            .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        || headers.get_all(header::CONTENT_LENGTH).iter().count() > 1
    {
        return Err(INVALID.into());
    }
    let start = match response.status() {
        StatusCode::OK if !headers.contains_key(header::CONTENT_RANGE) => 0,
        StatusCode::PARTIAL_CONTENT if offset > 0 && offset < total => {
            let expected = format!("bytes {offset}-{}/{total}", total - 1);
            if headers.get_all(header::CONTENT_RANGE).iter().count() != 1
                || headers
                    .get(header::CONTENT_RANGE)
                    .is_none_or(|v| v.as_bytes() != expected.as_bytes())
                || headers.contains_key(header::TRANSFER_ENCODING)
                || response.content_length() != Some(total - offset)
            {
                return Err(INVALID.into());
            }
            offset
        }
        StatusCode::PARTIAL_CONTENT | StatusCode::OK => return Err(INVALID.into()),
        _ => return Err(NETWORK.into()),
    };
    if response
        .content_length()
        .is_some_and(|len| len != total - start)
    {
        return Err(INVALID.into());
    }
    Ok(start)
}

async fn receive(
    client: &Client,
    release: &PackageRelease,
    operation: &Operation<'_>,
    file: &mut tokio::fs::File,
) -> Result<String, String> {
    let total = release.size;
    let mut size = 0u64;
    let mut reported = 0;
    let mut hasher = Sha256::new();
    operation.update("downloading", Some(DownloadProgress { received: 0, total }))?;
    // An official URL can change between requests. Resume only a pinned
    // digest or an exact strong validator, within this operation.
    let mut validator: Option<header::HeaderValue> = None;
    'attempts: for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(400 * attempt)).await;
        }
        let offset = if (release.sha256.is_some() || validator.is_some()) && size < total {
            size
        } else {
            0
        };
        let mut request = client
            .get(&release.url)
            .header(header::ACCEPT_ENCODING, "identity");
        if offset > 0 {
            request = request.header(header::RANGE, format!("bytes={offset}-"));
            if let Some(tag) = &validator {
                request = request.header(header::IF_RANGE, tag);
            }
        }
        let mut response = match request.send().await {
            Ok(r) => r,
            Err(e) if e.is_connect() || e.is_timeout() => continue,
            Err(_) => return Err(NETWORK.into()),
        };
        if matches!(response.status().as_u16(), 408 | 500 | 502 | 503 | 504)
            && !response.headers().contains_key(header::RETRY_AFTER)
        {
            continue;
        }
        let start = validate_response(&response, offset, total)?;
        if release.sha256.is_none() {
            let headers = response.headers();
            let strong = headers.get(header::ETAG).filter(|tag| {
                let value = tag.as_bytes();
                headers.get_all(header::ETAG).iter().count() == 1
                    && value.len() >= 2
                    && value.len() <= 256
                    && value.starts_with(b"\"")
                    && value.ends_with(b"\"")
                    && value[1..value.len() - 1]
                        .iter()
                        .all(|&c| c == 0x21 || (0x23..=0x7e).contains(&c))
            });
            if start > 0 && (strong.is_none() || strong != validator.as_ref()) {
                return Err(INVALID.into());
            }
            validator = strong.cloned();
        }
        if start == 0 && size != 0 {
            file.set_len(0).await.map_err(|_| STORAGE)?;
            file.seek(SeekFrom::Start(0)).await.map_err(|_| STORAGE)?;
            size = 0;
            reported = 0;
            hasher = Sha256::new();
            operation.update("downloading", Some(DownloadProgress { received: 0, total }))?;
        }
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => continue 'attempts,
            };
            size = size
                .checked_add(chunk.len() as u64)
                .filter(|&n| n <= total)
                .ok_or(INVALID)?;
            file.write_all(&chunk).await.map_err(|_| STORAGE)?;
            hasher.update(&chunk);
            if size == total || size - reported >= 128 * 1024 {
                operation.update(
                    "downloading",
                    Some(DownloadProgress {
                        received: size,
                        total,
                    }),
                )?;
                reported = size;
            }
        }
        if size != total {
            continue;
        }
        file.flush().await.map_err(|_| STORAGE)?;
        file.sync_all().await.map_err(|_| STORAGE)?;
        return Ok(format!("{:x}", hasher.finalize()));
    }
    Err(NETWORK.into())
}

pub(crate) fn transfer_timeout(size: u64) -> Duration {
    Duration::from_secs((size.div_ceil(256 * 1024) + 180).clamp(1800, 7200))
}

pub(crate) async fn download(
    client: &Client,
    release: &PackageRelease,
    op: &Operation<'_>,
) -> Result<StagedMsix, String> {
    let size = release.size;
    if size == 0 || size > MAX_PACKAGE_BYTES {
        return Err(INVALID.into());
    }
    let temporary = tempfile::Builder::new()
        .prefix("osir-codex-")
        .suffix(".msix")
        .tempfile()
        .map_err(|_| STORAGE)?;
    let mut file = tokio::fs::File::from_std(temporary.reopen().map_err(|_| STORAGE)?);
    let actual = tokio::time::timeout(
        transfer_timeout(size),
        receive(client, release, op, &mut file),
    )
    .await
    .map_err(|_| NETWORK)??;
    op.phase("verifying_artifact")?;
    drop(file.into_std().await);
    if release
        .sha256
        .as_deref()
        .is_some_and(|expected| expected != actual)
    {
        return Err("Windows 安装包 SHA-256 校验失败，未安装".into());
    }
    // Check the bytes again under a no-write, no-delete handle. It stays
    // live through manifest validation, Marketplace trust and deployment.
    tokio::task::spawn_blocking(move || {
        let staged =
            StagedMsix::seal(temporary, size).map_err(|_| "无法读取已下载的安装包，请重试")?;
        let mut hash = Sha256::new();
        let count = std::io::copy(&mut staged.reader(), &mut hash)
            .map_err(|_| "无法读取已下载的安装包，请重试")?;
        if count != size || format!("{:x}", hash.finalize()) != actual {
            return Err("Windows 安装包校验失败，请重新下载".into());
        }
        Ok(staged)
    })
    .await
    .map_err(|_| "安装包校验未完成，请重试")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, net::TcpListener};

    #[tokio::test]
    async fn cancel_only_owns_its_operation_and_cannot_race_deployment() {
        let ops = Operations::default();
        let op = ops.start().unwrap();
        let id = op.id.clone();
        assert!(ops.start().is_err());
        assert!(!ops.cancel("stale"));
        assert_eq!(ops.status()["phase"], "checking");
        op.update(
            "downloading",
            Some(DownloadProgress {
                received: 4,
                total: 10,
            }),
        )
        .unwrap();
        assert_eq!(ops.status()["download"], json!({"received":4,"total":10}));
        assert!(ops.cancel(&id));
        tokio::time::timeout(Duration::from_secs(1), op.cancelled())
            .await
            .unwrap();
        assert_eq!(op.phase("applying").unwrap_err(), CANCELLED);
        drop(op);
        assert!(ops.status()["operationId"].is_null());
        let op = ops.start().unwrap();
        assert!(!ops.cancel(&id));
        op.phase("verifying_application").unwrap();
        assert!(ops.status()["download"].is_null());
        op.phase("applying").unwrap();
        assert!(!ops.cancel(&op.id));
        assert!(op.phase("checking").is_err());
    }

    const FIRST: &str = "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc";
    const RESUME:&str="HTTP/1.1 206 Partial Content\r\nContent-Length: 7\r\nContent-Range: bytes 3-9/10\r\nConnection: close\r\n\r\ndefghij";
    const FULL: &str =
        "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabcdefghij";
    async fn run(
        responses: Vec<String>,
        digest: Option<String>,
    ) -> (Result<StagedMsix, String>, Vec<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/fixture", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") && headers.len() < 8192 {
                    headers.push(socket.read_u8().await.unwrap());
                }
                requests.push(String::from_utf8(headers).unwrap().to_ascii_lowercase());
                socket.write_all(response.as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_millis(45)).await;
            }
            requests
        });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let mut plan = super::super::windows_codex_package::object_release("x64").unwrap();
        plan.url = url;
        plan.size = 10;
        plan.sha256 = digest;
        let ops = Operations::default();
        let op = ops.start().unwrap();
        let result = tokio::time::timeout(Duration::from_secs(8), download(&client, &plan, &op))
            .await
            .unwrap();
        if result.is_ok() {
            assert_eq!(ops.status()["phase"], "verifying_artifact");
            assert!(ops.status()["download"].is_null());
        }
        let requests = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
        (result, requests)
    }
    fn hash() -> Option<String> {
        Some(format!("{:x}", Sha256::digest(b"abcdefghij")))
    }
    #[tokio::test]
    async fn pinned_msix_recovers_a_broken_response_and_replaces_ignored_ranges() {
        for next in [RESUME, FULL] {
            let (package, requests) = run(vec![FIRST.into(), next.into()], hash()).await;
            let package = package.unwrap();
            assert_eq!(std::fs::read(package.path()).unwrap(), b"abcdefghij");
            assert!(!requests[0].contains("range:"));
            assert!(requests[1].contains("\r\nrange: bytes=3-\r\n"));
            assert!(requests[1].contains("accept-encoding: identity"));
        }
    }
    #[tokio::test]
    async fn official_package_without_an_immutable_hash_restarts_from_zero() {
        let (package, requests) = run(vec![FIRST.into(), FULL.into()], None).await;
        assert_eq!(
            std::fs::read(package.unwrap().path()).unwrap(),
            b"abcdefghij"
        );
        assert!(!requests[1].contains("range:"));
    }
    #[tokio::test]
    async fn official_download_resumes_only_the_same_strong_etag() {
        let tag = "ETag: \"pkg-1\"\r\n";
        let tagged = |response: &str| response.replace("Connection:", &format!("{tag}Connection:"));
        let (package, requests) = run(vec![tagged(FIRST), tagged(RESUME)], None).await;
        assert!(requests[1].contains("\r\nif-range: \"pkg-1\"\r\n"));
        assert!(requests[1].contains("\r\nrange: bytes=3-\r\n"));
        assert_eq!(
            std::fs::read(package.unwrap().path()).unwrap(),
            b"abcdefghij"
        );
        for invalid in [RESUME.into(), tagged(RESUME).replace("pkg-1", "pkg-2")] {
            assert!(run(vec![tagged(FIRST), invalid], None).await.0.is_err());
        }
    }

    #[tokio::test]
    async fn transient_server_error_does_not_discard_a_partial_download() {
        let retry =
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (package, requests) =
            run(vec![FIRST.into(), retry.into(), RESUME.into()], hash()).await;
        assert_eq!(
            std::fs::read(package.unwrap().path()).unwrap(),
            b"abcdefghij"
        );
        assert!(requests[2].contains("range: bytes=3-"));
    }

    #[tokio::test]
    async fn invalid_partial_response_or_package_is_never_admitted() {
        for bad in [
            RESUME.replace("3-9/10", "2-8/10"),
            RESUME.replace("3-9/10", "3-9/11"),
            RESUME.replace("3-9/10", "3-9/10\r\nContent-Range: bytes 3-9/10"),
            RESUME.replace("3-9/10", "3-9/10\r\nContent-Encoding: custom"),
            RESUME.replace("defghij", "defghik"),
        ] {
            assert!(run(vec![FIRST.into(), bad], hash()).await.0.is_err());
        }
        assert!(run(vec![RESUME.into()], hash()).await.0.is_err());
        assert!(run(vec![FULL.into()], Some("0".repeat(64)))
            .await
            .0
            .is_err());
    }
    #[tokio::test]
    async fn retries_are_bounded_and_repeated_truncation_cannot_succeed() {
        let (result, requests) = run(vec![FIRST.into(); 3], hash()).await;
        assert!(result.is_err());
        assert_eq!(requests.len(), 3);
    }
}
