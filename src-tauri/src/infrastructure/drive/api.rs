use super::check_cancel;
use crate::application::drive::DriveAuth;
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::{HeaderValue, AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, LOCATION, RANGE},
    redirect::Policy,
    StatusCode, Url,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    ops::ControlFlow,
    sync::atomic::AtomicBool,
    time::Duration,
};

pub(super) const ENDPOINT: &str = "https://www.googleapis.com/drive/v3";
pub(super) const UPLOAD_ENDPOINT: &str = "https://www.googleapis.com/upload/drive/v3";
pub(super) const WRITABLE_NAME: &str = "FEOMS";
const FOLDER: &str = "application/vnd.google-apps.folder";
const FILE_FIELDS: &str =
    "id,name,mimeType,trashed,driveId,size,md5Checksum,headRevisionId,version,parents,capabilities(canDownload,canAddChildren)";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const MEDIA_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const DOWNLOAD_CHUNK_SIZE: u64 = 1024 * 1024;
const UPLOAD_CHUNK_SIZE: usize = 8 * 1024 * 1024;
const UPLOAD_RECOVERIES: usize = 3;
const METADATA_LIMIT: u64 = 8 * 1024 * 1024;
const ERROR_LIMIT: u64 = 32 * 1024;

pub(super) struct DriveApi<'a> {
    client: Client,
    endpoint: &'a str,
    upload_endpoint: &'a str,
    auth: &'a dyn DriveAuth,
    authorization: RefCell<HeaderValue>,
    account_id: String,
    account_verified: Cell<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct DriveFile {
    pub(super) id: String,
    pub(super) name: String,
    mime_type: String,
    #[serde(default)]
    pub(super) trashed: bool,
    drive_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_parents")]
    pub(super) parents: Option<Vec<String>>,
    pub(super) size: Option<String>,
    pub(super) md5_checksum: Option<String>,
    pub(super) head_revision_id: Option<String>,
    pub(super) version: Option<String>,
    #[serde(default)]
    pub(super) capabilities: Capabilities,
}

fn deserialize_parents<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    let mut parents = Option::<Vec<String>>::deserialize(deserializer)?;
    if let Some(ids) = &mut parents {
        ids.sort_unstable();
        ids.dedup();
    }
    Ok(parents)
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Capabilities {
    pub(super) can_download: Option<bool>,
    pub(super) can_add_children: Option<bool>,
}

impl DriveFile {
    pub(super) fn is_folder(&self) -> bool {
        self.mime_type == FOLDER
    }

    pub(super) fn is_writable_folder(&self) -> bool {
        self.is_folder() && !self.trashed && self.capabilities.can_add_children == Some(true)
    }

