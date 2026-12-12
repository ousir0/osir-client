//! Keep an authoritative copy of the active OSIR Stack projection. Codex and
//! other local tools share the public catalog path, so it is an output only.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::codex_config::{
    get_codex_model_catalog_path, read_codex_config_text, read_codex_model_catalog_text,
};
use crate::error::AppError;
use crate::live::engine::{lock_app, sha256_hex, DeviceStore};
use crate::live::project::codex::{CATALOG_FILENAME, MODEL_CATALOG_JSON};

pub(crate) const SNAPSHOT_FILENAME: &str = "codex-stack-published.json";

fn unavailable() -> AppError {
    AppError::Config("Codex 聚合模型目录暂不可用".into())
}

pub(super) fn points_to_published_file(config: &str, path: &Path) -> bool {
    config.parse::<toml_edit::DocumentMut>().is_ok_and(|doc| {
        doc.get(MODEL_CATALOG_JSON)
            .and_then(toml_edit::Item::as_str)
            .map(Path::new)
            .is_some_and(|value| value == Path::new(CATALOG_FILENAME) || value == path)
    })
}

/// Also recognizes an attached pre-snapshot Stack during the upgrade.
pub(super) fn owns_live_catalog(store: &DeviceStore) -> Result<bool, AppError> {
    let state = super::state::identity_snapshot(store)?;
    let attached = state.apps.get("codex").is_some_and(|codex| {
        codex.attached
            && codex.mode_state().is_proxy()
            && codex.stack.enabled
            && codex.contract.is_some()
            && codex.pending.is_none()
    });
    Ok(attached
        && points_to_published_file(&read_codex_config_text()?, &get_codex_model_catalog_path()))
}

fn published_digest(store: &DeviceStore) -> Result<Option<String>, AppError> {
    let state = super::state::identity_snapshot(store)?;
    let Some(codex) = state
        .apps
        .get("codex")
        .filter(|codex| codex.attached && codex.mode_state().is_proxy() && codex.stack.enabled)
    else {
        return Ok(None);
    };
    if codex.pending.is_some() {
        return Err(unavailable());
    }
    let digest = codex
        .contract
        .as_ref()
        .and_then(|c| c.codex_catalog_digest.clone());
    if digest.is_none()
        && !codex.stack.members.is_empty()
        && points_to_published_file(&read_codex_config_text()?, &get_codex_model_catalog_path())
    {
        // The previous version has no authoritative snapshot. Wait for startup
        // to reproject from saved providers before serving this catalog.
        return Err(unavailable());
    }
    Ok(digest)
}

fn read_regular(path: &Path) -> Result<Option<String>, AppError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => read_codex_model_catalog_text(path).map(Some),
        Ok(_) => Err(unavailable()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::io(path, error)),
    }
}

pub(super) fn read_verified(store: &DeviceStore, digest: &str) -> Result<String, AppError> {
    read_regular(&store.file(SNAPSHOT_FILENAME))?
        .filter(|text| sha256_hex(text.as_bytes()) == digest)
        .ok_or_else(unavailable)
}

/// A managed proxy responds from the settled projection even when another
/// process has just overwritten the file that Codex reads on startup.
pub(crate) fn active_catalog(store: &DeviceStore) -> Result<Option<Value>, AppError> {
    let Some(digest) = published_digest(store)? else {
        return Ok(None);
    };
    if !points_to_published_file(&read_codex_config_text()?, &get_codex_model_catalog_path()) {
        return Err(unavailable());
    }
    let text = read_verified(store, &digest)?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|_| unavailable())
}

pub(super) fn repair(store: &DeviceStore) -> Result<bool, AppError> {
    let _guard = lock_app("codex");
    let Some(digest) = published_digest(store)? else {
        return Ok(false);
    };
    let path = get_codex_model_catalog_path();
    let config = read_codex_config_text()?;
    if !points_to_published_file(&config, &path) {
        return Ok(false);
    }
    let current = read_regular(&path)?;
    if current
        .as_ref()
        .is_some_and(|text| sha256_hex(text.as_bytes()) == digest)
    {
        return Ok(false);
    }
    let text = read_verified(store, &digest)?;
    let staged = crate::config::stage_write(&path, text.as_bytes(), None, true)?;
    // External processes don't take the app lock. Recheck the exact samples
    // before the atomic replacement and retry a conflicting write next tick.
    let unchanged =
        (|| Ok(read_codex_config_text()? == config && read_regular(&path)? == current))();
    match unchanged {
        Ok(true) => {
            staged.commit()?;
            crate::services::provider::codex_client_catalog::observe_repair(store);
            Ok(true)
        }
        result => {
            let _ = fs::remove_file(staged.tmp_path());
            result
        }
    }
}

pub(crate) fn start_repair() {
    if !crate::distribution::is_osir() {
        return;
    }
    tauri::async_runtime::spawn(async {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let _ = tauri::async_runtime::spawn_blocking(|| {
                if repair(&DeviceStore::for_device()).is_ok_and(|repaired| repaired) {
                    log::info!("Restored the active Codex Stack catalog");
                }
            })
            .await;
        }
    });
}
