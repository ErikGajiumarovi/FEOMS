use super::{response_error, validate_id, DriveApi};
use crate::application::user_sync::{ChangesPage, Listing, Remote, RemoteItem, MAX_OBJECT_BYTES};
use reqwest::{header::CONTENT_TYPE, StatusCode};
use serde::Deserialize;
use serde_json::json;
use std::io::Read;
use uuid::Uuid;

const SPACE: &str = "appDataFolder";
const MARKER: &str = "feoms_personal";
const OBJECT: &str = "object";
const PART: &str = "part";

pub(in crate::infrastructure::drive) struct PersonalDrive<'a> {
    api: DriveApi<'a>,
    account: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    #[serde(default)]
    trashed: bool,
    #[serde(default)]
    app_properties: std::collections::HashMap<String, String>,
}

impl PersonalDrive<'_> {
    pub(in crate::infrastructure::drive) fn new(api: DriveApi<'_>) -> PersonalDrive<'_> {
        let account = api.account_key();
        PersonalDrive { account, api }
    }

    fn verify_scope(&self) -> Result<(), String> {
        if self.api.auth.personal_scope()? {
            Ok(())
        } else {
            Err("Разрешите FEOMS доступ к данным приложения в Google Drive.".into())
        }
    }
}

impl Remote for PersonalDrive<'_> {
    fn account(&self) -> &str {
        &self.account
    }

    fn label(&self) -> Result<Option<String>, String> {
        #[derive(Deserialize)]
        struct Response {
            user: User,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct User {
            email_address: Option<String>,
            display_name: Option<String>,
        }
        self.verify_scope()?;
        let response: Response = self
            .api
            .json("about", &[("fields", "user(emailAddress,displayName)")])?;
        Ok(response
            .user
            .email_address
            .or(response.user.display_name)
            .filter(|value| !value.is_empty()))
    }

    fn new_id(&self) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Response {
            ids: Vec<String>,
        }
        self.verify_scope()?;
        let response: Response = self
            .api
            .json("files/generateIds", &[("count", "1"), ("space", SPACE)])?;
        let [id]: [String; 1] = response
            .ids
            .try_into()
            .map_err(|_| "Google Drive не выдал ID пакета.")?;
        validate_id(&id)?;
        Ok(id)
    }

    fn start_cursor(&self) -> Result<String, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Response {
            start_page_token: String,
        }
        self.verify_scope()?;
        let response: Response = self.api.json("changes/startPageToken", &[])?;
        if response.start_page_token.is_empty() {
            return Err("Google Drive вернул пустой курсор.".into());
        }
        Ok(response.start_page_token)
    }

    fn list(&self, token: Option<&str>) -> Result<Listing, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Response {
            files: Vec<Entry>,
            next_page_token: Option<String>,
            #[serde(default)]
            incomplete_search: bool,
        }
        self.verify_scope()?;
        let query = format!(
            "trashed = false and (appProperties has {{ key='{MARKER}' and value='{OBJECT}' }} or appProperties has {{ key='{MARKER}' and value='{PART}' }})"
        );
        let mut parameters = vec![
            ("spaces", SPACE),
            ("q", query.as_str()),
            (
                "fields",
                "incompleteSearch,nextPageToken,files(id,appProperties)",
            ),
            ("pageSize", "1000"),
        ];
        if let Some(token) = token {
            parameters.push(("pageToken", token));
        }
        let data: Response = self.api.json("files", &parameters)?;
        if data.incomplete_search {
            return Err("Google Drive вернул неполный список личных данных.".into());
        }
        let mut items = Vec::new();
        for item in data.files {
            validate_id(&item.id)?;
            if let Some(kind) = item.app_properties.get(MARKER) {
                if kind == OBJECT || kind == PART {
                    items.push(RemoteItem {
                        id: item.id,
                        removed: false,
                        part: kind == PART,
                    });
                }
            }
        }
        Ok(Listing {
            items,
            next: data.next_page_token,
        })
    }

    fn changes(&self, token: &str) -> Result<Option<ChangesPage>, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Changed {
            file_id: String,
            #[serde(default)]
            removed: bool,
            file: Option<Entry>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Response {
            changes: Vec<Changed>,
            next_page_token: Option<String>,
            new_start_page_token: Option<String>,
        }
        self.verify_scope()?;
        let response = self.api.request(|| self.api.get("changes", &[
            ("spaces",SPACE),("includeRemoved","true"),("pageToken",token),
            ("fields","changes(fileId,removed,file(id,trashed,appProperties)),nextPageToken,newStartPageToken"),
        ]))?;
        if matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::GONE
        ) {
            return Ok(None);
        }
        let data: Response = DriveApi::decode(response)?;
        let complete = data.next_page_token.is_none();
        let next = data
            .next_page_token
            .or(data.new_start_page_token)
            .filter(|token| !token.is_empty())
            .ok_or("Google Drive не вернул курсор личных данных.")?;
        let mut items = Vec::new();
        for change in data.changes {
            validate_id(&change.file_id)?;
            let file = change.file.as_ref();
            let removed = change.removed || file.is_some_and(|file| file.trashed);
            let kind = file
                .and_then(|file| file.app_properties.get(MARKER))
                .map(String::as_str);
            if removed || matches!(kind, Some(OBJECT | PART)) {
                items.push(RemoteItem {
                    id: change.file_id,
                    removed,
                    part: kind == Some(PART),
                });
            }
        }
        Ok(Some(ChangesPage {
            items,
            next,
            complete,
        }))
    }

    fn read(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        self.verify_scope()?;
        validate_id(id)?;
        let path = format!("files/{id}");
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Location {
            spaces: Vec<String>,
            #[serde(default)]
            app_properties: std::collections::HashMap<String, String>,
        }
        let location = self
            .api
            .request(|| self.api.get(&path, &[("fields", "spaces,appProperties")]))?;
        if location.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let location: Location = DriveApi::decode(location)?;
        if !location.spaces.iter().any(|space| space == SPACE)
            || !location
                .app_properties
                .get(MARKER)
                .is_some_and(|kind| kind == OBJECT || kind == PART)
        {
            return Err("Файл не относится к личным данным FEOMS в Google Drive.".into());
        }
        let response = self
            .api
            .request(|| self.api.get(&path, &[("alt", "media")]))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if response.status() != StatusCode::OK {
            return Err(response_error(response));
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_OBJECT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Не удалось получить пакет личных данных.".to_owned())?;
        if bytes.len() > MAX_OBJECT_BYTES {
            return Err("Пакет Google Drive превышает ожидаемый размер.".into());
        }
        Ok(Some(bytes))
    }

    fn create(&self, id: &str, bytes: &[u8], part: bool) -> Result<(), String> {
        self.verify_scope()?;
        validate_id(id)?;
        if bytes.is_empty() || bytes.len() > MAX_OBJECT_BYTES {
            return Err("Недопустимый размер исходящего пакета.".into());
        }
        let boundary = format!("feoms-{}", Uuid::new_v4());
        let kind = if part { PART } else { OBJECT };
        let metadata = json!({
            "id": id, "name": format!("feoms-{kind}-{id}"), "parents": [SPACE],
            "appProperties": {(MARKER): kind}, "mimeType": "application/octet-stream",
        });
        let mut body = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let response = self.api.request(|| {
            self.api
                .client
                .post(format!("{}/files", self.api.upload_endpoint))
                .query(&[("uploadType", "multipart"), ("fields", "id")])
                .header(
                    CONTENT_TYPE,
                    format!("multipart/related; boundary={boundary}"),
                )
                .body(body.clone())
        })?;
        if response.status().is_success() || response.status() == StatusCode::CONFLICT {
            Ok(())
        } else {
            Err(response_error(response))
        }
    }
}
