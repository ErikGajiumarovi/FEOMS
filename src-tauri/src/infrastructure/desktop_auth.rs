mod google;
mod loopback;

use crate::application::drive::{AuthStatus, DriveAuth};
use google::{AccessToken, ClientConfig, Google, TokenError};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
};
use tempfile::NamedTempFile;

const CREDENTIAL_FILE: &str = "google-token.json";
const DISCONNECTED: &str = "Подключите Google Диск в FEOMS.";
const RECONNECT: &str =
    "Переподключите Google Диск в FEOMS, чтобы разрешить полный доступ к файлам.";
const CANCELLED: &str = "Подключение к Google Диску отменено.";
const STORE_READ_ERROR: &str = "Не удалось прочитать файл подключения Google Диска.";
const STORE_WRITE_ERROR: &str = "Не удалось сохранить файл подключения Google Диска.";
const STORE_DELETE_ERROR: &str = "Не удалось удалить файл подключения Google Диска.";

pub struct DesktopAuth {
    dir: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    attempt: Option<Arc<AtomicBool>>,
    access: Option<AccessToken>,
    generation: u64,
}

#[derive(Deserialize, Serialize)]
struct Credential {
    client: ClientConfig,
    refresh_token: String,
    #[serde(default)]
    scope: Option<String>,
}

impl Credential {
    fn has_required_scope(&self) -> bool {
        self.has_scope(google::SCOPE)
    }

    fn has_scope(&self, scope: &str) -> bool {
        self.scope
            .as_deref()
            .is_some_and(|granted| granted.split_ascii_whitespace().any(|value| value == scope))
    }
}

impl DesktopAuth {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, String> {
        self.state
            .lock()
            .map_err(|_| "Не удалось прочитать состояние подключения Google Диска.".into())
    }

    fn config(&self) -> Result<ClientConfig, &'static str> {
        let path = std::env::var_os("FEOMS_GOOGLE_CLIENT_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.dir.join("google-client.json"));
        ClientConfig::read(&path)
    }

    fn credential_path(&self) -> PathBuf {
        self.dir.join(CREDENTIAL_FILE)
    }

    fn status_for(&self, credential: Option<&Credential>) -> AuthStatus {
        let connected = credential.is_some_and(Credential::has_required_scope);
        AuthStatus {
            configured: credential.is_some() || self.config().is_ok(),
            connected,
            needs_reconnect: credential.is_some() && !connected,
        }
    }

    fn finish_connect(
        &self,
        client: ClientConfig,
        attempt: &AtomicBool,
    ) -> Result<AuthStatus, String> {
        let callback = loopback::Callback::bind()?;
        let redirect_uri = callback.redirect_uri();
        let grant = google::Authorization::new(&client, &redirect_uri);

        if attempt.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        open::that_detached(grant.url.as_str())
            .map_err(|_| "Не удалось открыть системный браузер для подключения Google Диска.")?;
        let code = callback.wait(&grant.state, attempt)?;
        drop(callback);

        // Serialize the exchange and credential write with disconnect and refresh.
        // A cancellation during browser consent must never restore the connection.
        let mut state = self.lock()?;
        if attempt.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        let path = self.credential_path();
        let google = Google::new()?;
        let response = google
            .exchange(&client, &redirect_uri, &code, &grant.verifier)
            .map_err(TokenError::message)?;
        let scope = response.scope.clone();
        let (access, refresh_token) = response.into_tokens(true).map_err(TokenError::message)?;
        let refresh_token = refresh_token.ok_or(
            "Google не выдал доступ для работы без повторного входа. Подключите Google Диск снова.",
        )?;
        let credential = Credential {
            client,
            refresh_token,
            scope,
        };
        if let Err(error) = write_credential(&path, &credential) {
            // Preserve the existing grant if saving its replacement fails.
            if matches!(read_credential(&path), Ok(None)) {
                let _ = google.revoke(&credential.refresh_token);
            }
            return Err(error.into());
        }
        state.access = Some(access);
        state.generation = state.generation.wrapping_add(1);
        Ok(self.status_for(Some(&credential)))
    }
}

