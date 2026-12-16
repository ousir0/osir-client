use crate::config::atomic_write;
use crate::error::AppError;
use crate::jsonc_document::JsoncDocument;
use crate::provider::OpenCodeConfigFormat;
use crate::settings::get_opencode_override_dir;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const STANDARD_OMO_PLUGIN_PREFIXES: [&str; 2] = ["oh-my-openagent", "oh-my-opencode"];
const SLIM_OMO_PLUGIN_PREFIXES: [&str; 1] = ["oh-my-opencode-slim"];
fn opencode_config_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

// Device-local write-ahead restore record, never returned over IPC. Only the
// fields owned by this connection are restored; unrelated JSONC survives.
#[derive(serde::Serialize, serde::Deserialize)]
struct OsirRestore {
    path: PathBuf,
    model: Option<Value>,
    applied_models: Vec<Value>,
    nodes: std::collections::BTreeMap<String, (Option<Value>, Vec<Value>)>,
    #[serde(default)]
    native_nodes: std::collections::BTreeMap<String, (Option<Value>, Vec<Value>)>,
    #[serde(default)]
    provider_present: Option<bool>,
    #[serde(default)]
    providers_present: Option<bool>,
    #[serde(default)]
    native_available: Option<bool>,
    #[serde(default)]
    restored: bool,
    #[serde(default)]
    cleared_model: bool,
}

fn osir_restore_path() -> PathBuf {
    crate::live::engine::DeviceStore::for_device().file("osir-opencode-restore.json")
}

fn read_osir_restore() -> Result<Option<OsirRestore>, AppError> {
    read_config_contents(&osir_restore_path())?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| osir_restore_error()))
        .transpose()
}

fn osir_restore_error() -> AppError {
    AppError::Config("OpenCode 配置或恢复记录已改变，未覆盖现有配置".into())
}

fn osir_restore_matches(record: &OsirRestore, config: &Value) -> bool {
    let model = config.get("model");
    (model.is_some_and(|m| record.applied_models.contains(m))
        || model == record.model.as_ref()
        || (record.cleared_model && model.is_none()))
        && [
            ("provider", &record.nodes),
            ("providers", &record.native_nodes),
        ]
        .into_iter()
        .all(|(key, nodes)| {
            nodes.iter().all(|(id, (before, written))| {
                let current = config.get(key).and_then(|nodes| nodes.get(id));
                current.is_some_and(|node| written.contains(node)) || current == before.as_ref()
            })
        })
}

/// Launch safety is independent of whether a native restore target exists.
/// These errors expose no configuration bytes or materialized credentials.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LaunchConfigError {
    Unreadable,
    RestoreConflict,
}

/// Pure read: an absent/default config is safe for OpenCode to initialize.
/// If our restore intent exists, verify its owned fields and selected path;
/// never settle, rewrite, create a native target, or accept unrelated bytes.
pub(crate) fn validated_launch_config_path() -> Result<PathBuf, LaunchConfigError> {
    let _guard = opencode_config_lock()
        .lock()
        .map_err(|_| LaunchConfigError::Unreadable)?;
    let path = get_opencode_config_path().map_err(|_| LaunchConfigError::Unreadable)?;
    let config =
        read_opencode_config_from_path(&path).map_err(|_| LaunchConfigError::Unreadable)?;
    let record = read_osir_restore().map_err(|_| LaunchConfigError::Unreadable)?;
    if record
        .as_ref()
        .is_some_and(|record| record.path != path || !osir_restore_matches(record, &config))
    {
        return Err(LaunchConfigError::RestoreConflict);
    }
    Ok(path)
}

#[cfg(test)]
pub fn osir_connection_mode() -> Result<crate::mode::controller::ConnectionModeView, AppError> {
    osir_connection_mode_for_providers(&[])
}

pub fn osir_connection_mode_for_providers(
    managed_ids: &[String],
) -> Result<crate::mode::controller::ConnectionModeView, AppError> {
    use crate::mode::controller::{ConnectionModeView, NativeConfiguration};
    let _guard = opencode_config_lock().lock()?;
    let path = get_opencode_config_path()?;
    let config = read_opencode_config_from_path(&path)?;
    let record = read_osir_restore()?;
    let valid = record
        .as_ref()
        .is_some_and(|r| r.path == path && osir_restore_matches(r, &config));
    let active = valid
        && record.as_ref().is_some_and(|r| {
            config
                .get("model")
                .is_some_and(|m| r.applied_models.contains(m))
        });
    let selected = config
        .get("model")
        .and_then(Value::as_str)
        .and_then(|m| m.split_once('/'))
        .filter(|(p, m)| !p.is_empty() && !m.is_empty());
    let known = selected.is_some_and(|(id, _)| managed_ids.iter().any(|p| p == id));
    let local = selected.is_some();
    let conflict = record.is_some() && !valid;
    let available = record.as_ref().map_or(local && !known, |r| {
        r.model.is_some() && r.native_available != Some(false)
    });
    Ok(ConnectionModeView {
        mode: if conflict {
            "unavailable"
        } else if active || (known && !record.as_ref().is_some_and(|r| r.restored)) {
            "api_key"
        } else if local {
            "native"
        } else {
            "unavailable"
        },
        can_restore_native: !conflict && available,
        reason: if conflict {
            Some("OpenCode 配置已另行修改，无法安全恢复")
        } else if !available {
            Some("没有可验证的原配置")
        } else {
            None
        },
        native_configuration: Some(if known && record.is_none() {
            NativeConfiguration::unknown()
        } else {
            NativeConfiguration::local(if available {
                "available"
            } else {
                "unavailable"
            })
        }),
    })
}

#[cfg(test)]
pub fn osir_set_connection_mode(
    provider: Option<&crate::provider::Provider>,
) -> Result<(), AppError> {
    osir_set_connection_mode_with_model(provider, None)
}

#[cfg(test)]
pub fn osir_set_connection_mode_with_model(
    provider: Option<&crate::provider::Provider>,
    model_id: Option<&str>,
) -> Result<(), AppError> {
    osir_set_connection_mode_with_sources(provider, model_id, &[])
}

pub fn osir_set_connection_mode_with_sources(
    provider: Option<&crate::provider::Provider>,
    model_id: Option<&str>,
    managed_ids: &[String],
) -> Result<(), AppError> {
    // Resolve only in native memory. The restore record is private (0600).
    let resolved = provider
        .map(|p| {
            crate::services::osir::managed::resolve_provider(
                &crate::app_config::AppType::OpenCode,
                p,
            )
        })
        .transpose()?;
    let _guard = opencode_config_lock().lock()?;
    let path = get_opencode_config_path()?;
    let mut document = OpenCodeDocument::load(&path)?;
    let mut desired = document.document.value().clone();
    let previous = read_osir_restore()?;
    if previous
        .as_ref()
        .is_some_and(|r| r.path != path || !osir_restore_matches(r, &desired))
    {
        return Err(osir_restore_error());
    }
    if let Some(provider) = resolved.as_ref() {
        let (fragment, format) = provider_fragment(
            &provider.id,
            &provider.settings_config,
            provider.opencode_config_format(),
        )?;
        let key = match format {
            OpenCodeConfigFormat::V1 => {
                if desired
                    .get("providers")
                    .and_then(|nodes| nodes.get(&provider.id))
                    .is_some_and(is_native_provider)
                {
                    return Err(osir_restore_error());
                }
                "provider"
            }
            OpenCodeConfigFormat::V2 => {
                validate_native_provider(&provider.id, fragment)?;
                "providers"
            }
        };
        if !fragment.is_object() || desired.get(key).is_some_and(|v| !v.is_object()) {
            return Err(osir_restore_error());
        }
        let models = fragment
            .get("models")
            .and_then(Value::as_object)
            .ok_or_else(osir_restore_error)?;
        let valid_model = |reference: &str| {
            reference
                .split_once('/')
                .is_some_and(|(id, model)| id == provider.id && models.contains_key(model))
        };
        let fallback = models
            .keys()
            .next()
            .map(|model| format!("{}/{model}", provider.id));
        let applied_model = model_id
            .map(str::to_owned)
            .or_else(|| {
                desired
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|model| valid_model(model))
                    .map(str::to_owned)
            })
            .or(fallback)
            .ok_or_else(osir_restore_error)?;
        if !valid_model(&applied_model) {
            return Err(osir_restore_error());
        }
        let proven_native = previous
            .as_ref()
            .is_some_and(|r| r.restored && r.native_available != Some(false));
        let mut record = previous
            .filter(|r| !r.restored)
            .unwrap_or_else(|| OsirRestore {
                path: path.clone(),
                model: desired.get("model").cloned(),
                applied_models: Vec::new(),
                nodes: Default::default(),
                native_nodes: Default::default(),
                provider_present: Some(desired.get("provider").is_some()),
                providers_present: Some(desired.get("providers").is_some()),
                native_available: Some(
                    proven_native
                        || !desired
                            .get("model")
                            .and_then(Value::as_str)
                            .and_then(|m| m.split_once('/'))
                            .is_some_and(|(id, _)| managed_ids.iter().any(|saved| saved == id)),
                ),
                restored: false,
                cleared_model: false,
            });
        let nodes = if key == "provider" {
            &mut record.nodes
        } else {
            &mut record.native_nodes
        };
        nodes
            .entry(provider.id.clone())
            .and_modify(|(_, written)| {
                if !written.contains(fragment) {
                    written.push(fragment.clone());
                }
            })
            .or_insert_with(|| {
                (
                    desired
                        .get(key)
                        .and_then(|nodes| nodes.get(&provider.id))
                        .cloned(),
                    vec![fragment.clone()],
                )
            });
        let applied_model = json!(applied_model);
        if !record.applied_models.contains(&applied_model) {
            record.applied_models.push(applied_model.clone());
        }
        desired[key][&provider.id] = fragment.clone();
        desired["model"] = applied_model;
        // Persist intent first: a crash before config publication remains safe
        // to restore (both before and after values are recognized).
        crate::config::atomic_write_private(
            &osir_restore_path(),
            &serde_json::to_vec(&record).map_err(|_| osir_restore_error())?,
        )?;
    } else if let Some(record) = previous {
        if record.native_available == Some(false) || record.model.is_none() {
            return Err(osir_restore_error());
        }
        if record.restored {
            return Ok(());
        }
        let native_model = record.model.clone();
        if let Some(model) = record.model {
            desired["model"] = model;
        } else {
            desired
                .as_object_mut()
                .ok_or_else(osir_restore_error)?
                .remove("model");
        }
        for (key, nodes, was_present) in [
            ("provider", record.nodes, record.provider_present),
            ("providers", record.native_nodes, record.providers_present),
        ] {
            for (id, (before, _)) in nodes {
                if let Some(before) = before {
                    desired[key][&id] = before;
                } else if let Some(nodes) = desired.get_mut(key).and_then(Value::as_object_mut) {
                    nodes.remove(&id);
                }
            }
            if was_present == Some(false)
                && desired
                    .get(key)
                    .and_then(Value::as_object)
                    .is_some_and(|nodes| nodes.is_empty())
            {
                desired
                    .as_object_mut()
                    .ok_or_else(osir_restore_error)?
                    .remove(key);
            }
        }
        // Retain only non-secret origin evidence for an original local model
        // that also happens to have a saved client row. Do not retain API nodes.
        let marker = OsirRestore {
            path: path.clone(),
            model: native_model,
            applied_models: vec![],
            nodes: Default::default(),
            native_nodes: Default::default(),
            provider_present: None,
            providers_present: None,
            native_available: Some(true),
            restored: true,
            cleared_model: false,
        };
        document.document.apply(&desired)?;
        document.save()?;
        crate::config::atomic_write_private(
            &osir_restore_path(),
            &serde_json::to_vec(&marker).map_err(|_| osir_restore_error())?,
        )?;
        return Ok(());
    } else {
        return Ok(());
    }
    document.document.apply(&desired)?;
    document.save()?;
    Ok(())
}