    pub(super) fn is_audio(&self) -> bool {
        if self.mime_type.starts_with("application/vnd.google-apps.")
            || matches!(self.mime_type.as_str(), "audio/mpegurl" | "audio/x-mpegurl")
        {
            return false;
        }
        if self.mime_type.starts_with("audio/") {
            return true;
        }
        self.name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "aac"
                    | "ac3"
                    | "aif"
                    | "aiff"
                    | "alac"
                    | "amr"
                    | "ape"
                    | "au"
                    | "dff"
                    | "dsf"
                    | "dts"
                    | "eac3"
                    | "flac"
                    | "m4a"
                    | "m4b"
                    | "mka"
                    | "mp2"
                    | "mp3"
                    | "mpc"
                    | "oga"
                    | "ogg"
                    | "opus"
                    | "wav"
                    | "weba"
                    | "wma"
                    | "wv"
            )
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilePage {
    #[serde(default)]
    files: Vec<DriveFile>,
    #[serde(default)]
    incomplete_search: bool,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DriveChange {
    pub(super) file_id: Option<String>,
    #[serde(default)]
    pub(super) removed: bool,
    pub(super) file: Option<ChangedFile>,
}

#[derive(Deserialize)]
pub(super) struct ChangedFile {
    pub(super) id: Option<String>,
    pub(super) parents: Option<Vec<String>>,
    #[serde(rename = "trashed")]
    _trashed: Option<bool>,
    #[serde(rename = "mimeType")]
    _mime_type: Option<String>,
}

impl<'a> DriveApi<'a> {
    pub(super) fn new(
        endpoint: &'a str,
        upload_endpoint: &'a str,
        auth: &'a dyn DriveAuth,
    ) -> Result<Self, String> {
        let authorization = Self::authorization(auth)?;
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(REQUEST_TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|_| "Не удалось запустить клиент Google Drive.".to_owned())?;
        let mut api = Self {
            client,
            endpoint,
            upload_endpoint,
            auth,
            authorization: RefCell::new(authorization),
            account_id: String::new(),
            account_verified: Cell::new(true),
        };
        let mut response = api.account_response()?;
        if response.status() == StatusCode::UNAUTHORIZED {
            auth.invalidate();
            *api.authorization.borrow_mut() = Self::authorization(auth)?;
            response = api.account_response()?;
        }
        api.account_id = Self::read_account(response)?;
        Ok(api)
    }

    fn authorization(auth: &dyn DriveAuth) -> Result<HeaderValue, String> {
        let token = auth.token()?;
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("Некорректный токен доступа Google Drive.".into());
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "Некорректный токен доступа Google Drive.".to_owned())?;
        authorization.set_sensitive(true);
        Ok(authorization)
    }
    pub(super) fn account(&self) -> &str {
        &self.account_id
    }

    pub(super) fn account_key(&self) -> String {
        crate::application::user_sync::digest(self.account().as_bytes())
    }

    fn account_response(&self) -> Result<Response, String> {
        self.send(self.get("about", &[("fields", "user(permissionId)")]))
    }

    fn refresh(&self) -> Result<(), String> {
        self.account_verified.set(false);
        self.auth.invalidate();
        *self.authorization.borrow_mut() = Self::authorization(self.auth)?;
        if Self::read_account(self.account_response()?)? != self.account_id {
            return Err("Аккаунт Google изменился во время передачи файлов.".into());
        }
        self.account_verified.set(true);
        Ok(())
    }

    fn check_account(&self) -> Result<(), String> {
        if !self.account_verified.get() {
            return Err("Не удалось подтвердить исходный аккаунт Google Drive.".into());
        }
        Ok(())
    }

    fn read_account(response: Response) -> Result<String, String> {
        #[derive(Deserialize)]
        struct About {
            user: User,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct User {
            permission_id: String,
        }

        let about: About = Self::decode(response)?;
        if about.user.permission_id.trim().is_empty() {
            return Err("Google Drive не вернул идентификатор аккаунта.".into());
        }
        Ok(about.user.permission_id)
    }

    pub(super) fn folder(&self, id: &str) -> Result<DriveFile, String> {
        let folder = self.file(id)?;
        if !folder.is_folder() || folder.trashed {
            return Err("Выберите доступную папку Google Drive.".into());
        }
        Ok(folder)
    }

    pub(super) fn file(&self, id: &str) -> Result<DriveFile, String> {
        self.find_file(id)?
            .ok_or_else(|| "Файл или папка не найдены в подключённом Google Drive.".into())
    }

    pub(super) fn find_file(&self, id: &str) -> Result<Option<DriveFile>, String> {
        validate_id(id)?;
        let path = format!("files/{id}");
        let query = [("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        let response = self.request(|| self.get(&path, &query))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let file: DriveFile = Self::decode(response)?;
        validate_id(&file.id)?;
        if file.id != id && id != "root" {
            return Err("Google Drive вернул другой идентификатор файла.".into());
        }
        Ok(Some(file))
    }

    pub(super) fn children(
        &self,
        parent: &DriveFile,
        folders_only: bool,
        cancel: &AtomicBool,
        visit: impl FnMut(DriveFile) -> Result<ControlFlow<()>, String>,
    ) -> Result<(), String> {
        validate_id(&parent.id)?;
        let mut query = format!("'{}' in parents and trashed = false", parent.id);
        if folders_only {
            query.push_str(&format!(" and mimeType = '{FOLDER}'"));
        }
        self.list_files(&query, parent.drive_id.as_deref(), cancel, visit)
    }

    pub(super) fn find_writable_folders(
        &self,
        cancel: &AtomicBool,
    ) -> Result<Vec<DriveFile>, String> {
        let query = format!(
            "'root' in parents and trashed = false and mimeType = '{FOLDER}' and name = '{WRITABLE_NAME}'"
        );
        let mut folders = Vec::new();
        self.list_files(&query, None, cancel, |file| {
            if file.is_writable_folder() && file.name == WRITABLE_NAME {
                folders.push(file);
            }
            Ok(ControlFlow::Continue(()))
        })?;
        Ok(folders)
    }

    fn list_files(
        &self,
        query: &str,
        drive_id: Option<&str>,
        cancel: &AtomicBool,
        mut visit: impl FnMut(DriveFile) -> Result<ControlFlow<()>, String>,
    ) -> Result<(), String> {
        let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
        let corpus = if drive_id.is_some() { "drive" } else { "user" };
        let mut params = vec![
            ("q", query),
            ("fields", fields.as_str()),
            ("pageSize", "100"),
            ("spaces", "drive"),
            ("corpora", corpus),
            ("includeItemsFromAllDrives", "true"),
            ("supportsAllDrives", "true"),
        ];
        if let Some(drive_id) = drive_id {
            validate_id(drive_id)?;
            params.push(("driveId", drive_id));
        }
        let mut seen = HashSet::new();
        let mut next = None::<String>;
        loop {
            check_cancel(cancel)?;
            let mut page_params = params.clone();
            if let Some(token) = next.as_deref() {
                page_params.push(("pageToken", token));
            }
            let page: FilePage = self.json("files", &page_params)?;
            check_cancel(cancel)?;
            if page.incomplete_search {
                return Err("Google Drive вернул неполный список файлов. Повторите запрос.".into());
            }
            for file in page.files {
                validate_id(&file.id)?;
                if visit(file)?.is_break() {
                    return Ok(());
                }
            }
            let Some(token) = page.next_page_token.filter(|token| !token.is_empty()) else {
                return Ok(());
            };
            if !seen.insert(token.clone()) {
                return Err("Google Drive повторил страницу списка файлов.".into());
            }
            next = Some(token);
        }
    }

    pub(super) fn start_page_token(&self, folder: &DriveFile) -> Result<String, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct StartPage {
            start_page_token: String,
        }

        let mut params = vec![("supportsAllDrives", "true")];
        if let Some(drive_id) = &folder.drive_id {
            validate_id(drive_id)?;
            params.push(("driveId", drive_id));
        }
        let page: StartPage = self.json("changes/startPageToken", &params)?;
        if page.start_page_token.is_empty() {
            return Err("Google Drive не вернул курсор изменений.".into());
        }
        Ok(page.start_page_token)
    }

    pub(super) fn changes_since(
        &self,
        folder: &DriveFile,
        cursor: &str,
        cancel: &AtomicBool,
        mut visit: impl FnMut(&DriveChange) -> bool,
    ) -> Result<Option<String>, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Changes {
            #[serde(default)]
            changes: Vec<DriveChange>,
            next_page_token: Option<String>,
            new_start_page_token: Option<String>,
        }

        let mut params = vec![
            ("spaces", "drive"),
            ("includeRemoved", "true"),
            ("includeItemsFromAllDrives", "true"),
            ("supportsAllDrives", "true"),
            ("fields", "nextPageToken,newStartPageToken,changes(fileId,removed,file(id,name,mimeType,trashed,parents))"),
        ];
        if let Some(drive_id) = &folder.drive_id {
            validate_id(drive_id)?;
            params.push(("driveId", drive_id));
        }
        let mut seen = HashSet::new();
        let mut token = cursor.to_owned();
        loop {
            check_cancel(cancel)?;
            if !seen.insert(token.clone()) {
                return Err("Google Drive повторил страницу изменений.".into());
            }
            let mut page_params = params.clone();
            page_params.push(("pageToken", &token));
            let response = self.request(|| self.get("changes", &page_params))?;
            check_cancel(cancel)?;
            if matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::GONE
            ) {
                return Ok(None);
            }
            let changes: Changes = Self::decode(response)?;
            check_cancel(cancel)?;
            if !changes.changes.iter().all(&mut visit) {
                return Ok(None);
            }
            match changes.next_page_token.filter(|token| !token.is_empty()) {
                Some(next) => token = next,
                None => {
                    return Ok(changes
                        .new_start_page_token
                        .filter(|token| !token.is_empty()))
                }
            }
        }
    }

    pub(super) fn generate_id(&self) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Ids {
            ids: Vec<String>,
        }

        let ids: Ids = self.json("files/generateIds", &[("count", "1"), ("space", "drive")])?;
        let [id]: [String; 1] = ids
            .ids
            .try_into()
            .map_err(|_| "Google Drive не вернул новый идентификатор файла.")?;
        validate_id(&id)?;
        Ok(id)
    }

