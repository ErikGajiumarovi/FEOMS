use super::{local_files, probe::Probe};
use crate::{application::ports::Collection, domain::Library};
use std::{
    fs,
    io::{self, BufReader},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

pub struct LocalCollection(pub PathBuf);

impl Collection for LocalCollection {
    fn load(&self) -> Result<Library, String> {
        match fs::File::open(&self.0) {
            Ok(file) => {
                let mut library: Library =
                    serde_json::from_reader(BufReader::new(file)).map_err(|e| {
                        format!("Не удалось прочитать индекс {}: {e}", self.0.display())
                    })?;
                if library.drive.is_some() {
                    let relative = library
                        .folder
                        .as_deref()
                        .ok_or("В индексе отсутствует путь к музыке.")?;
                    if !relative.starts_with("drive")
                        || !relative
                            .components()
                            .all(|c| matches!(c, Component::Normal(_)))
                    {
                        return Err("Некорректный путь к хранилищу FEOMS.".into());
                    }
                    library.folder = Some(
                        self.0
                            .parent()
                            .ok_or("Нет каталога данных.")?
                            .canonicalize()
                            .map_err(|e| e.to_string())?
                            .join(relative),
                    );
                }
                Ok(library)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Library::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn scan(&self, folder: &Path) -> Result<Library, String> {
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
        library
            .tracks
            .sort_by_cached_key(|t| (t.title.to_lowercase(), t.id.clone()));
        Ok(library)
    }

    fn save(&self, library: &Library) -> Result<(), String> {
        let parent = self.0.parent().ok_or("Нет каталога для индекса.")?;
        let mut file = NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        let mut saved = library.clone();
        if library.drive.is_some() {
            // The iOS container's absolute path can change after an update.
            let folder = library.folder.as_ref().ok_or("Нет папки снимка.")?;
            let relative = folder
                .strip_prefix(parent.canonicalize().map_err(|e| e.to_string())?)
                .map_err(|_| "Музыка Drive должна находиться в хранилище FEOMS.")?;
            if !relative.starts_with("drive") {
                return Err("Некорректный каталог Drive.".into());
            }
            saved.folder = Some(relative.to_owned());
        }
        serde_json::to_writer(file.as_file_mut(), &saved).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(&self.0).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_round_trips_and_replaces_previous_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalCollection(dir.path().join("library.json"));
        assert!(store.load().unwrap().folder.is_none());
        for folder in ["collection", "other"] {
            let library = Library {
                folder: Some(dir.path().join(folder)),
                ..Library::default()
            };
            store.save(&library).unwrap();
            assert_eq!(store.load().unwrap().folder, library.folder);
        }
    }

    #[test]
    fn playback_resolves_only_files_inside_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        let root = outer.join("music");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("track"), []).unwrap();
        fs::write(outer.join("outside"), []).unwrap();
        let store = LocalCollection(outer.join("library.json"));
        assert_eq!(store.resolve(&root, "track").unwrap(), root.join("track"));
        assert!(store.resolve(&root, "../outside").is_err());
        assert!(store.resolve(&root, "removed").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outer.join("outside"), root.join("replaced")).unwrap();
            assert!(store.resolve(&root, "replaced").is_err());
        }
    }
}
