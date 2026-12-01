use super::probe::local_media_path;
use crate::application::ports::Audio;
use crate::domain::{Phase, Playback};
use libloading::Library;
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_END_FILE: c_int = 7;
const EVENT_TICK: c_int = 14;
const EVENT_SEEK: c_int = 20;
const EVENT_PLAYBACK_RESTART: c_int = 21;
const EVENT_QUEUE_OVERFLOW: c_int = 24;
const END_EOF: c_int = 0;
const END_STOP: c_int = 2;
const END_ERROR: c_int = 4;
const END_REDIRECT: c_int = 5;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;
const ERROR_OPTION_NOT_FOUND: c_int = -5;
const ERROR_AO_INIT_FAILED: c_int = -14;
const START_TIMEOUT: Duration = Duration::from_secs(5);

#[repr(C)]
struct MpvEvent {
    id: c_int,
    _error: c_int,
    _reply_userdata: u64,
    data: *const c_void,
}

// The leading fields we read from mpv_event_end_file are stable across API versions.
#[repr(C)]
struct MpvEndFile {
    reason: c_int,
    error: c_int,
}

type Handle = *mut c_void;
type PropertyFn = unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int;

struct MpvApi {
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(Handle),
    set_option: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    get_property: PropertyFn,
    set_property: PropertyFn,
    request_event: unsafe extern "C" fn(Handle, c_int, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, f64) -> *const MpvEvent,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    // Function pointers are only used while the library is owned by the API.
    _library: Library,
}

impl MpvApi {
    fn load() -> Result<Self, String> {
        let mut diagnostic = None;
        for path in library_candidates() {
            match open_library(&path) {
                Ok(library) => match Self::from_library(library) {
                    Ok(api) => return Ok(api),
                    Err(error) => diagnostic = Some(format!("{}: {error}", path.display())),
                },
                Err(error) if path.is_absolute() && path.is_file() => {
                    diagnostic.get_or_insert_with(|| format!("{}: {error}", path.display()));
                }
                Err(_) => {}
            }
        }
        let message =
            "Не удалось загрузить libmpv. Установите mpv с библиотекой libmpv для вашей системы.";
        Err(diagnostic.map_or_else(|| message.into(), |detail| format!("{message} {detail}")))
    }

    fn from_library(library: Library) -> Result<Self, String> {
        // SAFETY: The exported C functions use the signatures declared in mpv/client.h.
        unsafe {
            let api_version = symbol::<unsafe extern "C" fn() -> c_ulong>(
                &library,
                b"mpv_client_api_version\0",
            )?();
            if !matches!(api_version >> 16, 1 | 2) {
                return Err(format!(
                    "Неподдерживаемая версия API libmpv: {}.{}",
                    api_version >> 16,
                    api_version & 0xffff
                ));
            }
            Ok(Self {
                create: symbol(&library, b"mpv_create\0")?,
                initialize: symbol(&library, b"mpv_initialize\0")?,
                terminate_destroy: symbol(&library, b"mpv_terminate_destroy\0")?,
                set_option: symbol(&library, b"mpv_set_option_string\0")?,
                command: symbol(&library, b"mpv_command\0")?,
                get_property: symbol(&library, b"mpv_get_property\0")?,
                set_property: symbol(&library, b"mpv_set_property\0")?,
                request_event: symbol(&library, b"mpv_request_event\0")?,
                wait_event: symbol(&library, b"mpv_wait_event\0")?,
                error_string: symbol(&library, b"mpv_error_string\0")?,
                _library: library,
            })
        }
    }

    fn check(&self, code: c_int, action: &str) -> Result<(), String> {
        if code >= 0 {
            return Ok(());
        }
        // SAFETY: mpv_error_string returns a static, non-null C string for any code.
        let detail = unsafe { CStr::from_ptr((self.error_string)(code)) }.to_string_lossy();
        if code == ERROR_AO_INIT_FAILED {
            return Err(format!(
                "Не удалось открыть устройство вывода звука: {detail}"
            ));
        }
        Err(format!("{action}: {detail}"))
    }
}

