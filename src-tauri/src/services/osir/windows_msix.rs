//! Keep the completed MSIX readable by Windows until deployment returns.
use std::{fs::File, io, path::Path};
use tempfile::{NamedTempFile, TempPath};

pub(crate) struct StagedMsix {
    // Field order matters: release the no-delete handle before TempPath cleans up.
    reader: File,
    path: TempPath,
}

impl StagedMsix {
    pub(crate) fn seal(temporary: NamedTempFile, expected_len: u64) -> io::Result<Self> {
        // Windows signature verification opens the package with FILE_SHARE_READ.
        // Even an idle NamedTempFile still owns a writable handle (0x80070020).
        let path = temporary.into_temp_path();
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            };
            options
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let reader = options.open(&path)?;
        let metadata = reader.metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        if !metadata.is_file() || expected_len == 0 || metadata.len() != expected_len {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self { reader, path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn reader(&self) -> &File {
        &self.reader
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sample() -> NamedTempFile {
        let mut file = tempfile::Builder::new()
            .prefix("OSIR 测试 ")
            .suffix(".msix")
            .tempfile()
            .unwrap();
        file.write_all(b"sample").unwrap();
        file
    }

    #[test]
    fn failed_length_check_removes_incomplete_msix() {
        for expected in [0, 5, 7] {
            let file = sample();
            let path = file.path().to_owned();
            assert!(StagedMsix::seal(file, expected).is_err());
            assert!(!path.exists());
        }
    }

    #[test]
    fn verification_reads_the_completed_package_and_cleanup_follows_release() {
        let package = StagedMsix::seal(sample(), 6).unwrap();
        let path = package.path().to_owned();
        let mut bytes = Vec::new();
        assert_eq!(io::copy(&mut package.reader(), &mut bytes).unwrap(), 6);
        assert_eq!(bytes, b"sample");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drop(package);
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn signer_can_reopen_msix_while_writes_and_replacement_stay_blocked() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let file = sample();
        let path = file.path().to_owned();
        let open_as_signer = || {
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&path)
        };
        assert_eq!(open_as_signer().unwrap_err().raw_os_error(), Some(32));
        let package = StagedMsix::seal(file, 6).unwrap();
        drop(open_as_signer().unwrap());
        assert!(File::options().write(true).open(&path).is_err());
        assert!(std::fs::remove_file(&path).is_err());
        drop(package);
        assert!(!path.exists());
    }
}
