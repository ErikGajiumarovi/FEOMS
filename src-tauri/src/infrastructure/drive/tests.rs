use super::*;
use crate::application::drive::AuthStatus;
use md5::{Digest, Md5};
use reqwest::Url;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};

const FOLDER: &str = "application/vnd.google-apps.folder";
const TOKEN: &str = "test-drive-bearer-secret";

#[derive(Default)]
struct Auth {
    tokens: AtomicUsize,
    invalidations: AtomicUsize,
}

impl DriveAuth for Auth {
    fn status(&self) -> Result<AuthStatus, String> {
        Ok(AuthStatus {
            configured: true,
            connected: true,
            needs_reconnect: false,
        })
    }

    fn connect(&self) -> Result<AuthStatus, String> {
        self.status()
    }

    fn disconnect(&self) -> Result<AuthStatus, String> {
        self.status()
    }

    fn token(&self) -> Result<String, String> {
        self.tokens.fetch_add(1, Ordering::Relaxed);
        Ok(TOKEN.into())
    }

    fn invalidate(&self) {
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }
}

struct Server {
    address: std::net::SocketAddr,
    stopped: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start(handle: impl Fn(&Url) -> Reply + Send + 'static) -> Self {
        Self::with_requests(move |request| {
            assert_eq!(request.method, "GET");
            handle(&request.url)
        })
    }

    fn with_requests(handle: impl Fn(Request) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_worker = stopped.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped_worker.load(Ordering::Relaxed) {
                    break;
                }
                serve(stream.unwrap(), &handle);
            }
        });
        Self {
            address,
            stopped,
            worker: Some(worker),
        }
    }

    fn adapter(&self, base: &Path, auth: Arc<Auth>) -> GoogleDrive {
        let mut drive = GoogleDrive::new(base.to_owned(), auth, |_| {});
        drive.endpoint = format!("http://{}/drive/v3", self.address);
        drive.upload_endpoint = format!("http://{}/upload/drive/v3", self.address);
        drive
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address);
        let worker = self.worker.take().unwrap();
        if !thread::panicking() {
            worker.join().unwrap();
        }
    }
}

struct Reply {
    status: &'static str,
    body: Vec<u8>,
    length: Option<usize>,
    extra_headers: String,
    disconnect: bool,
    cancel_after_prefix: Option<Arc<AtomicBool>>,
    pause_after_prefix: Option<(usize, std::sync::mpsc::Receiver<()>)>,
}

impl Reply {
    fn json(value: Value) -> Self {
        Self::bytes(serde_json::to_vec(&value).unwrap())
    }

    fn status(mut self, status: &'static str) -> Self {
        self.status = status;
        self
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.extra_headers.push_str(&format!("{name}: {value}\r\n"));
        self
    }

    fn disconnect(mut self) -> Self {
        self.disconnect = true;
        self
    }

    fn bytes(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: "200 OK",
            body: body.into(),
            length: None,
            extra_headers: String::new(),
            disconnect: false,
            cancel_after_prefix: None,
            pause_after_prefix: None,
        }
    }
}

struct Request {
    method: String,
    url: Url,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn range_reply(&self, bytes: &[u8]) -> Reply {
        let range = self.headers["range"].strip_prefix("bytes=").unwrap();
        let (start, end) = range.split_once('-').unwrap();
        let start: usize = start.parse().unwrap();
        let end: usize = end.parse().unwrap();
        Reply::bytes(&bytes[start..=end])
            .status("206 Partial Content")
            .header(
                "Content-Range",
                &format!("bytes {start}-{end}/{}", bytes.len()),
            )
    }
}

fn serve(mut stream: TcpStream, handle: &impl Fn(Request) -> Reply) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let origin = stream.local_addr().unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_ascii_whitespace();
    let method = parts.next().unwrap().to_owned();
    let url = Url::parse(&format!("http://{origin}{}", parts.next().unwrap())).unwrap();
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        let (header, value) = line.split_once(':').unwrap();
        headers.insert(header.to_ascii_lowercase(), value.trim().to_owned());
    }
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    let length = headers
        .get("content-length")
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();

    let response = handle(Request {
        method,
        url,
        headers,
        body,
    });
    if response.disconnect {
        return;
    }
    let length = response.length.unwrap_or(response.body.len());
    let headers = format!(
        "HTTP/1.1 {}\r\nContent-Length: {length}\r\n{}Connection: close\r\n\r\n",
        response.status, response.extra_headers
    );
    let result = stream.write_all(headers.as_bytes()).and_then(|()| {
        if let Some((prefix, resume)) = response.pause_after_prefix {
            let (first, rest) = response.body.split_at(prefix);
            stream.write_all(first)?;
            resume
                .recv_timeout(Duration::from_secs(10))
                .map_err(io::Error::other)?;
            stream.write_all(rest)
        } else if let Some(cancel) = response.cancel_after_prefix {
            let (first, rest) = response.body.split_at(64 * 1024);
            stream.write_all(first)?;
            cancel.store(true, Ordering::Release);
            stream.write_all(rest)
        } else {
            stream.write_all(&response.body)
        }
    });
    if let Err(error) = result {
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ),
            "mock HTTP response failed: {error:?}"
        );
    }
}

fn full_sync(
    drive: &GoogleDrive,
    folder: &str,
    previous: Option<&Path>,
) -> Result<SyncResult, String> {
    drive.sync(folder, previous, SyncMode::Full, &AtomicBool::new(false))
}

fn folder(id: &str, name: &str) -> Value {
    json!({"id": id, "name": name, "mimeType": FOLDER})
}

fn files(value: Vec<Value>) -> Reply {
    Reply::json(json!({ "files": value, "incompleteSearch": false }))
}