    pub(super) fn create_folder(&self, id: &str) -> Result<DriveFile, String> {
        let url = format!("{}/files", self.endpoint);
        let body =
            json!({"id": id, "name": WRITABLE_NAME, "mimeType": FOLDER, "parents": ["root"]});
        let result = self
            .request(|| {
                self.client
                    .post(&url)
                    .query(&[("supportsAllDrives", "true"), ("fields", FILE_FIELDS)])
                    .json(&body)
            })
            .and_then(Self::decode::<DriveFile>);
        match result {
            Ok(file) if file.id == id => Ok(file),
            Ok(_) => Err("Google Drive вернул другой идентификатор папки.".into()),
            Err(error) => self.find_file(id)?.ok_or(error),
        }
    }

    pub(super) fn upload(
        &self,
        file: Upload<'_>,
        mut input: File,
        reconcile: bool,
        cancel: &AtomicBool,
    ) -> Result<DriveFile, String> {
        check_cancel(cancel)?;
        self.check_account()?;
        validate_id(file.id)?;
        let mut upload = Resumable {
            api: self,
            file,
            cancel,
            refreshed: false,
        };
        if reconcile {
            if let Some(file) = upload.committed()? {
                return Ok(file);
            }
        }
        upload.send(&mut input)
    }

    pub(super) fn media(
        &self,
        id: &str,
        start: u64,
        end: u64,
        size: u64,
    ) -> Result<(Response, Option<u64>), String> {
        validate_id(id)?;
        let path = format!("files/{id}");
        let query = [("alt", "media"), ("supportsAllDrives", "true")];
        let range = format!("bytes={start}-{end}");
        let response = self.request(|| {
            let request = self.get(&path, &query).timeout(MEDIA_TIMEOUT);
            if size == 0 {
                request
            } else {
                request.header(RANGE, &range)
            }
        })?;
        match response.status() {
            StatusCode::OK => Ok((response, None)),
            StatusCode::PARTIAL_CONTENT => {
                let mut ranges = response.headers().get_all(CONTENT_RANGE).into_iter();
                let (actual_start, actual_end, total) = ranges
                    .next()
                    .and_then(content_range)
                    .ok_or("Google Drive вернул неверный диапазон аудиофайла.")?;
                if ranges.next().is_some()
                    || actual_start != start
                    || actual_end < actual_start
                    || actual_end > end
                    || actual_end >= total
                    || total != size
                {
                    return Err("Google Drive вернул неверный диапазон аудиофайла.".into());
                }
                Ok((response, Some(actual_end - actual_start + 1)))
            }
            _ => Err(response_error(response)),
        }
    }

