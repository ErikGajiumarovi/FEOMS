mod api;
mod storage;

#[cfg(test)]
mod tests;

use crate::{
    application::drive::{
        DownloadPage, DownloadTrack, DriveAuth, DriveItem, DriveRemote, SyncMode, SyncResult,
        UploadFailure, UploadReport, UploadedTrack,
    },
    infrastructure::{local_files::canonical_local, probe::Probe},
};
use api::{validate_id, DriveApi, DriveFile, Upload, WRITABLE_NAME};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File},
    io,
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

pub use storage::original_names;

#[derive(Default)]
struct DownloadQueue {
    tracks: Vec<DownloadTrack>,
    verified: usize,
}

struct DownloadTransfers {
    queue: Mutex<DownloadQueue>,
    on_start: Box<dyn Fn(DownloadPage) + Send + Sync>,
}

impl DownloadTransfers {
    fn begin(&self, mut tracks: Vec<DownloadTrack>) {
        let Some(first) = tracks.first_mut() else {
            return;
        };
        first.phase = crate::application::drive::DownloadPhase::Downloading;
        *self.queue.lock().unwrap() = DownloadQueue {
            tracks,
            verified: 0,
        };
        (self.on_start)(self.page(None, 8));
    }

    fn page(&self, offset: Option<usize>, limit: usize) -> DownloadPage {
        let queue = self.queue.lock().unwrap();
        let total = queue.tracks.len();
        let start = offset
            .unwrap_or_else(|| queue.verified.min(total.saturating_sub(limit)))
            .min(total);
        DownloadPage {
            offset: start,
            total,
            verified: queue.verified,
            tracks: queue.tracks[start..start.saturating_add(limit).min(total)].to_vec(),
        }
    }
}

pub struct GoogleDrive {
    base: PathBuf,
    auth: Arc<dyn DriveAuth>,
    endpoint: String,
    upload_endpoint: String,
    downloads: DownloadTransfers,
}

impl GoogleDrive {
    pub fn new(
        base: PathBuf,
        auth: Arc<dyn DriveAuth>,
        on_start: impl Fn(DownloadPage) + Send + Sync + 'static,
    ) -> Self {
        Self {
            downloads: DownloadTransfers {
                queue: Mutex::default(),
                on_start: Box::new(on_start),
            },
            base,
            auth,
            endpoint: api::ENDPOINT.into(),
            upload_endpoint: api::UPLOAD_ENDPOINT.into(),
        }
    }

    fn api(&self) -> Result<DriveApi<'_>, String> {
        DriveApi::new(&self.endpoint, &self.upload_endpoint, self.auth.as_ref())
    }

    fn ensure_writable_folder_with(
        &self,
        api: &DriveApi<'_>,
        cancel: &AtomicBool,
    ) -> Result<DriveItem, String> {
        check_cancel(cancel)?;
        let mut store = storage::WritableStore::open(&self.base, api.account())?;
        let mut cached = None;
        let mut pending_id = None;
        if let Some(id) = store.pending_id() {
            check_cancel(cancel)?;
            match api.find_file(id)? {
                Some(folder) if folder.is_writable_folder() => cached = Some(folder),
                Some(_) => {}
                None => pending_id = Some(id.to_owned()),
            }
        }
        let candidates = api.find_writable_folders(cancel)?;
        if !candidates.is_empty() || cached.is_some() {
            return store.remember(item(choose_writable_folder(
                api, candidates, cached, cancel,
            )?));
        }
        if let Some(id) = store.folder_id() {
            check_cancel(cancel)?;
            if let Some(folder) = api.find_file(id)?.filter(DriveFile::is_writable_folder) {
                return store.remember(item(folder));
            }
        }
        check_cancel(cancel)?;
        let id = match pending_id {
            Some(id) => id,
            None => {
                let id = api.generate_id()?;
                // Save the generated ID before the first write so a lost response
                // or app restart can reconcile the very same folder.
                store.set_pending(id.clone())?;
                id
            }
        };
        check_cancel(cancel)?;
        let folder = api.create_folder(&id)?;
        if !folder.is_writable_folder() {
            return Err("Google Drive не разрешил добавлять файлы в папку FEOMS.".into());
        }
        let candidates = api.find_writable_folders(cancel)?;
        store.remember(item(choose_writable_folder(
            api,
            candidates,
            Some(folder),
            cancel,
        )?))
    }
}