impl DriveAuth for DesktopAuth {
    fn status(&self) -> Result<AuthStatus, String> {
        let _state = self.lock()?;
        let credential = read_credential(&self.credential_path())?;
        Ok(self.status_for(credential.as_ref()))
    }

    fn connect(&self) -> Result<AuthStatus, String> {
        let (client, attempt) = {
            let mut state = self.lock()?;
            let credential = read_credential(&self.credential_path())?;
            let legacy_client = match credential {
                Some(credential)
                    if credential.has_required_scope()
                        && credential.has_scope(google::PERSONAL_SCOPE) =>
                {
                    return Ok(self.status_for(Some(&credential)));
                }
                Some(credential) => Some(credential.client),
                None => None,
            };
            if state.attempt.is_some() {
                return Err(
                    "Подключение к Google Диску уже ожидает подтверждения в браузере.".into(),
                );
            }
            let client = match self.config() {
                Ok(client) => client,
                Err(err) => legacy_client.ok_or(err)?,
            };
            let attempt = Arc::new(AtomicBool::new(false));
            state.attempt = Some(attempt.clone());
            (client, attempt)
        };

        let result = self.finish_connect(client, &attempt);
        let mut state = self.lock()?;
        if state
            .attempt
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &attempt))
        {
            state.attempt = None;
        }
        result
    }

    fn disconnect(&self) -> Result<AuthStatus, String> {
        let mut state = self.lock()?;
        if let Some(attempt) = state.attempt.take() {
            attempt.store(true, Ordering::Release);
        }
        state.access = None;
        state.generation = state.generation.wrapping_add(1);
        let path = self.credential_path();
        if let Some(credential) = read_credential(&path)? {
            Google::new()?.revoke(&credential.refresh_token)?;
            delete_credential(&path)?;
        }
        Ok(self.status_for(None))
    }

    fn token(&self) -> Result<String, String> {
        let (generation, mut credential) = {
            let mut state = self.lock()?;
            let credential = read_credential(&self.credential_path())?.ok_or(DISCONNECTED)?;
            if !credential.has_required_scope() {
                state.access = None;
                return Err(RECONNECT.into());
            }
            if let Some(access) = state.access.as_ref().filter(|access| access.is_fresh()) {
                return Ok(access.value.clone());
            }
            state.access = None;
            (state.generation, credential)
        };

        // Never hold `self.state` across blocking network I/O so `status()` and
        // `invalidate()` remain instantaneous even when offline.
        let refresh_result = Google::new()?.refresh(&credential.client, &credential.refresh_token);

        let mut state = self.lock()?;
        if state.generation != generation {
            return Err(DISCONNECTED.into());
        }
        let path = self.credential_path();
        let response = match refresh_result {
            Ok(response) => response,
            Err(TokenError::InvalidGrant) => {
                delete_credential(&path)?;
                return Err(TokenError::InvalidGrant.message().into());
            }
            Err(error) => return Err(error.message().into()),
        };
        let updated_scope = response.scope.clone();
        let (access, refresh_token) = match response.into_tokens(false) {
            Ok(tokens) => tokens,
            Err(TokenError::MissingScope) => {
                credential.scope = None;
                write_credential(&path, &credential)?;
                return Err(RECONNECT.into());
            }
            Err(error) => return Err(error.message().into()),
        };
        let mut changed = false;
        if let Some(token) = refresh_token.filter(|token| token != &credential.refresh_token) {
            credential.refresh_token = token;
            changed = true;
        }
        if let Some(scope) = updated_scope.filter(|scope| Some(scope) != credential.scope.as_ref())
        {
            credential.scope = Some(scope);
            changed = true;
        }
        if changed {
            write_credential(&path, &credential)?;
        }
        let value = access.value.clone();
        state.access = Some(access);
        Ok(value)
    }

    fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.access = None;
        }
    }

    fn personal_scope(&self) -> Result<bool, String> {
        let _state = self.lock()?;
        Ok(
            read_credential(&self.credential_path())?.is_some_and(|credential| {
                credential.has_required_scope() && credential.has_scope(google::PERSONAL_SCOPE)
            }),
        )
    }
}

