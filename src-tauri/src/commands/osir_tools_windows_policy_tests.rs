//! Identity policy and read-only Windows subprocess regression tests.
//! Never launch, close or restart a user application.
use super::*;

fn installed() -> Installation {
    Installation {
        root: r"C:\Program Files\WindowsApps\OpenAI.Codex_fixture".into(),
        executable: r"C:\Program Files\WindowsApps\OpenAI.Codex_fixture\app\ChatGPT.exe".into(),
        relative: "app/ChatGPT.exe".into(),
        window_executable: None,
        version: "26.1027.30824.22943".into(),
        family: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        app_id: Some("App".into()),
        protocol: true,
        package: Some(CODEX_PACKAGE.into()),
        publisher: CODEX_PUBLISHER.into(),
    }
}

#[test]
fn msix_version_accepts_full_u16_components() {
    let version = version_number("26.1027.30824.22943").unwrap();
    assert_eq!(
        version,
        (26u64 << 48) | (1027 << 32) | (30824 << 16) | 22943
    );
    assert!(version < 9_007_199_254_740_991);
    assert!(version_number("26.1027.3384.0").is_ok());
    assert!(version_number("26.65535.65535.65535").is_ok());
}

#[test]
fn msix_version_orders_all_four_components() {
    assert!(
        version_number("26.1027.30824.22944").unwrap()
            > version_number("26.1027.30824.22943").unwrap()
    );
    assert!(
        version_number("26.1028.0.0").unwrap() > version_number("26.1027.65535.65535").unwrap()
    );
}

#[test]
fn msix_version_rejects_overflow_and_invalid_text() {
    for value in [
        "26.1027.65536.0",
        "65535.65535.65535.65535",
        "32.0.0.0",
        "26.1.2",
        "26.1.2.3.4",
        "26.-1.2.3",
        "26.+1.2.3",
        "26.1.2.3\n",
    ] {
        assert!(version_number(value).is_err(), "{value}");
    }
}

#[test]
fn codex_identity_accepts_current_manifest_entry() {
    installed().validate("codex").unwrap();
}

#[test]
fn codex_identity_accepts_registered_store_package_without_using_policy_constants() {
    // Literal metadata from the Store/mirror package. Do not build this fixture
    // from CODEX_PUBLISHER: doing so hid the 0.1.3 publisher/family mismatch.
    let entry: Installation = serde_json::from_str(
        r#"{
          "root":"C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.1027.3384.0_x64__2p2nqsd0c76g0",
          "executable":"C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.1027.3384.0_x64__2p2nqsd0c76g0\\app\\ChatGPT.exe",
          "relative":"app/ChatGPT.exe", "version":"26.1027.3384.0",
          "family":"OpenAI.Codex_2p2nqsd0c76g0", "appId":"App",
          "protocol":true, "package":"OpenAI.Codex",
          "publisher":"CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B"
        }"#,
    )
    .unwrap();
    entry.validate("codex").unwrap();
}

#[test]
fn codex_identity_accepts_legacy_gui_entry() {
    let mut entry = installed();
    entry.relative = r"app\Codex.exe".into();
    entry.executable = format!(r"{}\app\Codex.exe", entry.root);
    entry.validate("codex").unwrap();
}

#[test]
fn codex_identity_rejects_unrelated_chatgpt_or_publisher() {
    let mut entry = installed();
    entry.package = Some("OpenAI.ChatGPT-Desktop".into());
    assert!(entry.validate("codex").is_err());
    entry.package = Some(CODEX_PACKAGE.into());
    entry.publisher = "CN=Other Publisher".into();
    assert!(entry.validate("codex").is_err());
}

#[test]
fn codex_identity_rejects_bundled_cli_and_native_host() {
    for relative in [
        r"app\resources\codex.exe",
        r"app\resources\codex-command-runner.exe",
        r"..\ChatGPT.exe",
        r"app\..\ChatGPT.exe",
    ] {
        let mut entry = installed();
        entry.relative = relative.into();
        entry.executable = format!(r"{}\{}", entry.root, relative);
        assert!(entry.validate("codex").is_err());
    }
}

