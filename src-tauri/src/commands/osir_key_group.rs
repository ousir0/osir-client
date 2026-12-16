use super::*;
use crate::services::osir::{account::KeyMetadata, managed};

#[tauri::command]
pub async fn osir_authorize_key_group(
    app: tauri::AppHandle,
    state: State<'_, OsirAccountState>,
    generation: u64,
) -> Result<SessionStatus, String> {
    let _lock = state
        .connection_operation
        .try_lock()
        .map_err(|_| "请等待上一步操作完成")?;
    check_connected(&state.auth, generation)?;
    if state.auth.status().can_change_key_group {
        return Ok(state.auth.status());
    }
    let attempt = state
        .auth
        .group_consent(generation)
        .await
        .map_err(|_| "暂时无法请求切换权限，请检查网络后重试")?;
    let result = async {
        app.opener()
            .open_url(attempt.browser_url(), None::<String>)
            .map_err(|_| "无法打开系统浏览器")?;
        let grant = attempt
            .wait()
            .await
            .map_err(|_| "授权未完成，原有登录仍可使用")?;
        state
            .auth
            .finish_group_consent(grant)
            .await
            .map_err(|_| "授权未完成，请使用当前 OSIR 账户重试")
    }
    .await;
    state.auth.cancel_group_consent(generation);
    let status = result?;
    emit_status(&app, &status);
    Ok(status)
}

#[tauri::command]
pub fn osir_cancel_key_group_authorization(state: State<'_, OsirAccountState>, generation: u64) {
    state.auth.cancel_group_consent(generation)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyGroupResult {
    key: KeyMetadata,
    synchronized: bool,
    updated_connections: usize,
}

#[tauri::command]
pub async fn osir_change_key_group(
    app: tauri::AppHandle,
    state: State<'_, OsirAccountState>,
    generation: u64,
    key_id: i64,
    expected_group_id: Option<i64>,
    group_id: i64,
) -> Result<KeyGroupResult, String> {
    let _operation = state
        .connection_operation
        .try_lock()
        .map_err(|_| "请等待上一步操作完成")?;
    let account_id = check_connected(&state.auth, generation)?;
    let session = state.session(generation)?;
    let changed = state
        .auth
        .change_key_group(key_id, expected_group_id, group_id, generation)
        .await;
    // Even an ambiguous network outcome must discard stale list and catalog data.
    let _ = state.sync.invalidate(&session, Some("keys"));
    let _ = state.sync.invalidate(
        &session,
        Some(crate::commands::osir_connection_details::RESOURCE),
    );
    crate::services::osir::gateway::invalidate_account_key(
        &state.auth.account_origin(),
        &account_id,
        key_id,
    );
    let wire = changed?;
    check_connected(&state.auth, generation)?;
    let key = wire.metadata();
    let auth = state.auth.clone();
    let synchronized = tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let _guard = recovery::lock()?;
        check_connected(&auth, generation)?;
        let db = &app.state::<crate::store::AppState>().db;
        let vault = managed::vault().map_err(|e| e.to_string())?;
        let journal =
            recovery::Journal::new(&app.path().app_data_dir().map_err(|_| "无法读取本机连接")?);
        recovery::recover_database(&journal, db, &vault)?;
        journal.ensure_clear()?;
        let secret = wire.into_active_secret().map_err(|e| e.to_string())?;
        vault
            .sync_key_group(db, &account_id, key_id, group_id, &secret)
            .map_err(|e| e.to_string())
    })
    .await
    .ok()
    .and_then(Result::ok);
    check_connected(&state.auth, generation)?;
    Ok(KeyGroupResult {
        key,
        synchronized: synchronized.is_some(),
        updated_connections: synchronized.unwrap_or(0),
    })
}
