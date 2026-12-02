#[cfg(desktop)]
use crate::application::{m3u_filename, write_m3u_track};
use crate::application::{Command, Reply, Service};
use serde::Serialize;
use std::sync::Arc;
#[cfg(desktop)]
use std::{
    fs,
    path::{Path, PathBuf},
};
use tauri::Manager;
use tauri::State;
#[cfg(desktop)]
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn execute(command: Command, service: State<'_, Arc<Service>>) -> Result<Reply, String> {
    let service = Arc::clone(&service);
    tauri::async_runtime::spawn_blocking(move || service.execute(command))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(desktop)]
#[tauri::command]
pub async fn choose_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .map(|folder| {
                let path = folder.into_path().map_err(|e| e.to_string())?;
                path.into_os_string()
                    .into_string()
                    .map_err(|_| "Путь к папке должен быть в UTF-8.".to_owned())
            })
            .transpose()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(mobile)]
#[tauri::command]
pub fn choose_folder() -> Result<Option<String>, String> {
    Err("На мобильном устройстве выберите папку Google Drive.".into())
}

#[cfg(desktop)]
#[tauri::command]
pub async fn choose_audio_files(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = app
            .dialog()
            .file()
            .add_filter(
                "Аудио",
                &[
                    "mp3", "flac", "wav", "m4a", "aac", "ogg", "oga", "opus", "aiff", "aif",
                    "alac", "wv", "mka", "wma",
                ],
            )
            .blocking_pick_files()
        else {
            return Ok(Vec::new());
        };
        let mut paths = Vec::with_capacity(files.len());
        for file in files {
            let path = file.into_path().map_err(|e| e.to_string())?;
            let text = path
                .into_os_string()
                .into_string()
                .map_err(|_| "Путь к файлу должен быть в UTF-8.".to_owned())?;
            paths.push(text);
        }
        Ok(paths)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(mobile)]
#[tauri::command]
pub fn choose_audio_files() -> Result<Vec<String>, String> {
    Err("Загрузка файлов с телефона пока не поддерживается. Добавьте треки в папку FEOMS в Google Drive или с компьютера.".into())
}

#[cfg(desktop)]
#[tauri::command]
pub async fn reveal_in_folder(
    track_id: String,
    service: State<'_, Arc<Service>>,
) -> Result<(), String> {
    let service = Arc::clone(&service);
    tauri::async_runtime::spawn_blocking(move || {
        let path = service.resolve_track_path(&track_id)?;
        reveal_path(&path).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(all(desktop, target_os = "macos"))]
fn reveal_path(path: &Path) -> std::io::Result<()> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "Finder не открыл файл ({status})."
        )))
    }
}

#[cfg(all(desktop, windows))]
fn reveal_path(path: &Path) -> std::io::Result<()> {
    let mut selection = std::ffi::OsString::from("/select,");
    selection.push(path);
    std::process::Command::new("explorer.exe")
        .arg(selection)
        .spawn()?;
    Ok(())
}

#[cfg(all(desktop, not(any(target_os = "macos", windows))))]
fn reveal_path(path: &Path) -> std::io::Result<()> {
    let folder = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Не найдена папка трека."))?;
    open::that_detached(folder)
}

#[cfg(mobile)]
#[tauri::command]
pub fn reveal_in_folder() -> Result<(), String> {
    Err("Показать файл трека в папке можно только на компьютере.".into())
}

#[derive(Serialize)]
pub struct PickedM3uFile {
    pub name: String,
    pub content: String,
    pub base_dir: Option<String>,
}

#[cfg(desktop)]
const M3U_EXTENSIONS: &[&str] = &["m3u", "m3u8"];

#[cfg(desktop)]
#[tauri::command]
pub async fn pick_m3u_file(app: tauri::AppHandle) -> Result<Option<PickedM3uFile>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(file) = app
            .dialog()
            .file()
            .add_filter("M3U / M3U8", M3U_EXTENSIONS)
            .blocking_pick_file()
        else {
            return Ok(None);
        };
        let path = file.into_path().map_err(|e| e.to_string())?;
        read_m3u_file(&path).map(Some)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(desktop)]