#[test]
fn browse_resolves_root_and_handles_empty_pages_and_shared_drive_corpus() {
    let temp = tempfile::tempdir().unwrap();
    let auth = Arc::new(Auth::default());
    let server = Server::start(|url| {
        let params: BTreeMap<_, _> = url.query_pairs().collect();
        match url.path() {
            "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"home-user"}})),
            "/drive/v3/files/root" => {
                assert_eq!(params["supportsAllDrives"], "true");
                Reply::json(folder("home", "My Drive"))
            }
            "/drive/v3/files/shared" => {
                let mut shared = folder("shared", "Shared");
                shared["driveId"] = json!("team-drive");
                Reply::json(shared)
            }
            "/drive/v3/files" => {
                assert_eq!(params["spaces"], "drive");
                assert_eq!(params["includeItemsFromAllDrives"], "true");
                if params["corpora"] == "drive" {
                    assert_eq!(params["driveId"], "team-drive");
                    assert!(params["q"].starts_with("'shared' in parents"));
                    return files(vec![folder("next", "Shared child")]);
                }
                assert!(params["q"].starts_with("'home' in parents and trashed = false"));
                assert!(params["q"].contains(FOLDER));
                if params.contains_key("pageToken") {
                    assert_eq!(params["pageToken"], "empty page+/=");
                    files(vec![
                        folder("b", "Zulu"),
                        folder("a", "alpha"),
                        folder("a", "alpha"),
                    ])
                } else {
                    Reply::json(json!({"nextPageToken":"empty page+/="}))
                }
            }
            path => panic!("unexpected path {path}"),
        }
    });
    let drive = server.adapter(temp.path(), auth.clone());
    assert!(drive.folders("../bad' id").is_err());
    assert_eq!(auth.tokens.load(Ordering::Relaxed), 0);
    let entries = drive.folders("root").unwrap();
    assert_eq!(
        entries.into_iter().map(|item| item.id).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(drive.folders("shared").unwrap()[0].id, "next");
    assert_eq!(auth.tokens.load(Ordering::Relaxed), 2);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    None,
    Capability,
    Checksum,
    Changed,
    Interrupted,
    Quota,
    Redirect,
    Unauthorized,
    ExpireOnce,
    SwitchAccount,
    Incomplete,
    RepeatedPage,
}

struct DriveFixture {
    account: &'static str,
    edition: usize,
    failure: Failure,
    media: Vec<String>,
    calls: Vec<String>,
    empty: bool,
    removed_b: bool,
    rename_only: bool,
    changes: Vec<Value>,
    changes_on_first_page: bool,
    expired_cursor: bool,
}

impl Default for DriveFixture {
    fn default() -> Self {
        Self {
            account: "permission-1",
            edition: 0,
            failure: Failure::None,
            media: vec![],
            calls: vec![],
            empty: false,
            removed_b: false,
            rename_only: false,
            changes: vec![],
            changes_on_first_page: false,
            expired_cursor: false,
        }
    }
}

impl DriveFixture {
    fn content(&self, id: &str) -> &'static [u8] {
        let edition = if self.rename_only { 0 } else { self.edition };
        match (id, edition) {
            ("a", 0 | 1) => b"alpha audio",
            ("a", _) => b"other audio",
            ("b", 0) => b"first lossless",
            ("b", _) => b"other lossless",
            _ => panic!("unexpected media id {id}"),
        }
    }

    fn metadata(&self, id: &str) -> Value {
        let content = self.content(id);
        let (mime, name) = if id == "a" {
            (
                "application/octet-stream",
                if self.edition == 0 {
                    "../Álbum.MP3"
                } else {
                    "Renamed.mp3"
                },
            )
        } else {
            ("audio/flac", "High rate")
        };
        let keep_revision = self.rename_only || (id == "a" && self.edition <= 1);
        let mut data = json!({
            "id": id, "name": name, "mimeType": mime, "size": content.len().to_string(),
            "version": (self.edition + 1).to_string(),
            "headRevisionId": if keep_revision { 0 } else { self.edition }.to_string(),
            "capabilities": { "canDownload": !(id == "b" && self.failure == Failure::Capability) },
        });
        if self.failure != Failure::Changed {
            data["md5Checksum"] = json!(hex::encode(Md5::digest(content)));
        }
        data
    }

    fn request(&mut self, url: &Url) -> Reply {
        let params: BTreeMap<_, _> = url.query_pairs().collect();
        self.calls.push(url.path().to_owned());
        match url.path() {
            "/drive/v3/about" => {
                assert_eq!(params["fields"], "user(permissionId)");
                Reply::json(json!({"user":{"permissionId": self.account}}))
            }
            "/drive/v3/files/root" | "/drive/v3/files/home" => {
                let name = format!("Selected folder {}", self.edition);
                Reply::json(folder("home", &name))
            }
            "/drive/v3/changes/startPageToken" => {
                assert_eq!(params["supportsAllDrives"], "true");
                Reply::json(json!({"startPageToken":format!("start-{}", self.edition)}))
            }
            "/drive/v3/changes" => {
                assert_eq!(params["spaces"], "drive");
                assert_eq!(params["supportsAllDrives"], "true");
                assert_eq!(params["includeItemsFromAllDrives"], "true");
                assert_eq!(params["includeRemoved"], "true");
                assert!(params["fields"]
                    .contains("changes(fileId,removed,file(id,name,mimeType,trashed,parents))"));
                if self.expired_cursor {
                    let mut reply = Reply::bytes([]);
                    reply.status = "410 Gone";
                    return reply;
                }
                if !self.changes.is_empty() && params["pageToken"] != "diff-page" {
                    if self.changes_on_first_page {
                        return Reply::json(json!({
                            "nextPageToken":"diff-page",
                            "changes":self.changes,
                        }));
                    }
                    return Reply::json(json!({"nextPageToken":"diff-page"}));
                }
                if self.changes_on_first_page {
                    return Reply::json(json!({"newStartPageToken":"next-start"}));
                }
                Reply::json(json!({"newStartPageToken":"next-start", "changes":self.changes}))
            }
            "/drive/v3/files" if params["q"].starts_with("'root'") => {
                files(vec![writable(self.account, "FEOMS")])
            }
            "/drive/v3/files" => {
                assert!(params["q"].ends_with("trashed = false"));
                if self.empty || (self.removed_b && params["q"].starts_with("'sub'")) {
                    return files(vec![]);
                }
                if self.failure == Failure::Incomplete {
                    return Reply::json(json!({"incompleteSearch": true}));
                }
                if self.failure == Failure::RepeatedPage {
                    return Reply::json(json!({"nextPageToken": "same"}));
                }
                if params["q"].starts_with("'sub'") {
                    return files(vec![
                        self.metadata("b"),
                        json!({"id": "shortcut", "name": "External.mp3",
                            "mimeType": "application/vnd.google-apps.shortcut"}),
                    ]);
                }
                assert!(params["q"].starts_with("'home'"));
                if params.contains_key("pageToken") {
                    assert_eq!(params["pageToken"], "next page");
                    files(vec![
                        folder("sub", "Nested music"),
                        json!({"id":"text", "name":"Notes.txt", "mimeType":"application/octet-stream"}),
                    ])
                } else {
                    Reply::json(json!({"files":[self.metadata("a")], "nextPageToken":"next page"}))
                }
            }
            "/drive/v3/files/a" | "/drive/v3/files/b" => {
                let id = url.path().rsplit('/').next().unwrap();
                if params.get("alt").is_some_and(|alt| alt == "media") {
                    assert_eq!(params["supportsAllDrives"], "true");
                    self.media.push(id.to_owned());
                    if id == "b"
                        && matches!(self.failure, Failure::ExpireOnce | Failure::SwitchAccount)
                    {
                        if self.failure == Failure::SwitchAccount {
                            self.account = "other-user";
                        }
                        self.failure = Failure::None;
                        let mut response = Reply::bytes(Vec::new());
                        response.status = "401 Unauthorized";
                        return response;
                    }
                    return self.media_reply(id);
                }
                let mut file = self.metadata(id);
                if id == "b" && self.failure == Failure::Changed {
                    file["headRevisionId"] = json!("new revision after download");
                }
                Reply::json(file)
            }
            path => panic!("unexpected path {path}"),
        }
    }

    fn media_reply(&self, id: &str) -> Reply {
        let mut reply = Reply::bytes(self.content(id));
        if id != "b" {
            return reply;
        }
        match self.failure {
            Failure::Checksum => reply.body.fill(0),
            Failure::Interrupted => {
                reply.length = Some(reply.body.len());
                reply.body.truncate(3);
            }
            Failure::Quota => {
                reply = Reply::json(json!({
                    "error": {"errors": [{"reason": "downloadQuotaExceeded", "message": TOKEN}]}
                }));
                reply.status = "403 Forbidden";
            }
            Failure::Redirect => {
                reply.status = "302 Found";
                reply.extra_headers = "Location: /must-not-follow\r\n".into();
            }
            Failure::Unauthorized => reply.status = "401 Unauthorized",
            _ => {}
        }
        reply
    }
}

fn mock_drive() -> (Server, Arc<Mutex<DriveFixture>>) {
    let fixture = Arc::new(Mutex::new(DriveFixture::default()));
    let remote = fixture.clone();
    (
        Server::start(move |url| remote.lock().unwrap().request(url)),
        fixture,
    )
}

#[test]
fn sync_publishes_local_snapshots_with_stable_ids_and_reuses_verified_media() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let auth = Arc::new(Auth::default());
    let drive = server.adapter(temp.path(), auth.clone());

    let first = full_sync(&drive, "root", None).unwrap();
    assert_eq!(first.folder_id, "home");
    assert_eq!(first.folder_name, "Selected folder 0");
    assert_eq!((first.downloaded, first.reused), (2, 0));
    let names = original_names(&first.root).unwrap();
    let mp3 = names
        .iter()
        .find(|(_, name)| name.as_str() == "../Álbum.MP3")
        .unwrap()
        .0;
    let flac = names
        .iter()
        .find(|(_, name)| name.as_str() == "High rate")
        .unwrap()
        .0;
    assert_eq!(fs::read(first.root.join(mp3)).unwrap(), b"alpha audio");
    assert_eq!(fs::read(first.root.join(flac)).unwrap(), b"first lossless");
    assert_eq!(&fixture.lock().unwrap().media, &["a", "b"]);

    let second = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_eq!(second.root, first.root);
    assert_eq!((second.downloaded, second.reused), (0, 2));
    assert_eq!(&fixture.lock().unwrap().media, &["a", "b"]);

    fixture.lock().unwrap().edition = 1;
    let changed = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_ne!(changed.root, first.root);
    assert_eq!((changed.downloaded, changed.reused), (1, 1));
    assert_eq!(original_names(&changed.root).unwrap()[mp3], "Renamed.mp3");
    assert_eq!(
        fs::read(changed.root.join(flac)).unwrap(),
        b"other lossless"
    );
    assert_eq!(fs::read(first.root.join(flac)).unwrap(), b"first lossless");
    assert_eq!(&fixture.lock().unwrap().media, &["a", "b", "b"]);
    assert_eq!(auth.tokens.load(Ordering::Relaxed), 3);

    fixture.lock().unwrap().account = "permission-2";
    let other = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_eq!((other.downloaded, other.reused), (2, 0));
    assert!(!other.root.join(mp3).exists());
    assert_eq!(original_names(&other.root).unwrap().len(), 2);

    drop(server);
    // Indexed paths remain ordinary files and their metadata is readable offline.
    assert_eq!(original_names(&changed.root).unwrap()[mp3], "Renamed.mp3");
    assert_eq!(fs::read(changed.root.join(mp3)).unwrap(), b"alpha audio");
}

#[test]
fn sync_without_an_active_root_reuses_only_the_committed_generation() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let first = full_sync(&drive, "home", None).unwrap();
    drive.published(&first.root, &[], None).unwrap();

    fixture.lock().unwrap().edition = 1;
    let candidate = full_sync(&drive, "home", Some(&first.root)).unwrap();
    fixture.lock().unwrap().media.clear();
    let second = full_sync(&drive, "home", None).unwrap();
    assert_ne!(second.root, candidate.root);
    assert_eq!((second.downloaded, second.reused), (1, 1));
    assert_eq!(fixture.lock().unwrap().media, ["b"]);

    // Simulate a store written before committed.json existed.
    drive
        .published(&first.root, &[], first.commit_cursor.as_deref())
        .unwrap();
    fs::remove_file(first.root.parent().unwrap().join("committed.json")).unwrap();
    let migrated = full_sync(&drive, "home", None).unwrap();
    assert_eq!((migrated.downloaded, migrated.reused), (1, 1));

    drive
        .published(&second.root, std::slice::from_ref(&first.root), None)
        .unwrap();
    let explicit = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_eq!((explicit.downloaded, explicit.reused), (1, 1));
}

