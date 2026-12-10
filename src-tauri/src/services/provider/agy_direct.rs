//! Antigravity CLI 供应商只作用于客户端启动的会话。旧 Gemini 卡继续使用私有配置目录。

use crate::app_config::AppType;
use serde_json::{json, Value};

use crate::agy_config;
use crate::database::Database;
use crate::error::AppError;
use crate::provider::Provider;

pub(crate) const GATEWAY_ENV: &[&str] = &[
    "AGY_LLM_GATEWAY_URL",
    "AGY_LLM_GATEWAY_API_KEY",
    "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
    "AGY_LLM_GATEWAY_MODELS",
    "AGY_LLM_GATEWAY_TIER_PRO",
    "AGY_LLM_GATEWAY_TIER_FLASH",
    "AGY_LLM_GATEWAY_TIER_FLASH_LITE",
    "AGY_LLM_GATEWAY_HEADERS",
    "AGY_LLM_GATEWAY_EXTRA_MODELS",
    "AGY_LLM_GATEWAY_PROXY_URL",
    "AGY_LLM_GATEWAY_CA_CERT",
    "AGY_LLM_GATEWAY_CLIENT_CERT",
    "AGY_LLM_GATEWAY_CLIENT_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "GEMINI_MODEL",
];

pub(crate) fn valid_gateway_model(id: &str) -> bool {
    crate::gemini_config::valid_model_id(id)
        && !id.contains([',', '"', '\\'])
        && crate::services::osir::connection::desktop_conversation_model(id)
}

fn invalid_gateway() -> AppError {
    AppError::InvalidInput("Antigravity CLI 连接配置无效，请检查服务地址、密钥和默认模型".into())
}

fn uses_gateway(provider: &Provider) -> bool {
    provider.meta.as_ref().is_some_and(|meta| {
        meta.osir_binding.is_some() || meta.api_format.as_deref() == Some("openai_chat")
    })
}

pub(crate) fn gateway_models(settings: &Value) -> Result<(&str, Vec<&str>), AppError> {
    let selected = settings
        .pointer("/env/GEMINI_MODEL")
        .or_else(|| settings.pointer("/config/model/name"))
        .and_then(Value::as_str)
        .filter(|model| valid_gateway_model(model))
        .ok_or_else(invalid_gateway)?;
    let mut models = match settings.get("modelCatalog") {
        Some(catalog) => {
            crate::gemini_config::catalog_models(catalog).ok_or_else(invalid_gateway)?
        }
        None => vec![selected],
    };
    if !models.contains(&selected) || !models.iter().all(|model| valid_gateway_model(model)) {
        return Err(invalid_gateway());
    }
    let mut seen = std::collections::HashSet::new();
    models.retain(|model| seen.insert(*model));
    Ok((selected, models))
}

fn gateway_credentials(settings: &Value) -> Result<(&str, &str), AppError> {
    let url = settings
        .pointer("/options/baseURL")
        .and_then(Value::as_str)
        .filter(|url| {
            *url == url.trim() && !url.contains(['"', '\\']) && !url.chars().any(char::is_control)
        })
        .ok_or_else(invalid_gateway)?;
    let parsed = reqwest::Url::parse(url).map_err(|_| invalid_gateway())?;
    if !matches!(parsed.scheme(), "https" | "http")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(invalid_gateway());
    }
    let key = settings
        .pointer("/options/apiKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty() && *key == key.trim() && !key.chars().any(char::is_control))
        .ok_or_else(invalid_gateway)?;
    Ok((url, key))
}

pub(crate) fn validate(provider: &Provider) -> Result<(), AppError> {
    if uses_gateway(provider) {
        gateway_models(&provider.settings_config)?;
        if provider
            .meta
            .as_ref()
            .is_some_and(|meta| meta.osir_binding.is_some())
        {
            crate::services::osir::managed::validate_managed_provider_shape(
                &AppType::Agy,
                provider,
            )?;
        } else {
            gateway_credentials(&provider.settings_config)?;
        }
    } else {
        crate::gemini_config::validate_gemini_settings(&provider.settings_config)?;
    }
    Ok(())
}

