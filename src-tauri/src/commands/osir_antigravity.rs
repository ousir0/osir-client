#[cfg(target_os = "macos")]
mod macos {
    use super::super::{check_connected, OsirAccountState, STALE};
    use crate::services::osir::{gateway, key_vault::GATEWAY_ORIGIN};
    use std::{
        path::PathBuf,
        process::{Command, Stdio},
    };
    use tauri::State;

    const BUNDLE: &str = "/Applications/Antigravity.app";
    const BUNDLE_ID: &str = "com.google.antigravity";

    pub async fn launch(
        state: State<'_, OsirAccountState>,
        generation: u64,
        key_id: i64,
        model_ids: Vec<String>,
    ) -> Result<(), String> {
        let _operation = state
            .connection_operation
            .try_lock()
            .map_err(|_| "连接操作进行中，请稍后重试")?;
        let account_id = check_connected(&state.auth, generation)?;
        if !valid_selection(&model_ids) {
            return Err("请选择可用的模型".into());
        }
        let key = state
            .auth
            .read_key(key_id, generation)
            .await
            .map_err(|e| e.to_string())?;
        if key.generation != generation || key.data.id != key_id {
            return Err(STALE.into());
        }
        let group_id = key.data.group_id;
        let secret = key.data.into_active_secret().map_err(|e| e.to_string())?;
        let models = gateway::models_for_account_key(
            &secret,
            &state.auth.account_origin(),
            &account_id,
            key_id,
            group_id,
            generation,
            &state.auth.request_budget(),
        )
        .await?;
        if model_ids
            .iter()
            .any(|id| !models.iter().any(|model| &model.id == id))
        {
            return Err("所选模型已不可用，请重新读取模型目录".into());
        }

        let auth = state.auth.clone();
        tokio::task::spawn_blocking(move || {
            let executable = installed_executable()?;
            // Administrator policy can override the destination while retaining our key.
            let admin_policy = "/Library/Application Support/Antigravity/admin_settings.json";
            match std::fs::symlink_metadata(admin_policy) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => {
                    return Err(
                        "此电脑的 Antigravity App 由管理员配置，请使用管理员提供的连接方式".into(),
                    )
                }
            }
            let mut running = Command::new("/usr/bin/pgrep");
            let status = running
                .args(["-x", "Antigravity"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|_| "无法检查 Antigravity App 是否正在运行")?;
            match status.code() {
                Some(0) => return Err("请先退出 Antigravity App，再从 OSIR Client 打开。".into()),
                Some(1) => {}
                _ => return Err("无法检查 Antigravity App 是否正在运行".into()),
            }
            check_connected(&auth, generation)?;

            let mut command = Command::new(executable);
            if crate::distribution::is_isolated() {
                let home = crate::config::get_home_dir();
                let profile = crate::distribution::checked_directory_override(
                    home.join("antigravity-profile"),
                )
                .ok_or("无法打开隔离的 Antigravity App 配置目录")?;
                let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
                profile_arg.push(profile);
                command.env("HOME", home).arg(profile_arg);
            }
            for (name, _) in std::env::vars_os() {
                if name.to_string_lossy().starts_with("AGY_LLM_GATEWAY_") {
                    command.env_remove(name);
                }
            }
            let mut child = command
                .env("AGY_LLM_GATEWAY_URL", GATEWAY_ORIGIN)
                .env("AGY_LLM_GATEWAY_API_KEY", secret.expose())
                .env("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "openai")
                .env("AGY_LLM_GATEWAY_MODELS", model_ids.join(","))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "无法打开 Antigravity App")?;
            std::thread::sleep(std::time::Duration::from_millis(750));
            if child
                .try_wait()
                .map_err(|_| "无法确认 Antigravity App 已打开")?
                .is_some()
            {
                return Err("Antigravity App 启动后已退出，请检查是否已有窗口打开".into());
            }
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        })
        .await
        .map_err(|_| "无法确认 Antigravity App 已打开")?
    }

    fn valid_selection(ids: &[String]) -> bool {
        !ids.is_empty()
            && ids.iter().all(|id| {
                !id.is_empty()
                    && !id
                        .chars()
                        .any(|c| c == ',' || c.is_control() || c.is_whitespace())
            })
    }

    fn installed_executable() -> Result<PathBuf, String> {
        let executable = PathBuf::from(BUNDLE).join("Contents/MacOS/Antigravity");
        if !executable.is_file() {
            return Err("请先将 Google Antigravity App 安装到「应用程序」文件夹".into());
        }
        let requirement = format!("=anchor apple generic and identifier \"{BUNDLE_ID}\" and certificate leaf[subject.OU] = \"EQHXZ8M8AV\"");
        let verified = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict", "-R", &requirement, BUNDLE])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !verified {
            return Err("无法验证 Antigravity App 的 Google 签名，请从 Google 重新下载安装".into());
        }
        let version = Command::new("/usr/libexec/PlistBuddy")
            .args([
                "-c",
                "Print :CFBundleShortVersionString",
                &format!("{BUNDLE}/Contents/Info.plist"),
            ])
            .output()
            .ok()
            .filter(|result| result.status.success())
            .and_then(|result| String::from_utf8(result.stdout).ok());
        if !version.as_deref().is_some_and(supported_version) {
            return Err("请将 Google Antigravity App 更新至 2.15.0 或更高版本".into());
        }
        Ok(executable)
    }

    fn supported_version(version: &str) -> bool {
        let parts = version
            .trim()
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>();
        matches!(parts.as_deref(), Ok([major, minor, patch]) if (*major, *minor, *patch) >= (2, 15, 0))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn validates_gateway_version_and_model_list() {
            assert!(supported_version("2.15.0"));
            assert!(supported_version("2.36.0\n"));
            assert!(!supported_version("2.14.9"));
            assert!(!supported_version("2.36"));
            assert!(valid_selection(&[
                "gemini-2.5-flash".into(),
                "vendor/model".into()
            ]));
            assert!(!valid_selection(&[]));
            assert!(!valid_selection(&["model,other".into()]));
            assert!(!valid_selection(&["model\n".into()]));
        }
    }
}

#[tauri::command]
pub async fn osir_launch_antigravity(
    state: tauri::State<'_, super::OsirAccountState>,
    generation: u64,
    key_id: i64,
    model_ids: Vec<String>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::launch(state, generation, key_id, model_ids).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, generation, key_id, model_ids);
        Err("当前仅支持在 macOS 中打开 Antigravity App".into())
    }
}