impl DriveRemote for GoogleDrive {
    fn downloads(&self, offset: Option<usize>, limit: usize) -> DownloadPage {
        self.downloads.page(offset, limit)
    }

    fn folders(&self, parent: &str) -> Result<Vec<DriveItem>, String> {
        validate_id(parent)?;
        let api = self.api()?;
        let parent = api.folder(parent)?;
        let mut folders = BTreeMap::new();
        api.children(&parent, true, &AtomicBool::new(false), |file| {
            if file.is_folder() && !file.trashed {
                folders.insert(
                    file.id.clone(),
                    DriveItem {
                        id: file.id,
                        name: file.name,
                    },
                );
            }
            Ok(ControlFlow::Continue(()))
        })?;
        let mut folders: Vec<_> = folders.into_values().collect();
        folders.sort_by_cached_key(|item| (item.name.to_lowercase(), item.id.clone()));
        Ok(folders)
    }

    fn ensure_writable_folder(&self) -> Result<DriveItem, String> {
        self.ensure_writable_folder_with(&self.api()?, &AtomicBool::new(false))
    }

    fn writable_folder(&self) -> Option<DriveItem> {
        storage::writable_folder(&self.base)
    }

    fn on_disconnect(&self) {
        if let Err(error) = storage::clear_writable_account(&self.base) {
            eprintln!("{error}");
        }
    }

    fn account_matches(&self, root: &Path) -> Result<bool, String> {
        let api = self.api()?;
        Ok(storage::account_matches(&self.base, root, api.account()))
    }

    fn upload(&self, paths: &[PathBuf], cancel: &AtomicBool) -> Result<UploadReport, String> {
        check_cancel(cancel)?;
        let api = self.api()?;
        let folder = self.ensure_writable_folder_with(&api, cancel)?;
        let mut report = UploadReport {
            folder_id: folder.id,
            folder_name: folder.name,
            uploaded: Vec::new(),
            failed: Vec::new(),
            synced: false,
            published_to_library: false,
            sync_error: None,
        };
        for path in paths {
            let result = check_cancel(cancel)
                .and_then(|()| upload_track(&self.base, &api, &report.folder_id, path, cancel));
            match result {
                Ok(track) => report.uploaded.push(track),
                Err(error) => report.failed.push(UploadFailure {
                    path: path.clone(),
                    error,
                }),
            }
        }
        Ok(report)
    }

    fn sync(
        &self,
        folder: &str,
        published_root: Option<&Path>,
        mode: SyncMode,
        cancel: &AtomicBool,
    ) -> Result<SyncResult, String> {
        validate_id(folder)?;
        check_cancel(cancel)?;
        let api = self.api()?;
        check_cancel(cancel)?;
        let folder = api.folder(folder)?;
        let store = storage::Store::open(&self.base, api.account(), &folder.id)?;
        if mode == SyncMode::Background {
            if let Some(baseline) = store.idle_baseline(published_root, &folder) {
                if let Some(commit_cursor) =
                    api.changes_since(&folder, &baseline.cursor, cancel, |change| {
                        baseline.unrelated(change)
                    })?
                {
                    return Ok(SyncResult {
                        root: baseline.root,
                        folder_id: folder.id,
                        folder_name: folder.name,
                        downloaded: 0,
                        reused: baseline.reused,
                        removed: 0,
                        changed: false,
                        commit_cursor: Some(commit_cursor),
                    });
                }
            }
        }

        check_cancel(cancel)?;
        let start_token = api.start_page_token(&folder)?;
        let files = audio_files(&api, &folder, cancel)?;
        let result = store.sync(
            &folder,
            files,
            &api,
            published_root,
            cancel,
            &self.downloads,
        );
        *self.downloads.queue.lock().unwrap() = DownloadQueue::default();
        let snapshot = result?;
        Ok(SyncResult {
            root: snapshot.root,
            folder_id: folder.id,
            folder_name: folder.name,
            downloaded: snapshot.downloaded,
            reused: snapshot.reused,
            removed: snapshot.removed,
            changed: snapshot.changed,
            commit_cursor: Some(start_token),
        })
    }