    fn json<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T, String> {
        Self::decode(self.request(|| self.get(path, query))?)
    }

    fn decode<T: DeserializeOwned>(response: Response) -> Result<T, String> {
        if !matches!(response.status(), StatusCode::OK | StatusCode::CREATED) {
            return Err(response_error(response));
        }
        let mut bytes = Vec::new();
        response
            .take(METADATA_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Не удалось прочитать ответ Google Drive.".to_owned())?;
        if bytes.len() as u64 > METADATA_LIMIT {
            return Err("Ответ Google Drive слишком велик.".into());
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| "Google Drive вернул некорректные данные.".to_owned())
    }

    fn request(&self, build: impl Fn() -> RequestBuilder) -> Result<Response, String> {
        self.check_account()?;
        let response = self.send(build())?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh()?;
            return self.send(build());
        }
        Ok(response)
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> RequestBuilder {
        self.client
            .get(format!("{}/{path}", self.endpoint))
            .query(query)
    }

    fn send(&self, request: RequestBuilder) -> Result<Response, String> {
        request
            .header(AUTHORIZATION, self.authorization.borrow().clone())
            .send()
            .map_err(|error| {
                if error.is_timeout() {
                    "Google Drive не ответил вовремя."
                } else {
                    "Не удалось подключиться к Google Drive."
                }
                .to_owned()
            })
    }
}

fn content_range(value: &HeaderValue) -> Option<(u64, u64, u64)> {
    let (range, total) = value
        .to_str()
        .ok()?
        .strip_prefix("bytes ")?
        .split_once('/')?;
    let (start, end) = range.split_once('-')?;
    if [start, end, total]
        .iter()
        .any(|digits| !digits.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

pub(super) struct Upload<'a> {
    pub(super) id: &'a str,
    pub(super) parent: &'a str,
    pub(super) name: &'a str,
    pub(super) mime: &'a str,
    pub(super) size: u64,
    pub(super) md5: &'a str,
}

struct Resumable<'a, 'b> {
    api: &'a DriveApi<'b>,
    file: Upload<'a>,
    cancel: &'a AtomicBool,
    refreshed: bool,
}

enum UploadStart {
    Session(Url),
    Committed(DriveFile),
}

impl Resumable<'_, '_> {
    fn send(&mut self, input: &mut File) -> Result<DriveFile, String> {
        let mut session = match self.start()? {
            UploadStart::Session(session) => session,
            UploadStart::Committed(file) => return Ok(file),
        };
        let mut offset = 0;
        let mut recoveries = 0;
        loop {
            check_cancel(self.cancel)?;
            let length = (self.file.size - offset).min(UPLOAD_CHUNK_SIZE as u64) as usize;
            let end = offset + length as u64;
            let body = read_chunk(input, offset, length, self.cancel)?;
            let range = format!("bytes {offset}-{}/{total}", end - 1, total = self.file.size);
            let response = self.put(&session, &range, body);
            let response = match response {
                Ok(response) if !retry_upload(response.status()) => response,
                interrupted => {
                    if interrupted
                        .as_ref()
                        .is_ok_and(|response| response.status() == StatusCode::UNAUTHORIZED)
                    {
                        self.refresh_once()?;
                    }
                    check_cancel(self.cancel)?;
                    if end == self.file.size {
                        if let Some(file) = self.committed()? {
                            return Ok(file);
                        }
                    }
                    recoveries += 1;
                    if recoveries > UPLOAD_RECOVERIES {
                        return Err(match interrupted {
                            Ok(response) => response_error(response),
                            Err(error) => error,
                        });
                    }
                    self.status(&session)?
                }
            };
            match response.status() {
                StatusCode::OK | StatusCode::CREATED => {
                    return self.finished(response);
                }
                StatusCode::PERMANENT_REDIRECT => {
                    let next = received_offset(&response)?;
                    if next < offset || next > end || next >= self.file.size {
                        return Err("Google Drive вернул некорректную позицию загрузки.".into());
                    }
                    if next == offset {
                        recoveries += 1;
                        if recoveries > UPLOAD_RECOVERIES {
                            return Err("Google Drive не подтвердил загрузку аудиофайла.".into());
                        }
                    }
                    offset = next;
                }
                StatusCode::NOT_FOUND | StatusCode::GONE => {
                    check_cancel(self.cancel)?;
                    if let Some(file) = self.committed()? {
                        return Ok(file);
                    }
                    recoveries += 1;
                    if recoveries > UPLOAD_RECOVERIES {
                        return Err(response_error(response));
                    }
                    session = match self.start()? {
                        UploadStart::Session(session) => session,
                        UploadStart::Committed(file) => return Ok(file),
                    };
                    offset = 0;
                }
                _ => return Err(response_error(response)),
            }
        }
    }

    fn start(&mut self) -> Result<UploadStart, String> {
        check_cancel(self.cancel)?;
        let url = format!("{}/files", self.api.upload_endpoint);
        let body =
            json!({"id": self.file.id, "name": self.file.name, "parents": [self.file.parent]});
        let mime = self.file.mime;
        let size = self.file.size;
        let api = self.api;
        let request = || {
            api.client
                .post(&url)
                .query(&[
                    ("uploadType", "resumable"),
                    ("supportsAllDrives", "true"),
                    ("fields", FILE_FIELDS),
                ])
                .json(&body)
                .header(CONTENT_TYPE, "application/json; charset=UTF-8")
                .header("X-Upload-Content-Type", mime)
                .header("X-Upload-Content-Length", size)
        };
        let mut response = self.api.send(request());
        if response
            .as_ref()
            .is_ok_and(|response| response.status() == StatusCode::UNAUTHORIZED)
        {
            self.refresh_once()?;
            check_cancel(self.cancel)?;
            if let Some(file) = self.committed()? {
                return Ok(UploadStart::Committed(file));
            }
            response = self.api.send(request());
        }
        match response {
            Ok(response) if response.status() == StatusCode::OK => {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok());
                session_url(location, self.api.upload_endpoint).map(UploadStart::Session)
            }
            other => {
                check_cancel(self.cancel)?;
                if let Some(file) = self.committed()? {
                    return Ok(UploadStart::Committed(file));
                }
                Err(match other {
                    Ok(response) => response_error(response),
                    Err(error) => error,
                })
            }
        }
    }

    fn put(&self, session: &Url, range: &str, bytes: Vec<u8>) -> Result<Response, String> {
        check_cancel(self.cancel)?;
        self.api.send(
            self.api
                .client
                .put(session.clone())
                .header(CONTENT_TYPE, self.file.mime)
                .header(CONTENT_RANGE, range)
                .timeout(MEDIA_TIMEOUT)
                .body(bytes),
        )
    }

    fn status(&mut self, session: &Url) -> Result<Response, String> {
        let range = format!("bytes */{}", self.file.size);
        let response = self.put(session, &range, Vec::new())?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once()?;
            return self.put(session, &range, Vec::new());
        }
        Ok(response)
    }