pub(crate) fn gateway_launch(
    provider: &Provider,
) -> Result<Option<agy_config::AgyLaunch>, AppError> {
    if !uses_gateway(provider) {
        return Ok(None);
    }
    let (model, models) = gateway_models(&provider.settings_config)?;
    let row = crate::services::osir::managed::resolve_provider(&AppType::Agy, provider).map_err(
        |_| {
            AppError::InvalidInput("无法读取 Antigravity CLI 的连接密钥，请重新选择账户密钥".into())
        },
    )?;
    let (url, key) = gateway_credentials(&row.settings_config)?;
    let configured = [
        Some(url.to_owned()),
        Some(key.to_owned()),
        Some("openai".into()),
        Some(models.join(",")),
        Some(model.to_owned()),
        Some(model.to_owned()),
        Some(model.to_owned()),
    ];
    Ok(Some(agy_config::AgyLaunch {
        gemini_dir: None,
        model: Some(model.into()),
        env: GATEWAY_ENV
            .iter()
            .copied()
            .zip(configured.into_iter().chain(std::iter::repeat(None)))
            .collect(),
    }))
}

pub(crate) fn check_selection(provider: &Provider) -> Result<(), AppError> {
    if gateway_launch(provider)?.is_none() {
        let settings = live_settings(provider)?;
        if !settings
            .pointer("/env/GEMINI_API_KEY")
            .and_then(Value::as_str)
            .is_some_and(|key| !key.trim().is_empty())
        {
            return Err(invalid_gateway());
        }
    }
    Ok(())
}

pub(crate) fn is_official(provider: &Provider) -> bool {
    // Provider names are user editable and must never silently select OAuth.
    provider.category.as_deref() == Some("official")
        || provider
            .meta
            .as_ref()
            .and_then(|meta| meta.partner_promotion_key.as_deref())
            == Some("google-official")
}

fn live_settings(provider: &Provider) -> Result<Value, AppError> {
    crate::gemini_config::validate_gemini_settings(&provider.settings_config)?;
    let mut settings = provider.settings_config.clone();
    if is_official(provider) {
        if let Some(env) = settings.get_mut("env").and_then(Value::as_object_mut) {
            env.remove("GEMINI_API_KEY");
            env.remove("GOOGLE_GEMINI_BASE_URL");
        } else {
            settings
                .as_object_mut()
                .map(|obj| obj.insert("env".to_string(), json!({})));
        }
    }
    for value in [
        settings.pointer("/env/GEMINI_API_KEY"),
        settings.pointer("/env/GOOGLE_GEMINI_BASE_URL"),
        settings.pointer("/config/model/name"),
        settings.pointer("/env/GEMINI_MODEL"),
    ]
    .into_iter()
    .flatten()
    {
        if !value.is_null() && !value.is_string() {
            return Err(AppError::Config(
                "Antigravity credentials, endpoint and model must be strings".into(),
            ));
        }
        if value
            .as_str()
            .is_some_and(|text| text.chars().any(char::is_control))
        {
            return Err(AppError::Config(
                "Antigravity credentials, endpoint and model must be single-line values".into(),
            ));
        }
    }
    // A model-only environment still uses native login. Gemini CLI's generic
    // validator treats any nonempty env as API authentication, which rejects
    // GEMINI_MODEL written by the shared editor when no key is needed.
    let has_key = settings["env"]["GEMINI_API_KEY"]
        .as_str()
        .is_some_and(|value| !value.trim().is_empty());
    let has_endpoint = settings["env"]["GOOGLE_GEMINI_BASE_URL"]
        .as_str()
        .is_some_and(|value| !value.trim().is_empty());
    if has_endpoint && !has_key {
        return Err(AppError::localized(
            "gemini.validation.missing_api_key",
            "Gemini 配置缺少必需字段: GEMINI_API_KEY",
            "Gemini config missing required field: GEMINI_API_KEY",
        ));
    }
    Ok(settings)
}