#[test]
fn post_download_metadata_accepts_version_bumps_with_identical_media() {
    for (change, accepted) in [
        ("version", true),
        ("new revision", true),
        ("changed revision", false),
        ("size", false),
        ("md5", false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let audio = b"newly uploaded audio";
        let mut listed = json!({
            "id":"new", "name":"New.mp3", "mimeType":"audio/mpeg",
            "size":audio.len().to_string(), "md5Checksum":hex::encode(Md5::digest(audio)),
            "version":"2",
        });
        if matches!(change, "changed revision" | "md5") {
            listed["headRevisionId"] = json!("initial");
        }
        let mut current = listed.clone();
        current["version"] = json!("3");
        match change {
            "new revision" | "changed revision" => current["headRevisionId"] = json!("present"),
            "size" => current["size"] = json!((audio.len() + 1).to_string()),
            "md5" => current["md5Checksum"] = json!("0".repeat(32)),
            _ => {}
        }
        let server = Server::start(move |url| match url.path() {
            "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"listener"}})),
            "/drive/v3/files/home" => Reply::json(folder("home", "Music")),
            "/drive/v3/changes/startPageToken" => Reply::json(json!({"startPageToken":"start"})),
            "/drive/v3/files" => files(vec![listed.clone()]),
            "/drive/v3/files/new" if url.query_pairs().any(|(key, _)| key == "alt") => {
                Reply::bytes(audio)
            }
            "/drive/v3/files/new" => Reply::json(current.clone()),
            path => panic!("unexpected path {path}"),
        });
        let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
        let result = full_sync(&drive, "home", None);
        if accepted {
            let snapshot = result.unwrap();
            let manifest: Value = serde_json::from_reader(
                File::open(snapshot.root.join(".feoms-drive.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest["files"]["new"]["content"]["version"], "3");
            if change == "new revision" {
                assert_eq!(
                    manifest["files"]["new"]["content"]["head_revision"],
                    "present"
                );
            }
        } else {
            assert!(
                result.unwrap_err().contains("изменился при скачивании"),
                "{change}"
            );
        }
    }
}

#[test]
fn download_rejects_media_moved_to_another_parent() {
    let temp = tempfile::tempdir().unwrap();
    let audio = b"unchanged audio";
    let listed = json!({
        "id":"media", "name":"Music.flac", "mimeType":"audio/flac",
        "size":audio.len().to_string(), "md5Checksum":hex::encode(Md5::digest(audio)),
        "headRevisionId":"same-revision", "version":"1", "parents":["home"],
    });
    let mut current = listed.clone();
    current["parents"] = json!(["elsewhere"]);
    let server = Server::start(move |url| match url.path() {
        "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"parent-test"}})),
        "/drive/v3/files/home" => Reply::json(folder("home", "Music")),
        "/drive/v3/changes/startPageToken" => Reply::json(json!({"startPageToken":"start"})),
        "/drive/v3/files" => files(vec![listed.clone()]),
        "/drive/v3/files/media" if url.query_pairs().any(|(key, _)| key == "alt") => {
            Reply::bytes(audio)
        }
        "/drive/v3/files/media" => {
            let params: BTreeMap<_, _> = url.query_pairs().collect();
            assert!(params["fields"].split(',').any(|field| field == "parents"));
            Reply::json(current.clone())
        }
        path => panic!("unexpected path {path}"),
    });
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));

    assert_eq!(
        full_sync(&drive, "home", None).unwrap_err(),
        "Файл в Google Drive изменился при скачивании. Повторите синхронизацию."
    );
}

#[test]
fn failures_leave_the_previous_snapshot_intact_and_never_expose_tokens() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let auth = Arc::new(Auth::default());
    let drive = server.adapter(temp.path(), auth.clone());
    let first = full_sync(&drive, "home", None).unwrap();
    let original = original_names(&first.root).unwrap();
    let parent = first.root.parent().unwrap();
    fixture.lock().unwrap().edition = 2;

    for (failure, message) in [
        (Failure::Capability, "запретил скачивать"),
        (Failure::Checksum, "Контрольная сумма"),
        (Failure::Changed, "изменился при скачивании"),
        (Failure::Interrupted, "прочитать аудиофайл"),
        (Failure::Quota, "лимит"),
        (Failure::Redirect, "перенаправил"),
        (Failure::Unauthorized, "Срок действия доступа"),
        (Failure::Incomplete, "неполный список"),
        (Failure::RepeatedPage, "повторил страницу"),
    ] {
        fixture.lock().unwrap().failure = failure;
        let error = full_sync(&drive, "home", Some(&first.root)).unwrap_err();
        assert!(error.contains(message), "{error}");
        assert!(!error.contains(TOKEN));
        assert_eq!(original_names(&first.root).unwrap(), original);
        assert_eq!(fs::read_dir(parent).unwrap().count(), 2); // lock and committed generation
    }
    assert_eq!(auth.invalidations.load(Ordering::Relaxed), 1);

    fixture.lock().unwrap().failure = Failure::None;
    let updated = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_eq!((updated.downloaded, updated.reused), (2, 0));
    assert!(first.root.is_dir());
}

#[test]
fn reuse_repairs_a_corrupted_file_and_pruning_only_discards_older_published_scope() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let first = full_sync(&drive, "home", None).unwrap();
    let names = original_names(&first.root).unwrap();
    let mp3 = names
        .iter()
        .find(|(_, name)| name.ends_with("MP3"))
        .unwrap()
        .0;
    fs::write(first.root.join(mp3), b"wrong audio").unwrap();
    let repaired = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_eq!((repaired.downloaded, repaired.reused), (1, 1));
    assert_ne!(repaired.root, first.root);
    assert_eq!(fs::read(repaired.root.join(mp3)).unwrap(), b"alpha audio");

    fixture.lock().unwrap().edition = 1;
    let third = full_sync(&drive, "home", Some(&repaired.root)).unwrap();
    fixture.lock().unwrap().edition = 2;
    let newer = full_sync(&drive, "home", Some(&third.root)).unwrap();
    fixture.lock().unwrap().account = "permission-2";
    let other = full_sync(&drive, "home", Some(&first.root)).unwrap();
    drive.published(temp.path(), &[], None).unwrap();
    assert!(first.root.exists());
    drive
        .published(
            &third.root,
            &[first.root.join(".")],
            third.commit_cursor.as_deref(),
        )
        .unwrap();
    assert!(first.root.exists());
    drive
        .published(&third.root, &[], third.commit_cursor.as_deref())
        .unwrap();
    assert!(!first.root.exists());
    assert!(repaired.root.exists());
    assert!(third.root.exists());
    assert!(newer.root.exists());
    assert!(other.root.exists());
    assert_eq!(fs::read(third.root.join(mp3)).unwrap(), b"alpha audio");
}

#[test]
fn publication_returns_an_error_if_committed_file_cannot_be_written() {
    let temp = tempfile::tempdir().unwrap();
    let (server, _) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let snapshot = full_sync(&drive, "home", None).unwrap();
    let parent = snapshot.root.parent().unwrap();
    fs::create_dir(parent.join("committed.json")).unwrap();

    let error = drive
        .published(&snapshot.root, &[], snapshot.commit_cursor.as_deref())
        .unwrap_err();
    assert!(error.contains("Не удалось сохранить опубликованный снимок Google Drive"));
    assert!(error.contains("committed.json"));
    assert!(!parent.join("cursor.json").exists());
    assert!(snapshot.root.is_dir());
}

#[test]
fn expired_token_retries_one_file_and_checks_account() {
    for switching in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (server, fixture) = mock_drive();
        fixture.lock().unwrap().failure = if switching {
            Failure::SwitchAccount
        } else {
            Failure::ExpireOnce
        };
        let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
        let result = full_sync(&drive, "home", None);
        if switching {
            assert!(result.is_err());
            assert_eq!(fixture.lock().unwrap().media, ["a", "b"]);
        } else {
            assert_eq!(result.unwrap().downloaded, 2);
            assert_eq!(fixture.lock().unwrap().media, ["a", "b", "b"]);
        }
    }
}

