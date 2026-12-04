use crate::application::drive::{AuthStatus, DriveAuth};
use serde::Deserialize;
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_drive_native::Native;

pub struct MobileAuth(pub AppHandle);

impl MobileAuth {
    fn bridge(&self) -> tauri::State<'_, Native<Wry>> {
        self.0.state()
    }
}

#[derive(Deserialize)]
struct Credential {
    token: String,
}

#[derive(Deserialize)]
struct PersonalStatus {
    #[serde(default)]
    personal_scope: bool,
}

impl DriveAuth for MobileAuth {
    fn status(&self) -> Result<AuthStatus, String> {
        self.bridge().call("status")
    }
    fn connect(&self) -> Result<AuthStatus, String> {
        self.bridge().call("connect")
    }
    fn disconnect(&self) -> Result<AuthStatus, String> {
        self.bridge().call("disconnect")
    }
    fn token(&self) -> Result<String, String> {
        self.bridge().call::<Credential>("token").map(|v| v.token)
    }
    fn invalidate(&self) {
        let _ = self.bridge().call::<serde_json::Value>("invalidate");
    }
    fn personal_scope(&self) -> Result<bool, String> {
        self.bridge()
            .call::<PersonalStatus>("status")
            .map(|status| status.personal_scope)
    }
}