    fn published(
        &self,
        root: &Path,
        keep_roots: &[PathBuf],
        cursor: Option<&str>,
    ) -> Result<(), String> {
        storage::commit_generation(&self.base, root, keep_roots, cursor)
    }

    fn track_identity(&self, root: &Path, track_id: &str) -> Option<(String, String)> {
        storage::track_identity(&self.base, root, track_id)
    }

    fn authenticated_account_key(&self) -> Result<String, String> {
        Ok(self.api()?.account_key())
    }

    fn personal_sync(&self) -> Result<Box<dyn crate::application::user_sync::Remote + '_>, String> {
        if !self.auth.personal_scope()? {
            return Err(
                "Переподключите Google Drive и разрешите доступ к данным приложения FEOMS.".into(),
            );
        }
        Ok(Box::new(api::PersonalDrive::new(self.api()?)))
    }
}

fn item(file: DriveFile) -> DriveItem {
    DriveItem {
        id: file.id,
        name: file.name,
    }
}

fn choose_writable_folder(
    api: &DriveApi<'_>,
    mut candidates: Vec<DriveFile>,
    fallback: Option<DriveFile>,
    cancel: &AtomicBool,
) -> Result<DriveFile, String> {
    if let Some(folder) = fallback {
        // A just-created FEOMS folder can appear in files.get before files.list.
        if candidates.is_empty() || folder.name == WRITABLE_NAME {
            candidates.push(folder);
        }
    }
    candidates.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    candidates.dedup_by(|left, right| left.id == right.id);
    let mut with_music = None;
    if candidates.len() > 1 {
        for folder in &candidates {
            if contains_audio(api, folder, cancel)? {
                if with_music.is_some() {
                    return Err(
                        "В Google Drive несколько папок FEOMS с музыкой. Объедините их или выберите нужную папку в списке папок Google Drive.".into(),
                    );
                }
                with_music = Some(folder.clone());
            }
        }
    }
    with_music
        .or_else(|| candidates.into_iter().next())
        .ok_or_else(|| "Папка FEOMS не найдена в Google Drive.".into())
}