/// 在终端里启动这张卡要用的参数；Key 卡会先建好它的私有目录。
pub(crate) fn terminal_launch(provider: &Provider) -> Result<agy_config::AgyLaunch, AppError> {
    if let Some(launch) = gateway_launch(provider)? {
        return Ok(launch);
    }
    let settings = live_settings(provider)?;
    agy_config::prepare_launch(&provider.id, &settings)
}

/// 会话页的恢复命令如果指向某张 Key 卡的私有目录，返回那张卡和会话 ID，好按「打开终端」
/// 的方式补上 Key 再恢复。认不出（官方登录会话、卡已删除）时返回 `None`，照原命令执行。
pub(crate) fn key_resume_target(
    db: &Database,
    command: &str,
) -> Result<Option<(Provider, String)>, AppError> {
    for provider in db.get_all_providers("agy")?.into_values() {
        let dir = agy_config::key_profile_dir(&provider.id);
        let prefix = agy_config::resume_command(Some(&dir), "");
        let Some(id) = command.strip_prefix(&prefix) else {
            continue;
        };
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Ok(Some((provider, id.to_string())));
        }
    }
    Ok(None)
}

/// 启动时调用：撤掉 #8268 测试版装的包装脚本、`env` 文件和 shell PATH 片段，以及它写进
/// 真实 `settings.json` 的 `modelProvider`，让直接敲 `agy` 回到官方登录。模型不动。没有旧
/// 现场时什么都不做。
pub(crate) fn migrate_legacy_launcher(db: &Database) -> Result<(), AppError> {
    if agy_config::remove_legacy_launcher()? {
        agy_config::release_model_provider(db)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn provider(name: &str) -> Provider {
        Provider::with_id(
            "test".into(),
            name.into(),
            json!({"env":{"GEMINI_API_KEY":"fixture","GOOGLE_GEMINI_BASE_URL":"https://example.test"},"config":{"model":{"name":"test-model"}}}),
            None,
        )
    }
    #[test]
    fn agy_provider_names_do_not_override_credentials() {
        let row = provider("Google API key");
        assert!(!is_official(&row));
        assert_eq!(
            live_settings(&row).unwrap()["env"]["GEMINI_API_KEY"],
            "fixture"
        );
        let mut official = row;
        official.category = Some("official".into());
        let config = live_settings(&official).unwrap();
        assert!(config["env"].get("GEMINI_API_KEY").is_none());
        assert!(config["env"].get("GOOGLE_GEMINI_BASE_URL").is_none());
        assert_eq!(config["config"]["model"]["name"], "test-model");
    }
    #[test]
    fn agy_model_only_login_does_not_require_api_key() {
        let mut row = provider("Imported login");
        row.settings_config["env"] = json!({"GEMINI_MODEL":"gemini-3.8-flash-low"});
        assert!(live_settings(&row).is_ok());
    }

    #[test]
    fn agy_endpoint_requires_a_nonempty_key() {
        for key in [Value::Null, json!(""), json!("   ")] {
            let mut row = provider("Relay");
            row.settings_config["env"]["GEMINI_API_KEY"] = key;
            assert!(live_settings(&row).is_err());
        }
    }

    #[test]
    fn agy_key_can_use_the_default_google_endpoint() {
        let mut row = provider("Google API key");
        row.settings_config["env"] = json!({"GEMINI_API_KEY":"fixture"});
        assert!(live_settings(&row).is_ok());
    }

    #[test]
    fn agy_rejects_non_string_credentials_before_writing() {
        let mut row = provider("Relay");
        row.settings_config["env"]["GEMINI_API_KEY"] = json!(123);
        assert!(live_settings(&row).is_err());
    }

    #[test]
    fn agy_invalid_credentials_fail_before_writing() {
        let mut row = provider("Relay");
        row.settings_config["env"]["GEMINI_API_KEY"] = json!("bad\nkey");
        assert!(live_settings(&row).is_err());
    }
}