fn read_config_contents(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    match std::fs::read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io(path, err)),
    }
}

fn matches_plugin_prefix(plugin_name: &str, prefix: &str) -> bool {
    plugin_name == prefix
        || plugin_name
            .strip_prefix(prefix)
            .map(|suffix| suffix.starts_with('@'))
            .unwrap_or(false)
}

fn matches_any_plugin_prefix(plugin_name: &str, prefixes: &[&str]) -> bool {
    prefixes
        .iter()
        .any(|prefix| matches_plugin_prefix(plugin_name, prefix))
}

fn canonicalize_plugin_name(plugin_name: &str) -> String {
    if let Some(suffix) = plugin_name.strip_prefix("oh-my-opencode") {
        if suffix.is_empty() || suffix.starts_with('@') {
            return format!("oh-my-openagent{suffix}");
        }
    }
    plugin_name.to_string()
}

pub fn get_opencode_dir() -> PathBuf {
    if let Some(override_dir) = get_opencode_override_dir() {
        return override_dir;
    }

    crate::config::get_home_dir()
        .join(".config")
        .join("opencode")
}

pub fn get_opencode_config_path() -> Result<PathBuf, AppError> {
    resolve_config_path(&get_opencode_dir())
}

fn resolve_config_path(dir: &Path) -> Result<PathBuf, AppError> {
    for name in ["opencode.jsonc", "opencode.json"] {
        let path = dir.join(name);
        if path.try_exists().map_err(|e| AppError::io(&path, e))? {
            return Ok(path);
        }
    }
    Ok(dir.join("opencode.json"))
}

/// 获取 OpenCode SQLite 数据库路径
/// 优先级: OPENCODE_DB 环境变量 > XDG_DATA_HOME > ~/.local/share/opencode
pub fn get_opencode_db_path() -> PathBuf {
    // 支持 OPENCODE_DB 环境变量覆盖（忽略空字符串）
    if let Ok(custom_path) = std::env::var("OPENCODE_DB") {
        if !custom_path.is_empty() {
            let path = PathBuf::from(&custom_path);
            if path.is_absolute() {
                return path;
            }
            // 相对路径基于数据目录
            return get_opencode_data_dir().join(path);
        }
    }

    get_opencode_data_dir().join("opencode.db")
}

fn get_opencode_data_dir() -> PathBuf {
    // 尊重 XDG_DATA_HOME（按 XDG 规范，空字符串视为未设置）
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
        if !xdg_data.is_empty() {
            return PathBuf::from(xdg_data).join("opencode");
        }
    }

    // OpenCode 使用 xdg-basedir，不遵守 macOS/Windows 平台约定，
    // 所有平台默认都落在 ~/.local/share/opencode
    crate::config::get_home_dir()
        .join(".local")
        .join("share")
        .join("opencode")
}

#[allow(dead_code)]
pub fn get_opencode_env_path() -> PathBuf {
    get_opencode_dir().join(".env")
}

struct OpenCodeDocument {
    path: PathBuf,
    previous_contents: Option<Vec<u8>>,
    document: JsoncDocument,
}

impl OpenCodeDocument {
    fn load(path: &Path) -> Result<Self, AppError> {
        let previous_contents = read_config_contents(path)?;
        let source = match &previous_contents {
            Some(contents) => std::str::from_utf8(contents).map_err(|e| {
                AppError::Config(format!(
                    "Invalid UTF-8 in OpenCode config {}: {e}",
                    path.display()
                ))
            })?,
            None => "{\n  \"$schema\": \"https://opencode.ai/config.json\"\n}\n",
        };
        let document = JsoncDocument::parse(source).map_err(|e| {
            AppError::Config(format!("Invalid OpenCode config {}: {e}", path.display()))
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            previous_contents,
            document,
        })
    }

    // The caller holds opencode_config_lock from path selection through commit.
    fn save(self) -> Result<(), AppError> {
        let source = self.document.validated_source()?;
        if read_config_contents(&self.path)? != self.previous_contents {
            return Err(AppError::Config(format!(
                "OpenCode config changed on disk. Please reload and try again: {}",
                self.path.display()
            )));
        }
        if self.previous_contents.as_deref() != Some(source.as_bytes()) {
            atomic_write(&self.path, source.as_bytes())?;
        }
        Ok(())
    }
}

pub(crate) fn read_opencode_config_from_path(path: &Path) -> Result<Value, AppError> {
    Ok(OpenCodeDocument::load(path)?.document.value().clone())
}

pub fn read_opencode_config() -> Result<Value, AppError> {
    read_opencode_config_from_path(&get_opencode_config_path()?)
}

fn edit_config(
    resolve_path: impl FnOnce() -> Result<PathBuf, AppError>,
    edit: impl FnOnce(&mut Value),
) -> Result<bool, AppError> {
    try_edit_config(resolve_path, |_, config| {
        edit(config);
        Ok(())
    })
}

/// Like `edit_config`, but the edit may reject the change; nothing is written then.
fn try_edit_config(
    resolve_path: impl FnOnce() -> Result<PathBuf, AppError>,
    edit: impl FnOnce(&Path, &mut Value) -> Result<(), AppError>,
) -> Result<bool, AppError> {
    let _guard = opencode_config_lock().lock()?;
    let path = resolve_path()?;
    let mut document = OpenCodeDocument::load(&path)?;
    let mut desired = document.document.value().clone();
    edit(&path, &mut desired)?;
    if !document.document.apply(&desired)? {
        return Ok(false);
    }
    document.save()?;
    Ok(true)
}

pub fn get_providers() -> Result<Map<String, Value>, AppError> {
    Ok(get_providers_with_format()?
        .into_iter()
        .map(|(id, (value, _))| (id, value))
        .collect())
}

/// Preserve the declaration's format alongside its JSON, including package-less
/// built-in overrides. Do not recursively mix legacy and native entries.
pub fn get_providers_with_format(
) -> Result<IndexMap<String, (Value, OpenCodeConfigFormat)>, AppError> {
    let mut config = read_opencode_config()?;
    let mut take = |key| match config.get_mut(key).map(Value::take) {
        Some(Value::Object(providers)) => providers,
        _ => Map::new(),
    };
    let (legacy, native) = (take("provider"), take("providers"));
    let mut providers: IndexMap<_, _> = legacy
        .into_iter()
        .map(|(id, value)| (id, (value, OpenCodeConfigFormat::V1)))
        .collect();
    for (id, value) in native {
        match native_provider_problem(&value) {
            None => {
                providers.insert(id, (value, OpenCodeConfigFormat::V2));
            }
            Some(path) => {
                let field = if path.is_empty() { "<root>" } else { &path };
                log::warn!(
                    "Invalid native OpenCode provider '{id}' at {field}, leaving its source untouched"
                );
            }
        }
    }
    Ok(providers)
}

/// Validate known native fields before giving V2 precedence over V1. Keep the
/// original JSON (including unknown extensions) rather than projecting it into
/// a partial type. Constraints follow OpenCode v2.0.12, commit 2670273ff17d:
/// packages/schema/src/config/provider.ts, model.ts and provider.ts.
pub fn is_native_provider(value: &Value) -> bool {
    native_provider_problem(value).is_none()
}

/// The dotted path of the first known field that does not match the native
/// schema; an empty path means the declaration is not an object. Like OpenCode,
/// which decodes with `onExcessProperty: "ignore"`, treat V1-only keys such as
/// `npm` and `options` as unknown extensions rather than as a format mismatch.
pub fn native_provider_problem(value: &Value) -> Option<String> {
    let Some(obj) = value.as_object() else {
        return Some(String::new());
    };
    if let Some(key) = first_invalid_field(
        obj,
        &[
            ("name", Value::is_string),
            ("package", Value::is_string),
            ("canonical", Value::is_string),
            ("env", native_string_array),
            ("settings", native_provider_settings),
            ("headers", native_headers),
            ("body", Value::is_object),
        ],
    ) {
        return Some(key.to_string());
    }
    match obj.get("models") {
        None => None,
        Some(Value::Object(models)) => models.iter().find_map(|(id, model)| {
            native_model_problem(model).map(|key| match key {
                "" => format!("models.{id}"),
                key => format!("models.{id}.{key}"),
            })
        }),
        Some(_) => Some("models".to_string()),
    }
}