unsafe fn symbol<T: Copy>(library: &Library, name: &[u8]) -> Result<T, String> {
    // SAFETY: The caller pairs each name with its C signature and retains the library.
    unsafe { library.get::<T>(name) }
        .map(|symbol| *symbol)
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "macos")]
fn library_candidates() -> Vec<PathBuf> {
    [
        "@executable_path/../Frameworks/libmpv.2.dylib",
        "@executable_path/../Frameworks/libmpv.dylib",
        "/opt/homebrew/lib/libmpv.2.dylib",
        "/opt/homebrew/lib/libmpv.dylib",
        "/usr/local/lib/libmpv.2.dylib",
        "/usr/local/lib/libmpv.dylib",
        "/opt/local/lib/libmpv.2.dylib",
        "/opt/local/lib/libmpv.dylib",
        "libmpv.2.dylib",
        "libmpv.1.dylib",
        "libmpv.dylib",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn library_candidates() -> Vec<PathBuf> {
    ["libmpv.so.2", "libmpv.so.1", "libmpv.so"]
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

#[cfg(windows)]
fn library_candidates() -> Vec<PathBuf> {
    let names = [
        "libmpv-2.dll",
        "mpv-2.dll",
        "libmpv-1.dll",
        "mpv-1.dll",
        "mpv.dll",
        "libmpv.dll",
    ];
    let mut candidates: Vec<PathBuf> = names.into_iter().map(PathBuf::from).collect();
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path).filter(|path| path.is_absolute()) {
            candidates.extend(
                names
                    .iter()
                    .map(|name| directory.join(name))
                    .filter(|path| path.is_file()),
            );
        }
    }
    candidates
}

#[cfg(not(windows))]
fn open_library(path: &Path) -> Result<Library, String> {
    // SAFETY: Only platform library names and standard installation paths are used.
    unsafe { Library::new(path) }.map_err(|error| error.to_string())
}

#[cfg(windows)]
fn open_library(path: &Path) -> Result<Library, String> {
    use libloading::os::windows::{
        Library as WindowsLibrary, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    };
    let mut flags = LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
    if path.is_absolute() {
        flags |= LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR;
    }
    // SAFETY: The restricted search flags exclude the current working directory.
    unsafe { WindowsLibrary::load_with_flags(path, flags) }
        .map(Library::from)
        .map_err(|error| error.to_string())
}

struct Mpv {
    handle: NonNull<c_void>,
    api: Arc<MpvApi>,
}

// SAFETY: libmpv handles can move between threads. Only the owner polls events
// and accesses the handle, and destroying it requires exclusive ownership.
unsafe impl Send for Mpv {}

enum Event {
    None,
    Seeking,
    Restart,
    Eof,
    Stopped,
    Failed(String),
    Other,
}

enum Start {
    Playing,
    Eof,
    Stopped,
}

impl Mpv {
    fn new(api: Arc<MpvApi>) -> Result<Self, String> {
        // SAFETY: create is valid before initialization and returns an owned handle.
        let handle =
            NonNull::new(unsafe { (api.create)() }).ok_or("Не удалось создать плеер libmpv.")?;
        let player = Self { handle, api };
        for name in [
            c"config",
            c"terminal",
            c"load-scripts",
            c"osc",
            c"ytdl",
            c"autoload-files",
            c"access-references",
            c"load-unsafe-playlists",
            c"audio-fallback-to-null",
            c"vid",
            c"sid",
        ] {
            player.option(name, c"no", false)?;
        }
        for name in [
            c"load-stats-overlay",
            c"load-osd-console",
            c"load-console",
            c"load-auto-profiles",
            c"load-commands",
            c"load-select",
            c"load-context-menu",
            c"load-positioning",
        ] {
            player.option(name, c"no", true)?;
        }
        player.option(c"audio-channels", c"auto", false)?;
        // Keep EOF observable, with file properties still available, until the next poll.
        player.option(c"keep-open", c"yes", false)?;
        player.option(c"keep-open-pause", c"no", false)?;
        player.option(c"gapless-audio", c"no", false)?;
        player.option(c"demuxer", c"lavf", false)?;
        // libmpv opens the selected file itself. Its demuxer needs no URL
        // protocols for secondary inputs, and should not follow references.
        player.option(c"demuxer-lavf-o", c"protocol_whitelist=none", false)?;
        player.option(c"aid", c"1", false)?;
        // SAFETY: The handle has been created and its initial options have been set.
        let code = unsafe { (player.api.initialize)(player.handle.as_ptr()) };
        player
            .api
            .check(code, "Не удалось инициализировать libmpv")?;
        // SAFETY: The handle is initialized. Tick is deprecated and can otherwise fill the event queue.
        unsafe { (player.api.request_event)(player.handle.as_ptr(), EVENT_TICK, 0) };
        Ok(player)
    }

    fn option(&self, name: &CStr, value: &CStr, optional: bool) -> Result<(), String> {
        // SAFETY: The handle and both NUL-terminated strings remain valid during the call.
        let code =
            unsafe { (self.api.set_option)(self.handle.as_ptr(), name.as_ptr(), value.as_ptr()) };
        if optional && code == ERROR_OPTION_NOT_FOUND {
            return Ok(());
        }
        self.api.check(
            code,
            &format!("Не удалось настроить libmpv ({})", name.to_string_lossy()),
        )
    }

    fn load(&mut self, path: &Path) -> Result<Start, String> {
        #[cfg(unix)]
        let path_bytes = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes()
        };
        #[cfg(not(unix))]
        let path_bytes = path
            .to_str()
            .ok_or("Путь к файлу не поддерживается libmpv.")?
            .as_bytes();
        let path = CString::new(path_bytes).map_err(|_| "Недопустимый путь к файлу.")?;
        let args = [
            c"loadfile".as_ptr(),
            path.as_ptr(),
            c"replace".as_ptr(),
            ptr::null(),
        ];
        // SAFETY: The handle is valid and args is a null-terminated list of C strings.
        let code = unsafe { (self.api.command)(self.handle.as_ptr(), args.as_ptr()) };
        self.api.check(code, "Не удалось открыть аудиофайл")?;

        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("libmpv не успел запустить воспроизведение.".into());
            }
            match self.event(remaining.as_secs_f64()) {
                Event::Restart if self.has_audio_output() => return Ok(Start::Playing),
                Event::Eof => return Ok(Start::Eof),
                Event::Stopped => return Ok(Start::Stopped),
                Event::Failed(error) => return Err(error),
                _ => {}
            }
        }
    }

    fn seek(&self, seconds: f64) -> Result<(), String> {
        let target = CString::new(seconds.to_string()).expect("a number has no NUL bytes");
        let args = [
            c"seek".as_ptr(),
            target.as_ptr(),
            c"absolute+exact".as_ptr(),
            ptr::null(),
        ];
        // SAFETY: The handle is valid and args is a null-terminated list of C strings.
        let code = unsafe { (self.api.command)(self.handle.as_ptr(), args.as_ptr()) };
        self.api.check(code, "Не удалось перемотать аудио")
    }

    fn event(&mut self, timeout: f64) -> Event {
        // SAFETY: One owner polls this handle, and reads each event before polling again.
        let event = unsafe { &*(self.api.wait_event)(self.handle.as_ptr(), timeout) };
        match event.id {
            EVENT_NONE => Event::None,
            EVENT_SEEK => Event::Seeking,
            EVENT_PLAYBACK_RESTART => Event::Restart,
            EVENT_SHUTDOWN => {
                Event::Failed("libmpv завершил работу во время воспроизведения.".into())
            }
            EVENT_QUEUE_OVERFLOW => Event::Failed("Переполнена очередь событий libmpv.".into()),
            EVENT_END_FILE => {
                // SAFETY: An end-file event carries an mpv_event_end_file until the next poll.
                let end = unsafe { &*event.data.cast::<MpvEndFile>() };
                match end.reason {
                    END_EOF => Event::Eof,
                    END_STOP => Event::Stopped,
                    END_ERROR => Event::Failed(
                        self.api
                            .check(end.error, "Ошибка воспроизведения")
                            .err()
                            .unwrap_or_else(|| "Ошибка воспроизведения libmpv.".into()),
                    ),
                    END_REDIRECT => {
                        Event::Failed("FEOMS воспроизводит только локальные аудиофайлы.".into())
                    }
                    _ => Event::Failed("libmpv прервал воспроизведение.".into()),
                }
            }
            _ => Event::Other,
        }
    }

    unsafe fn property<T: Default>(&self, name: &CStr, format: c_int) -> Option<T> {
        let mut value = T::default();
        // SAFETY: The caller pairs the format with its matching scalar C type.
        let code = unsafe {
            (self.api.get_property)(
                self.handle.as_ptr(),
                name.as_ptr(),
                format,
                (&mut value as *mut T).cast(),
            )
        };
        (code >= 0).then_some(value)
    }

    fn has_audio_output(&self) -> bool {
        // SAFETY: MPV_FORMAT_INT64 writes an i64.
        unsafe { self.property::<i64>(c"audio-out-params/samplerate", FORMAT_INT64) }
            .is_some_and(|rate| rate > 0)
    }

    fn flag(&self, name: &CStr) -> Option<bool> {
        // SAFETY: MPV_FORMAT_FLAG writes a C int.
        unsafe { self.property::<c_int>(name, FORMAT_FLAG) }.map(|value| value != 0)
    }

    fn seconds(&self, name: &CStr) -> Option<f64> {
        // SAFETY: MPV_FORMAT_DOUBLE writes an f64.
        unsafe { self.property::<f64>(name, FORMAT_DOUBLE) }.filter(|value| value.is_finite())
    }

    fn position(&self) -> Option<f64> {
        self.seconds(c"time-pos").map(|position| position.max(0.0))
    }

    fn duration(&self) -> Option<f64> {
        self.seconds(c"duration").filter(|duration| *duration > 0.0)
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        let mut value = c_int::from(paused);
        // SAFETY: MPV_FORMAT_FLAG uses a pointer to C int.
        let code = unsafe {
            (self.api.set_property)(
                self.handle.as_ptr(),
                c"pause".as_ptr(),
                FORMAT_FLAG,
                (&mut value as *mut c_int).cast(),
            )
        };
        self.api.check(code, "Не удалось изменить паузу")
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: The exclusively owned handle is destroyed once, with the library still loaded.
        unsafe { (self.api.terminate_destroy)(self.handle.as_ptr()) };
    }
}