fn read_m3u_file(path: &Path) -> Result<PickedM3uFile, String> {
    use std::io::Read;

    const MAX_BYTES: u64 = 48 * 1024;
    const TOO_LARGE: &str = "Файл плейлиста превышает 48 КБ.";

    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or("Имя файла плейлиста должно быть в UTF-8.")?
        .to_owned();
    let base_dir = path.parent().and_then(Path::to_str).map(str::to_owned);
    let path =
        crate::infrastructure::local_files::canonical_local(path).map_err(|e| e.to_string())?;
    let metadata = fs::metadata(&path).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Выберите обычный файл плейлиста.".into());
    }
    if metadata.len() > MAX_BYTES {
        return Err(TOO_LARGE.into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TOO_LARGE.into());
    }
    let content = String::from_utf8(bytes).map_err(|_| "Файл плейлиста должен быть в UTF-8.")?;
    Ok(PickedM3uFile {
        name,
        content,
        base_dir,
    })
}

#[cfg(mobile)]
#[tauri::command]
pub fn pick_m3u_file() -> Result<Option<PickedM3uFile>, String> {
    Err("Импорт плейлиста из файла доступен только на компьютере.".into())
}

#[cfg(desktop)]
#[tauri::command]
pub async fn save_playlist_m3u(
    app: tauri::AppHandle,
    playlist_id: String,
    service: State<'_, Arc<Service>>,
) -> Result<bool, String> {
    let service = Arc::clone(&service);
    tauri::async_runtime::spawn_blocking(move || {
        let Reply::Playlist(playlist) = service.execute(Command::GetPlaylist {
            id: playlist_id.clone(),
        })?
        else {
            return Err("Не удалось подготовить плейлист для экспорта.".into());
        };
        let Some(dest_path) = pick_export_path(
            &app,
            &m3u_filename(&playlist.name),
            "M3U8",
            &["m3u8", "m3u"],
        )?
        else {
            return Ok(false);
        };
        write_desktop_m3u(&dest_path, service.resolve_playlist_paths(&playlist_id)?)?;
        Ok(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(desktop)]
fn write_desktop_m3u(
    destination: &Path,
    tracks: Vec<(crate::domain::PlaylistItem, PathBuf)>,
) -> Result<(), String> {
    let mut content = String::from("#EXTM3U\n");
    for (item, path) in tracks {
        let path = desktop_m3u_path(destination, &path)?;
        let path = path
            .to_str()
            .filter(|path| !path.contains(['\r', '\n']))
            .ok_or("Путь к треку нельзя записать в M3U8.")?;
        write_m3u_track(&mut content, &item, path);
    }
    fs::write(destination, content).map_err(|error| error.to_string())
}

#[cfg(desktop)]
fn desktop_m3u_path(destination: &Path, track: &Path) -> Result<PathBuf, String> {
    use std::path::Component;

    let directory = destination
        .parent()
        .ok_or("У файла плейлиста нет папки.")?
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let track = track.canonicalize().map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let parent_device = fs::metadata(&directory)
            .map_err(|error| error.to_string())?
            .dev();
        let track_device = fs::metadata(&track)
            .map_err(|error| error.to_string())?
            .dev();
        if parent_device != track_device {
            return Ok(track);
        }
    }
    let mut from = directory.components().peekable();
    let mut to = track.components().peekable();
    while from.peek().is_some() && from.peek() == to.peek() {
        from.next();
        to.next();
    }
    if from
        .peek()
        .is_some_and(|component| !matches!(component, Component::Normal(_)))
        || to
            .peek()
            .is_some_and(|component| !matches!(component, Component::Normal(_)))
    {
        return Ok(track);
    }
    let mut relative = PathBuf::new();
    for _ in from {
        relative.push("..");
    }
    relative.extend(to);
    Ok(relative)
}

#[cfg(mobile)]
#[tauri::command]
pub fn save_playlist_m3u() -> Result<bool, String> {
    Err("Сохранение плейлиста в файл доступно только на компьютере.".into())
}

#[cfg(desktop)]
#[tauri::command]
pub async fn save_history_export(
    app: tauri::AppHandle,
    format: String,
    query: Option<String>,
    service: State<'_, Arc<Service>>,
) -> Result<bool, String> {
    let (name, label, extension) = match format.as_str() {
        "json" => ("feoms-history.json", "JSON", "json"),
        "csv" => ("feoms-history.csv", "CSV", "csv"),
        _ => return Err("Формат экспорта истории должен быть JSON или CSV.".into()),
    };
    let service = Arc::clone(&service);
    tauri::async_runtime::spawn_blocking(move || {
        let history = service.export_listening_history(query.as_deref())?;
        let content = match extension {
            "json" => serde_json::to_vec_pretty(&history).map_err(|e| e.to_string())?,
            _ => history_csv(&history.entries).into_bytes(),
        };
        save_export(&app, name, label, &[extension], &content)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(mobile)]
#[tauri::command]
pub fn save_history_export() -> Result<bool, String> {
    Err("Сохранение истории в файл доступно только на компьютере.".into())
}

#[cfg(desktop)]
fn history_csv(entries: &[crate::application::listening::ListenEntry]) -> String {
    fn cell(text: &str) -> String {
        let prefix = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            "'"
        } else {
            ""
        };
        format!("\"{prefix}{}\"", text.replace('"', "\"\""))
    }

    let mut csv =
        String::from("session_id,started_at,listened_ms,track_id,title,artist,album,codec\r\n");
    for entry in entries {
        let track = &entry.track;
        csv.push_str(
            &[
                cell(&entry.session_id),
                entry.started_at.to_string(),
                entry.listened_ms.to_string(),
                cell(&track.id),
                cell(&track.title),
                cell(track.artist.as_deref().unwrap_or("")),
                cell(track.album.as_deref().unwrap_or("")),
                cell(&track.codec),
            ]
            .join(","),
        );
        csv.push_str("\r\n");
    }
    csv
}

#[cfg(desktop)]
fn save_export(
    app: &tauri::AppHandle,
    name: &str,
    label: &str,
    extensions: &[&str],
    content: &[u8],
) -> Result<bool, String> {
    let Some(path) = pick_export_path(app, name, label, extensions)? else {
        return Ok(false);
    };
    fs::write(path, content).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(desktop)]
fn pick_export_path(
    app: &tauri::AppHandle,
    name: &str,
    label: &str,
    extensions: &[&str],
) -> Result<Option<PathBuf>, String> {
    app.dialog()
        .file()
        .set_file_name(name)
        .add_filter(label, extensions)
        .blocking_save_file()
        .map(|file| file.into_path().map_err(|error| error.to_string()))
        .transpose()
}

// Called only after an explicit reveal in the local app window.
#[tauri::command]
pub fn agent_connection(app: tauri::AppHandle) -> Result<super::discovery::Discovery, String> {
    let dir = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    super::discovery::read(&dir).map_err(|e| e.to_string())
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::{application::listening::ListenEntry, domain::Track};

    #[test]
    fn m3u_import_accepts_utf8_within_the_limit_and_requires_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Музыка.m3u8");
        fs::write(&path, "#EXTM3U\nтрек.flac\n").unwrap();
        let picked = read_m3u_file(&path).unwrap();
        assert_eq!(picked.name, "Музыка");
        assert_eq!(picked.content, "#EXTM3U\nтрек.flac\n");
        assert_eq!(picked.base_dir.as_deref(), dir.path().to_str());
        assert!(read_m3u_file(dir.path()).is_err());

        fs::write(&path, [0xff]).unwrap();
        assert!(read_m3u_file(&path).is_err());
        fs::write(&path, vec![b'a'; 48 * 1024]).unwrap();
        assert!(read_m3u_file(&path).is_ok());
        fs::write(&path, vec![b'a'; 48 * 1024 + 1]).unwrap();
        assert!(read_m3u_file(&path).is_err());
    }

    #[test]
    fn history_csv_quotes_fields_and_escapes_spreadsheet_formulas() {
        let entry = ListenEntry {
            session_id: "=one".into(),
            source_key: "internal".into(),
            available_track_id: None,
            track: Track {
                id: "+two".into(),
                title: "-three, \"four\"\r\nfive".into(),
                artist: Some("@six".into()),
                album: Some("\tseven".into()),
                codec: "\reight".into(),
                ..Track::default()
            },
            started_at: 1,
            listened_ms: 2,
        };
        assert_eq!(
            history_csv(&[entry]),
            concat!(
                "session_id,started_at,listened_ms,track_id,title,artist,album,codec\r\n",
                "\"'=one\",1,2,\"'+two\",\"'-three, \"\"four\"\"\r\nfive\",\"'@six\",\"'\tseven\",\"'\reight\"\r\n"
            )
        );
    }

    #[test]
    fn desktop_m3u_round_trips_tracks_with_paths_relative_to_the_playlist() {
        use crate::application::ports::Collection;
        use crate::domain::Library;
        use crate::infrastructure::audio::AudioEngine;

        let dir = tempfile::tempdir().unwrap();
        let downloads = dir.path().join("Downloads");
        let music = dir.path().join("Music");
        fs::create_dir(&downloads).unwrap();
        fs::create_dir(&music).unwrap();
        let music = crate::infrastructure::local_files::canonical_local(&music).unwrap();
        let album = music.join("Album");
        fs::create_dir(&album).unwrap();
        let first = if cfg!(unix) {
            "some song: live.flac"
        } else {
            "some song.flac"
        };
        let ids = [first, "second.flac", "Album/01.flac"];
        let track = music.join(ids[0]);
        let indexed_ids = ids.into_iter().chain(["01.flac"]);
        for id in indexed_ids.clone() {
            fs::write(music.join(id), "local audio").unwrap();
        }
        let database = Arc::new(crate::DeviceDatabase::open(dir.path()).unwrap());
        database
            .save(&Library {
                folder: Some(music),
                tracks: indexed_ids
                    .map(|id| Track {
                        id: id.into(),
                        title: "Same title".into(),
                        ..Track::default()
                    })
                    .collect(),
                ..Library::default()
            })
            .unwrap();
        let service = Service::with_stores(
            Box::new(database.as_ref().clone()),
            Box::new(AudioEngine::new()),
            None,
            database.clone(),
            database,
        )
        .unwrap();
        let Reply::Playlist(playlist) = service
            .execute(Command::CreatePlaylist {
                name: "mix".into(),
                description: None,
            })
            .unwrap()
        else {
            panic!("expected playlist");
        };
        service
            .execute(Command::AddToPlaylist {
                playlist_id: playlist.id.clone(),
                track_ids: ids.into_iter().map(str::to_owned).collect(),
            })
            .unwrap();

        let round_trip = |destination: &Path| {
            write_desktop_m3u(
                destination,
                service.resolve_playlist_paths(&playlist.id).unwrap(),
            )
            .unwrap();
            let picked = read_m3u_file(destination).unwrap();
            let import = Command::ImportPlaylistM3u {
                name: picked.name,
                content: picked.content.clone(),
                base_dir: picked.base_dir.map(PathBuf::from),
            };
            let Reply::M3uImportReport(report) = service.execute(import).unwrap() else {
                panic!("expected import report");
            };
            assert_eq!((report.matched, report.unmatched), (ids.len(), 0));
            let Reply::Playlist(imported) = service
                .execute(Command::GetPlaylist {
                    id: report.playlist_id,
                })
                .unwrap()
            else {
                panic!("expected imported playlist");
            };
            assert_eq!(
                imported
                    .items
                    .iter()
                    .map(|item| item.track_id.as_str())
                    .collect::<Vec<_>>(),
                ids
            );
            picked.content
        };

        let downloads_export = round_trip(&downloads.join("mix.m3u8"));
        let relative = Path::new("..").join("Music").join(ids[0]);
        assert!(downloads_export.contains(relative.to_str().unwrap()));
        let album_export = round_trip(&album.join("mix.m3u8"));
        assert!(album_export.lines().any(|line| line == "01.flac"));

        let outside = downloads.join(ids[0]);
        fs::write(&outside, "unindexed audio").unwrap();
        let absolute = format!(
            "{}\n{}\nfile://{}",
            track.display(),
            outside.display(),
            track.display()
        );
        let Reply::M3uImportReport(report) = service
            .execute(Command::ImportPlaylistM3u {
                name: "absolute".into(),
                content: absolute.clone(),
                base_dir: None,
            })
            .unwrap()
        else {
            panic!("expected import report");
        };
        assert_eq!((report.matched, report.unmatched), (1, 2));
        let Reply::M3uImportReport(report) = service
            .execute_agent(Command::ImportPlaylistM3u {
                name: "agent".into(),
                content: format!("{downloads_export}{absolute}"),
                base_dir: Some(downloads),
            })
            .unwrap()
        else {
            panic!("expected import report");
        };
        assert_eq!((report.matched, report.unmatched), (0, ids.len() + 3));
    }
}