    fn refresh_once(&mut self) -> Result<(), String> {
        if self.refreshed {
            return Err(expired_token());
        }
        check_cancel(self.cancel)?;
        self.refreshed = true;
        self.api.refresh()
    }

    fn committed(&mut self) -> Result<Option<DriveFile>, String> {
        let path = format!("files/{}", self.file.id);
        let query = [("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        let mut response = self.api.send(self.api.get(&path, &query))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once()?;
            response = self.api.send(self.api.get(&path, &query))?;
        }
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.validate_file(DriveApi::decode(response)?).map(Some)
    }

    fn finished(&mut self, response: Response) -> Result<DriveFile, String> {
        match DriveApi::decode(response).and_then(|file| self.validate_file(file)) {
            Ok(file) => Ok(file),
            Err(error) => self.committed()?.ok_or(error),
        }
    }

    fn validate_file(&self, file: DriveFile) -> Result<DriveFile, String> {
        if file.id != self.file.id
            || file.trashed
            || !file.is_audio()
            || file.size.as_deref().and_then(|size| size.parse().ok()) != Some(self.file.size)
            || file
                .md5_checksum
                .as_deref()
                .is_some_and(|md5| !md5.eq_ignore_ascii_case(self.file.md5))
            || !file
                .parents
                .as_ref()
                .is_some_and(|parents| parents.iter().any(|id| id == self.file.parent))
        {
            return Err("Google Drive вернул некорректное описание загруженного файла.".into());
        }
        Ok(file)
    }
}

fn retry_upload(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
}

fn read_chunk(
    input: &mut File,
    offset: u64,
    length: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let error = |_| "Не удалось прочитать локальный аудиофайл для загрузки.".to_owned();
    input.seek(SeekFrom::Start(offset)).map_err(error)?;
    let mut bytes = vec![0; length];
    for chunk in bytes.chunks_mut(64 * 1024) {
        check_cancel(cancel)?;
        input.read_exact(chunk).map_err(error)?;
    }
    Ok(bytes)
}

fn received_offset(response: &Response) -> Result<u64, String> {
    let Some(range) = response.headers().get(RANGE) else {
        return Ok(0);
    };
    range
        .to_str()
        .ok()
        .and_then(|range| range.strip_prefix("bytes=0-"))
        .and_then(|last| last.parse::<u64>().ok())
        .and_then(|last| last.checked_add(1))
        .ok_or_else(|| "Google Drive вернул некорректный диапазон загрузки.".into())
}

fn session_url(location: Option<&str>, _endpoint: &str) -> Result<Url, String> {
    let invalid = || "Google Drive вернул недопустимый адрес загрузки.".to_owned();
    let session = Url::parse(location.ok_or_else(invalid)?).map_err(|_| invalid())?;
    #[cfg(test)]
    let trusted = Url::parse(_endpoint).is_ok_and(|endpoint| session.origin() == endpoint.origin());
    #[cfg(not(test))]
    let trusted = session.scheme() == "https"
        && session.port_or_known_default() == Some(443)
        && session
            .host_str()
            .is_some_and(|host| host.ends_with(".googleapis.com"));
    if !trusted
        || !session.username().is_empty()
        || session.password().is_some()
        || session.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(session)
}

fn expired_token() -> String {
    "Срок действия доступа Google Drive истёк. Повторите запрос.".into()
}

pub(super) fn validate_id(id: &str) -> Result<(), String> {
    if !crate::application::drive::valid_file_id(id) {
        return Err("Некорректный идентификатор Google Drive.".into());
    }
    Ok(())
}

fn response_error(response: Response) -> String {
    let status = response.status();
    match status {
        StatusCode::UNAUTHORIZED => expired_token(),
        StatusCode::FORBIDDEN if quota_error(response) => {
            "Достигнут лимит Google Drive. Повторите запрос позже.".into()
        }
        StatusCode::FORBIDDEN => "Google Drive отказал в доступе к файлу или папке.".into(),
        StatusCode::TOO_MANY_REQUESTS => {
            "Достигнут лимит Google Drive. Повторите запрос позже.".into()
        }
        StatusCode::NOT_FOUND => "Файл или папка не найдены в подключённом Google Drive.".into(),
        _ if status.is_redirection() => "Google Drive перенаправил запрос.".into(),
        _ => format!("Ошибка запроса Google Drive (HTTP {}).", status.as_u16()),
    }
}

fn quota_error(response: Response) -> bool {
    let mut body = Vec::new();
    if response.take(ERROR_LIMIT).read_to_end(&mut body).is_err() {
        return false;
    }
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return false;
    };
    data.pointer("/error/errors")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|errors| {
            errors.iter().any(|error| {
                matches!(
                    error.get("reason").and_then(serde_json::Value::as_str),
                    Some(
                        "rateLimitExceeded"
                            | "userRateLimitExceeded"
                            | "dailyLimitExceeded"
                            | "downloadQuotaExceeded"
                            | "quotaExceeded"
                            | "storageQuotaExceeded"
                    )
                )
            })
        })
}
mod personal;
pub(super) use personal::PersonalDrive;