type NativeFieldCheck<'a> = (&'a str, fn(&Value) -> bool);

/// Optional means absent, not null. Unknown keys remain untouched at every level.
fn first_invalid_field<'a>(
    obj: &Map<String, Value>,
    fields: &[NativeFieldCheck<'a>],
) -> Option<&'a str> {
    fields
        .iter()
        .find(|(key, check)| obj.get(*key).is_some_and(|value| !check(value)))
        .map(|(key, _)| *key)
}

fn native_fields_valid(value: &Value, fields: &[NativeFieldCheck<'_>]) -> bool {
    value
        .as_object()
        .is_some_and(|obj| first_invalid_field(obj, fields).is_none())
}

fn native_string_array(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|values| values.iter().all(Value::is_string))
}

fn native_finite(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
}

fn native_integer(value: &Value) -> bool {
    // Effect Schema.Int uses JavaScript's safe integer range, including 1.0.
    value
        .as_f64()
        .is_some_and(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
}

fn native_compaction(value: &Value) -> bool {
    value.as_object().is_some_and(|obj| {
        matches!(
            obj.get("type").and_then(Value::as_str),
            Some("summary" | "native")
        )
    })
}

fn native_provider_settings(value: &Value) -> bool {
    native_fields_valid(
        value,
        &[
            ("timeout", |v| v == &Value::Bool(false) || native_finite(v)),
            ("chunkTimeout", native_finite),
            ("compaction", native_compaction),
            ("transport", |v| {
                matches!(v.as_str(), Some("http" | "websocket"))
            }),
        ],
    )
}

fn native_headers(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|headers| headers.values().all(Value::is_string))
}

// Model/variant settings only constrain compaction; timeout and transport here
// are package-specific extensions, unlike provider settings.
fn native_model_settings(value: &Value) -> bool {
    native_fields_valid(value, &[("compaction", native_compaction)])
}

fn native_model_overlays(value: &Value) -> bool {
    native_fields_valid(
        value,
        &[
            ("settings", native_model_settings),
            ("headers", native_headers),
            ("body", Value::is_object),
        ],
    )
}

/// The first invalid field of a model; an empty name means it is not an object.
fn native_model_problem(value: &Value) -> Option<&'static str> {
    let Some(obj) = value.as_object() else {
        return Some("");
    };
    first_invalid_field(
        obj,
        &[
            ("modelID", Value::is_string),
            ("family", Value::is_string),
            ("name", Value::is_string),
            ("package", Value::is_string),
            ("disabled", Value::is_boolean),
            ("settings", native_model_settings),
            ("headers", native_headers),
            ("body", Value::is_object),
            ("compatibility", native_compatibility),
            ("capabilities", |v| {
                v.as_object().is_some_and(|obj| {
                    obj.get("tools").is_some_and(Value::is_boolean)
                        && obj.get("input").is_some_and(native_string_array)
                        && obj.get("output").is_some_and(native_string_array)
                })
            }),
            ("variants", |v| {
                v.as_array().is_some_and(|variants| {
                    variants.iter().all(|variant| {
                        variant.get("id").is_some_and(Value::is_string)
                            && native_model_overlays(variant)
                    })
                })
            }),
            ("cost", |v| match v.as_array() {
                Some(costs) => costs.iter().all(native_cost),
                None => native_cost(v),
            }),
            ("limit", |v| {
                native_fields_valid(
                    v,
                    &[
                        ("context", native_integer),
                        ("input", native_integer),
                        ("output", native_integer),
                    ],
                )
            }),
        ],
    )
}

fn native_compatibility(value: &Value) -> bool {
    native_fields_valid(
        value,
        &[
            ("reasoningField", Value::is_string),
            ("requireReasoning", Value::is_boolean),
            ("maxTokensField", |v| {
                matches!(v.as_str(), Some("max_completion_tokens" | "max_tokens"))
            }),
            ("requireFinishReason", Value::is_boolean),
            ("requireAssistantAfterTool", Value::is_boolean),
            ("supportsPromptCacheKey", Value::is_boolean),
        ],
    )
}

fn native_cost(value: &Value) -> bool {
    value.get("input").is_some_and(native_finite)
        && value.get("output").is_some_and(native_finite)
        && native_fields_valid(
            value,
            &[
                ("tier", |v| {
                    v.as_object().is_some_and(|obj| {
                        obj.get("type").and_then(Value::as_str) == Some("context")
                            && obj.get("size").is_some_and(native_integer)
                    })
                }),
                ("cache", |v| {
                    native_fields_valid(v, &[("read", native_finite), ("write", native_finite)])
                }),
            ],
        )
}

// Keys only a V1 declaration has, and keys only a native one has. Mirrored by
// isNativeOpencodeConfig in src/components/providers/forms/helpers/opencodeFormUtils.ts.
const LEGACY_ONLY_KEYS: [&str; 3] = ["npm", "options", "api"];
const NATIVE_ONLY_KEYS: [&str; 5] = ["package", "settings", "headers", "body", "canonical"];

/// Infer the format of a declaration whose source is unknown. Unlike validation,
/// V1-only keys decide here: a native declaration would not normally carry them.
pub fn provider_format(
    value: &Value,
    source: Option<OpenCodeConfigFormat>,
) -> OpenCodeConfigFormat {
    source.unwrap_or_else(|| {
        let has_any = |keys: &[&str]| keys.iter().any(|key| value.get(*key).is_some());
        if !has_any(&LEGACY_ONLY_KEYS) && has_any(&NATIVE_ONLY_KEYS) {
            OpenCodeConfigFormat::V2
        } else {
            OpenCodeConfigFormat::V1
        }
    })
}

/// The declaration to write for a stored provider, and its format. Settings are
/// normally the declaration itself but may hold a full config (older copies or a
/// pasted file); pick from it as the reader does, preferring a valid native entry.
pub fn provider_fragment<'a>(
    id: &str,
    settings: &'a Value,
    source: Option<OpenCodeConfigFormat>,
) -> Result<(&'a Value, OpenCodeConfigFormat), AppError> {
    let Some(obj) = settings.as_object().filter(|obj| {
        ["$schema", "provider", "providers"]
            .iter()
            .any(|key| obj.contains_key(*key))
    }) else {
        return Ok((settings, provider_format(settings, source)));
    };
    log::warn!(
        "OpenCode provider '{id}' has full config structure in settings_config, attempting to extract fragment"
    );
    let native = obj.get("providers").and_then(|providers| providers.get(id));
    let legacy = obj.get("provider").and_then(|providers| providers.get(id));
    match (native, legacy) {
        (Some(native), legacy) if legacy.is_none() || is_native_provider(native) => {
            Ok((native, OpenCodeConfigFormat::V2))
        }
        (_, Some(legacy)) => Ok((legacy, OpenCodeConfigFormat::V1)),
        _ if obj.contains_key("provider") || obj.contains_key("providers") => {
            Err(AppError::localized(
                "provider.opencode.fragment_missing",
                format!("OpenCode 配置中没有供应商「{id}」"),
                format!("OpenCode config does not contain provider '{id}'"),
            ))
        }
        _ => Ok((settings, provider_format(settings, source))),
    }
}

/// Reject a native declaration OpenCode would skip, naming the offending field.
pub fn validate_native_provider(id: &str, value: &Value) -> Result<(), AppError> {
    match native_provider_problem(value) {
        None => Ok(()),
        Some(path) if path.is_empty() => Err(AppError::localized(
            "provider.opencode.native_not_object",
            format!("OpenCode 原生供应商「{id}」必须是 JSON 对象"),
            format!("Native OpenCode provider '{id}' must be a JSON object"),
        )),
        Some(path) => Err(AppError::localized(
            "provider.opencode.native_invalid_field",
            format!("OpenCode 原生供应商「{id}」的字段 {path} 不符合 OpenCode V2 配置格式"),
            format!("Native OpenCode provider '{id}' has an invalid field: {path}"),
        )),
    }
}

/// Test convenience: writes with the format inferred from the content alone.
#[cfg(test)]
pub fn set_provider(id: &str, config: Value) -> Result<(), AppError> {
    let format = provider_format(&config, None);
    set_provider_with_format(id, config, format)
}

/// Native additive write. Resolve before selecting the fragment; preserve the
/// stored reference and keep provider_fragment a pure preview operation.
pub fn write_provider(provider: &crate::provider::Provider) -> Result<(), AppError> {
    let resolved = crate::services::osir::managed::resolve_provider(
        &crate::app_config::AppType::OpenCode,
        provider,
    )?;
    let (fragment, format) = provider_fragment(
        &resolved.id,
        &resolved.settings_config,
        resolved.opencode_config_format(),
    )?;
    if format == OpenCodeConfigFormat::V1 {
        let has_npm = fragment
            .get("npm")
            .and_then(Value::as_str)
            .is_some_and(|npm| !npm.trim().is_empty());
        let has_models = fragment
            .get("models")
            .and_then(Value::as_object)
            .is_some_and(|models| !models.is_empty());
        if (!has_npm || !has_models) && !get_providers()?.contains_key(&resolved.id) {
            return Err(AppError::Config(
                "A new OpenCode provider requires an npm package and at least one model".into(),
            ));
        }
    }
    set_provider_with_format(&resolved.id, fragment.clone(), format)
}

