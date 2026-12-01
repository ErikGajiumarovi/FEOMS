use serde::de::DeserializeOwned;
use tauri::{
    plugin::{Builder, PluginHandle, TauriPlugin},
    Manager, Runtime,
};

#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_drive_native);

pub struct Native<R: Runtime>(PluginHandle<R>);
impl<R: Runtime> Native<R> {
    pub fn call<T: DeserializeOwned>(&self, operation: &str) -> Result<T, String> {
        self.0
            .run_mobile_plugin(operation, ())
            .map_err(|e| e.to_string())
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("drive-native")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let handle = api.register_android_plugin("app.feoms.drive", "DrivePlugin")?;
            #[cfg(target_os = "ios")]
            let handle = api.register_ios_plugin(init_plugin_drive_native)?;
            app.manage(Native(handle));
            Ok(())
        })
        .build()
}

/// Keep redownloadable audio, its index and local agent credentials on this device.
#[cfg(target_os = "ios")]
pub fn exclude_from_backup(dir: &std::path::Path) -> std::io::Result<()> {
    use std::ffi::{c_char, CString};
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn feoms_exclude_from_backup(path: *const c_char) -> bool;
    }
    let path = CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: the Swift function consumes a filesystem path synchronously.
    if unsafe { feoms_exclude_from_backup(path.as_ptr()) } {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "Не удалось настроить хранилище музыки на iOS.",
        ))
    }
}