fn contains_audio(
    api: &DriveApi<'_>,
    folder: &DriveFile,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let mut pending = vec![folder.clone()];
    let mut visited = HashSet::new();
    while let Some(parent) = pending.pop() {
        if !visited.insert(parent.id.clone()) {
            continue;
        }
        let mut found = false;
        api.children(&parent, false, cancel, |file| {
            if !file.trashed {
                if file.is_folder() {
                    pending.push(file);
                } else if file.is_audio() {
                    found = true;
                    return Ok(ControlFlow::Break(()));
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

fn upload_track(
    base: &Path,
    api: &DriveApi<'_>,
    parent: &str,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<UploadedTrack, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && !name.starts_with('.'))
        .ok_or("Некорректное имя аудиофайла для загрузки.")?;
    if !path.is_absolute() {
        return Err("Для загрузки требуется абсолютный путь к аудиофайлу.".into());
    }
    let valid_file = |metadata: &fs::Metadata| metadata.is_file() && metadata.len() > 0;
    if !fs::symlink_metadata(path).is_ok_and(|metadata| valid_file(&metadata)) {
        return Err("Для загрузки требуется обычный непустой аудиофайл.".into());
    }
    let canonical = canonical_local(path)
        .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
    let track = Probe::discover()?
        .read(&canonical, name.to_owned())?
        .ok_or("Не удалось распознать локальный аудиофайл для загрузки.")?;
    check_cancel(cancel)?;
    let mut input = File::open(&canonical)
        .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
    let metadata = input
        .metadata()
        .ok()
        .filter(valid_file)
        .ok_or("Для загрузки требуется обычный непустой аудиофайл.")?;
    let size = metadata.len();
    let mime = upload_mime(path, &track.codec);
    let hashes = storage::hash_media(&mut input, io::sink(), size, cancel)?;
    let fingerprint = storage::UploadFingerprint {
        folder_id: parent.into(),
        file_name: name.into(),
        size,
        local_sha256: hashes.sha256,
    };
    let mut pending = storage::PendingUploads::open(base, api.account())?;
    check_cancel(cancel)?;
    let (id, reconcile) = match pending.find(&fingerprint) {
        Some(id) => (id.to_owned(), true),
        None => {
            let id = api.generate_id()?;
            pending.insert(fingerprint, &id)?;
            (id, false)
        }
    };
    let file = api.upload(
        Upload {
            id: &id,
            parent,
            name,
            mime,
            size,
            md5: &hashes.md5,
        },
        input,
        reconcile,
        cancel,
    )?;
    pending.remove(&id)?;
    Ok(UploadedTrack {
        path: path.to_owned(),
        file_id: file.id,
        name: file.name,
        size,
        md5: file.md5_checksum,
    })
}

fn upload_mime(path: &Path, codec: &str) -> &'static str {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "aac" => "audio/aac",
        "ac3" => "audio/ac3",
        "aif" | "aiff" => "audio/aiff",
        "amr" => "audio/amr",
        "flac" => "audio/flac",
        "m4a" | "m4b" => "audio/mp4",
        "mka" => "audio/x-matroska",
        "mp2" | "mp3" => "audio/mpeg",
        "oga" | "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "weba" => "audio/webm",
        "wma" => "audio/x-ms-wma",
        "wv" => "audio/wavpack",
        _ => match codec {
            "flac" => "audio/flac",
            "mp2" | "mp3" => "audio/mpeg",
            _ => "audio/x-unknown",
        },
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Передача Google Drive отменена.".into());
    }
    Ok(())
}

struct FolderContents {
    audio: BTreeMap<String, DriveFile>,
    folders: BTreeSet<String>,
    files: BTreeSet<String>,
}

fn audio_files(
    api: &DriveApi<'_>,
    folder: &DriveFile,
    cancel: &AtomicBool,
) -> Result<FolderContents, String> {
    let mut audio = BTreeMap::new();
    let mut files = BTreeSet::new();
    let mut pending = vec![folder.clone()];
    let mut folders = BTreeSet::new();
    while let Some(parent) = pending.pop() {
        check_cancel(cancel)?;
        if !folders.insert(parent.id.clone()) {
            continue;
        }
        api.children(&parent, false, cancel, |file| {
            if file.trashed {
                return Ok(ControlFlow::Continue(()));
            }
            if file.is_folder() {
                pending.push(file);
                return Ok(ControlFlow::Continue(()));
            }
            files.insert(file.id.clone());
            if file.is_audio() {
                if file.capabilities.can_download == Some(false) {
                    return Err(format!(
                        "Google Drive запретил скачивать файл «{}».",
                        file.name
                    ));
                }
                match audio.entry(file.id.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(file);
                    }
                    std::collections::btree_map::Entry::Occupied(entry) if entry.get() == &file => {
                    }
                    std::collections::btree_map::Entry::Occupied(_) => {
                        return Err(
                            "Содержимое Google Drive изменилось. Повторите синхронизацию.".into(),
                        );
                    }
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
    }
    Ok(FolderContents {
        audio,
        folders,
        files,
    })
}
