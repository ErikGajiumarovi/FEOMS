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
    Restart,
    Stopped,
    Failed(String),
    Other,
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

    fn load(&mut self, path: &Path) -> Result<bool, String> {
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
                Event::Restart if self.has_audio_output() => return Ok(true),
                Event::Stopped => return Ok(false),
                Event::Failed(error) => return Err(error),
                _ => {}
            }
        }
    }

    fn event(&mut self, timeout: f64) -> Event {
        // SAFETY: One owner polls this handle, and reads each event before polling again.
        let event = unsafe { &*(self.api.wait_event)(self.handle.as_ptr(), timeout) };
        match event.id {
            EVENT_NONE => Event::None,
            EVENT_PLAYBACK_RESTART => Event::Restart,
            EVENT_SHUTDOWN => {
                Event::Failed("libmpv завершил работу во время воспроизведения.".into())
            }
            EVENT_QUEUE_OVERFLOW => Event::Failed("Переполнена очередь событий libmpv.".into()),
            EVENT_END_FILE => {
                // SAFETY: An end-file event carries an mpv_event_end_file until the next poll.
                let end = unsafe { &*event.data.cast::<MpvEndFile>() };
                match end.reason {
                    END_EOF | END_STOP => Event::Stopped,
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

    fn paused(&self) -> Option<bool> {
        // SAFETY: MPV_FORMAT_FLAG writes a C int.
        unsafe { self.property::<c_int>(c"pause", FORMAT_FLAG) }.map(|paused| paused != 0)
    }

    fn seconds(&self, name: &CStr) -> Option<f64> {
        // SAFETY: MPV_FORMAT_DOUBLE writes an f64.
        unsafe { self.property::<f64>(name, FORMAT_DOUBLE) }
            .filter(|value| value.is_finite() && *value >= 0.0)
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
}

impl AudioEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn start(&mut self, path: &Path) -> Result<Option<Mpv>, String> {
        let local_path = local_media_path(path)
            .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
        if self.api.is_none() {
            self.api = Some(Arc::new(MpvApi::load()?));
        }
        let mut player = Mpv::new(self.api.as_ref().unwrap().clone())?;
        Ok(player.load(&local_path)?.then_some(player))
    }

    fn fail(&mut self, error: String) -> String {
        self.player = None;
        self.playback.phase = Phase::Error;
        self.playback.error = Some(error.clone());
        error
    }

    fn drain_events(&mut self) {
        while let Some(player) = &mut self.player {
            match player.event(0.0) {
                Event::None => return,
                Event::Stopped => {
                    self.player = None;
                    self.playback = Playback::default();
                }
                Event::Failed(error) => {
                    self.fail(error);
                }
                _ => {}
            }
        }
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        self.drain_events();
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
            Ok(Some(player)) => {
                self.player = Some(player);
                self.playback.phase = Phase::Playing;
                Ok(())
            }
            Ok(None) => self.stop(),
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
        Ok(())
    }

    fn state(&mut self) -> Playback {
        self.drain_events();
        if let Some(player) = &self.player {
            if let Some(paused) = player.paused() {
                self.playback.phase = if paused {
                    Phase::Paused
                } else {
                    Phase::Playing
                };
            }
            if let Some(position) = player.seconds(c"time-pos") {
                self.playback.position_secs = player
                    .seconds(c"duration")
                    .filter(|duration| *duration > 0.0)
                    .map_or(position, |duration| position.min(duration));
            }
        }
        self.drain_events();
        self.playback.clone()
    }
}