#[cfg(desktop)]
#[test]
#[ignore = "requires FFmpeg, ffprobe, libmpv and a working audio output"]
fn plays_downloaded_mp3_and_high_rate_flac_after_offline_restart() {
    use crate::{
        application::{drive::Drive, Command, Reply as AppReply, Service},
        domain::Phase,
        infrastructure::{audio::AudioEngine, database::DeviceDatabase},
        presentation::agent,
    };

    let fixtures = tempfile::tempdir().unwrap();
    let media: BTreeMap<_, _> = [("mp3", 44_100), ("flac", 192_000)]
        .into_iter()
        .map(|(format, rate)| {
            let filename = format!("Offline.{format}");
            let path = fixtures.path().join(&filename);
            let result = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("anullsrc=r={rate}:cl=stereo"))
                .args(["-t", "5"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let bytes = fs::read(path).unwrap();
            let checksum = hex::encode(Md5::digest(&bytes));
            let metadata = json!({
                "id": format,
                "name": filename,
                "mimeType": if format == "mp3" { "audio/mpeg" } else { "audio/flac" },
                "size": bytes.len().to_string(),
                "md5Checksum": checksum,
                "version": "1",
                "capabilities": { "canDownload": true },
            });
            (format, (metadata, bytes))
        })
        .collect();
    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let server = Server::with_requests(move |request| {
        let url = &request.url;
        match url.path() {
            "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"offline-test"}})),
            "/drive/v3/changes/startPageToken" => {
                Reply::json(json!({"startPageToken":"offline-start"}))
            }
            "/drive/v3/files/home" => Reply::json(writable("home", "FEOMS")),
            "/drive/v3/files"
                if url
                    .query_pairs()
                    .any(|(key, value)| key == "q" && value.contains("name = 'FEOMS'")) =>
            {
                files(vec![writable("home", "FEOMS")])
            }
            "/drive/v3/files" => files(
                media
                    .values()
                    .map(|(metadata, _)| metadata.clone())
                    .collect(),
            ),
            path => {
                let (metadata, bytes) = &media[path.rsplit('/').next().unwrap()];
                if url
                    .query_pairs()
                    .any(|(param, value)| param == "alt" && value == "media")
                {
                    if metadata["id"] == "flac" {
                        if request.headers["range"].starts_with("bytes=0-") {
                            return Reply::bytes(&bytes[..128])
                                .status("206 Partial Content")
                                .header("Content-Range", &format!("bytes 0-127/{}", bytes.len()));
                        }
                        paused_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                    request.range_reply(bytes)
                } else {
                    Reply::json(metadata.clone())
                }
            }
        }
    });

    let profile = tempfile::tempdir().unwrap();
    let address = server.address;
    let auth = Arc::new(Auth::default());
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let service = || {
        let started = started_tx.clone();
        let mut remote =
            GoogleDrive::new(profile.path().join("drive"), auth.clone(), move |page| {
                started.send(page).unwrap();
            });
        remote.endpoint = format!("http://{}/drive/v3", address);
        let database = DeviceDatabase::open(profile.path()).unwrap();
        Arc::new(
            Service::with_stores(
                Box::new(database.clone()),
                Box::new(AudioEngine::new()),
                Some(Drive {
                    auth: auth.clone(),
                    remote: Box::new(remote),
                }),
                Arc::new(database.clone()),
                Arc::new(database),
            )
            .unwrap(),
        )
    };
    let online = service();
    // The long interval proves that consent wakes the worker immediately.
    let mut background = online
        .start_background_sync(Duration::from_secs(600), Duration::from_secs(600))
        .unwrap();
    online.execute(Command::DriveConnect).unwrap();
    let start = started_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert_eq!(start.total, 2);
    assert_eq!(start.tracks[0].id, "flac");
    assert_eq!(
        start.tracks[0].phase,
        crate::application::drive::DownloadPhase::Downloading
    );
    assert_eq!(start.tracks[0].received_bytes, 0);
    paused_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    let app_queue = serde_json::to_value(
        online
            .execute(Command::DriveDownloads {
                offset: None,
                limit: None,
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(app_queue["total"], 2);
    assert_eq!(app_queue["tracks"][0]["id"], "flac");
    assert_eq!(app_queue["tracks"][0]["phase"], "downloading");
    assert_eq!(app_queue["tracks"][0]["received_bytes"], 128);
    assert_eq!(app_queue["tracks"][1]["phase"], "queued");
    let live_agent = agent::start(online.clone(), profile.path()).unwrap();
    let connection: Value =
        serde_json::from_slice(&fs::read(profile.path().join("agent.json")).unwrap()).unwrap();
    let from_mcp: Value = reqwest::blocking::Client::new().post(connection["mcp_url"].as_str().unwrap())
        .bearer_auth(connection["token"].as_str().unwrap())
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_drive_downloads","arguments":{}}}))
        .send().unwrap().error_for_status().unwrap().json().unwrap();
    assert_eq!(from_mcp["result"]["structuredContent"], app_queue);
    resume_tx.send(()).unwrap();
    drop(live_agent);
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let saved = loop {
        let AppReply::Library(library) = online.execute(Command::Library).unwrap() else {
            unreachable!()
        };
        if library.tracks.len() == 2 {
            break library;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "automatic sync timed out"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let album_id = "personal:favorites";
    for track in &saved.tracks {
        online
            .execute(Command::SetAlbumTrack {
                id: album_id.into(),
                track_id: track.id.clone(),
                included: true,
            })
            .unwrap();
    }
    background.shutdown(Duration::from_secs(2));
    drop(background);
    drop(online);
    drop(server);

    let online_tokens = auth.tokens.load(Ordering::Relaxed);
    let offline = service();
    let AppReply::Library(library) = offline.execute(Command::Library).unwrap() else {
        panic!("offline startup did not load a library")
    };
    assert_eq!(library.tracks, saved.tracks);
    let AppReply::Tracks(album_tracks) = offline
        .execute(Command::GetAlbumTracks {
            id: album_id.into(),
        })
        .unwrap()
    else {
        panic!("offline startup did not load album tracks")
    };
    assert_eq!(album_tracks.len(), 2);
    let mut monitor = offline.start_playback_monitor(|_| |_| {}).unwrap();
    let agent = agent::start(offline.clone(), profile.path()).unwrap();
    let discovery: Value =
        serde_json::from_slice(&fs::read(profile.path().join("agent.json")).unwrap()).unwrap();
    let client = reqwest::blocking::Client::new();
    let agent_command = |op: &str| -> Value {
        client
            .post(discovery["url"].as_str().unwrap())
            .bearer_auth(discovery["token"].as_str().unwrap())
            .json(&json!({"op": op}))
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .unwrap()
    };
    let mcp_call = |name: &str, arguments: Value| -> Value {
        let response: Value = client.post(discovery["mcp_url"].as_str().unwrap())
            .bearer_auth(discovery["token"].as_str().unwrap())
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
            .send().unwrap().error_for_status().unwrap().json().unwrap();
        assert!(
            response["result"]["structuredContent"].is_object(),
            "{response}"
        );
        response["result"]["structuredContent"].clone()
    };
    assert_eq!(
        agent_command("library")["tracks"].as_array().unwrap().len(),
        2
    );
    for (codec, sample_rate) in [("mp3", 44_100), ("flac", 192_000)] {
        let track = library
            .tracks
            .iter()
            .find(|track| track.codec == codec)
            .unwrap();
        assert_eq!(track.title, format!("Offline.{codec}"));
        assert_eq!(track.sample_rate_hz, Some(sample_rate));
        let AppReply::Playback(playing) = offline
            .execute(Command::PlayContext {
                kind: crate::domain::PlaybackContextKind::Album,
                id: Some(album_id.into()),
                name: None,
                track_ids: None,
                start_track_id: Some(track.id.clone()),
            })
            .unwrap()
        else {
            panic!("play did not return playback state")
        };
        assert_eq!(playing.phase, Phase::Playing);
        assert_eq!(playing.context_name.as_deref(), Some("Избранное"));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while agent_command("state")["position_secs"].as_f64().unwrap() < 0.18 {
            assert!(
                std::time::Instant::now() < deadline,
                "playback did not advance"
            );
            thread::sleep(Duration::from_millis(35));
        }
        assert_eq!(mcp_call("pause_playback", json!({}))["phase"], "paused");
        let AppReply::Playback(paused) = offline.execute(Command::State).unwrap() else {
            panic!("state did not return playback state")
        };
        assert_eq!(paused.phase, Phase::Paused);
        let end = track.duration_secs.unwrap();
        let edge = mcp_call("seek_playback", json!({"position_secs": end}));
        assert_eq!(edge["phase"], "paused");
        assert!(edge["position_secs"].as_f64().unwrap() > end - 0.1);
        assert_eq!(
            mcp_call("seek_playback", json!({"position_secs":3.1}))["phase"],
            "paused"
        );
        offline.execute(Command::Resume).unwrap();
        assert_eq!(agent_command("state")["phase"], "playing");
        offline.execute(Command::Stop).unwrap();
    }
    let history = mcp_call("get_listening_history", json!({"limit": 1}));
    assert_eq!(history["total_sessions"], 2);
    assert_eq!(history["entries"].as_array().unwrap().len(), 1);
    let total_ms = history["total_ms"].as_u64().unwrap();
    assert!(
        (200..5000).contains(&total_ms),
        "unexpected listening time {total_ms}"
    );
    drop(agent);
    monitor.shutdown();
    drop(monitor);
    drop(offline);
    let restarted = service();
    let persisted = serde_json::to_value(
        restarted
            .execute(Command::ListeningHistory {
                offset: None,
                limit: None,
                query: None,
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(persisted["total_ms"], total_ms);
    assert_eq!(persisted["total_sessions"], 2);
    assert_eq!(auth.tokens.load(Ordering::Relaxed), online_tokens);
}

fn writable(id: &str, name: &str) -> Value {
    let mut file = folder(id, name);
    file["capabilities"]["canAddChildren"] = json!(true);
    file
}

#[test]
fn writable_folder_recovers_creation_and_remembers_account_identity_and_renames() {
    #[derive(Default)]
    struct State {
        account: usize,
        posts: usize,
        generations: usize,
        lookups: usize,
        fail_first_reconciliation: bool,
        renamed: bool,
    }
    let state = Arc::new(Mutex::new(State::default()));
    let requests = state.clone();
    let server = Server::with_requests(move |request| {
        let mut state = requests.lock().unwrap();
        let params: BTreeMap<_, _> = request.url.query_pairs().collect();
        match (request.method.as_str(), request.url.path()) {
            ("GET", "/drive/v3/about") => {
                Reply::json(json!({"user":{"permissionId":format!("account-{}",state.account)}}))
            }
            ("GET", "/drive/v3/files") if params["q"].starts_with("'root'") => {
                assert!(params["q"].starts_with("'root' in parents and trashed = false"));
                assert!(params["q"].contains("and name = 'FEOMS'"));
                assert!(params["fields"].contains("capabilities(canDownload,canAddChildren)"));
                if state.account == 0 {
                    if state.posts > 0 && !state.renamed {
                        files(vec![writable("generated-folder", "FEOMS")])
                    } else {
                        files(vec![])
                    }
                } else {
                    let mut trashed = writable("a-trashed", "FEOMS");
                    trashed["trashed"] = json!(true);
                    files(vec![
                        writable("z-folder", "FEOMS"),
                        folder("a-unwritable", "FEOMS"),
                        trashed,
                        writable("b-folder", "FEOMS"),
                    ])
                }
            }
            ("GET", "/drive/v3/files/generateIds") => {
                assert_eq!(params["count"], "1");
                assert_eq!(params["space"], "drive");
                state.generations += 1;
                Reply::json(json!({"ids":["generated-folder"]}))
            }
            ("POST", "/drive/v3/files") => {
                assert_eq!(params["supportsAllDrives"], "true");
                assert_eq!(
                    serde_json::from_slice::<Value>(&request.body).unwrap(),
                    json!({"id":"generated-folder", "name":"FEOMS", "mimeType":FOLDER, "parents":["root"]})
                );
                state.posts += 1;
                state.fail_first_reconciliation = true;
                Reply::bytes([]).disconnect()
            }
            ("GET", "/drive/v3/files/generated-folder") => {
                assert_eq!(state.account, 0);
                state.lookups += 1;
                if std::mem::take(&mut state.fail_first_reconciliation) {
                    return Reply::bytes([]).status("503 Service Unavailable");
                }
                let name = if state.renamed {
                    "My saved music"
                } else {
                    "FEOMS"
                };
                Reply::json(writable("generated-folder", name))
            }
            ("GET", "/drive/v3/files") => {
                assert!(
                    params["q"].starts_with("'b-folder'") || params["q"].starts_with("'z-folder'")
                );
                files(vec![])
            }
            other => panic!("unexpected request {other:?}"),
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let auth = Arc::new(Auth::default());
    let drive = server.adapter(temp.path(), auth.clone());
    assert_eq!(drive.writable_folder(), None);
    assert!(drive.ensure_writable_folder().is_err());
    assert_eq!(drive.writable_folder(), None);
    let drive = server.adapter(temp.path(), auth.clone());
    assert_eq!(
        drive.ensure_writable_folder().unwrap().id,
        "generated-folder"
    );
    state.lock().unwrap().renamed = true;
    let renamed = drive.ensure_writable_folder().unwrap();
    assert_eq!(renamed.name, "My saved music");

    let token_calls = auth.tokens.load(Ordering::Relaxed);
    assert_eq!(drive.writable_folder(), Some(renamed.clone()));
    assert_eq!(auth.tokens.load(Ordering::Relaxed), token_calls);
    state.lock().unwrap().account = 1;
    assert_eq!(drive.ensure_writable_folder().unwrap().id, "b-folder");
    assert_eq!(drive.ensure_writable_folder().unwrap().id, "b-folder");
    state.lock().unwrap().account = 0;
    assert_eq!(drive.ensure_writable_folder().unwrap(), renamed);
    let state = state.lock().unwrap();
    assert_eq!((state.posts, state.generations, state.lookups), (1, 1, 4));
    let registry = fs::read_to_string(temp.path().join("writable.json")).unwrap();
    assert!(!registry.contains("account-0") && !registry.contains("account-1"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = fs::metadata(temp.path().join("writable.json")).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn writable_folder_reconciles_concurrent_duplicates_and_reports_music_conflicts() {
    let state = Arc::new(Mutex::new((false, false, false)));
    let remote = state.clone();
    let server = Server::with_requests(move |request| {
        let mut state = remote.lock().unwrap();
        let params: BTreeMap<_, _> = request.url.query_pairs().collect();
        match (request.method.as_str(), request.url.path()) {
            ("GET", "/drive/v3/about") => {
                Reply::json(json!({"user":{"permissionId":"same-account"}}))
            }
            ("GET", "/drive/v3/files/generateIds") => Reply::json(json!({"ids":["z-folder"]})),
            ("POST", "/drive/v3/files") => {
                assert!(!state.0);
                assert_eq!(
                    serde_json::from_slice::<Value>(&request.body).unwrap()["id"],
                    "z-folder"
                );
                // The other device creates its own folder before the post-create listing.
                state.0 = true;
                Reply::json(writable("z-folder", "FEOMS"))
            }
            ("GET", "/drive/v3/files") if params["q"].starts_with("'root'") => {
                if state.0 {
                    files(vec![
                        writable("z-folder", "FEOMS"),
                        writable("a-folder", "FEOMS"),
                    ])
                } else {
                    files(vec![])
                }
            }
            ("GET", "/drive/v3/files") if params["q"].starts_with("'a-folder'") && state.1 => {
                files(vec![folder("nested", "Album")])
            }
            ("GET", "/drive/v3/files") if params["q"].starts_with("'nested'") => files(vec![
                json!({"id":"one", "name":"One.mp3", "mimeType":"audio/mpeg"}),
            ]),
            ("GET", "/drive/v3/files") if params["q"].starts_with("'z-folder'") && state.2 => {
                assert!(
                    !params.contains_key("pageToken"),
                    "stop after finding the first audio file"
                );
                Reply::json(json!({"nextPageToken":"more", "files":[
                    {"id":"two", "name":"Two.flac", "mimeType":"audio/flac"}
                ]}))
            }
            ("GET", "/drive/v3/files") => files(vec![]),
            other => panic!("unexpected request {other:?}"),
        }
    });
    let dir1 = tempfile::tempdir().unwrap();
    let dir2 = tempfile::tempdir().unwrap();
    let first = server.adapter(dir1.path(), Arc::new(Auth::default()));
    let second = server.adapter(dir2.path(), Arc::new(Auth::default()));
    for drive in [&first, &second] {
        assert_eq!(drive.ensure_writable_folder().unwrap().id, "a-folder");
    }
    state.lock().unwrap().2 = true;
    thread::scope(|scope| {
        let one = scope.spawn(|| first.ensure_writable_folder().unwrap());
        let two = scope.spawn(|| second.ensure_writable_folder().unwrap());
        assert_eq!(one.join().unwrap().id, "z-folder");
        assert_eq!(two.join().unwrap().id, "z-folder");
    });
    state.lock().unwrap().1 = true;
    for drive in [&first, &second] {
        let error = drive.ensure_writable_folder().unwrap_err();
        assert!(error.contains("несколько папок FEOMS с музыкой"));
    }
}

#[test]
fn disconnect_clears_the_writable_pointer_and_snapshot_accounts_stay_isolated() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    assert_eq!(drive.ensure_writable_folder().unwrap().id, "permission-1");
    let first = full_sync(&drive, "home", None).unwrap();
    drive
        .published(&first.root, &[], first.commit_cursor.as_deref())
        .unwrap();
    assert!(drive.account_matches(&first.root).unwrap());

    drive.on_disconnect();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    assert_eq!(drive.writable_folder(), None);
    fixture.lock().unwrap().account = "permission-2";
    assert!(!drive.account_matches(&first.root).unwrap());
    assert!(!drive.account_matches(temp.path()).unwrap());
    assert_eq!(drive.ensure_writable_folder().unwrap().id, "permission-2");
    assert_eq!(original_names(&first.root).unwrap().len(), 2);
    let registry: Value =
        serde_json::from_reader(File::open(temp.path().join("writable.json")).unwrap()).unwrap();
    assert_eq!(registry["accounts"].as_object().unwrap().len(), 2);
}

#[test]
fn background_idle_uses_only_published_cursor_without_hashing_or_listing_even_when_empty() {
    for empty in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (server, fixture) = mock_drive();
        fixture.lock().unwrap().empty = empty;
        let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
        let first = full_sync(&drive, "home", None).unwrap();
        let folder = first.root.parent().unwrap();
        assert!(!folder.join("cursor.json").exists());
        let names = original_names(&first.root).unwrap();
        if let Some(track) = names.keys().next() {
            // Missing media would make full reconciliation attempt a download.
            fs::remove_file(first.root.join(track)).unwrap();
        }
        drive
            .published(&first.root, &[], first.commit_cursor.as_deref())
            .unwrap();
        let cursor_path = folder.join("cursor.json");
        let original_cursor = fs::read(&cursor_path).unwrap();
        let dirs = fs::read_dir(folder).unwrap().count();
        fixture.lock().unwrap().calls.clear();

        let idle = drive
            .sync(
                "home",
                Some(&first.root),
                SyncMode::Background,
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(idle.root, first.root);
        assert!(!idle.changed);
        assert_eq!(
            (idle.downloaded, idle.reused, idle.removed),
            (0, names.len(), 0)
        );
        assert_eq!(idle.commit_cursor.as_deref(), Some("next-start"));
        assert_eq!(fs::read_dir(folder).unwrap().count(), dirs);
        assert_eq!(fs::read(&cursor_path).unwrap(), original_cursor);
        assert_eq!(
            fixture.lock().unwrap().calls,
            [
                "/drive/v3/about",
                "/drive/v3/files/home",
                "/drive/v3/changes"
            ]
        );
        drive
            .published(&idle.root, &[], idle.commit_cursor.as_deref())
            .unwrap();
        assert_ne!(fs::read(cursor_path).unwrap(), original_cursor);
        if empty {
            let full = full_sync(&drive, "home", Some(&first.root)).unwrap();
            assert!(!full.changed);
            assert_eq!(full.root, first.root);
        }
    }
}

#[test]
fn background_skips_unrelated_changes_and_reconciles_changes_inside_subfolders() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let first = full_sync(&drive, "home", None).unwrap();
    drive
        .published(&first.root, &[], first.commit_cursor.as_deref())
        .unwrap();
    let track = original_names(&first.root)
        .unwrap()
        .into_keys()
        .next()
        .unwrap();
    fs::remove_file(first.root.join(track)).unwrap();
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.changes = vec![json!({
            "fileId":"document","removed":false,
            "file":{"id":"document","name":"Notes","mimeType":"application/vnd.google-apps.document",
                "trashed":false,"parents":["elsewhere"]},
        })];
        fixture.calls.clear();
        fixture.media.clear();
    }
    let cancel = AtomicBool::new(false);
    let idle = drive
        // With a desktop local folder active only the cache knows the last Drive root.
        .sync("home", None, SyncMode::Background, &cancel)
        .unwrap();
    assert_eq!(idle.root, first.root);
    assert!(!idle.changed);
    assert_eq!(idle.commit_cursor.as_deref(), Some("next-start"));
    {
        let mut fixture = fixture.lock().unwrap();
        assert!(fixture.media.is_empty());
        assert_eq!(
            fixture.calls,
            [
                "/drive/v3/about",
                "/drive/v3/files/home",
                "/drive/v3/changes",
                "/drive/v3/changes",
            ]
        );
        fixture.calls.clear();
        fixture.changes[0]["file"]["parents"] = json!(["sub"]);
    }
    drive
        .published(&idle.root, &[], idle.commit_cursor.as_deref())
        .unwrap();

    let repaired = drive
        .sync("home", Some(&first.root), SyncMode::Background, &cancel)
        .unwrap();
    assert!(repaired.changed);
    assert_eq!((repaired.downloaded, repaired.reused), (1, 1));
    assert!(fixture
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|path| path == "/drive/v3/files"));
}

#[test]
fn background_reconciles_without_requesting_pages_after_a_relevant_change() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let first = full_sync(&drive, "home", None).unwrap();
    drive
        .published(&first.root, &[], first.commit_cursor.as_deref())
        .unwrap();
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.edition = 1;
        fixture.changes = vec![json!({
            "fileId":"b", "file":{"id":"b", "parents":["sub"]},
        })];
        fixture.changes_on_first_page = true;
        fixture.calls.clear();
    }

    let synced = drive
        .sync(
            "home",
            Some(&first.root),
            SyncMode::Background,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(synced.changed);
    assert_eq!(synced.commit_cursor.as_deref(), Some("start-1"));
    assert_eq!(
        fixture
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|path| path.as_str() == "/drive/v3/changes")
            .count(),
        1
    );
}

#[test]
fn reconciliation_uses_published_generation_and_counts_rename_removal_and_repairs() {
    let temp = tempfile::tempdir().unwrap();
    let (server, fixture) = mock_drive();
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let first = full_sync(&drive, "home", None).unwrap();
    drive
        .published(&first.root, &[], first.commit_cursor.as_deref())
        .unwrap();

    fixture.lock().unwrap().edition = 2;
    let unpublished = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert_eq!(unpublished.downloaded, 2);

    fixture.lock().unwrap().edition = 0;
    let unchanged = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert!(!unchanged.changed);
    assert_eq!(unchanged.root, first.root);
    assert_eq!((unchanged.downloaded, unchanged.reused), (0, 2));

    {
        let mut fixture = fixture.lock().unwrap();
        fixture.edition = 1;
        fixture.rename_only = true;
    }
    let renamed = full_sync(&drive, "home", Some(&first.root)).unwrap();
    assert!(renamed.changed);
    assert!(renamed.root > unpublished.root);
    assert_eq!(
        (renamed.downloaded, renamed.reused, renamed.removed),
        (0, 2, 0)
    );
    let track = original_names(&renamed.root)
        .unwrap()
        .into_iter()
        .find(|(_, name)| name == "Renamed.mp3")
        .unwrap()
        .0;
    let expected = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"alpha audio"));
    assert_eq!(
        drive
            .track_identity(&renamed.root, &track.replace('/', "\\"))
            .unwrap()
            .1,
        expected,
    );
    assert!(drive.track_identity(temp.path(), &track).is_none());

    drive
        .published(&renamed.root, &[], renamed.commit_cursor.as_deref())
        .unwrap();
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.removed_b = true;
        fixture.changes = vec![json!({"fileId":"b","removed": true})];
        fixture.calls.clear();
    }
    let full_removal = full_sync(&drive, "home", Some(&renamed.root)).unwrap();
    assert!(full_removal.changed);
    assert_eq!(
        (
            full_removal.downloaded,
            full_removal.reused,
            full_removal.removed
        ),
        (0, 1, 1)
    );
    fixture.lock().unwrap().calls.clear();

    let removed = drive
        .sync(
            "home",
            Some(&renamed.root),
            SyncMode::Background,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(removed.changed);
    assert_eq!(
        (removed.downloaded, removed.reused, removed.removed),
        (0, 1, 1)
    );
    assert_eq!(
        &fixture.lock().unwrap().calls[2..6],
        [
            "/drive/v3/changes",
            "/drive/v3/changes",
            "/drive/v3/changes/startPageToken",
            "/drive/v3/files"
        ]
    );
    drive
        .published(&removed.root, &[], removed.commit_cursor.as_deref())
        .unwrap();

    fixture.lock().unwrap().expired_cursor = true;
    let expired = drive
        .sync(
            "home",
            Some(&removed.root),
            SyncMode::Background,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(!expired.changed && expired.root == removed.root);

    fs::write(removed.root.join(&track), b"wrong audio").unwrap();
    let repaired = full_sync(&drive, "home", Some(&removed.root)).unwrap();
    assert!(repaired.changed);
    assert_eq!(
        (repaired.downloaded, repaired.reused, repaired.removed),
        (1, 0, 0)
    );
    assert_eq!(fs::read(repaired.root.join(track)).unwrap(), b"alpha audio");
}

const TEST_CHUNK: usize = 8 * 1024 * 1024;
const WAV_SIZE: usize = TEST_CHUNK + 128;

fn wav_fixture(path: &Path) -> Vec<u8> {
    let mut wav = Vec::with_capacity(WAV_SIZE);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((WAV_SIZE - 8) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&44_100u32.to_le_bytes());
    wav.extend_from_slice(&88_200u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&((WAV_SIZE - 44) as u32).to_le_bytes());
    wav.resize(TEST_CHUNK, 0x01);
    wav.resize(WAV_SIZE, 0x02);
    fs::write(path, &wav).unwrap();
    wav
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadCase {
    LostFinal,
    LostFinalAndLookup,
    ExpiredSession,
    SwitchedAccount,
    Cancelled,
    ForeignSession,
}

#[derive(Debug, Default)]
struct UploadRequests {
    generated: usize,
    sessions: usize,
    chunks: usize,
    account_checks: usize,
    status_checks: usize,
    file_checks: usize,
    committed: bool,
}

fn upload_server(
    case: UploadCase,
    wav: Vec<u8>,
    cancel: Arc<AtomicBool>,
) -> (Server, Arc<Mutex<UploadRequests>>) {
    let counts = Arc::new(Mutex::new(UploadRequests::default()));
    let requests = counts.clone();
    let uploaded = json!({
        "id":"track-id", "name":"Music.wav", "mimeType":"audio/wav",
        "size":wav.len().to_string(), "md5Checksum":hex::encode(Md5::digest(&wav)),
        "parents":["destination"],
    });
    let server = Server::with_requests(move |request| {
        let mut c = requests.lock().unwrap();
        let params: BTreeMap<_, _> = request.url.query_pairs().collect();
        match (request.method.as_str(), request.url.path()) {
            ("GET", "/drive/v3/about") => {
                c.account_checks += 1;
                let id = if case == UploadCase::SwitchedAccount && c.account_checks > 1 {
                    "other-upload-user"
                } else {
                    "upload-user"
                };
                Reply::json(json!({"user":{"permissionId":id}}))
            }
            ("GET", "/drive/v3/files") => files(vec![writable("destination", "FEOMS")]),
            ("GET", "/drive/v3/files/generateIds") => {
                assert_eq!(params["count"], "1");
                assert_eq!(params["space"], "drive");
                c.generated += 1;
                Reply::json(json!({"ids":["track-id"]}))
            }
            ("GET", "/drive/v3/files/track-id") => {
                c.file_checks += 1;
                if c.committed {
                    if case == UploadCase::LostFinalAndLookup && c.file_checks == 2 {
                        return Reply::bytes([]).status("503 Service Unavailable");
                    }
                    Reply::json(uploaded.clone())
                } else {
                    Reply::bytes([]).status("404 Not Found")
                }
            }
            ("POST", "/upload/drive/v3/files") => {
                c.sessions += 1;
                assert_eq!(params["uploadType"], "resumable");
                assert_eq!(params["supportsAllDrives"], "true");
                assert_eq!(
                    request.headers["content-type"],
                    "application/json; charset=UTF-8"
                );
                assert_eq!(request.headers["x-upload-content-type"], "audio/wav");
                assert_eq!(
                    request.headers["x-upload-content-length"],
                    WAV_SIZE.to_string()
                );
                assert_eq!(
                    serde_json::from_slice::<Value>(&request.body).unwrap(),
                    json!({"id":"track-id", "name":"Music.wav", "parents":["destination"]})
                );
                let location = if case == UploadCase::ForeignSession {
                    "http://example.invalid/session".to_owned()
                } else {
                    request
                        .url
                        .join(&format!("/session/{}", c.sessions))
                        .unwrap()
                        .to_string()
                };
                Reply::bytes([]).header("Location", &location)
            }
            ("PUT", path) if path.starts_with("/session/") => {
                let range = &request.headers["content-range"];
                assert_eq!(request.headers["content-type"], "audio/wav");
                if range == &format!("bytes */{WAV_SIZE}") {
                    c.status_checks += 1;
                    assert!(request.body.is_empty());
                    if case == UploadCase::ExpiredSession {
                        return Reply::bytes([]).status("410 Gone");
                    }
                    assert!(matches!(
                        case,
                        UploadCase::LostFinal | UploadCase::LostFinalAndLookup
                    ));
                    return Reply::bytes([])
                        .status("308 Resume Incomplete")
                        .header("Range", &format!("bytes=0-{}", TEST_CHUNK - 1));
                }

                c.chunks += 1;
                if range == &format!("bytes 0-{}/{WAV_SIZE}", TEST_CHUNK - 1) {
                    assert_eq!(request.body, &wav[..TEST_CHUNK]);
                    if case == UploadCase::Cancelled && c.sessions == 1 {
                        cancel.store(true, Ordering::Release);
                    }
                    return Reply::bytes([])
                        .status("308 Resume Incomplete")
                        .header("Range", &format!("bytes=0-{}", TEST_CHUNK - 1));
                }
                assert_eq!(
                    range,
                    &format!("bytes {TEST_CHUNK}-{}/{WAV_SIZE}", WAV_SIZE - 1)
                );
                assert_eq!(request.body, &wav[TEST_CHUNK..]);
                if c.chunks == 2 {
                    return Reply::bytes([]).status("401 Unauthorized");
                }
                c.committed = true;
                if matches!(case, UploadCase::LostFinal | UploadCase::LostFinalAndLookup) {
                    return Reply::bytes([]).disconnect();
                }
                Reply::json(uploaded.clone()).status("201 Created")
            }
            other => panic!("unexpected request {other:?}"),
        }
    });
    (server, counts)
}

#[test]
fn resumable_upload_reconciles_without_duplicates_or_cross_account_writes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Music.wav");
    let wav = wav_fixture(&path);
    for (case, sessions, chunks, statuses, file_checks) in [
        (UploadCase::LostFinal, 1, 3, 1, 2),
        (UploadCase::ExpiredSession, 2, 4, 1, 2),
        (UploadCase::SwitchedAccount, 1, 2, 0, 0),
        (UploadCase::Cancelled, 1, 1, 0, 0),
        (UploadCase::ForeignSession, 1, 0, 0, 0),
    ] {
        let cancel = Arc::new(AtomicBool::new(false));
        let (server, counts) = upload_server(case, wav.clone(), cancel.clone());
        let auth = Auth::default();
        let endpoint = format!("http://{}/drive/v3", server.address);
        let upload_endpoint = format!("http://{}/upload/drive/v3", server.address);
        let api = DriveApi::new(&endpoint, &upload_endpoint, &auth).unwrap();
        let id = api.generate_id().unwrap();
        let result = api.upload(
            Upload {
                id: &id,
                parent: "destination",
                name: "Music.wav",
                mime: "audio/wav",
                size: WAV_SIZE as u64,
                md5: &hex::encode(Md5::digest(&wav)),
            },
            File::open(&path).unwrap(),
            false,
            &cancel,
        );
        match case {
            UploadCase::Cancelled => assert!(result.unwrap_err().contains("отменена")),
            UploadCase::SwitchedAccount => {
                assert!(result.unwrap_err().contains("Аккаунт Google изменился"))
            }
            UploadCase::ForeignSession => {
                assert!(result.unwrap_err().contains("недопустимый адрес"))
            }
            UploadCase::LostFinal | UploadCase::ExpiredSession => {
                assert_eq!(result.unwrap().id, "track-id")
            }
            UploadCase::LostFinalAndLookup => unreachable!(),
        }
        let c = counts.lock().unwrap();
        assert_eq!(
            (
                c.generated,
                c.sessions,
                c.chunks,
                c.status_checks,
                c.file_checks
            ),
            (1, sessions, chunks, statuses, file_checks),
            "{case:?}: {c:?}"
        );
        let refreshed = matches!(
            case,
            UploadCase::LostFinal | UploadCase::ExpiredSession | UploadCase::SwitchedAccount
        );
        assert_eq!(
            auth.invalidations.load(Ordering::Relaxed),
            usize::from(refreshed)
        );
    }
}

#[test]
fn upload_retries_reconcile_or_reuse_the_persisted_file_id() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Music.wav");
    let wav = wav_fixture(&path);
    for (case, sessions, chunks) in [
        (UploadCase::LostFinalAndLookup, 1, 3),
        (UploadCase::Cancelled, 2, 3),
    ] {
        let cache = tempfile::tempdir().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (server, counts) = upload_server(case, wav.clone(), cancel.clone());
        let auth = Arc::new(Auth::default());
        let drive = server.adapter(cache.path(), auth.clone());
        let first = drive.upload(std::slice::from_ref(&path), &cancel).unwrap();
        assert!(first.uploaded.is_empty());
        assert_eq!(first.failed.len(), 1);
        let pending = cache
            .path()
            .join(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
                b"upload-user",
            )))
            .join("pending-uploads.json");
        let entries: Value = serde_json::from_reader(File::open(&pending).unwrap()).unwrap();
        assert_eq!(entries[0]["id"], "track-id");
        assert_eq!(
            entries[0]["local_sha256"],
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&wav))
        );

        cancel.store(false, Ordering::Release);
        let drive = server.adapter(cache.path(), auth);
        let second = drive.upload(std::slice::from_ref(&path), &cancel).unwrap();
        assert!(second.failed.is_empty(), "{:?}", second.failed);
        assert_eq!(second.uploaded.len(), 1);
        assert_eq!(second.uploaded[0].file_id, "track-id");
        assert_eq!(fs::read_to_string(pending).unwrap(), "[]");
        let counts = counts.lock().unwrap();
        assert!(counts.committed);
        assert_eq!(
            (counts.generated, counts.sessions, counts.chunks),
            (1, sessions, chunks)
        );
        let checks = if case == UploadCase::LostFinalAndLookup {
            3
        } else {
            1
        };
        assert_eq!(counts.file_checks, checks);
    }
}

#[test]
fn upload_batches_report_valid_audio_and_invalid_files_individually() {
    if let Err(error) = Probe::discover() {
        eprintln!("Skipping audio upload integration test without the system audio probe: {error}");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Music.wav");
    let wav = wav_fixture(&path);
    let invalid = temp.path().join("Not music.mp3");
    fs::write(&invalid, b"plain text").unwrap();
    let mut paths = vec![invalid.clone(), path.clone(), PathBuf::from("relative.wav")];
    #[cfg(unix)]
    {
        let link = temp.path().join("Link.wav");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        paths.push(link);
    }
    let hidden = temp.path().join(".hidden.wav");
    fs::hard_link(&path, &hidden).unwrap();
    paths.push(hidden);
    let cancel = Arc::new(AtomicBool::new(false));
    let (server, counts) = upload_server(UploadCase::LostFinal, wav, cancel.clone());
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));

    let report = drive.upload(&paths, &cancel).unwrap();
    assert_eq!(
        (report.folder_id.as_str(), report.folder_name.as_str()),
        ("destination", "FEOMS")
    );
    assert!(!report.synced && !report.published_to_library && report.sync_error.is_none());
    assert_eq!(report.uploaded.len(), 1);
    assert_eq!(report.uploaded[0].path, path);
    assert_eq!(report.uploaded[0].file_id, "track-id");
    assert_eq!(report.uploaded[0].name, "Music.wav");
    assert_eq!(report.uploaded[0].size, WAV_SIZE as u64);
    assert!(report.uploaded[0].md5.is_some());
    assert_eq!(
        report
            .failed
            .iter()
            .map(|failure| &failure.path)
            .collect::<Vec<_>>(),
        paths
            .iter()
            .filter(|candidate| *candidate != &path)
            .collect::<Vec<_>>(),
    );
    assert_eq!(counts.lock().unwrap().generated, 1);
}

#[test]
fn download_assembles_verified_ranges_and_renews_access_between_chunks() {
    let temp = tempfile::tempdir().unwrap();
    let chunk = api::DOWNLOAD_CHUNK_SIZE as usize;
    let mut bytes = vec![0x42; chunk];
    bytes.extend_from_slice(b"final audio bytes");
    let digest = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let ranges = Arc::new(Mutex::new(Vec::new()));
    let requested = ranges.clone();
    let size = bytes.len();
    let meta = json!({
        "id":"media", "name":"Music.flac", "mimeType":"audio/flac",
        "size":size.to_string(), "md5Checksum":hex::encode(Md5::digest(&bytes)),
    });
    let server = Server::with_requests(move |request| match request.url.path() {
        "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"range-test"}})),
        "/drive/v3/files/home" => Reply::json(folder("home", "Music")),
        "/drive/v3/changes/startPageToken" => Reply::json(json!({"startPageToken":"start"})),
        "/drive/v3/files" => files(vec![meta.clone()]),
        "/drive/v3/files/media" if request.url.query_pairs().any(|(key, _)| key == "alt") => {
            let mut ranges = requested.lock().unwrap();
            ranges.push(request.headers["range"].clone());
            if ranges.len() == 2 {
                return Reply::bytes([]).status("401 Unauthorized");
            }
            request.range_reply(&bytes)
        }
        "/drive/v3/files/media" => Reply::json(meta.clone()),
        path => panic!("unexpected path {path}"),
    });
    let auth = Arc::new(Auth::default());
    let drive = server.adapter(temp.path(), auth.clone());
    let synced = full_sync(&drive, "home", None).unwrap();
    assert_eq!(synced.downloaded, 1);
    let track = original_names(&synced.root)
        .unwrap()
        .into_keys()
        .next()
        .unwrap();
    let downloaded = fs::read(synced.root.join(&track)).unwrap();
    assert_eq!(downloaded.len(), size);
    assert_eq!(
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(downloaded)),
        digest
    );
    assert_eq!(
        drive.track_identity(&synced.root, &track).unwrap().1,
        digest
    );
    assert_eq!(auth.invalidations.load(Ordering::Relaxed), 1);
    let tail = format!("bytes={chunk}-{}", size - 1);
    assert_eq!(
        *ranges.lock().unwrap(),
        [format!("bytes=0-{}", chunk - 1), tail.clone(), tail]
    );
}

#[test]
fn progress_resets_when_drive_replaces_a_resumed_range_with_the_full_file() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = vec![7; 256 * 1024];
    let size = bytes.len();
    let first = 128 * 1024;
    let restarted_prefix = 32 * 1024;
    let meta = json!({
        "id":"media", "name":"Restart.flac", "mimeType":"audio/flac",
        "size":size.to_string(), "md5Checksum":hex::encode(Md5::digest(&bytes)),
    });
    let (resume, receiver) = std::sync::mpsc::channel();
    let (restarting, restarted) = std::sync::mpsc::channel();
    let receiver = Mutex::new(Some(receiver));
    let server = Server::with_requests(move |request| match request.url.path() {
        "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"restart-test"}})),
        "/drive/v3/files/home" => Reply::json(folder("home", "Music")),
        "/drive/v3/changes/startPageToken" => Reply::json(json!({"startPageToken":"start"})),
        "/drive/v3/files" => files(vec![meta.clone()]),
        "/drive/v3/files/media" if request.headers.contains_key("range") => {
            if request.headers["range"].starts_with("bytes=0-") {
                Reply::bytes(&bytes[..first])
                    .status("206 Partial Content")
                    .header("Content-Range", &format!("bytes 0-{}/{}", first - 1, size))
            } else {
                assert!(request.headers["range"].starts_with(&format!("bytes={first}-")));
                restarting.send(()).unwrap();
                let mut reply = Reply::bytes(bytes.clone());
                reply.pause_after_prefix =
                    Some((restarted_prefix, receiver.lock().unwrap().take().unwrap()));
                reply
            }
        }
        "/drive/v3/files/media" => Reply::json(meta.clone()),
        path => panic!("unexpected path {path}"),
    });
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    thread::scope(|scope| {
        let sync = scope.spawn(|| full_sync(&drive, "home", None));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        restarted.recv_timeout(Duration::from_secs(5)).unwrap();
        // The restarted response stalls here, so a counter retaining the old range cannot pass.
        loop {
            let page = drive.downloads(None, 8);
            if page
                .tracks
                .first()
                .is_some_and(|track| track.received_bytes == restarted_prefix as u64)
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{page:?}");
            thread::sleep(Duration::from_millis(5));
        }
        resume.send(()).unwrap();
        assert_eq!(sync.join().unwrap().unwrap().downloaded, 1);
    });
    assert_eq!(drive.downloads(None, 8).total, 0);
}

#[test]
fn download_rejects_missing_or_invalid_content_ranges() {
    for header in [
        None,
        Some("bytes 1-3/8"),
        Some("bytes 0-5/8"),
        Some("bytes 0-3/9"),
        Some("bytes 0-8/8"),
        Some("bytes 0-3/*"),
        Some("bytes +0-3/8"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let server = Server::with_requests(move |request| match request.url.path() {
            "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"range-test"}})),
            "/drive/v3/files/media" => {
                assert_eq!(request.headers["range"], "bytes=0-3");
                let reply = Reply::bytes(b"abcd").status("206 Partial Content");
                if let Some(header) = header {
                    reply.header("Content-Range", header)
                } else {
                    reply
                }
            }
            path => panic!("unexpected path {path}"),
        });
        let drive = server.adapter(temp.path(), Arc::new(Auth::default()));

        assert_eq!(
            drive.api().unwrap().media("media", 0, 3, 8).unwrap_err(),
            "Google Drive вернул неверный диапазон аудиофайла.",
            "{header:?}"
        );
    }
}

#[test]
fn download_resumes_an_interrupted_range_from_the_last_written_byte() {
    let temp = tempfile::tempdir().unwrap();
    let chunk = api::DOWNLOAD_CHUNK_SIZE as usize;
    let size = chunk + 128;
    let first = 128 * 1024;
    let prefix = 64 * 1024 + 17;
    let bytes: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
    let md5 = hex::encode(Md5::digest(&bytes));
    let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let meta = json!({
        "id":"media", "name":"Music.flac", "mimeType":"audio/flac",
        "size":size.to_string(), "md5Checksum":md5,
    });
    let ranges = Arc::new(Mutex::new(Vec::new()));
    let requested = ranges.clone();
    let server = Server::with_requests(move |request| match request.url.path() {
        "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"resume-test"}})),
        "/drive/v3/files/home" => Reply::json(folder("home", "Music")),
        "/drive/v3/changes/startPageToken" => Reply::json(json!({"startPageToken":"start"})),
        "/drive/v3/files" => files(vec![meta.clone()]),
        "/drive/v3/files/media" if request.url.query_pairs().any(|(key, _)| key == "alt") => {
            let mut ranges = requested.lock().unwrap();
            ranges.push(request.headers["range"].clone());
            if ranges.len() == 1 {
                return Reply::bytes(&bytes[..first])
                    .status("206 Partial Content")
                    .header("Content-Range", &format!("bytes 0-{}/{size}", first - 1));
            }
            let mut reply = request.range_reply(&bytes);
            if ranges.len() == 2 {
                reply.length = Some(reply.body.len());
                reply.body.truncate(prefix);
            }
            reply
        }
        "/drive/v3/files/media" => Reply::json(meta.clone()),
        path => panic!("unexpected path {path}"),
    });
    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));

    let synced = full_sync(&drive, "home", None).unwrap();
    let track = original_names(&synced.root)
        .unwrap()
        .into_keys()
        .next()
        .unwrap();
    let downloaded = fs::read(synced.root.join(&track)).unwrap();
    assert_eq!(hex::encode(Md5::digest(&downloaded)), md5);
    assert_eq!(
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&downloaded)),
        sha256
    );
    assert_eq!(
        drive.track_identity(&synced.root, &track).unwrap().1,
        sha256
    );
    assert_eq!(
        *ranges.lock().unwrap(),
        [
            format!("bytes=0-{}", chunk - 1),
            format!("bytes={first}-{}", size - 1),
            format!("bytes={}-{}", first + prefix, size - 1),
        ]
    );
}

