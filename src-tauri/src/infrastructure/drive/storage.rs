use super::{
    api::{validate_id, DriveApi, DriveChange, DriveFile, DOWNLOAD_CHUNK_SIZE},
    check_cancel, DownloadTransfers, FolderContents,
};
use crate::application::drive::{DownloadPhase, DownloadTrack, DriveItem};
use md5::Md5;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const MANIFEST: &str = ".feoms-drive.json";
const CURSOR: &str = "cursor.json";
const COMMITTED: &str = "committed.json";
const WRITABLE: &str = "writable.json";
const PENDING_UPLOADS: &str = "pending-uploads.json";
const SCHEMA: u32 = 1;
const STAGING_PREFIX: &str = ".pending-";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Manifest {
    schema: u32,
    account: String,
    folder_id: String,
    folder_name: String,
    files: BTreeMap<String, Track>,
    #[serde(default)]
    known_folders: BTreeSet<String>,
    #[serde(default)]
    known_files: BTreeSet<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Track {
    name: String,
    content: Content,
    local_sha256: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Content {
    size: u64,
    md5: Option<String>,
    head_revision: Option<String>,
    version: Option<String>,
}

impl Content {
    fn from_drive(file: &DriveFile) -> Result<Self, String> {
        let size = file
            .size
            .as_deref()
            .and_then(|size| size.parse::<u64>().ok())
            .ok_or("Google Drive не вернул размер аудиофайла.")?;
        let md5 = file
            .md5_checksum
            .as_ref()
            .map(|md5| md5.to_ascii_lowercase());
        if md5
            .as_ref()
            .is_some_and(|md5| md5.len() != 32 || !md5.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err("Google Drive вернул некорректную контрольную сумму аудиофайла.".into());
        }
        let head_revision = file
            .head_revision_id
            .clone()
            .filter(|value| !value.is_empty());
        let version = file.version.clone().filter(|value| !value.is_empty());
        if md5.is_none() && head_revision.is_none() && version.is_none() {
            return Err("Google Drive не вернул контрольную сумму или версию аудиофайла.".into());
        }
        Ok(Self {
            size,
            md5,
            head_revision,
            version,
        })
    }

    fn matches_media(&self, other: &Self) -> bool {
        if self.size != other.size {
            return false;
        }
        let revision_matches = self
            .head_revision
            .as_ref()
            .zip(other.head_revision.as_ref())
            .map(|(left, right)| left == right);
        let md5_matches = self
            .md5
            .as_ref()
            .zip(other.md5.as_ref())
            .map(|(left, right)| left == right);
        match (revision_matches, md5_matches) {
            (None, None) => self.version.is_some() && self.version == other.version,
            (revision, md5) => revision.unwrap_or(true) && md5.unwrap_or(true),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct WritableFolders {
    latest_account: Option<String>,
    accounts: BTreeMap<String, WritableFolder>,
}

#[derive(Default, Deserialize, Serialize)]
struct WritableFolder {
    folder: Option<DriveItem>,
    pending_id: Option<String>,
}

pub(super) struct WritableStore {
    base: PathBuf,
    account: String,
    data: WritableFolders,
    _guard: File,
}

impl WritableStore {
    pub(super) fn open(base: &Path, account: &str) -> Result<Self, String> {
        let base = canonical_base(base)?;
        let guard = lock(&base.join(".writable.lock")).map_err(storage_error)?;
        let data = read_json(&base.join(WRITABLE))
            .map_err(storage_error)?
            .unwrap_or_default();
        Ok(Self {
            base,
            account: key(account),
            data,
            _guard: guard,
        })
    }

    pub(super) fn folder_id(&self) -> Option<&str> {
        self.data
            .accounts
            .get(&self.account)?
            .folder
            .as_ref()
            .map(|folder| folder.id.as_str())
    }

    pub(super) fn pending_id(&self) -> Option<&str> {
        self.data.accounts.get(&self.account)?.pending_id.as_deref()
    }

    pub(super) fn set_pending(&mut self, id: String) -> Result<(), String> {
        self.data
            .accounts
            .entry(self.account.clone())
            .or_default()
            .pending_id = Some(id);
        self.save()
    }

    pub(super) fn remember(&mut self, folder: DriveItem) -> Result<DriveItem, String> {
        let entry = self.data.accounts.entry(self.account.clone()).or_default();
        if entry.folder.as_ref() != Some(&folder)
            || entry.pending_id.is_some()
            || self.data.latest_account.as_ref() != Some(&self.account)
        {
            entry.folder = Some(folder.clone());
            entry.pending_id = None;
            self.data.latest_account = Some(self.account.clone());
            self.save()?;
        }
        Ok(folder)
    }

    fn save(&self) -> Result<(), String> {
        write_json(&self.base, WRITABLE, &self.data).map_err(storage_error)
    }
}

pub(super) fn writable_folder(base: &Path) -> Option<DriveItem> {
    let base = base.canonicalize().ok()?;
    let mut data: WritableFolders = read_json(&base.join(WRITABLE)).ok()??;
    data.accounts.remove(&data.latest_account?)?.folder
}

pub(super) fn clear_writable_account(base: &Path) -> Result<(), String> {
    let base = canonical_base(base)?;
    let _guard = lock(&base.join(".writable.lock")).map_err(storage_error)?;
    if let Some(mut data) =
        read_json::<WritableFolders>(&base.join(WRITABLE)).map_err(storage_error)?
    {
        if data.latest_account.take().is_some() {
            write_json(&base, WRITABLE, &data).map_err(storage_error)?;
        }
    }
    Ok(())
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct UploadFingerprint {
    pub(super) folder_id: String,
    pub(super) file_name: String,
    pub(super) size: u64,
    pub(super) local_sha256: String,
}

#[derive(Deserialize, Serialize)]
struct PendingUpload {
    #[serde(flatten)]
    fingerprint: UploadFingerprint,
    id: String,
}

pub(super) struct PendingUploads {
    dir: PathBuf,
    entries: Vec<PendingUpload>,
    _guard: File,
}

impl PendingUploads {
    pub(super) fn open(base: &Path, account: &str) -> Result<Self, String> {
        let base = canonical_base(base)?;
        let dir = base.join(key(account));
        checked_store_dir(&dir)?;
        sync_dir(&base).map_err(storage_error)?;
        // Hold the lock from reconciliation until the upload outcome is recorded.
        let guard = lock(&dir.join(".pending-uploads.lock")).map_err(storage_error)?;
        let entries = read_json(&dir.join(PENDING_UPLOADS))
            .map_err(storage_error)?
            .unwrap_or_default();
        Ok(Self {
            dir,
            entries,
            _guard: guard,
        })
    }

    pub(super) fn find(&self, fingerprint: &UploadFingerprint) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| &entry.fingerprint == fingerprint)
            .map(|entry| entry.id.as_str())
    }

    pub(super) fn insert(
        &mut self,
        fingerprint: UploadFingerprint,
        id: &str,
    ) -> Result<(), String> {
        self.entries.push(PendingUpload {
            fingerprint,
            id: id.into(),
        });
        self.save()
    }

    pub(super) fn remove(&mut self, id: &str) -> Result<(), String> {
        self.entries.retain(|entry| entry.id != id);
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        write_json(&self.dir, PENDING_UPLOADS, &self.entries).map_err(storage_error)
    }
}

#[derive(Serialize, Deserialize)]
struct Committed {
    generation: String,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    generation: String,
    token: String,
}

pub(super) struct Store {
    account: String,
    folder: PathBuf,
    _guard: File,
}

pub(super) struct Snapshot {
    pub(super) root: PathBuf,
    pub(super) downloaded: usize,
    pub(super) reused: usize,
    pub(super) removed: usize,
    pub(super) changed: bool,
}

pub(super) struct IdleBaseline {
    pub(super) root: PathBuf,
    pub(super) cursor: String,
    pub(super) reused: usize,
    known_folders: BTreeSet<String>,
    known_files: BTreeSet<String>,
}

impl IdleBaseline {
    pub(super) fn unrelated(&self, change: &DriveChange) -> bool {
        let Some(file) = &change.file else {
            return false;
        };
        let Some(id) = file.id.as_deref() else {
            return false;
        };
        !change.removed
            && !id.is_empty()
            && change
                .file_id
                .as_deref()
                .is_none_or(|file_id| file_id == id)
            && !self.known_folders.is_empty()
            && !self.known_files.contains(id)
            && !self.known_folders.contains(id)
            && file.parents.as_ref().is_some_and(|parents| {
                !parents.is_empty()
                    && parents
                        .iter()
                        .all(|parent| !parent.is_empty() && !self.known_folders.contains(parent))
            })
    }
}

impl Store {
    pub(super) fn open(base: &Path, account: &str, folder_id: &str) -> Result<Self, String> {
        let base = canonical_base(base)?;
        let account = key(account);
        let account_dir = base.join(&account);
        checked_store_dir(&account_dir)?;
        let folder = account_dir.join(key(folder_id));
        checked_store_dir(&folder)?;
        sync_dir(&base)
            .and_then(|()| sync_dir(&account_dir))
            .map_err(storage_error)?;
        let guard = lock(&folder.join(".lock")).map_err(storage_error)?;
        Ok(Self {
            account,
            folder,
            _guard: guard,
        })
    }

    fn baseline(&self, root: &Path, folder: &DriveFile) -> Option<(PathBuf, Manifest)> {
        let root = canonical_generation(root)?;
        if root.parent()? != self.folder {
            return None;
        }
        let manifest = read_manifest(&root)?;
        (manifest.account == self.account && manifest.folder_id == folder.id)
            .then_some((root, manifest))
    }

    fn committed_baseline(&self, folder: &DriveFile) -> Option<(PathBuf, Manifest)> {
        let generation_name = match read_json::<Committed>(&self.folder.join(COMMITTED)).ok()? {
            Some(committed) => committed.generation,
            // Before committed.json, the published cursor recorded the generation.
            None => {
                read_json::<Cursor>(&self.folder.join(CURSOR))
                    .ok()??
                    .generation
            }
        };
        generation(generation_name.as_ref())?;
        self.baseline(&self.folder.join(generation_name), folder)
    }

    pub(super) fn idle_baseline(
        &self,
        root: Option<&Path>,
        folder: &DriveFile,
    ) -> Option<IdleBaseline> {
        let (root, manifest) = match root {
            Some(root) => self.baseline(root, folder),
            None => self.committed_baseline(folder),
        }?;
        let cursor: Cursor = read_json(&self.folder.join(CURSOR)).ok()??;
        (root.file_name()?.to_str()? == cursor.generation && !cursor.token.is_empty()).then_some(
            IdleBaseline {
                root,
                cursor: cursor.token,
                reused: manifest.files.len(),
                known_folders: manifest.known_folders,
                known_files: manifest.known_files,
            },
        )
    }

    pub(super) fn sync(
        &self,
        folder: &DriveFile,
        contents: FolderContents,
        api: &DriveApi<'_>,
        published_root: Option<&Path>,
        cancel: &AtomicBool,
        downloads: &DownloadTransfers,
    ) -> Result<Snapshot, String> {
        check_cancel(cancel)?;
        let generations = generations(&self.folder).map_err(storage_error)?;
        let previous = match published_root {
            Some(root) => self.baseline(root, folder),
            None => self.committed_baseline(folder),
        };
        let FolderContents {
            audio,
            folders,
            files,
        } = contents;
        let removed = previous.as_ref().map_or(0, |(_, manifest)| {
            manifest
                .files
                .keys()
                .filter(|id| !audio.contains_key(*id))
                .count()
        });

        // Only this lock holder can create a stage in this scope. A discarded
        // stage cannot be referenced by either the library index or playback.
        remove_abandoned_stages(&self.folder).map_err(storage_error)?;
        let stage = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempdir_in(&self.folder)
            .map_err(storage_error)?;
        let tracks = track_dir(stage.path(), &self.account);
        create_private_dir(&tracks).map_err(storage_error)?;
        let mut manifest = Manifest {
            schema: SCHEMA,
            account: self.account.clone(),
            folder_id: folder.id.clone(),
            folder_name: folder.name.clone(),
            files: BTreeMap::new(),
            known_folders: folders,
            known_files: files,
        };
        let mut pending = Vec::new();
        let mut reused = 0;
        for (id, file) in audio {
            check_cancel(cancel)?;
            let content = Content::from_drive(&file)?;
            let media_key = key(&id);
            let target = tracks.join(&media_key);
            if let Some(local_sha256) = reuse(
                previous.as_ref(),
                &id,
                &media_key,
                &content,
                &target,
                cancel,
            )? {
                reused += 1;
                manifest.files.insert(
                    id,
                    Track {
                        name: file.name,
                        content,
                        local_sha256,
                    },
                );
            } else {
                pending.push((file, content, target));
            }
        }

        let downloaded = pending.len();
        let tracks_to_download = pending
            .iter()
            .map(|(file, content, _)| DownloadTrack {
                id: file.id.clone(),
                name: file.name.clone(),
                phase: DownloadPhase::Queued,
                received_bytes: 0,
                total_bytes: content.size,
            })
            .collect();
        downloads.begin(tracks_to_download);
        for (index, (file, content, target)) in pending.into_iter().enumerate() {
            check_cancel(cancel)?;
            downloads.queue.lock().unwrap().tracks[index].phase = DownloadPhase::Downloading;
            let (local_sha256, content) =
                download(api, &file, &content, &target, cancel, |received| {
                    downloads.queue.lock().unwrap().tracks[index].received_bytes = received;
                })?;
            manifest.files.insert(
                file.id,
                Track {
                    name: file.name,
                    content,
                    local_sha256,
                },
            );
            let mut queue = downloads.queue.lock().unwrap();
            queue.tracks[index].phase = DownloadPhase::Verified;
            queue.verified += 1;
        }

        check_cancel(cancel)?;
        if let Some((root, old)) = previous {
            if downloaded == 0 && old == manifest {
                return Ok(Snapshot {
                    root,
                    downloaded,
                    reused,
                    removed,
                    changed: false,
                });
            }
        }

        write_manifest(stage.path(), &manifest)?;
        sync_dir(&tracks)
            .and_then(|()| sync_dir(&stage.path().join("tracks")))
            .and_then(|()| sync_dir(stage.path()))
            .map_err(storage_error)?;
        let next = generations
            .keys()
            .next_back()
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("Закончились номера снимков Google Drive.")?;
        let root = self.folder.join(format!("g-{next:020}"));
        check_cancel(cancel)?;
        fs::rename(stage.path(), &root).map_err(storage_error)?;
        if let Err(error) = sync_dir(&self.folder) {
            let _ = fs::remove_dir_all(&root);
            return Err(storage_error(error));
        }
        Ok(Snapshot {
            root,
            downloaded,
            reused,
            removed,
            changed: true,
        })
    }
}

/// Keys are relative paths separated by slashes. Read the metadata once per
/// scan, then look up each track without further I/O.
pub fn original_names(root: &Path) -> Option<BTreeMap<String, String>> {
    let manifest = read_manifest(root)?;
    Some(
        manifest
            .files
            .into_iter()
            .map(|(id, track)| {
                let path = format!("tracks/{}/{}", manifest.account, key(&id));
                (path, track.name)
            })
            .collect(),
    )
}

pub(super) fn commit_generation(
    base: &Path,
    root: &Path,
    keep_roots: &[PathBuf],
    cursor: Option<&str>,
) -> Result<(), String> {
    let Some(root) = scoped_generation(base, root) else {
        return Ok(());
    };
    let folder = root.parent().unwrap();
    let _guard = lock(&folder.join(".lock")).map_err(storage_error)?;
    let manifest = scoped_manifest(&root).ok_or("Не удалось прочитать снимок Google Drive.")?;
    let generation = root.file_name().unwrap().to_string_lossy().into_owned();
    let committed = Committed {
        generation: generation.clone(),
    };
    write_json(folder, COMMITTED, &committed).map_err(|error| {
        format!("Не удалось сохранить опубликованный снимок Google Drive (committed.json). {error}")
    })?;
    if let Some(token) = cursor.filter(|token| !token.is_empty()) {
        let cursor = Cursor {
            generation,
            token: token.into(),
        };
        // A failed write leaves the previous cursor intact. It can only match
        // its own generation, so the next tick can safely reconcile again.
        let _ = write_json(folder, CURSOR, &cursor);
    }
    prune(&root, &manifest, keep_roots);
    Ok(())
}

pub(super) fn account_matches(base: &Path, root: &Path, account: &str) -> bool {
    scoped_generation(base, root)
        .and_then(|root| scoped_manifest(&root))
        .is_some_and(|manifest| manifest.account == key(account))
}

/// Keep the published root, one valid predecessor, any newer candidate
/// awaiting publication, and all generations still used by playback.
fn prune(root: &Path, manifest: &Manifest, keep_roots: &[PathBuf]) {
    let keep: HashSet<_> = keep_roots
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    let current = root.file_name().and_then(generation).unwrap();
    let Ok(generations) = generations(root.parent().unwrap()) else {
        return;
    };
    let mut older = generations.range(..current).rev().filter(|(_, candidate)| {
        read_manifest(candidate).is_some_and(|other| {
            other.account == manifest.account && other.folder_id == manifest.folder_id
        })
    });
    older.next();
    for (_, candidate) in older {
        if !keep.contains(candidate) {
            let _ = fs::remove_dir_all(candidate);
        }
    }
}

pub(super) fn track_identity(base: &Path, root: &Path, track_id: &str) -> Option<(String, String)> {
    let manifest = scoped_manifest(&scoped_generation(base, root)?)?;
    let normalized = track_id.replace('\\', "/");
    let media_key = normalized.strip_prefix("tracks/")?;
    let (account, media_key) = media_key.split_once('/')?;
    if account != manifest.account || !valid_key(media_key) {
        return None;
    }
    let track = manifest
        .files
        .into_iter()
        .find(|(id, _)| key(id) == media_key)?
        .1;
    valid_key(&track.local_sha256).then_some((manifest.account, track.local_sha256))
}

fn canonical_generation(root: &Path) -> Option<PathBuf> {
    generation(root.file_name()?)?;
    let scope = root.parent()?;
    if ![root, scope, scope.parent()?].into_iter().all(real_dir) {
        return None;
    }
    root.canonicalize().ok()
}

fn scoped_generation(base: &Path, root: &Path) -> Option<PathBuf> {
    let base = base.canonicalize().ok()?;
    let root = canonical_generation(root)?;
    (root.parent()?.parent()?.parent()? == base).then_some(root)
}

fn scoped_manifest(root: &Path) -> Option<Manifest> {
    let manifest = read_manifest(root)?;
    let folder = root.parent()?;
    let account = folder.parent()?;
    (account.file_name()?.to_str()? == manifest.account
        && folder.file_name()?.to_str()? == key(&manifest.folder_id))
    .then_some(manifest)
}

fn reuse(
    previous: Option<&(PathBuf, Manifest)>,
    id: &str,
    media_key: &str,
    content: &Content,
    target: &Path,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    let Some((root, manifest)) = previous else {
        return Ok(None);
    };
    let Some(track) = manifest
        .files
        .get(id)
        .filter(|track| content.matches_media(&track.content))
    else {
        return Ok(None);
    };
    let source_dir = track_dir(root, &manifest.account);
    if !real_dir(&root.join("tracks")) || !real_dir(&source_dir) {
        return Ok(None);
    }
    let source = source_dir.join(media_key);
    if !fs::symlink_metadata(&source)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == content.size)
    {
        return Ok(None);
    }
    let Ok(mut input) = File::open(&source) else {
        return Ok(None);
    };
    let hashes = hash_media(&mut input, io::sink(), content.size, cancel);
    check_cancel(cancel)?;
    let Ok(hashes) = hashes else { return Ok(None) };
    if hashes.sha256 != track.local_sha256
        || content.md5.as_ref().is_some_and(|md5| md5 != &hashes.md5)
    {
        return Ok(None);
    }
    if fs::hard_link(&source, target).is_err() {
        input.rewind().map_err(storage_error)?;
        let mut output = new_media(target)?;
        let copied = hash_media(&mut input, &mut output, content.size, cancel)?;
        if copied.sha256 != hashes.sha256 {
            return Err("Локальный файл Google Drive изменился при копировании.".into());
        }
        output.sync_all().map_err(storage_error)?;
    }
    Ok(Some(hashes.sha256))
}

fn download(
    api: &DriveApi<'_>,
    file: &DriveFile,
    content: &Content,
    target: &Path,
    cancel: &AtomicBool,
    mut report: impl FnMut(u64),
) -> Result<(String, Content), String> {
    let mut output = new_media(target)?;
    let mut hasher = MediaHasher::default();
    let mut offset = 0;
    loop {
        check_cancel(cancel)?;
        let length = (content.size - offset).min(DOWNLOAD_CHUNK_SIZE);
        let end = (offset + length).saturating_sub(1);
        let (response, partial_length) = api.media(&file.id, offset, end, content.size)?;
        let expected = partial_length.unwrap_or(content.size);
        if response
            .content_length()
            .is_some_and(|size| size != expected)
        {
            return Err("Размер ответа Google Drive отличается от размера аудиофайла.".into());
        }
        // If the server starts returning the whole file, discard the partial copy.
        let restarted = partial_length.is_none() && offset != 0;
        if restarted {
            output.set_len(0).map_err(storage_error)?;
            output.rewind().map_err(storage_error)?;
            hasher = MediaHasher::default();
            offset = 0;
            report(0);
        }
        if let Some(interruption) =
            hasher.copy(response, &mut output, expected, cancel, |written| {
                report(offset + written)
            })?
        {
            // A full response to a resumed request ignored the Range header.
            // Retrying after another interruption could keep replaying those bytes.
            if restarted || interruption.written == 0 || interruption.written == expected {
                return Err(interruption.message.into());
            }
            offset += interruption.written;
            continue;
        }
        offset += expected;
        if offset == content.size {
            break;
        }
    }
    let hashes = hasher.finish();
    if content.md5.as_ref().is_some_and(|md5| md5 != &hashes.md5) {
        return Err("Контрольная сумма скачанного файла Google Drive не совпала.".into());
    }
    check_cancel(cancel)?;
    let current = api.file(&file.id)?;
    let verified = Content::from_drive(&current)?;
    if current.trashed
        || current.capabilities.can_download == Some(false)
        || current.name != file.name
        || current.parents != file.parents
        || !current.is_audio()
        || !verified.matches_media(content)
        || verified.md5.as_ref().is_some_and(|md5| md5 != &hashes.md5)
    {
        return Err(
            "Файл в Google Drive изменился при скачивании. Повторите синхронизацию.".into(),
        );
    }
    output.sync_all().map_err(storage_error)?;
    Ok((hashes.sha256, verified))
}

fn new_media(target: &Path) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(storage_error)
}

pub(super) struct Hashes {
    pub(super) md5: String,
    pub(super) sha256: String,
}

pub(super) fn hash_media(
    input: impl Read,
    output: impl Write,
    expected: u64,
    cancel: &AtomicBool,
) -> Result<Hashes, String> {
    let mut hasher = MediaHasher::default();
    if let Some(interruption) = hasher.copy(input, output, expected, cancel, |_| {})? {
        return Err(interruption.message.into());
    }
    Ok(hasher.finish())
}

struct ReadInterruption {
    written: u64,
    message: &'static str,
}

#[derive(Default)]
struct MediaHasher {
    md5: Md5,
    sha256: Sha256,
}

impl MediaHasher {
    fn copy(
        &mut self,
        mut input: impl Read,
        mut output: impl Write,
        expected: u64,
        cancel: &AtomicBool,
        mut report: impl FnMut(u64),
    ) -> Result<Option<ReadInterruption>, String> {
        let mut buffer = [0u8; 64 * 1024];
        let mut remaining = expected;
        loop {
            check_cancel(cancel)?;
            let read = input.read(&mut buffer);
            check_cancel(cancel)?;
            let count = match read {
                Ok(count) => count,
                Err(_) => {
                    return Ok(Some(ReadInterruption {
                        written: expected - remaining,
                        message: "Не удалось прочитать аудиофайл Google Drive.",
                    }));
                }
            };
            if count == 0 {
                break;
            }
            if count as u64 > remaining {
                return Err("Аудиофайл Google Drive превышает заявленный размер.".into());
            }
            let mut bytes = &buffer[..count];
            while !bytes.is_empty() {
                check_cancel(cancel)?;
                let written = match output.write(bytes) {
                    Ok(0) => return Err(storage_error(io::ErrorKind::WriteZero.into())),
                    Ok(n) => n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(storage_error(error)),
                };
                let (saved, rest) = bytes.split_at(written);
                md5::Digest::update(&mut self.md5, saved);
                self.sha256.update(saved);
                remaining -= written as u64;
                report(expected - remaining);
                bytes = rest;
            }
        }
        Ok((remaining != 0).then_some(ReadInterruption {
            written: expected - remaining,
            message: "Аудиофайл Google Drive скачан не полностью.",
        }))
    }

    fn finish(self) -> Hashes {
        Hashes {
            md5: hex::encode(md5::Digest::finalize(self.md5)),
            sha256: hex::encode(self.sha256.finalize()),
        }
    }
}

fn read_manifest(root: &Path) -> Option<Manifest> {
    let path = root.join(MANIFEST);
    if !real_dir(root) || !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let manifest: Manifest = serde_json::from_reader(BufReader::new(file)).ok()?;
    (manifest.schema == SCHEMA
        && valid_key(&manifest.account)
        && validate_id(&manifest.folder_id).is_ok())
    .then_some(manifest)
}

fn write_manifest(root: &Path, manifest: &Manifest) -> Result<(), String> {
    let mut file = File::create(root.join(MANIFEST)).map_err(storage_error)?;
    serde_json::to_writer(&mut file, manifest)
        .map_err(|error| format!("Не удалось записать описание снимка Google Drive. {error}"))?;
    file.sync_all().map_err(storage_error)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(io::Error::other("Требуется обычный файл Google Drive.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    Ok(Some(serde_json::from_reader(BufReader::new(File::open(
        path,
    )?))?))
}

