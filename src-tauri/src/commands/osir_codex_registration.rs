//! Registration belongs to the current Windows user. A missing GUI file or
//! unreadable manifest must not turn a registered package into a fresh install.
use super::{version_number, Installation, CODEX_PACKAGE, CODEX_PUBLISHER, PACKAGE_FAMILY};

const INVALID: &str = "无法确认 Codex 安装信息，请重新检测或在 Microsoft Store 中修复";
pub(super) const CHANGED: &str = "Codex 安装状态已变化，请重新检测";

pub(crate) struct CodexRegistration {
    pub root: String,
    pub version: String,
    pub entry: Option<Installation>,
    architecture: String,
}

impl CodexRegistration {
    pub(super) fn from_package(full_name: &str, root: String) -> Result<Self, String> {
        let parts = full_name.split('_').collect::<Vec<_>>();
        if parts.len() != 5
            || parts[0] != CODEX_PACKAGE
            || !matches!(parts[2], "x64" | "arm64" | "x86")
            || !parts[3].is_empty()
            || !PACKAGE_FAMILY.ends_with(&format!("_{}", parts[4]))
            || !root.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            || root.as_bytes().get(1..3) != Some(b":\\")
            || root.chars().any(char::is_control)
            || root[3..]
                .split('\\')
                .any(|part| matches!(part, "" | "." | "..") || part.contains(['/', ':']))
            || !root
                .rsplit('\\')
                .next()
                .is_some_and(|dir| dir.eq_ignore_ascii_case(full_name))
        {
            return Err(INVALID.into());
        }
        version_number(parts[1])?;
        Ok(Self {
            root,
            version: parts[1].into(),
            architecture: parts[2].into(),
            entry: None,
        })
    }

    pub(crate) fn confirm(&self, target: Option<&str>, build: Option<u64>) -> Result<(), String> {
        if !target.is_some_and(|path| super::same_path(path, &self.root))
            || build != Some(version_number(&self.version)?)
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    pub(super) fn manifest_entry(&self, xml: &str) -> Result<Installation, String> {
        crate::services::osir::windows_codex_package::parse_msix_identity(
            xml,
            &self.version,
            &self.architecture,
        )?;
        let document = roxmltree::Document::parse(xml).map_err(|_| INVALID)?;
        let mut apps = document
            .root_element()
            .children()
            .filter(|node| node.has_tag_name("Applications"))
            .flat_map(|node| node.children())
            .filter(|node| node.has_tag_name("Application") && node.attribute("Id") == Some("App"));
        let app = apps.next().ok_or(INVALID)?;
        if apps.next().is_some() {
            return Err(INVALID.into());
        }
        let relative = app
            .attribute("Executable")
            .ok_or(INVALID)?
            .replace('/', "\\");
        let entry = Installation {
            root: self.root.clone(),
            executable: format!(r"{}\{}", self.root, relative),
            relative,
            version: self.version.clone(),
            app_id: Some("App".into()),
            family: Some(PACKAGE_FAMILY.into()),
            package: Some(CODEX_PACKAGE.into()),
            publisher: CODEX_PUBLISHER.into(),
            protocol: app.descendants().any(|node| {
                node.has_tag_name("Protocol") && node.attribute("Name") == Some("codex")
            }),
            window_executable: None,
        };
        entry.validate("codex")?;
        Ok(entry)
    }
}

#[cfg(windows)]
fn native_registration() -> Result<Option<CodexRegistration>, String> {
    use std::{fs::File, io::Read, path::Path};
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily},
    };
    let family: Vec<u16> = PACKAGE_FAMILY.encode_utf16().chain([0]).collect();
    // The API supplies pointers into this caller-owned buffer. Bound both the
    // number of registered packages and the strings before reading any name.
    let mut names = [std::ptr::null_mut(); 64];
    let mut count = names.len() as u32;
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    let result = unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut length,
            buffer.as_mut_ptr(),
        )
    };
    if result != ERROR_SUCCESS || count as usize > names.len() {
        return Err(INVALID.into());
    }
    let mut registration = None;
    for pointer in &names[..count as usize] {
        let bytes = (*pointer as usize)
            .checked_sub(buffer.as_ptr() as usize)
            .ok_or(INVALID)?;
        let name = buffer.get(bytes / 2..).ok_or(INVALID)?;
        let end = name.iter().position(|&c| c == 0).ok_or(INVALID)?;
        let full_name = String::from_utf16(&name[..end]).map_err(|_| INVALID)?;
        // Skip resource packs and bundles, which have a nonempty resource ID.
        if full_name.split('_').nth(3).is_some_and(|id| !id.is_empty()) {
            continue;
        }
        if registration.is_some() {
            return Err("检测到多个 Codex 注册版本，请在 Microsoft Store 中确认安装".into());
        }
        let mut path = vec![0u16; 32768];
        let mut size = path.len() as u32;
        let result =
            unsafe { GetPackagePathByFullName(name.as_ptr(), &mut size, path.as_mut_ptr()) };
        if result != ERROR_SUCCESS || size < 2 || size as usize > path.len() {
            return Err(INVALID.into());
        }
        let root = String::from_utf16(&path[..size as usize - 1]).map_err(|_| INVALID)?;
        let mut package = CodexRegistration::from_package(&full_name, root)?;
        let mut xml = String::new();
        if File::open(Path::new(&package.root).join("AppxManifest.xml"))
            .and_then(|file| file.take(1_048_577).read_to_string(&mut xml))
            .is_ok()
            && xml.len() <= 1_048_576
        {
            package.entry = package
                .manifest_entry(&xml)
                .ok()
                .filter(|entry| Path::new(&entry.executable).is_file());
        }
        registration = Some(package);
    }
    Ok(registration)
}

#[cfg(windows)]
pub(crate) async fn registered_codex() -> Result<Option<CodexRegistration>, String> {
    let native = tokio::task::spawn_blocking(native_registration)
        .await
        .map_err(|_| INVALID)?;
    // A successful empty current-user query is authoritative, including
    // machines where PowerShell is unavailable.
    if matches!(&native, Ok(None))
        || matches!(&native, Ok(Some(package)) if package.entry.is_some())
    {
        return native;
    }
    // AppX can read manifests on machines that restrict direct WindowsApps
    // access. Never infer an uninstall from a failed or partial second probe.
    let fallback = super::powershell(super::CODEX_DISCOVERY, super::DISCOVERY_BUDGET)
        .await
        .and_then(|json| super::parse_installations("codex", json));
    match fallback {
        Ok(mut entries) if entries.len() == 1 => {
            let entry = entries.remove(0);
            let name = entry.root.rsplit('\\').next().ok_or(INVALID)?;
            let mut package = CodexRegistration::from_package(name, entry.root.clone())?;
            if package.version != entry.version
                || matches!(&native, Ok(Some(current)) if !super::same_path(&current.root, &package.root))
            {
                return Err(CHANGED.into());
            }
            package.entry = Some(entry);
            Ok(Some(package))
        }
        Ok(entries) if !entries.is_empty() => {
            Err("检测到多个 Codex 注册版本，请在 Microsoft Store 中确认安装".into())
        }
        Ok(_) => native,
        Err(error) => match native {
            Ok(Some(package)) => Ok(Some(package)),
            _ => Err(error),
        },
    }
}