pub fn set_provider_with_format(
    id: &str,
    config: Value,
    format: OpenCodeConfigFormat,
) -> Result<(), AppError> {
    try_edit_config(get_opencode_config_path, |path, full_config| {
        let key = match format {
            OpenCodeConfigFormat::V1 => {
                if full_config
                    .get("providers")
                    .and_then(|providers| providers.get(id))
                    .is_some_and(is_native_provider)
                {
                    return Err(AppError::localized(
                        "provider.opencode.native_shadows_legacy",
                        format!("OpenCode 配置中已有原生 V2 格式的供应商「{id}」，请重新导入供应商后再编辑"),
                        format!(
                            "OpenCode provider '{id}' has a native V2 declaration. Reload providers before editing it."
                        ),
                    ));
                }
                "provider"
            }
            OpenCodeConfigFormat::V2 => {
                validate_native_provider(id, &config)?;
                "providers"
            }
        };

        // 判空要连「存在但不是对象」一起算：否则写入会静默失效——界面显示添加成功而
        // 文件里没有。provider 段是 cc-switch 的投影区，归一化不会碰用户自有的
        // model / theme 等顶层配置；providers 是原生声明，格式有误时拒绝而不是清空。
        match full_config.get(key) {
            Some(Value::Object(_)) => {}
            Some(_) if format == OpenCodeConfigFormat::V2 => {
                return Err(AppError::localized(
                    "provider.opencode.providers_not_object",
                    "OpenCode 配置中的 providers 必须是 JSON 对象",
                    "OpenCode providers must be a JSON object",
                ));
            }
            Some(_) => {
                log::warn!("OpenCode 的供应商配置格式有误，将清空原有供应商配置，再保存当前供应商");
                full_config[key] = json!({});
            }
            None => full_config[key] = json!({}),
        }
        if let Some(mut record) = read_osir_restore()? {
            let tracked = match format {
                OpenCodeConfigFormat::V1 => &record.nodes,
                OpenCodeConfigFormat::V2 => &record.native_nodes,
            };
            if !record.restored && record.path == path && tracked.contains_key(id) {
                if !osir_restore_matches(&record, full_config) {
                    return Err(osir_restore_error());
                }
                let nodes = match format {
                    OpenCodeConfigFormat::V1 => &mut record.nodes,
                    OpenCodeConfigFormat::V2 => &mut record.native_nodes,
                };
                let (_, written) = nodes.get_mut(id).ok_or_else(osir_restore_error)?;
                if !written.contains(&config) {
                    written.push(config.clone());
                    // Either the prior or the new node remains safe to restore
                    // if publishing the updated config subsequently fails.
                    crate::config::atomic_write_private(
                        &osir_restore_path(),
                        &serde_json::to_vec(&record).map_err(|_| osir_restore_error())?,
                    )?;
                }
            }
        }
        full_config[key][id] = config;
        Ok(())
    })
    .map(|_| ())
}

pub fn remove_provider(id: &str) -> Result<(), AppError> {
    let _guard = opencode_config_lock().lock()?;
    let path = get_opencode_config_path()?;
    let mut document = OpenCodeDocument::load(&path)?;
    let mut desired = document.document.value().clone();
    let config = &mut desired;
    let references = |model: &Value| {
        model
            .as_str()
            .and_then(|m| m.split_once('/'))
            .is_some_and(|(p, _)| p == id)
    };
    let mut restore = read_osir_restore()?;
    if let Some(record) = restore.as_ref() {
        if record.path != path || !osir_restore_matches(record, config) {
            return Err(osir_restore_error());
        }
    }
    let active = config.get("model").is_some_and(references);
    for key in ["model", "small_model"] {
        if config.get(key).is_some_and(references) {
            config
                .as_object_mut()
                .ok_or_else(osir_restore_error)?
                .remove(key);
        }
    }
    let removed_legacy = config
        .get_mut("provider")
        .and_then(Value::as_object_mut)
        .is_some_and(|providers| providers.remove(id).is_some());
    // A valid native declaration shadowed the legacy one; remove both so the
    // older one cannot resurface. An invalid one never took effect: leave it.
    if let Some(providers) = config.get_mut("providers").and_then(Value::as_object_mut) {
        if !removed_legacy || providers.get(id).is_some_and(is_native_provider) {
            providers.remove(id);
        }
    }
    // Stage a record accepting both the current and removed node before
    // publishing the JSONC edit. Never resurrect a deleted key on restore.
    let save_record = |record: &OsirRestore| {
        crate::config::atomic_write_private(
            &osir_restore_path(),
            &serde_json::to_vec(record).map_err(|_| osir_restore_error())?,
        )
    };
    if let Some(record) = restore.as_mut() {
        for nodes in [&mut record.nodes, &mut record.native_nodes] {
            if let Some((before, written)) = nodes.get_mut(id) {
                if let Some(value) = before.take() {
                    written.push(value);
                }
            }
        }
        if record.model.as_ref().is_some_and(references) {
            if let Some(value) = record.model.take() {
                record.applied_models.push(value);
            }
            record.native_available = Some(false);
        }
        record.cleared_model |= active;
        save_record(record)?;
    }
    if document.document.apply(&desired)? {
        document.save()?;
    }
    if let Some(record) = restore.as_mut() {
        record.nodes.remove(id);
        record.native_nodes.remove(id);
        record.applied_models.retain(|model| !references(model));
        save_record(record)?;
    }
    Ok(())
}

