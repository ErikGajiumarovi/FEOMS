use std::{fs, io, path::Path};

/// Opt out process-wide because libmpv opens files on its own worker threads.
#[cfg(target_os = "macos")]
pub fn prevent_cloud_downloads() -> io::Result<()> {
    unsafe extern "C" {
        fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32;
    }
    // Values from <sys/resource.h>. They are part of Darwin's public ABI.
    const VFS_MATERIALIZE_DATALESS_FILES: i32 = 3;
    const SCOPE_PROCESS: i32 = 0;
    const MATERIALIZE_OFF: i32 = 1;
    // SAFETY: This API takes three integer constants and no pointers.
    if unsafe {
        setiopolicy_np(
            VFS_MATERIALIZE_DATALESS_FILES,
            SCOPE_PROCESS,
            MATERIALIZE_OFF,
        )
    } == -1
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
pub fn prevent_cloud_downloads() -> io::Result<()> {
    use windows_sys::Wdk::Storage::FileSystem::RtlSetProcessPlaceholderCompatibilityMode;
    const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;
    // SAFETY: the process mode is set using a documented scalar value.
    let previous = unsafe { RtlSetProcessPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS) };
    if previous < 0 {
        return Err(io::Error::other(format!(
            "Windows не раскрыла атрибуты облачных файлов ({previous})."
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn available(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        Ok(metadata.st_flags() & SF_DATALESS == 0)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Ok(metadata.is_dir() || metadata.is_file())
    }
}

#[cfg(windows)]
pub fn available(path: &Path) -> io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, PathBuf, Prefix};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindFirstFileW, GetDriveTypeW, FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_REPARSE_POINT, WIN32_FIND_DATAW,
    };

    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Ok(false);
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if path.is_absolute() => letter,
        _ => return Ok(false),
    };
    let drive_root = [letter as u16, ':' as u16, 92, 0];
    // SAFETY: drive_root contains a NUL-terminated drive letter, colon and backslash.
    let drive_type = unsafe { GetDriveTypeW(drive_root.as_ptr()) };
    if !matches!(
        drive_type,
        DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM | DRIVE_RAMDISK
    ) {
        return Ok(false);
    }
    // FindFirstFile returns the enumeration-only RECALL_ON_OPEN flag without
    // opening the target. Inspect parents before looking inside them.
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part.as_os_str());
        match part {
            Component::Prefix(_) | Component::RootDir => continue,
            Component::Normal(_) => {}
            _ => return Ok(false),
        }
        let mut name: Vec<u16> = current.as_os_str().encode_wide().collect();
        name.push(0);
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: name is NUL terminated and data has the required writable layout.
        let search = unsafe { FindFirstFileW(name.as_ptr(), &mut data) };
        if search == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this handle was just returned by a successful FindFirstFileW.
        unsafe {
            FindClose(search);
        }
        let flags = data.dwFileAttributes;
        let needs_recall = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        // A name-surrogate reparse point (symlink or junction) can redirect the lookup.
        let redirects =
            flags & FILE_ATTRIBUTE_REPARSE_POINT != 0 && data.dwReserved0 & 0x2000_0000 != 0;
        if flags & needs_recall != 0 || redirects {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn canonical_local(path: &Path) -> io::Result<std::path::PathBuf> {
    if !available(path)? {
        return Err(io::Error::other(
            "Этот путь недоступен локально. Сначала сохраните файлы на устройстве.",
        ));
    }
    path.canonicalize()
}

pub struct InstanceLock(fs::File);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // A child between fork and exec may briefly hold the same open file.
        let _ = self.0.unlock();
    }
}

pub fn instance_lock(dir: &Path) -> io::Result<Option<InstanceLock>> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("instance.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(InstanceLock(lock))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_instance_can_write_each_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("one");
        let held = instance_lock(&first).unwrap().unwrap();
        assert!(instance_lock(&first).unwrap().is_none());
        assert!(instance_lock(&tmp.path().join("two")).unwrap().is_some());
        #[cfg(unix)]
        let _inherited_fd = held.0.try_clone().unwrap();
        drop(held);
        assert!(instance_lock(&first).unwrap().is_some());
    }
}