#[derive(Default)]
pub struct AudioEngine {
    api: Option<Arc<MpvApi>>,
    player: Option<Mpv>,
    playback: Playback,
    duration: Option<f64>,
    finished: Option<(String, f64)>,
}

impl AudioEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn start(&mut self, path: &Path) -> Result<(Mpv, Start), String> {
        let local_path = local_media_path(path)
            .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
        if self.api.is_none() {
            self.api = Some(Arc::new(MpvApi::load()?));
        }
        let mut player = Mpv::new(self.api.as_ref().unwrap().clone())?;
        let outcome = player.load(&local_path)?;
        Ok((player, outcome))
    }

    fn fail(&mut self, error: String) -> String {
        self.player = None;
        self.finished = None;
        self.playback.phase = Phase::Error;
        self.playback.error = Some(error.clone());
        error
    }

    fn finish(&mut self, position: f64) {
        let id = self.playback.track_id.take();
        self.player = None;
        self.playback = Playback::default();
        self.finished = id.map(|id| (id, position));
    }

    fn drain_events(&mut self) {
        while let Some(player) = &mut self.player {
            match player.event(0.0) {
                Event::None => return,
                Event::Eof => self.finish(self.duration.unwrap_or(self.playback.position_secs)),
                Event::Stopped => {
                    let _ = self.stop();
                }
                Event::Failed(error) => {
                    self.fail(error);
                }
                _ => {}
            }
        }
    }

    fn refresh(&mut self) {
        self.drain_events();
        let Some(player) = &self.player else {
            return;
        };
        let ended = player.flag(c"eof-reached") == Some(true);
        let position = player.position();
        self.duration = player.duration().or(self.duration);
        if let Some(position) = position {
            let position = self.duration.map_or(position, |end| position.min(end));
            // The audio clock can briefly move backward while the device fills after a seek.
            self.playback.position_secs = self.playback.position_secs.max(position);
        }
        if let Some(paused) = player.flag(c"pause") {
            self.playback.phase = if paused {
                Phase::Paused
            } else {
                Phase::Playing
            };
        }
        self.drain_events();
        if ended && self.player.is_some() {
            self.finish(
                position
                    .or(self.duration)
                    .unwrap_or(self.playback.position_secs),
            );
        }
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        self.refresh();
        if let Some(player) = &mut self.player {
            player
                .set_paused(paused)
                .map_err(|error| self.fail(error))?;
        }
        Ok(())
    }
}