/// Top-level `model` (`"<provider>/<model>"`): the model OpenCode starts with.
pub fn get_default_model() -> Result<Option<String>, AppError> {
    Ok(read_opencode_config()?
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// Only rewrites the top-level `model`; `small_model` and everything else stay as is.
pub fn set_default_model(model: &str) -> Result<(), AppError> {
    let model = model.trim();
    if !model
        .split_once('/')
        .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
    {
        return Err(AppError::InvalidInput(format!(
            "OpenCode model must be \"<provider>/<model>\": {model}"
        )));
    }
    edit_config(get_opencode_config_path, |config| {
        config["model"] = json!(model);
    })
    .map(|_| ())
}

pub fn get_mcp_servers() -> Result<Map<String, Value>, AppError> {
    let config = read_opencode_config()?;
    Ok(config
        .get("mcp")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default())
}

pub fn set_mcp_server(id: &str, config: Value) -> Result<(), AppError> {
    edit_config(get_opencode_config_path, |full_config| {
        if !full_config.get("mcp").is_some_and(Value::is_object) {
            if full_config.get("mcp").is_some() {
                log::warn!(
                    "OpenCode 的 MCP 服务配置格式有误，将清空原有 MCP 服务配置，再保存当前服务"
                );
            }
            full_config["mcp"] = json!({});
        }
        full_config["mcp"][id] = config;
    })
    .map(|_| ())
}

pub fn remove_mcp_server(id: &str) -> Result<(), AppError> {
    edit_config(get_opencode_config_path, |config| {
        if let Some(mcp) = config.get_mut("mcp").and_then(Value::as_object_mut) {
            mcp.remove(id);
        }
    })
    .map(|_| ())
}

pub fn add_plugin(plugin_name: &str) -> Result<(), AppError> {
    edit_config(get_opencode_config_path, |config| {
        insert_plugin(config, plugin_name)
    })
    .map(|_| ())
}

fn insert_plugin(config: &mut Value, plugin_name: &str) {
    let normalized = canonicalize_plugin_name(plugin_name);
    let target_is_omo = matches_any_plugin_prefix(&normalized, &STANDARD_OMO_PLUGIN_PREFIXES)
        || matches_any_plugin_prefix(&normalized, &SLIM_OMO_PLUGIN_PREFIXES);
    if let Some(plugins) = config.get_mut("plugin").and_then(Value::as_array_mut) {
        let mut found = false;
        plugins.retain(|value| {
            let Some(name) = value.as_str() else {
                return true;
            };
            if name == normalized {
                let keep = !found;
                found = true;
                return keep;
            }
            // Standard OMO and OMO Slim remain mutually exclusive.
            !(target_is_omo
                && (matches_any_plugin_prefix(name, &STANDARD_OMO_PLUGIN_PREFIXES)
                    || matches_any_plugin_prefix(name, &SLIM_OMO_PLUGIN_PREFIXES)))
        });
        if !found {
            plugins.push(Value::String(normalized));
        }
    } else {
        config["plugin"] = json!([normalized]);
    }
}

pub fn remove_plugins_by_prefixes(prefixes: &[&str]) -> Result<bool, AppError> {
    edit_config(get_opencode_config_path, |config| {
        remove_plugins(config, prefixes)
    })
}

fn remove_plugins(config: &mut Value, prefixes: &[&str]) {
    if let Some(plugins) = config.get_mut("plugin").and_then(Value::as_array_mut) {
        let previous_len = plugins.len();
        plugins.retain(|value| {
            value
                .as_str()
                .is_none_or(|name| !matches_any_plugin_prefix(name, prefixes))
        });
        if plugins.len() != previous_len && plugins.is_empty() {
            config
                .as_object_mut()
                .expect("validated object root")
                .remove("plugin");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::serial]
    fn confirmed_removal_clears_only_selected_opencode_defaults_and_retains_restore() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let original = json!({"model":"native/a","small_model":"removed/b","provider":{"native":{"npm":"@ai-sdk/anthropic"}},"mcp":{"keep":{"type":"local"}}});
        write_config(temp.path(), &original.to_string());
        let provider = crate::provider::Provider::with_id(
            "removed".into(),
            "Remove".into(),
            json!({"npm":"@ai-sdk/openai-compatible","models":{"a":{},"b":{}}}),
            None,
        );
        osir_set_connection_mode(Some(&provider)).unwrap();
        remove_provider("removed").unwrap();
        let config = read_opencode_config().unwrap();
        assert!(config.get("model").is_none());
        assert!(config.get("small_model").is_none());
        assert_eq!(config["mcp"], original["mcp"]);
        assert!(osir_connection_mode().unwrap().can_restore_native);
        osir_set_connection_mode(None).unwrap();
        let restored = read_opencode_config().unwrap();
        assert_eq!(restored["model"], "native/a");
        assert_eq!(restored["provider"], original["provider"]);
    }

    #[test]
    #[serial_test::serial]
    fn osir_mode_restores_native_fields_and_rejects_external_edits() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let original = json!({
            "model": "native/model", "small_model": "native/small",
            "provider": {"native": {"npm": "@ai-sdk/anthropic"}},
            "mcp": {"keep": {"type": "local", "command": ["fixture"]}}
        });
        write_config(temp.path(), &original.to_string());
        let provider = crate::provider::Provider::with_id(
            "osir-fixture".into(),
            "OSIR".into(),
            json!({"npm": "@ai-sdk/openai-compatible",
                "options": {"baseURL": "https://api.osirclaw.com/v1"},
                "models": {"model": {"name": "model"}}}),
            None,
        );
        assert_eq!(osir_connection_mode().unwrap().mode, "native");
        osir_set_connection_mode(Some(&provider)).unwrap();
        assert_eq!(osir_connection_mode().unwrap().mode, "api_key");
        // A process restart reads the same private record, with no memory flag.
        assert!(read_osir_restore().unwrap().is_some());
        set_default_model("external/changed").unwrap();
        let edited = read_opencode_config().unwrap();
        assert!(osir_set_connection_mode(None).is_err());
        assert_eq!(read_opencode_config().unwrap(), edited);
        set_default_model("osir-fixture/model").unwrap();
        osir_set_connection_mode(None).unwrap();
        assert_eq!(read_opencode_config().unwrap(), original);
        assert!(read_osir_restore().unwrap().unwrap().restored);
        assert_eq!(osir_connection_mode().unwrap().mode, "native");
    }

    #[test]
    #[serial_test::serial]
    fn u1_opencode_manual_models_v1_v2_roundtrip_and_origin_are_journaled() {
        for native in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let _guard = TestHomeGuard::set(temp.path());
            let original = json!({"model":"original/model", "mcp":{"keep":{"type":"local","command":["fixture"]}}, "theme":"light"});
            write_config(temp.path(), &original.to_string());
            let fragment = if native {
                json!({"package":"@ai-sdk/openai-compatible", "settings":{"baseURL":"https://fixture.invalid/v1"}, "models":{"first":{},"second":{}}})
            } else {
                json!({"npm":"@ai-sdk/openai-compatible", "options":{"baseURL":"https://fixture.invalid/v1","apiKey":"fixture-only"}, "models":{"first":{},"second":{}}})
            };
            let mut row = crate::provider::Provider::with_id(
                "manual".into(),
                "Manual".into(),
                fragment,
                None,
            );
            for model in ["manual/first", "manual/second"] {
                osir_set_connection_mode_with_sources(Some(&row), Some(model), &[row.id.clone()])
                    .unwrap();
                assert_eq!(read_opencode_config().unwrap()["model"], model);
                let before = std::fs::read(osir_restore_path()).unwrap();
                assert_eq!(
                    osir_connection_mode_for_providers(&[row.id.clone()])
                        .unwrap()
                        .mode,
                    "api_key"
                );
                assert_eq!(std::fs::read(osir_restore_path()).unwrap(), before);
            }
            assert_eq!(
                read_osir_restore().unwrap().unwrap().applied_models.len(),
                2
            );
            row.settings_config["models"]["third"] = json!({});
            write_provider(&row).unwrap();
            assert!(
                osir_set_connection_mode_with_sources(Some(&row), Some("manual/missing"), &[])
                    .is_err()
            );
            osir_set_connection_mode_with_sources(Some(&row), None, &[]).unwrap();
            assert_eq!(
                get_default_model().unwrap().as_deref(),
                Some("manual/second")
            );
            osir_set_connection_mode_with_sources(Some(&row), Some("manual/third"), &[]).unwrap();
            assert_eq!(
                get_default_model().unwrap().as_deref(),
                Some("manual/third")
            );
            osir_set_connection_mode_with_sources(None, None, &[row.id.clone()]).unwrap();
            assert_eq!(read_opencode_config().unwrap(), original);
            assert_eq!(
                osir_connection_mode_for_providers(&[row.id.clone()])
                    .unwrap()
                    .mode,
                "native"
            );
            // Marker retains source metadata, no materialized API nodes or keys.
            assert!(
                !String::from_utf8(std::fs::read(osir_restore_path()).unwrap())
                    .unwrap()
                    .contains("fixture-only")
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn u1_opencode_existing_managed_model_is_not_a_native_restore_target() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let original = json!({"model":"manual/first","provider":{"manual":{"npm":"@ai-sdk/openai-compatible","models":{"first":{},"second":{}}}}});
        write_config(temp.path(), &original.to_string());
        let row = crate::provider::Provider::with_id(
            "manual".into(),
            "Manual".into(),
            original["provider"]["manual"].clone(),
            None,
        );
        let before = osir_connection_mode_for_providers(&[row.id.clone()]).unwrap();
        assert_eq!(before.mode, "api_key");
        assert!(!before.can_restore_native);
        osir_set_connection_mode_with_sources(Some(&row), Some("manual/second"), &[row.id.clone()])
            .unwrap();
        assert!(
            !osir_connection_mode_for_providers(&[row.id.clone()])
                .unwrap()
                .can_restore_native
        );
        assert!(osir_set_connection_mode_with_sources(None, None, &[row.id.clone()]).is_err());
        assert_eq!(read_opencode_config().unwrap()["model"], "manual/second");
    }

    #[test]
    #[serial_test::serial]
    fn u1_opencode_empty_and_corrupt_records_are_read_only() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        assert_eq!(osir_connection_mode().unwrap().mode, "unavailable");
        assert!(!get_opencode_config_path().unwrap().exists());
        crate::config::atomic_write_private(&osir_restore_path(), b"{broken").unwrap();
        assert!(osir_connection_mode().is_err());
        assert_eq!(std::fs::read(osir_restore_path()).unwrap(), b"{broken");
    }

    #[test]
    #[serial_test::serial]
    fn u1_opencode_launch_allows_unknown_default_without_writing() {
        for original in [
            None,
            Some("{}"),
            Some(r#"{"mcp":{"keep":{"type":"local","command":["fixture"]}}}"#),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let _guard = TestHomeGuard::set(temp.path());
            if let Some(original) = original {
                write_config(temp.path(), original);
            }
            let path = get_opencode_config_path().unwrap();
            let before = std::fs::read(&path).ok();
            let state_path = crate::live::engine::DeviceStore::for_device().state_path();
            let state_before = std::fs::read(&state_path).ok();
            let view = osir_connection_mode().unwrap();
            assert_eq!(view.mode, "unavailable");
            assert!(!view.can_restore_native);
            assert_eq!(validated_launch_config_path().unwrap(), path);
            assert_eq!(std::fs::read(&path).ok(), before);
            assert_eq!(std::fs::read(state_path).ok(), state_before);
            assert!(!osir_restore_path().exists());
            if original.is_none() {
                assert!(!get_opencode_dir().exists());
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn u1_opencode_launch_validates_owned_restore_fields_without_requiring_native_target() {
        for original in ["{}", r#"{"model":"original/model"}"#] {
            let temp = tempfile::tempdir().unwrap();
            let _guard = TestHomeGuard::set(temp.path());
            write_config(temp.path(), original);
            let row = launch_fixture_provider();
            osir_set_connection_mode_with_sources(
                Some(&row),
                Some("manual/model"),
                &[row.id.clone()],
            )
            .unwrap();
            // MCP remains user-owned and is not a restore conflict.
            set_mcp_server("keep", json!({"type":"local","command":["fixture"]})).unwrap();
            let path = get_opencode_config_path().unwrap();
            let config_before = std::fs::read(&path).unwrap();
            let record_before = std::fs::read(osir_restore_path()).unwrap();
            let view = osir_connection_mode().unwrap();
            assert_eq!(view.mode, "api_key");
            assert_eq!(view.can_restore_native, original != "{}");
            assert_eq!(validated_launch_config_path().unwrap(), path);
            assert_eq!(std::fs::read(&path).unwrap(), config_before);
            assert_eq!(std::fs::read(osir_restore_path()).unwrap(), record_before);
            set_default_model("external/changed").unwrap();
            let external = std::fs::read(&path).unwrap();
            assert_eq!(
                validated_launch_config_path(),
                Err(LaunchConfigError::RestoreConflict)
            );
            assert_eq!(std::fs::read(path).unwrap(), external);
            assert_eq!(std::fs::read(osir_restore_path()).unwrap(), record_before);
        }
    }

    #[test]
    #[serial_test::serial]
    fn u1_opencode_launch_rejects_corrupt_record_config_and_path_conflict_without_writing() {
        for kind in ["config", "record", "path", "provider"] {
            let temp = tempfile::tempdir().unwrap();
            let _guard = TestHomeGuard::set(temp.path());
            write_config(temp.path(), "{}");
            let row = launch_fixture_provider();
            osir_set_connection_mode_with_sources(
                Some(&row),
                Some("manual/model"),
                &[row.id.clone()],
            )
            .unwrap();
            let path = get_opencode_config_path().unwrap();
            match kind {
                "config" => std::fs::write(&path, b"{broken").unwrap(),
                "record" => std::fs::write(osir_restore_path(), b"{broken").unwrap(),
                "path" => {
                    let mut record = read_osir_restore().unwrap().unwrap();
                    record.path = temp.path().join("other-opencode.json");
                    std::fs::write(osir_restore_path(), serde_json::to_vec(&record).unwrap())
                        .unwrap();
                }
                "provider" => {
                    let mut config = read_opencode_config().unwrap();
                    config["provider"]["manual"]["options"]["baseURL"] =
                        json!("https://external.invalid");
                    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
                }
                _ => unreachable!(),
            }
            let config_before = std::fs::read(&path).unwrap();
            let record_before = std::fs::read(osir_restore_path()).unwrap();
            let expected = if matches!(kind, "config" | "record") {
                LaunchConfigError::Unreadable
            } else {
                LaunchConfigError::RestoreConflict
            };
            assert_eq!(validated_launch_config_path(), Err(expected), "{kind}");
            assert_eq!(std::fs::read(path).unwrap(), config_before);
            assert_eq!(std::fs::read(osir_restore_path()).unwrap(), record_before);
        }
    }

    fn launch_fixture_provider() -> crate::provider::Provider {
        crate::provider::Provider::with_id(
            "manual".into(),
            "Manual".into(),
            json!({"npm":"@ai-sdk/openai-compatible", "options":{"baseURL":"https://fixture.invalid/v1"}, "models":{"model":{}}}),
            None,
        )
    }

    struct TestHomeGuard(Option<std::ffi::OsString>, crate::settings::AppSettings);
    impl TestHomeGuard {
        fn set(home: &std::path::Path) -> Self {
            let previous_env = std::env::var_os("CC_SWITCH_TEST_HOME");
            std::env::set_var("CC_SWITCH_TEST_HOME", home);
            let guard = Self(previous_env, crate::settings::get_settings());
            crate::settings::update_settings(Default::default()).unwrap();
            guard
        }
    }
    impl Drop for TestHomeGuard {
        fn drop(&mut self) {
            crate::settings::update_settings(self.1.clone()).unwrap();
            match self.0.take() {
                Some(value) => std::env::set_var("CC_SWITCH_TEST_HOME", value),
                None => std::env::remove_var("CC_SWITCH_TEST_HOME"),
            }
        }
    }

    fn write_config(home: &std::path::Path, content: &str) {
        let dir = home.join(".config").join("opencode");
        std::fs::create_dir_all(&dir).expect("create config dir");
        std::fs::write(dir.join("opencode.json"), content).expect("write config");
    }

    #[test]
    #[serial_test::serial]
    fn native_providers_take_precedence_independently_of_key_order() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let legacy = r#""provider":{"shared":{"npm":"@ai-sdk/anthropic"},"legacy":{"npm":"@ai-sdk/openai"}}"#;
        let native = r#""providers":{"shared":{"settings":{"baseURL":"https://native.example"}},"builtin":{"models":{"alias":{"modelID":"upstream"}}}}"#;
        for text in [
            format!("{{{legacy},{native}}}"),
            format!("{{{native},{legacy}}}"),
        ] {
            write_config(temp.path(), &text);
            let providers = get_providers_with_format().unwrap();
            assert_eq!(providers.len(), 3);
            assert_eq!(providers["legacy"].1, OpenCodeConfigFormat::V1);
            assert_eq!(providers["builtin"].1, OpenCodeConfigFormat::V2);
            assert_eq!(
                providers["shared"].0,
                json!({"settings":{"baseURL":"https://native.example"}})
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn native_provider_write_and_remove_preserve_other_declarations() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let original = json!({
            "model": "shared/model",
            "provider": {"shared": {"npm": "@ai-sdk/anthropic"}, "legacy": {"npm": "@ai-sdk/openai"}},
            "providers": {"shared": {}, "builtin": {"body": {"metadata": {"keep": true}}}},
            "mcp": {"servers": {"example": {"type": "remote", "url": "https://mcp.example"}}},
            "plugins": [{"package": "example", "options": {"keep": true}}]
        });
        write_config(temp.path(), &original.to_string());
        let native = json!({"models": {"model": {"variants": [
            {"id": "low", "settings": {"reasoningEffort": "low"}},
            {"id": "high", "body": {"reasoning": {"effort": "high"}}}
        ]}}});
        set_provider_with_format("shared", native.clone(), OpenCodeConfigFormat::V2).unwrap();
        let mut expected = original;
        expected["providers"]["shared"] = native;
        assert_eq!(read_opencode_config().unwrap(), expected);

        let before = std::fs::read(get_opencode_config_path().unwrap()).unwrap();
        assert!(set_provider("shared", json!({"npm": "@ai-sdk/anthropic"})).is_err());
        assert!(set_provider_with_format(
            "shared",
            json!({"settings": []}),
            OpenCodeConfigFormat::V2
        )
        .is_err());
        assert_eq!(
            std::fs::read(get_opencode_config_path().unwrap()).unwrap(),
            before
        );

        remove_provider("shared").unwrap();
        // Removing this provider also invalidates its default model. All
        // unrelated declarations must still match byte-for-byte as values.
        expected.as_object_mut().unwrap().remove("model");
        expected["providers"]
            .as_object_mut()
            .unwrap()
            .remove("shared");
        expected["provider"]
            .as_object_mut()
            .unwrap()
            .remove("shared");
        assert_eq!(read_opencode_config().unwrap(), expected);
        assert!(!get_providers().unwrap().contains_key("shared"));
    }

    #[test]
    #[serial_test::serial]
    fn malformed_native_provider_does_not_hide_legacy_or_rewrite_source() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let original = r#"{
            "provider": {"shared": {"npm": "@ai-sdk/openai"}},
            "providers": {"shared": {"package": false}, "valid": {}}
        }"#;
        write_config(temp.path(), original);
        let providers = get_providers_with_format().unwrap();
        assert_eq!(providers["shared"].1, OpenCodeConfigFormat::V1);
        assert_eq!(providers["valid"].1, OpenCodeConfigFormat::V2);
        assert_eq!(
            std::fs::read_to_string(get_opencode_config_path().unwrap()).unwrap(),
            original
        );
        let updated = json!({"npm": "@ai-sdk/openai", "options": {"apiKey": "fake-new"}});
        set_provider_with_format("shared", updated.clone(), OpenCodeConfigFormat::V1).unwrap();
        let mut expected: Value = serde_json::from_str(original).unwrap();
        expected["provider"]["shared"] = updated;
        assert_eq!(read_opencode_config().unwrap(), expected);
    }

    #[test]
    #[serial_test::serial]
    fn malformed_native_nested_fields_fall_back_to_legacy() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let legacy = json!({"npm": "@ai-sdk/openai", "options": {"apiKey": "fake-old"}});
        let mut invalid = vec![
            json!({"models": {"m": {"variants": {}}}}),
            json!({"settings": {"timeout": "1000"}}),
            json!({"settings": {"timeout": true}}),
            json!({"settings": {"timeout": null}}),
            json!({"settings": {"chunkTimeout": false}}),
            json!({"settings": {"compaction": {}}}),
            json!({"settings": {"compaction": {"type": "unknown"}}}),
            json!({"settings": {"transport": "sse"}}),
            json!({"headers": {"X-Tenant": 1}}),
            json!({"env": [1]}),
        ];
        for model in [
            json!(null),
            json!({"modelID": false}),
            json!({"family": []}),
            json!({"name": null}),
            json!({"package": {}}),
            json!({"disabled": "false"}),
            json!({"settings": null}),
            json!({"settings": {"compaction": "native"}}),
            json!({"headers": {"X-Tenant": false}}),
            json!({"body": []}),
            json!({"variants": [null]}),
            json!({"variants": [{}]}),
            json!({"variants": [{"id": 1}]}),
            json!({"variants": [{"id": "low", "settings": {"compaction": {"type": false}}}]}),
            json!({"variants": [{"id": "low", "headers": {"X-Tenant": null}}]}),
            json!({"variants": [{"id": "low", "body": []}]}),
            json!({"limit": []}),
            json!({"limit": {"context": "1000"}}),
            json!({"limit": {"input": 1.5}}),
            json!({"limit": {"output": null}}),
            json!({"limit": {"context": 9007199254740992_u64}}),
            json!({"capabilities": {"tools": true}}),
            json!({"capabilities": {"tools": "true", "input": [], "output": []}}),
            json!({"capabilities": {"tools": true, "input": "text", "output": []}}),
            json!({"capabilities": {"tools": true, "input": [], "output": [false]}}),
            json!({"compatibility": false}),
            json!({"compatibility": {"reasoningField": false}}),
            json!({"compatibility": {"maxTokensField": "tokens"}}),
            json!({"cost": {}}),
            json!({"cost": [{"input": 1}]}),
            json!({"cost": {"input": "1", "output": 2}}),
            json!({"cost": {"input": 1, "output": 2, "cache": {"read": false}}}),
            json!({"cost": {"input": 1, "output": 2, "cache": {"write": null}}}),
            json!({"cost": {"input": 1, "output": 2, "tier": {"type": "context"}}}),
            json!({"cost": {"input": 1, "output": 2, "tier": {"type": "other", "size": 10}}}),
            json!({"cost": {"input": 1, "output": 2, "tier": {"type": "context", "size": 1.5}}}),
        ] {
            invalid.push(json!({"models": {"m": model}}));
        }
        for key in [
            "requireReasoning",
            "requireFinishReason",
            "requireAssistantAfterTool",
            "supportsPromptCacheKey",
        ] {
            invalid.push(json!({"models": {"m": {"compatibility": {key: "true"}}}}));
        }
        for native in invalid {
            let original = json!({
                "provider": {"shared": legacy},
                "providers": {"shared": native, "native-only": native}
            });
            let source = original.to_string();
            write_config(temp.path(), &source);
            let providers = get_providers_with_format().unwrap();
            assert_eq!(providers.len(), 1, "{native}");
            assert_eq!(
                providers["shared"],
                (legacy.clone(), OpenCodeConfigFormat::V1),
                "{native}"
            );
            assert!(
                set_provider_with_format("shared", native.clone(), OpenCodeConfigFormat::V2)
                    .is_err(),
                "{native}"
            );
            assert_eq!(
                std::fs::read_to_string(get_opencode_config_path().unwrap()).unwrap(),
                source
            );
            let updated = json!({"npm": "@ai-sdk/openai", "options": {"apiKey": "fake-new"}});
            set_provider_with_format("shared", updated.clone(), OpenCodeConfigFormat::V1).unwrap();
            let mut expected = original;
            expected["provider"]["shared"] = updated;
            assert_eq!(read_opencode_config().unwrap(), expected);
        }
    }

    #[test]
    #[serial_test::serial]
    fn native_nested_fields_and_unknown_extensions_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        let native = json!({
            "name": "Native", "package": "@opencode/ai/providers/openai", "canonical": "openai",
            "env": ["TEST_API_KEY"], "extension": [null, {"keep": true}],
            "settings": {"timeout": false, "chunkTimeout": 1.5, "transport": "websocket",
                "compaction": {"type": "native", "extension": true}, "custom": {"keep": null}},
            "headers": {"X-Tenant": "example"}, "body": {"metadata": {"keep": true}},
            "models": {"m": {
                "modelID": "upstream", "family": "gpt", "name": "Model", "package": "custom",
                "disabled": false, "extension": {"keep": [1, 2]},
                "settings": {"compaction": {"type": "summary"}, "timeout": "package-specific"},
                "headers": {"X-Model": "example"}, "body": {"custom": [null]},
                "limit": {"context": 1000.0, "input": -1, "output": 0, "extension": true},
                "capabilities": {"tools": false, "input": ["text", "custom"], "output": [], "extension": []},
                "compatibility": {"reasoningField": "custom", "requireReasoning": true,
                    "maxTokensField": "max_tokens", "requireFinishReason": false,
                    "requireAssistantAfterTool": true, "supportsPromptCacheKey": false, "extension": null},
                "cost": [{"input": 1.5, "output": 2, "cache": {"read": 0.5, "extension": true},
                    "tier": {"type": "context", "size": 1000, "extension": null}, "extension": []}],
                "variants": [
                    {"id": "high", "settings": {"compaction": {"type": "native"}, "transport": "custom"},
                        "headers": {"X-Variant": "example"}, "body": {"custom": true}, "extension": null},
                    {"id": "low"}
                ]
            }}
        });
        for value in [
            native,
            json!({}),
            json!({"settings": {"timeout": 1000.5, "transport": "http"}}),
            json!({"models": {"m": {"cost": {"input": 0, "output": 0, "cache": {}}, "variants": []}}}),
            json!({"models": {"m": {"cost": [], "limit": {}, "compatibility": {"maxTokensField": "max_completion_tokens"}}}}),
        ] {
            let mut expected = json!({"provider": {"shared": {"npm": "@ai-sdk/openai"}}});
            write_config(temp.path(), &expected.to_string());
            set_provider_with_format("shared", value.clone(), OpenCodeConfigFormat::V2).unwrap();
            expected["providers"] = json!({"shared": value});
            assert_eq!(read_opencode_config().unwrap(), expected);
            assert_eq!(
                get_providers_with_format().unwrap()["shared"],
                (value, OpenCodeConfigFormat::V2)
            );
            assert!(set_provider_with_format(
                "shared",
                json!({"npm": "@ai-sdk/openai"}),
                OpenCodeConfigFormat::V1
            )
            .is_err());
            assert_eq!(read_opencode_config().unwrap(), expected);
        }
    }

    #[test]
    #[serial_test::serial]
    fn native_provider_with_v1_only_keys_still_takes_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        // OpenCode ignores keys the native schema does not know, V1-only ones included.
        let native = json!({"settings": {"apiKey": "native"}, "options": {}});
        let renamed = json!({"npm": "@ai-sdk/openai", "options": {"apiKey": "k"}, "models": {"m": {"name": "M"}}});
        let source = json!({
            "provider": {"shared": {"npm": "@ai-sdk/openai", "options": {"apiKey": "legacy"}}},
            "providers": {"shared": native, "renamed": renamed}
        })
        .to_string();
        write_config(temp.path(), &source);

        let providers = get_providers_with_format().unwrap();
        assert_eq!(
            providers["shared"],
            (native.clone(), OpenCodeConfigFormat::V2)
        );
        assert_eq!(providers["renamed"], (renamed, OpenCodeConfigFormat::V2));
        assert!(set_provider_with_format(
            "shared",
            json!({"npm": "@ai-sdk/openai", "options": {"apiKey": "edited"}}),
            OpenCodeConfigFormat::V1
        )
        .is_err());
        assert_eq!(
            std::fs::read_to_string(get_opencode_config_path().unwrap()).unwrap(),
            source
        );
        // Format inference still treats V1-only keys as legacy when the source is unknown.
        assert_eq!(provider_format(&native, None), OpenCodeConfigFormat::V1);
        set_provider_with_format("shared", native.clone(), OpenCodeConfigFormat::V2).unwrap();
        assert_eq!(
            read_opencode_config().unwrap()["providers"]["shared"],
            native
        );
    }

    #[test]
    fn native_provider_problem_names_the_invalid_field() {
        for (value, path) in [
            (json!(5), Some("")),
            (json!({}), None),
            (json!({"settings": {"timeout": "1"}}), Some("settings")),
            (json!({"headers": {"X": 1}}), Some("headers")),
            (json!({"models": []}), Some("models")),
            (json!({"models": {"m": null}}), Some("models.m")),
            (
                json!({"models": {"m": {"limit": {"input": "1"}}}}),
                Some("models.m.limit"),
            ),
            (
                json!({"models": {"m": {"variants": {}}}}),
                Some("models.m.variants"),
            ),
            (
                json!({"models": {"m": {"settings": {"compaction": {}}}}}),
                Some("models.m.settings"),
            ),
        ] {
            assert_eq!(native_provider_problem(&value).as_deref(), path, "{value}");
        }
        let err = validate_native_provider("p", &json!({"models": {"m": {"cost": {}}}}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("models.m.cost"), "{err}");
    }

    #[test]
    #[serial_test::serial]
    fn removing_a_legacy_provider_leaves_an_invalid_native_declaration() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        write_config(
            temp.path(),
            r#"{"provider":{"shared":{"npm":"@ai-sdk/openai"}},"providers":{"shared":{"package":false},"orphan":{"package":false}}}"#,
        );
        remove_provider("shared").unwrap();
        remove_provider("orphan").unwrap();
        assert_eq!(
            read_opencode_config().unwrap(),
            json!({"provider": {}, "providers": {"shared": {"package": false}}})
        );
    }

    #[test]
    fn provider_fragment_picks_from_a_full_config_like_the_reader() {
        let legacy = json!({"npm": "@ai-sdk/openai"});
        let full = |native: Value| json!({"provider": {"shared": legacy}, "providers": {"shared": native}});
        assert_eq!(
            provider_fragment("shared", &full(json!({"package": false})), None).unwrap(),
            (&legacy, OpenCodeConfigFormat::V1)
        );
        assert_eq!(
            provider_fragment("shared", &full(json!({})), None).unwrap(),
            (&json!({}), OpenCodeConfigFormat::V2)
        );
        // Without a legacy entry an invalid native one is still chosen, so that
        // validation reports its field instead of an unrelated fallback.
        assert_eq!(
            provider_fragment(
                "shared",
                &json!({"providers": {"shared": {"package": false}}}),
                None
            )
            .unwrap()
            .1,
            OpenCodeConfigFormat::V2
        );
        assert!(provider_fragment("other", &full(json!({})), None).is_err());
        assert_eq!(
            provider_fragment("shared", &json!({}), Some(OpenCodeConfigFormat::V2)).unwrap(),
            (&json!({}), OpenCodeConfigFormat::V2)
        );
    }

    #[test]
    #[serial_test::serial]
    fn read_rejects_non_object_root_instead_of_panicking_downstream() {
        let temp = tempfile::tempdir().expect("tempdir");
        let _guard = TestHomeGuard::set(temp.path());

        // 顶层数组/标量会让下游 `config["provider"] = …` 触发 serde_json panic。
        // 顶层 null 例外——serde_json 会把它自动升级成对象，本来就不炸。
        for malformed in ["[]", "[{\"a\":1}]", "42", "\"oops\""] {
            write_config(temp.path(), malformed);
            let result = read_opencode_config();
            assert!(
                result.is_err(),
                "non-object root must be rejected: {malformed}"
            );
        }

        write_config(temp.path(), "{\"model\": \"x\"}");
        assert!(
            read_opencode_config().is_ok(),
            "a normal object config must still load"
        );
    }

    #[test]
    #[serial_test::serial]
    fn set_mcp_server_normalizes_non_object_section() {
        let temp = tempfile::tempdir().expect("tempdir");
        let _guard = TestHomeGuard::set(temp.path());

        // `"mcp": []` 时旧代码的 as_object_mut 返回 None → 写入静默失效
        write_config(temp.path(), "{\"model\": \"keep-me\", \"mcp\": []}");

        set_mcp_server("echo", json!({"command": "npx"})).expect("set must succeed");

        let config = read_opencode_config().expect("reload");
        assert_eq!(
            config["mcp"]["echo"]["command"], "npx",
            "server must actually be written"
        );
        assert_eq!(
            config["model"], "keep-me",
            "unrelated user config must be preserved"
        );
    }

    #[test]
    #[serial_test::serial]
    fn set_default_model_only_touches_top_level_model() {
        let temp = tempfile::tempdir().expect("tempdir");
        let _guard = TestHomeGuard::set(temp.path());

        write_config(
            temp.path(),
            "{\n  // keep me\n  \"model\": \"old/a\",\n  \"small_model\": \"old/b\"\n}\n",
        );
        assert_eq!(get_default_model().unwrap().as_deref(), Some("old/a"));

        set_default_model("relay/vendor/model-x").expect("set must succeed");

        let path = get_opencode_config_path().unwrap();
        let source = std::fs::read_to_string(&path).unwrap();
        assert!(source.contains("// keep me"), "comments must survive");
        let config = read_opencode_config().unwrap();
        assert_eq!(config["model"], "relay/vendor/model-x");
        assert_eq!(config["small_model"], "old/b");

        for invalid in ["", "no-slash", "/model", "provider/"] {
            assert!(set_default_model(invalid).is_err(), "{invalid:?}");
        }
        assert_eq!(
            read_opencode_config().unwrap()["model"],
            "relay/vendor/model-x"
        );
    }

    #[test]
    #[serial_test::serial]
    fn unicode_line_comments_do_not_panic_or_poison_later_writes() {
        let temp = tempfile::tempdir().unwrap();
        let _home = TestHomeGuard::set(temp.path());
        std::fs::create_dir_all(get_opencode_dir()).unwrap();
        let path = get_opencode_dir().join("opencode.jsonc");

        for suffix in [
            "// 中文",
            "// 😀",
            "/* 中文 */ // 尾",
            "// ab\u{2028}",
            "// 中文\u{2028}",
            "// ab\u{2029}",
            "// 中文\u{2029}",
        ] {
            let source = format!("{{\"provider\":{{}}}} {suffix}");
            std::fs::write(&path, &source).unwrap();

            // Startup import uses this read path without holding the write lock.
            let read = std::panic::catch_unwind(read_opencode_config)
                .expect("valid Unicode line comments must not panic during reads")
                .unwrap();
            assert_eq!(read, json!({"provider":{}}));
            assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());

            // These inputs used to unwind while holding opencode_config_lock.
            std::panic::catch_unwind(|| set_provider("first", json!({"name":"First"})))
                .expect("valid Unicode line comments must not panic during edits")
                .unwrap();
            assert!(!opencode_config_lock().is_poisoned());
            assert!(std::fs::read_to_string(&path).unwrap().ends_with(suffix));

            // Repeat the reported recovery scenario: replace the config with plain
            // JSON and verify all three writers still work in the same process.
            std::fs::write(&path, "{}").unwrap();
            set_provider("next", json!({"name":"Next"})).unwrap();
            set_mcp_server("tool", json!({"type":"local","command":["echo"]})).unwrap();
            add_plugin("oh-my-openagent@latest").unwrap();
            assert_eq!(
                read_opencode_config().unwrap(),
                json!({
                    "provider":{"next":{"name":"Next"}},
                    "mcp":{"tool":{"type":"local","command":["echo"]}},
                    "plugin":["oh-my-openagent@latest"]
                })
            );
        }
    }

    #[test]
    fn remove_missing_plugin_does_not_create_config_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("opencode.json");

        let result = edit_config(
            || Ok(path.clone()),
            |config| remove_plugins(config, &["oh-my-openagent"]),
        )
        .unwrap();

        assert!(!result);
        assert!(!path.exists());
    }

    #[test]
    fn remove_missing_plugin_preserves_existing_source() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("opencode.json");
        let original = r#"{
  // Keep formatting when the target plugin is absent.
  "plugin": ["unrelated-plugin"],
  "theme": "dark",
}"#;
        std::fs::write(&path, original).unwrap();

        let result = edit_config(
            || Ok(path.clone()),
            |config| remove_plugins(config, &["oh-my-openagent"]),
        )
        .unwrap();

        assert!(!result);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn add_existing_plugin_preserves_existing_source() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("opencode.json");
        let original = r#"{
  // Keep comments and formatting when the plugin is already configured.
  plugin: ['oh-my-openagent@latest'],
  theme: 'dark',
}"#;
        std::fs::write(&path, original).unwrap();

        edit_config(
            || Ok(path.clone()),
            |config| insert_plugin(config, "oh-my-openagent@latest"),
        )
        .unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    #[serial_test::serial]
    fn selection_and_crud_preserve_selected_file_and_leave_other_file_untouched() {
        for custom in [false, true] {
            for (has_json, has_jsonc) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let temp = tempfile::tempdir().unwrap();
                let _guard = TestHomeGuard::set(temp.path());
                let dir = if custom {
                    let dir = temp.path().join("custom");
                    crate::settings::update_settings(crate::settings::AppSettings {
                        opencode_config_dir: Some(dir.to_string_lossy().into_owned()),
                        ..Default::default()
                    })
                    .unwrap();
                    dir
                } else {
                    temp.path().join(".config/opencode")
                };
                std::fs::create_dir_all(&dir).unwrap();
                let json_path = dir.join("opencode.json");
                let jsonc_path = dir.join("opencode.jsonc");
                let original = "{\r\n\t/* 中文注释 */\r\n\t\"model\": \"keep\", // 模型\r\n\t\"provider\": {},\r\n\t\"mcp\": {},\r\n}\r\n";
                if has_json {
                    std::fs::write(&json_path, original).unwrap();
                }
                if has_jsonc {
                    std::fs::write(&jsonc_path, original).unwrap();
                }
                let selected = if has_jsonc { &jsonc_path } else { &json_path };
                assert_eq!(get_opencode_config_path().unwrap(), *selected);
                remove_provider("missing").unwrap();
                remove_mcp_server("missing").unwrap();
                assert_eq!(selected.exists(), has_json || has_jsonc);

                for value in ["first", "updated"] {
                    set_provider("escaped\"供应商", json!({"options":{"apiKey":value}})).unwrap();
                    set_mcp_server("tool", json!({"type":"local","command":[value]})).unwrap();
                    assert_eq!(
                        get_providers().unwrap()["escaped\"供应商"]["options"]["apiKey"],
                        value
                    );
                    assert_eq!(get_mcp_servers().unwrap()["tool"]["command"][0], value);
                    let before = std::fs::read(selected).unwrap();
                    let modified = std::fs::metadata(selected).unwrap().modified().unwrap();
                    set_provider("escaped\"供应商", json!({"options":{"apiKey":value}})).unwrap();
                    set_mcp_server("tool", json!({"type":"local","command":[value]})).unwrap();
                    assert_eq!(std::fs::read(selected).unwrap(), before);
                    assert_eq!(
                        std::fs::metadata(selected).unwrap().modified().unwrap(),
                        modified
                    );
                }
                add_plugin("unrelated").unwrap();
                add_plugin("oh-my-opencode@latest").unwrap();
                assert_eq!(
                    read_opencode_config().unwrap()["plugin"],
                    json!(["unrelated", "oh-my-openagent@latest"])
                );
                add_plugin("oh-my-opencode-slim@latest").unwrap();
                assert_eq!(
                    read_opencode_config().unwrap()["plugin"],
                    json!(["unrelated", "oh-my-opencode-slim@latest"])
                );
                assert!(remove_plugins_by_prefixes(&SLIM_OMO_PLUGIN_PREFIXES).unwrap());
                assert_eq!(
                    read_opencode_config().unwrap()["plugin"],
                    json!(["unrelated"])
                );
                remove_provider("escaped\"供应商").unwrap();
                remove_mcp_server("tool").unwrap();
                assert!(get_providers().unwrap().is_empty());
                assert!(get_mcp_servers().unwrap().is_empty());
                let saved = std::fs::read_to_string(selected).unwrap();
                if has_json || has_jsonc {
                    assert!(
                        saved.contains("\t/* 中文注释 */\r\n\t\"model\": \"keep\", // 模型\r\n")
                    );
                    assert!(!saved.replace("\r\n", "").contains('\n'));
                }
                if has_json && has_jsonc {
                    assert_eq!(std::fs::read_to_string(&json_path).unwrap(), original);
                }
                assert_eq!(jsonc_path.exists(), has_jsonc);
                assert_eq!(json_path.exists(), has_json || !has_jsonc);
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn invalid_selected_config_never_falls_back_or_overwrites_files() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(temp.path());
        write_config(temp.path(), "{\"model\":\"fallback\"}");
        let path = get_opencode_dir().join("opencode.jsonc");
        for invalid in ["{broken", "[]", "null", "42", "\"text\""] {
            std::fs::write(&path, invalid).unwrap();
            assert!(read_opencode_config().is_err());
            assert!(set_provider("p", json!({})).is_err());
            assert!(remove_provider("p").is_err());
            assert!(set_mcp_server("m", json!({})).is_err());
            assert!(remove_mcp_server("m").is_err());
            assert!(add_plugin("oh-my-openagent").is_err());
            assert!(remove_plugins_by_prefixes(&STANDARD_OMO_PLUGIN_PREFIXES).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        }
        assert_eq!(
            std::fs::read_to_string(get_opencode_dir().join("opencode.json")).unwrap(),
            "{\"model\":\"fallback\"}"
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(read_opencode_config().is_err());
        assert!(set_provider("p", json!({})).is_err());
    }

    #[test]
    fn edits_detect_external_changes_and_pin_the_selected_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.json");
        for original in [None, Some("{}")] {
            if let Some(original) = original {
                std::fs::write(&path, original).unwrap();
            }
            let error = edit_config(
                || resolve_config_path(temp.path()),
                |value| {
                    value["model"] = json!("ours");
                    std::fs::write(&path, "{\"model\":\"external\"}").unwrap();
                },
            )
            .unwrap_err();
            assert!(error.to_string().contains("changed on disk"));
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "{\"model\":\"external\"}"
            );
        }
        edit_config(
            || resolve_config_path(temp.path()),
            |value| {
                value["model"] = json!("ours");
                std::fs::write(temp.path().join("opencode.jsonc"), "{}").unwrap();
            },
        )
        .unwrap();
        assert_eq!(
            read_opencode_config_from_path(&path).unwrap()["model"],
            "ours"
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("opencode.jsonc")).unwrap(),
            "{}"
        );
        assert!(edit_config(
            || Ok(path.clone()),
            |value| {
                value["model"] = json!("next");
                std::fs::remove_file(&path).unwrap();
            }
        )
        .is_err());
        assert!(!path.exists());
    }

    #[test]
    fn path_lookup_propagates_access_errors() {
        let temp = tempfile::tempdir().unwrap();
        assert!(resolve_config_path(&temp.path().join("invalid\0directory")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn unreadable_selected_file_never_falls_back() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.jsonc");
        std::fs::write(&path, "{}").unwrap();
        std::fs::write(temp.path().join("opencode.json"), "{\"keep\":true}").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(edit_config(
            || resolve_config_path(temp.path()),
            |value| value["new"] = json!(true)
        )
        .is_err());
        drop(held);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        assert_eq!(
            std::fs::read_to_string(temp.path().join("opencode.json")).unwrap(),
            "{\"keep\":true}"
        );
    }

    #[test]
    fn invalid_output_never_overwrites_original_config() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.jsonc");
        let original = "{/* keep */\"model\":\"original\"}";
        std::fs::write(&path, original).unwrap();
        for parseable in [false, true] {
            let _guard = opencode_config_lock().lock().unwrap();
            let mut document = OpenCodeDocument::load(&path).unwrap();
            document
                .document
                .apply(&json!({"model":"changed"}))
                .unwrap();
            document.document.corrupt_output_for_test(parseable);
            assert!(document.save().is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }
}