fn read_credential(path: &Path) -> Result<Option<Credential>, &'static str> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Err(STORE_READ_ERROR),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(STORE_READ_ERROR),
    }
    let secret = fs::read_to_string(path).map_err(|_| STORE_READ_ERROR)?;
    serde_json::from_str(&secret)
        .map(Some)
        .map_err(|_| STORE_READ_ERROR)
}

fn write_credential(path: &Path, credential: &Credential) -> Result<(), &'static str> {
    let parent = path.parent().ok_or(STORE_WRITE_ERROR)?;
    create_private_dir(parent).map_err(|_| STORE_WRITE_ERROR)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => return Err(STORE_WRITE_ERROR),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(STORE_WRITE_ERROR),
    }
    let secret = serde_json::to_vec(credential).map_err(|_| STORE_WRITE_ERROR)?;
    let mut temp = NamedTempFile::new_in(parent).map_err(|_| STORE_WRITE_ERROR)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| STORE_WRITE_ERROR)?;
    }
    temp.as_file_mut()
        .write_all(&secret)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| STORE_WRITE_ERROR)?;
    temp.persist(path).map_err(|_| STORE_WRITE_ERROR)?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn delete_credential(path: &Path) -> Result<(), &'static str> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(STORE_DELETE_ERROR),
    }
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_credentials_need_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIAL_FILE);
        fs::write(
            &path,
            r#"{"client":{"client_id":"fixture.apps.googleusercontent.com"},"refresh_token":"legacy-fixture"}"#,
        )
        .unwrap();

        let auth = DesktopAuth::new(dir.path().to_path_buf());
        let credential = read_credential(&path).unwrap().unwrap();
        assert_eq!(credential.scope, None);
        assert_eq!(credential.refresh_token, "legacy-fixture");
        let reconnect = AuthStatus {
            configured: true,
            connected: false,
            needs_reconnect: true,
        };
        assert_eq!(auth.status().unwrap(), reconnect);

        let mut credential = credential;
        credential.scope = Some("https://www.googleapis.com/auth/drive.readonly".into());
        write_credential(&path, &credential).unwrap();
        assert_eq!(auth.status().unwrap(), reconnect);
    }

    #[test]
    fn persists_refresh_token_and_required_scope_in_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIAL_FILE);
        assert!(read_credential(&path).unwrap().is_none());

        let client = serde_json::from_str(
            r#"{"client_id":"fixture.apps.googleusercontent.com","client_secret":"client-fixture"}"#,
        )
        .unwrap();
        let mut credential = Credential {
            client,
            refresh_token: "refresh-fixture".into(),
            scope: Some(google::SCOPE.into()),
        };
        write_credential(&path, &credential).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let restored = read_credential(&path).unwrap().unwrap();
        assert_eq!(restored.refresh_token, "refresh-fixture");
        assert!(restored.has_required_scope());
        let payload: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            payload["client"]["client_id"],
            "fixture.apps.googleusercontent.com"
        );
        assert_eq!(payload["scope"], "https://www.googleapis.com/auth/drive");
        assert!(payload.get("access_token").is_none());

        credential.refresh_token = "rotated-fixture".into();
        write_credential(&path, &credential).unwrap();
        assert_eq!(
            read_credential(&path).unwrap().unwrap().refresh_token,
            "rotated-fixture"
        );
        delete_credential(&path).unwrap();
        assert!(read_credential(&path).unwrap().is_none());
        delete_credential(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_credential_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside.json");
        fs::write(&target, "{}").unwrap();
        let link = dir.path().join(CREDENTIAL_FILE);
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(read_credential(&link).is_err());
        let client = serde_json::from_str(
            r#"{"client_id":"fixture.apps.googleusercontent.com","client_secret":"client-fixture"}"#,
        )
        .unwrap();
        let credential = Credential {
            client,
            refresh_token: "refresh-fixture".into(),
            scope: Some(google::SCOPE.into()),
        };
        assert!(write_credential(&link, &credential).is_err());
    }
}