impl Audio for AudioEngine {
    fn play(&mut self, id: &str, path: &Path) -> Result<(), String> {
        // Use one handle per track so terminal events from a replaced track cannot affect its successor.
        self.stop()?;
        self.playback.track_id = Some(id.into());
        match self.start(path) {
            Ok((player, Start::Playing)) => {
                self.duration = player.duration();
                self.player = Some(player);
                self.playback.phase = Phase::Playing;
                Ok(())
            }
            Ok((player, Start::Eof)) => {
                self.finish(
                    player
                        .position()
                        .or_else(|| player.duration())
                        .unwrap_or_default(),
                );
                Ok(())
            }
            Ok((_, Start::Stopped)) => self.stop(),
            Err(error) => Err(self.fail(error)),
        }
    }

    fn pause(&mut self) -> Result<(), String> {
        self.set_paused(true)
    }

    fn resume(&mut self) -> Result<(), String> {
        self.set_paused(false)
    }

    fn stop(&mut self) -> Result<(), String> {
        self.player = None;
        self.playback = Playback::default();
        self.duration = None;
        self.finished = None;
        Ok(())
    }

    fn seek(&mut self, seconds: f64) -> Result<(), String> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err("Недопустимая позиция перемотки.".into());
        }
        self.refresh();
        let Some(player) = &mut self.player else {
            return Err("Нет активного аудиофайла.".into());
        };
        if self.duration.is_some_and(|end| seconds >= end) {
            return Err("Позиция перемотки за пределами аудиофайла.".into());
        }
        if player.flag(c"seekable") != Some(true) {
            return Err("Перемотка этого аудиофайла не поддерживается.".into());
        }
        player.seek(seconds)?;

        // mpv_command queues the seek. Wait for its restart before exposing a position.
        let deadline = Instant::now() + START_TIMEOUT;
        let mut seeking = false;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(self.fail("libmpv не успел завершить перемотку.".into()));
            }
            match player.event(remaining.as_secs_f64()) {
                Event::Seeking => seeking = true,
                Event::Restart if seeking => {
                    if let Some(position) = player.position() {
                        self.playback.position_secs =
                            self.duration.map_or(position, |end| position.min(end));
                        return Ok(());
                    }
                    return Err(self.fail("Не удалось определить позицию после перемотки.".into()));
                }
                Event::Eof if !seeking => {
                    self.finish(self.duration.unwrap_or(self.playback.position_secs));
                    return Err("Воспроизведение завершилось до перемотки.".into());
                }
                Event::Eof | Event::Stopped => {
                    let _ = self.stop();
                    return Err("Воспроизведение завершилось во время перемотки.".into());
                }
                Event::Failed(error) => return Err(self.fail(error)),
                _ => {}
            }
        }
    }

    fn state(&mut self) -> Playback {
        self.refresh();
        self.playback.clone()
    }

    fn take_finished(&mut self) -> Option<(String, f64)> {
        self.refresh();
        self.finished.take()
    }
}
