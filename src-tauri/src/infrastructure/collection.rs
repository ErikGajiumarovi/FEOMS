use super::{local_files, probe::Probe};
use crate::domain::Library;
use std::{
    fs,
    io::{self, BufReader},
    path::{Component, Path, PathBuf},
};

/// Read the old index in its on-disk form, where Drive roots are relative to the profile.
pub(super) fn read_legacy_index(profile: &Path) -> Result<Library, String> {
    let path = profile.join("library.json");
    match fs::File::open(&path) {
        Ok(file) => serde_json::from_reader(BufReader::new(file))
            .map_err(|e| format!("Не удалось прочитать индекс {}: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Library::default()),
        Err(e) => Err(e.to_string()),
    }
}

pub(super) fn remove_local_legacy_index(profile: &Path) -> Result<(), String> {
    // A stale or damaged legacy index must not prevent opening an upgraded database.
    if read_legacy_index(profile).is_ok_and(|index| index.drive.is_none() && index.folder.is_some())
    {
        match fs::remove_file(profile.join("library.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

pub(super) fn relative_drive_root(folder: Option<&Path>) -> Result<PathBuf, String> {
    let path = folder.ok_or("В индексе отсутствует путь к музыке.")?;
    if !path.starts_with("drive") || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err("Некорректный путь к хранилищу FEOMS.".into());
    }
    Ok(path.components().collect())
}

pub(super) fn scan(folder: &Path) -> Result<Library, String> {
    if !folder.is_absolute() {
        return Err("Укажите абсолютный путь к доступной папке.".into());
    }
    let root = local_files::canonical_local(folder).map_err(|e| e.to_string())?;
    let probe = Probe::discover()?;
    let mut library = Library {
        folder: Some(root.clone()),
        ..Default::default()
    };
    let originals = super::drive::original_names(&root).unwrap_or_default();
    let mut pending = vec![root.clone()];
    while let Some(dir) = pending.pop() {
        if !local_files::available(&dir).unwrap_or(false) {
            if dir == root {
                return Err("Папка недоступна локально.".into());
            }
            library.skipped += 1;
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if dir == root => return Err(format!("Не удалось открыть папку: {e}")),
            Err(_) => {
                library.skipped += 1;
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                library.skipped += 1;
                continue;
            };
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                library.skipped += 1;
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let Some(id) = path.strip_prefix(&root).ok().and_then(Path::to_str) else {
                    library.skipped += 1;
                    continue;
                };
                match probe.read(&path, id.to_owned())? {
                    Some(mut track) => {
                        if let Some(name) =
                            originals.get(&id.replace(std::path::MAIN_SEPARATOR, "/"))
                        {
                            if Some(track.title.as_str())
                                == path.file_stem().and_then(|s| s.to_str())
                            {
                                track.title = name.clone();
                            }
                        }
                        library.tracks.push(track);
                    }
                    None => library.skipped += 1,
                }
            }
        }
    }
    crate::search::sort_tracks_by_title(&mut library.tracks);
    Ok(library)
}

pub(super) fn resolve(folder: &Path, id: &str) -> Result<PathBuf, String> {
    if !Path::new(id)
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err("Некорректный путь трека.".into());
    }
    let file = local_files::canonical_local(&folder.join(id))
        .map_err(|e| format!("Трек недоступен. Обновите медиатеку. {e}"))?;
    if !file.starts_with(folder) || !file.is_file() {
        return Err("Файл больше не находится в выбранной папке.".into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_sorts_titles_by_the_same_normalization_as_search() {
        if Probe::discover().is_err() {
            eprintln!("ffprobe with seekable stdin is needed for this test");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\
                    \x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0";
        for name in ["Жук.wav", "Ёлка.wav"] {
            fs::write(dir.path().join(name), wav).unwrap();
        }
        let library = super::scan(dir.path()).unwrap();
        let titles: Vec<_> = library
            .tracks
            .iter()
            .map(|track| track.title.as_str())
            .collect();
        assert_eq!(titles, ["Ёлка", "Жук"]);
    }

    #[test]
    fn playback_resolves_only_files_inside_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        let root = outer.join("music");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("track"), []).unwrap();
        fs::write(outer.join("outside"), []).unwrap();
        assert_eq!(resolve(&root, "track").unwrap(), root.join("track"));
        assert!(resolve(&root, "../outside").is_err());
        assert!(resolve(&root, "removed").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outer.join("outside"), root.join("replaced")).unwrap();
            assert!(resolve(&root, "replaced").is_err());
        }
    }
}