#[test]
fn cancellation_during_media_read_discards_stage_and_keeps_published_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancellation = cancel.clone();
    let large = vec![0x42; 2 * 1024 * 1024];
    let large_checksum = hex::encode(Md5::digest(&large));
    let round = Arc::new(AtomicBool::new(false));
    let updated = round.clone();
    let server = Server::start(move |url| {
        let new_file = updated.load(Ordering::Acquire);
        match url.path() {
            "/drive/v3/about" => Reply::json(json!({"user":{"permissionId":"cancel-test"}})),
            "/drive/v3/files/home" => Reply::json(folder("home", "Music")),
            "/drive/v3/changes/startPageToken" => Reply::json(json!({"startPageToken":"start"})),
            "/drive/v3/files" if !new_file => files(vec![]),
            "/drive/v3/files" => files(vec![json!({
                "id":"media", "name":"Music.mp3", "mimeType":"audio/mpeg",
                "size":large.len().to_string(), "md5Checksum":large_checksum,
            })]),
            "/drive/v3/files/media" => {
                assert!(url
                    .query_pairs()
                    .any(|(key, value)| key == "alt" && value == "media"));
                let mut reply = Reply::bytes(large.clone());
                reply.cancel_after_prefix = Some(cancellation.clone());
                reply
            }
            path => panic!("unexpected path {path}"),
        }
    });

    let drive = server.adapter(temp.path(), Arc::new(Auth::default()));
    let first = full_sync(&drive, "home", None).unwrap();
    drive
        .published(&first.root, &[], first.commit_cursor.as_deref())
        .unwrap();
    let entries = fs::read_dir(first.root.parent().unwrap()).unwrap().count();
    round.store(true, Ordering::Release);
    let error = drive
        .sync("home", Some(&first.root), SyncMode::Full, &cancel)
        .unwrap_err();
    assert!(error.contains("отменена"));
    assert_eq!(drive.downloads(None, 8).total, 0);
    assert!(original_names(&first.root).unwrap().is_empty());
    assert_eq!(
        fs::read_dir(first.root.parent().unwrap()).unwrap().count(),
        entries
    );
}