#[test]
fn codex_identity_rejects_wrong_family_or_app() {
    let mut entry = installed();
    entry.family = Some("OtherPackage_family".into());
    assert!(entry.validate("codex").is_err());
    entry.family = Some("OpenAI.Codex_2p2nqsd0c76g0".into());
    entry.app_id = Some("CodexCoreCommandRunner".into());
    assert!(entry.validate("codex").is_err());
}

#[test]
fn windows_paths_are_exact_and_case_insensitive() {
    assert!(same_path(
        r"\\?\C:\Program Files\App",
        "c:/program files/app/"
    ));
    assert!(!same_path(r"C:\App", r"C:\App-Other"));
    assert!(!same_path("", ""));
}

#[test]
fn windows_sources_are_fixed_official_architecture_links() {
    assert_eq!(
        package_url("x86_64").unwrap(),
        "https://persistent.oaistatic.com/codex-app-prod/ChatGPT-x64.msix"
    );
    assert_eq!(
        package_url("aarch64").unwrap(),
        "https://persistent.oaistatic.com/codex-app-prod/ChatGPT-arm64.msix"
    );
    assert!(package_url("x86").is_err());
    assert_eq!(STORE_URL, "https://apps.microsoft.com/detail/9PLM9XGG6VKS");
}

#[test]
fn desktop_session_protocol_does_not_accept_url_syntax() {
    assert_eq!(
        session_url("019aa123-abcd-7000-8000-123456789abc").unwrap(),
        "codex://threads/019aa123-abcd-7000-8000-123456789abc"
    );
    for id in [
        "",
        "-latest",
        "id?target=other",
        "../thread",
        "id#fragment",
        "id\";exit",
        "id\n",
    ] {
        assert!(session_url(id).is_err());
    }
}

#[test]
fn powershell_values_are_single_literal_arguments() {
    assert_eq!(
        ps_literal("C:\\folder's\\file.exe"),
        "'C:\\folder''s\\file.exe'"
    );
    assert_eq!(ps_literal("$(not-a-command)"), "'$(not-a-command)'");
}

#[test]
fn empty_discovery_is_absent_but_invalid_or_partial_output_is_an_error() {
    assert!(parse_installations("codex", serde_json::json!([]))
        .unwrap()
        .is_empty());
    for invalid in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!([{}]),
        serde_json::json!([{"package": "OpenAI.Codex"}]),
    ] {
        assert!(parse_installations("codex", invalid).is_err());
    }
}