fn write_json(dir: &Path, name: &str, data: &impl Serialize) -> io::Result<()> {
    let target = dir.join(name);
    match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
        Ok(_) => return Err(io::Error::other("Требуется обычный файл Google Drive.")),
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(temp.as_file_mut(), data)?;
    temp.as_file().sync_all()?;
    temp.persist(target)?;
    sync_dir(dir)
}

fn canonical_base(base: &Path) -> Result<PathBuf, String> {
    create_private_dir(base).map_err(storage_error)?;
    base.canonicalize().map_err(storage_error)
}

fn key(id: &str) -> String {
    hex::encode(Sha256::digest(id.as_bytes()))
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn relative_track_dir(account: &str) -> PathBuf {
    Path::new("tracks").join(account)
}

fn track_dir(root: &Path, account: &str) -> PathBuf {
    root.join(relative_track_dir(account))
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn checked_store_dir(path: &Path) -> Result<(), String> {
    create_private_dir(path).map_err(storage_error)?;
    if !real_dir(path) {
        return Err("Каталог Google Drive недоступен в локальном хранилище.".into());
    }
    Ok(())
}

fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn generation(name: &std::ffi::OsStr) -> Option<u64> {
    let suffix = name.to_str()?.strip_prefix("g-")?;
    if suffix.len() != 20 || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    suffix.parse().ok()
}

fn generations(folder: &Path) -> io::Result<BTreeMap<u64, PathBuf>> {
    let mut output = BTreeMap::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if let Some(number) = generation(&entry.file_name()) {
            output.insert(number, entry.path());
        }
    }
    Ok(output)
}

fn remove_abandoned_stages(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
            && entry.file_type()?.is_dir()
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

fn lock(path: &Path) -> io::Result<File> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_file()) {
        return Err(io::Error::other(
            "Требуется обычный файл блокировки Google Drive.",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    // std does not expose opening directory handles for sync on Windows.
    Ok(())
}

fn storage_error(error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            "В локальном хранилище недостаточно места для синхронизации Google Drive.".into()
        }
        _ => format!("Ошибка локального хранилища Google Drive. {error}"),
    }
}

#[cfg(test)]
mod write_tests {
    use super::*;

    #[test]
    fn reports_a_partial_write_before_the_next_write_fails() {
        struct PartialWriter(bool);
        impl Write for PartialWriter {
            fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::Error::other("write failed"));
                }
                self.0 = true;
                Ok(2)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut counts = Vec::new();
        let result = MediaHasher::default().copy(
            &b"data"[..],
            PartialWriter(false),
            4,
            &AtomicBool::new(false),
            |count| counts.push(count),
        );
        assert!(result.is_err());
        assert_eq!(counts, [2]);
    }
}