#[cfg(windows)]
#[tokio::test]
async fn cold_powershell_probe_can_complete_after_the_old_five_second_limit() {
    let started = std::time::Instant::now();
    let value = powershell("Start-Sleep -Milliseconds 5250; '[]'", DISCOVERY_BUDGET)
        .await
        .unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(5250));
    assert!(parse_installations("codex", value).unwrap().is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_timeout_and_failed_query_never_become_not_installed() {
    let error = powershell(
        "Start-Sleep -Seconds 30; '[]'",
        std::time::Duration::from_millis(300),
    )
    .await
    .unwrap_err();
    assert!(error.contains("超时"), "{error}");
    assert!(
        powershell("throw 'synthetic query failure'", DISCOVERY_BUDGET)
            .await
            .is_err()
    );
}

#[cfg(windows)]
#[tokio::test]
async fn real_registered_codex_query_returns_verified_entries_or_explicit_absence() {
    let entries = discover("codex").await.unwrap();
    for entry in &entries {
        entry.validate("codex").unwrap();
        assert!(std::path::Path::new(&entry.executable).is_file());
    }
    // An empty runner only covers absence; report real installed-tool coverage
    // separately instead of treating this test as evidence of installation.
    eprintln!("Registered Codex installations observed: {}", entries.len());
}

#[test]
fn workbuddy_user_install_is_identified_by_the_signed_launcher() {
    let mut item = Installation {
        root: r"C:\Users\Example\AppData\Local\Programs\WorkBuddy".to_owned(),
        executable: r"C:\Users\Example\AppData\Local\Programs\WorkBuddy\WorkBuddy.exe".to_owned(),
        relative: "WorkBuddy.exe".into(),
        window_executable: None,
        version: "5.13.1.0".into(),
        publisher: "Tencent Technology (Shenzhen) Company Limited".into(),
        package: None,
        family: None,
        app_id: None,
        protocol: false,
    };
    assert!(item.validate("workbuddy").is_ok());
    assert_eq!(item.window_image(), item.executable);
    let image = format!(r"{}\versions\5.13.1\WorkBuddy-app.exe", item.root);
    item.window_executable = Some(image.clone());
    assert!(item.validate("workbuddy").is_ok());
    assert_eq!(item.window_image(), image);
    for other in [
        image.replace("5.13.1", "5.13.2"),
        image.replace("Example", "Other"),
        image.replace("-app", "-other"),
    ] {
        let mut invalid = item.clone();
        invalid.window_executable = Some(other);
        assert!(invalid.validate("workbuddy").is_err());
    }
    let mut codex = installed();
    codex.window_executable = Some(image);
    assert!(codex.validate("codex").is_err());
    assert!(WORKBUDDY_DISCOVERY.contains("$windowSignature.Status"));
    assert!(WORKBUDDY_DISCOVERY.contains("$v.ProductVersion -ne $version"));
    assert!(item.validate("claude-desktop").is_err());
    assert!(WORKBUDDY_DISCOVERY.contains("DisplayIcon"));
    assert!(WORKBUDDY_DISCOVERY.contains("Get-AuthenticodeSignature"));
    assert!(!WORKBUDDY_DISCOVERY.contains("Start-Process"));
    item.publisher.push_str(" Other");
    assert!(item.validate("workbuddy").is_err());
    item.publisher = "Tencent Technology (Shenzhen) Company Limited".into();
    item.version = "5.13.1+".into();
    assert!(item.validate("workbuddy").is_err());
    item.version = "5.13.1".into();
    item.app_id = Some("App".into());
    assert!(item.validate("workbuddy").is_err());
}

#[test]
fn registered_codex_survives_missing_entry_without_enabling_launch() {
    let name = "OpenAI.Codex_26.1027.3384.0_x64__2p2nqsd0c76g0";
    let root = format!(r"D:\WindowsApps\{name}");
    let manifest = r#"<Package xmlns="urn:test">
      <Identity Name="OpenAI.Codex" Publisher="CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B" Version="26.1027.3384.0" ProcessorArchitecture="x64"/>
      <Applications><Application Id="App" Executable="app\Codex.exe">
      <Extensions><Protocol Name="codex"/></Extensions></Application>
      <Application Id="Command" Executable="app\resources\codex.exe"/></Applications>
    </Package>"#;
    let registration = CodexRegistration::from_package(name, root.clone()).unwrap();
    assert_eq!(registration.version, "26.1027.3384.0");
    assert!(registration.entry.is_none());
    let entry = registration.manifest_entry(manifest).unwrap();
    assert_eq!(entry.executable, format!(r"{root}\app\Codex.exe"));
    assert!(entry.protocol);
    assert!(registration
        .manifest_entry(&manifest.replace("Codex.exe", "ChatGPT.exe"))
        .is_ok());
    for invalid in [
        manifest.replace("50BDFD77", "40BDFD77"),
        manifest.replace("3384", "3385"),
        manifest.replace("x64", "arm64"),
        manifest.replace("OpenAI.Codex", "OpenAI.ChatGPT"),
        manifest.replace("Id=\"App\"", "Id=\"Other\""),
        manifest.replace("app\\Codex.exe", "app\\resources\\codex.exe"),
        manifest.replace(
            "</Applications>",
            r#"<Application Id="App" Executable="app\Codex.exe"/></Applications>"#,
        ),
    ] {
        assert!(registration.manifest_entry(&invalid).is_err());
    }
    assert!(
        CodexRegistration::from_package(&name.replace("2p2nqsd0c76g0", "other"), root.clone())
            .is_err()
    );
    assert!(CodexRegistration::from_package(name, format!(r"{root}\..\other")).is_err());
    assert!(registration
        .confirm(Some(&root), Some(version_number("26.1027.3384.0").unwrap()))
        .is_ok());
    assert!(registration.confirm(Some(&root), None).is_err());
    assert!(registration.confirm(None, Some(1)).is_err());
    assert!(registration.confirm(Some(&root), Some(1)).is_err());
}
