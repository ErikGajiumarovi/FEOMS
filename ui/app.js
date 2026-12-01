"use strict";

const ui = {
  choose: document.getElementById("choose"),
  chooseLabel: document.getElementById("choose-label"),
  refresh: document.getElementById("refresh"),
  refreshLabel: document.getElementById("refresh-label"),
  localOptions: document.getElementById("local-options"),
  driveCaption: document.getElementById("drive-caption"),
  driveStatus: document.getElementById("drive-status"),
  driveConnect: document.getElementById("drive-connect"),
  driveUpload: document.getElementById("drive-upload"),
  driveUseFeoms: document.getElementById("drive-use-feoms"),
  driveBrowse: document.getElementById("drive-browse"),
  driveBrowseLabel: document.getElementById("drive-browse-label"),
  driveDisconnect: document.getElementById("drive-disconnect"),
  driveDialog: document.getElementById("drive-dialog"),
  driveDialogHeading: document.getElementById("drive-dialog-heading"),
  driveClose: document.getElementById("drive-close"),
  driveBack: document.getElementById("drive-back"),
  drivePath: document.getElementById("drive-path"),
  drivePicker: document.getElementById("drive-picker"),
  driveFolderStatus: document.getElementById("drive-folder-status"),
  driveRetry: document.getElementById("drive-retry"),
  driveFolders: document.getElementById("drive-folders"),
  driveSelect: document.getElementById("drive-select"),
  driveConfirmation: document.getElementById("drive-confirmation"),
  driveConfirmCaption: document.getElementById("drive-confirm-caption"),
  driveConfirm: document.getElementById("drive-confirm"),
  agentOptions: document.getElementById("agent-options"),
  agentReveal: document.getElementById("agent-reveal"),
  agentStatus: document.getElementById("agent-status"),
  agentConnection: document.getElementById("agent-connection"),
  agentUrl: document.getElementById("agent-url"),
  agentToken: document.getElementById("agent-token"),
  folder: document.getElementById("folder"),
  main: document.getElementById("main"),
  sourceOptions: document.getElementById("source-options"),
  navigation: document.querySelector(".navigation"),
  libraryHeading: document.getElementById("library-heading"),
  search: document.getElementById("search"),
  libraryError: document.getElementById("library-error"),
  downloads: document.getElementById("downloads"),
  downloadList: document.getElementById("download-list"),
  downloadCount: document.getElementById("download-count"),
  downloadPages: document.getElementById("download-pages"),
  downloadPrev: document.getElementById("download-prev"),
  downloadNext: document.getElementById("download-next"),
  downloadFollow: document.getElementById("download-follow"),
  libraryEmpty: document.getElementById("library-empty"),
  emptyTitle: document.getElementById("empty-title"),
  emptyDetail: document.getElementById("empty-detail"),
  emptySettings: document.getElementById("empty-settings"),
  trackCount: document.getElementById("track-count"),
  skippedCount: document.getElementById("skipped-count"),
  columns: document.getElementById("column-labels"),
  tracks: document.getElementById("tracks"),
  player: document.getElementById("player"),
  phase: document.getElementById("phase"),
  nowTitle: document.getElementById("now-title"),
  nowArtist: document.getElementById("now-artist"),
  dockTitle: document.getElementById("dock-title"),
  dockArtist: document.getElementById("dock-artist"),
  position: document.getElementById("position"),
  duration: document.getElementById("duration"),
  progress: document.getElementById("progress"),
  seekFill: document.getElementById("seek-fill"),
  toggle: document.getElementById("toggle"),
  toggleIcon: document.getElementById("toggle-icon"),
  previous: document.getElementById("previous"),
  next: document.getElementById("next"),
  stop: document.getElementById("stop"),
  playbackError: document.getElementById("playback-error"),
  sourceDetails: document.getElementById("source-details"),
  source: document.getElementById("source"),
  historyTotals: document.getElementById("history-totals"),
  historyTotal: document.getElementById("history-total"),
  historySessions: document.getElementById("history-sessions"),
  historyStatus: document.getElementById("history-status"),
  historyMessage: document.getElementById("history-message"),
  historyRetry: document.getElementById("history-retry"),
  historyList: document.getElementById("history-list"),
  historyPages: document.getElementById("history-pages"),
  historyPage: document.getElementById("history-page"),
  historyPrevious: document.getElementById("history-previous"),
  historyNext: document.getElementById("history-next"),
  announcement: document.getElementById("announcement"),
  playbackAnnouncement: document.getElementById("playback-announcement"),
};

const tauri = window.__TAURI__?.core;
let mobilePlatform = null;
const connected = typeof tauri?.invoke === "function";
const narrowPlayer = window.matchMedia("(max-width: 45rem)");
const number = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 3 });
const plural = new Intl.PluralRules("ru-RU");
const historyDate = new Intl.DateTimeFormat("ru-RU", {
  day: "numeric", month: "short", hour: "2-digit", minute: "2-digit",
});
const historyPageSize = 20;
const views = new Map([...ui.navigation.querySelectorAll("[data-view]")].map((button) => [
  button.dataset.view,
  { button, panel: document.getElementById(button.getAttribute("aria-controls")) },
]));
const phaseLabels = {
  stopped: "Остановлено",
  playing: "Воспроизводится",
  paused: "Пауза",
  error: "Ошибка",
  loading: "Загрузка…",
  unavailable: "Недоступен",
};
const driveRoot = { id: "root", name: "Мой диск" };
const driveProgress = {
  drive_connect: "Подтвердите доступ к Google Drive в окне входа.",
  drive_disconnect: "Отключаем Google Drive…",
  drive_sync: "Синхронизируем кеш с Google Drive…",
  drive_upload: "Загружаем треки в Google Drive…",
  drive_ensure_folder: "Подготавливаем папку FEOMS в Google Drive…",
};
const driveErrors = {
  drive_connect: "Не удалось подключить Google Drive.",
  drive_disconnect: "Не удалось отключить Google Drive.",
  drive_sync: "Не удалось синхронизировать музыку.",
  drive_upload: "Не удалось загрузить треки в Google Drive.",
  drive_ensure_folder: "Не удалось подготовить папку FEOMS в Google Drive.",
};

let library = null;
let libraryRevision = null;
let view = "library";
let visibleTracks = 0;
let history = null;
let historyOffset = 0;
let historyRequest = 0;
let historyPending = false;
let historyError = "";
let playback = null;
let tracksById = new Map();
let displayedTrack = null;
let libraryReadError = "";
let libraryActionError = "";
let playbackReadError = "";
let playbackActionError = "";
let libraryPoll = null;
let libraryAction = null;
let playbackPoll = null;
let playbackPending = false;
let playbackEpoch = 0;
let scrub = null;
let drive = null;
let drivePoll = null;
let downloadPage = null;
let downloadOffset = null;
let downloadPollPending = false;
let downloadTimer;
let downloadEpoch = 0;
let downloadStartedAt = -Infinity;
const downloadRows = new Map();
const downloadPageSize = 8;
let driveStatusAt = -Infinity;
let driveStatusError = "";
let driveAction = null;
let driveActionError = "";
let driveNotice = "";
let drivePath = [driveRoot];
let folderRequest = 0;
let folderLoading = false;
let folderError = "";
let confirmingFolder = false;
let agentRequest = 0;
let agentRequested = false;

function text(element, value) {
  if (element.textContent !== value) element.textContent = value;
}

function optionalText(element, value) {
  text(element, value);
  element.hidden = !value;
}

function disabled(button, value) {
  const attribute = String(Boolean(value));
  if (button.getAttribute("aria-disabled") !== attribute) {
    button.setAttribute("aria-disabled", attribute);
  }
}

function element(tag, className, value) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (value) node.textContent = value;
  return node;
}

function errorMessage(context, error) {
  const detail = typeof error === "string" ? error : error?.message;
  return detail ? `${context} ${detail}` : context;
}

function positive(value) {
  return Number.isFinite(value) && value > 0;
}

function countLabel(value, forms) {
  return `${number.format(value)} ${forms[plural.select(value)] ?? forms.many}`;
}

function trackCount(count) {
  return countLabel(count, { one: "трек", few: "трека", many: "треков" });
}

function formatTime(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return "—";
  const total = Math.floor(seconds);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor(total / 60) % 60;
  const remainder = String(total % 60).padStart(2, "0");
  if (hours) return `${hours}:${String(minutes).padStart(2, "0")}:${remainder}`;
  return `${minutes}:${remainder}`;
}

function sampleRate(track) {
  return positive(track.sample_rate_hz) ? `${number.format(track.sample_rate_hz / 1000)} кГц` : "";
}

function bitDepth(track) {
  return positive(track.bit_depth) ? `${number.format(track.bit_depth)} бит` : "";
}

function bitrate(track) {
  return positive(track.bitrate_bps) ? `${number.format(Math.round(track.bitrate_bps / 1000))} кбит/с` : "";
}

function trackCredits(track) {
  return [track?.artist, track?.album].filter(Boolean).join(" · ");
}

function searchText(value) {
  return value.normalize("NFC").toLowerCase().replace(/ё/g, "е");
}

const fallbackDialogs = [];

function openModalDialog(dialog, returnFocusEl = document.activeElement) {
  if (dialog.hasAttribute("open")) return;
  if (typeof dialog.showModal === "function" && typeof dialog.close === "function") {
    dialog.showModal();
    return;
  }

  fallbackDialogs[fallbackDialogs.length - 1]?.classList.remove("dialog-fallback-active");
  fallbackDialogs.push(dialog);
  dialog.setAttribute("open", "");
  dialog.classList.add("dialog-fallback-active");
  document.body.classList.add("dialog-fallback-open");
  dialog.addEventListener("close", () => returnFocusEl?.focus({ preventScroll: true }), { once: true });
  dialog.querySelector("h2")?.focus({ preventScroll: true });
}

function closeModalDialog(dialog) {
  if (!dialog.hasAttribute("open")) return;
  if (typeof dialog.showModal === "function" && typeof dialog.close === "function") {
    dialog.close();
    return;
  }

  fallbackDialogs.splice(fallbackDialogs.indexOf(dialog), 1);
  dialog.removeAttribute("open");
  dialog.classList.remove("dialog-fallback-active");
  fallbackDialogs[fallbackDialogs.length - 1]?.classList.add("dialog-fallback-active");
  document.body.classList.toggle("dialog-fallback-open", fallbackDialogs.length > 0);
  dialog.dispatchEvent(new Event("close"));
}

function handleFallbackDialogKey(event) {
  const dialog = fallbackDialogs[fallbackDialogs.length - 1];
  if (!dialog || event.defaultPrevented) return;
  if (event.key === "Escape") {
    event.preventDefault();
    closeModalDialog(dialog);
  }
  if (event.key === "Tab") {
    const controls = [...dialog.querySelectorAll("button, input, select, textarea, a[href], [tabindex]")]
      .filter((control) => control.tabIndex >= 0 && !control.disabled && control.getClientRects().length);
    const index = controls.indexOf(document.activeElement);
    const next = event.shiftKey ? (index <= 0 ? controls.length - 1 : index - 1)
      : index === controls.length - 1 ? 0 : index + 1;
    event.preventDefault();
    (controls[next] ?? dialog.querySelector("h2"))?.focus();
  }
}

function selectView(next) {
  if (next === view || !views.has(next)) return;
  if (view === "settings") hideAgentConnection();
  if (view === "history") {
    historyRequest += 1;
    historyPending = false;
  }
  view = next;
  if (view === "queue") queueContextLimit = trackPageSize;
  for (const [name, { button, panel }] of views) {
    panel.hidden = name !== view;
    if (name === view) button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
  ui.main.scrollTop = 0;
  views.get(view).panel.querySelector("h1").focus({ preventScroll: true });
  if (view === "settings") {
    ui.sourceOptions.before(ui.downloads);
    storedInfoKey = null;
  }
  else if (view === "library") byId("library-nav").before(ui.downloads);
  if (view === "library" || view === "settings") pollDownloads();
  refreshEditorial();
}

function listeningTotal(ms) {
  const seconds = Math.floor(ms / 1000);
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  if (hours) return `${number.format(hours)} ч ${minutes} мин`;
  if (minutes) return `${minutes} мин ${seconds % 60} с`;
  return `${seconds} с`;
}

function historyRow(entry) {
  const item = element("li", "history-entry");
  const track = element("div", "track-info");
  track.append(element("span", "track-title", entry.track.title));
  const credits = trackCredits(entry.track);
  if (credits) track.append(element("span", "track-artist", credits));
  const session = element("div", "history-session");
  const date = new Date(entry.started_at * 1000);
  if (Number.isFinite(date.getTime())) {
    const started = element("time", "history-date", historyDate.format(date));
    started.dateTime = date.toISOString();
    started.title = date.toLocaleString("ru-RU");
    session.append(started);
  }
  session.append(element("span", "history-duration", formatTime(entry.listened_ms / 1000)));
  if (entry.available_track_id) {
    track.classList.add("has-play");
    const play = action("Воспроизвести", () => playCommand("play", {
      id: entry.available_track_id, expected_source_key: entry.source_key,
    }), {
      glyph: "▶", key: `${entry.session_id}:play`,
    });
    track.prepend(play);
  }
  const remove = action(`Удалить прослушивание «${entry.track.title}»`, () =>
    changeHistory("delete_history_entry", { session_id: entry.session_id }), {
    glyph: "×", key: `${entry.session_id}:remove`,
  });
  item.append(track, session, remove);
  return item;
}

function renderHistory() {
  const page = history?.offset === historyOffset && history.query === historyQuery ? history : null;
  const entries = page?.entries ?? [];
  const total = page?.total_sessions ?? 0;
  const status = historyError || (!page ? "Загружаем историю…" : total === 0
    ? historyQuery ? "По этому запросу ничего не найдено." : "Здесь появятся ваши прослушивания."
    : "");
  optionalText(ui.historyMessage, status);
  ui.historyStatus.hidden = !status;
  ui.historyRetry.hidden = !historyError || !connected;
  disabled(ui.historyRetry, historyPending);
  ui.historyList.hidden = entries.length === 0;
  const pages = Math.ceil(total / historyPageSize);
  ui.historyPages.hidden = pages <= 1;
  if (pages > 1) {
    text(ui.historyPage, `${Math.floor(historyOffset / historyPageSize) + 1} / ${pages}`);
    disabled(ui.historyPrevious, historyOffset === 0);
    disabled(ui.historyNext, historyOffset + historyPageSize >= total);
  }
}

async function loadHistory(offset) {
  const current = ++historyRequest;
  const query = historyQuery;
  historyOffset = offset;
  historyPending = true;
  renderHistory();
  try {
    const result = await request("listening_history", { offset, limit: historyPageSize, query });
    if (current !== historyRequest) return;
    if (offset > 0 && offset >= result.total_sessions) {
      const lastPage = Math.max(0, Math.ceil(result.total_sessions / historyPageSize) - 1);
      return loadHistory(lastPage * historyPageSize);
    }
    historyError = "";
    renderSnapshot(ui.historyList, [libraryGeneration, result.entries], () => result.entries.map(historyRow));
    history = { ...result, offset, query };
  } catch (failure) {
    if (current !== historyRequest) return;
    historyError = errorMessage("Не удалось загрузить историю.", failure);
  } finally {
    if (current === historyRequest) {
      historyPending = false;
      renderHistory();
      renderControls();
    }
  }
}

function pollHistory() {
  if (view !== "history" || document.hidden || historyPending || historyWriting) return;
  if (!connected) {
    historyError = "Откройте приложение FEOMS, чтобы просмотреть историю.";
    renderHistory();
    return;
  }
  loadHistory(historyOffset);
  refreshStats();
}

function request(op, fields) {
  return tauri.invoke("execute", { command: { op, ...fields } });
}

function localLibraryBusy() {
  return libraryAction !== null && libraryAction !== "drive_sync";
}

function sourceActionsBusy() {
  return driveAction !== null || drive?.busy || localLibraryBusy() || folderLoading;
}

function selectedDriveFolder() {
  if (library?.drive) return library.drive;
  return drive?.folder_id ? { id: drive.folder_id, name: drive.folder_name } : null;
}

function renderControls() {
  const busy = localLibraryBusy();
  const canControl = Boolean(connected && playback && !playbackReadError);
  const hasActiveAudio = canControl && (playback.phase === "playing" || playback.phase === "paused");
  const hasTracks = Boolean(library?.tracks.length);
  const canStop = canControl && playback.track_id && playback.phase !== "stopped";
  const desktop = (mobilePlatform ?? drive?.mobile) === false;
  const localFolder = desktop && !selectedDriveFolder() ? library?.folder : null;
  const sourcesBusy = sourceActionsBusy();
  ui.localOptions.hidden = !desktop;
  ui.refresh.hidden = !localFolder;
  disabled(ui.choose, !desktop || sourcesBusy);
  disabled(ui.refresh, !localFolder || sourcesBusy);
  disabled(ui.toggle, !canControl || playbackPending || (!hasActiveAudio && (!hasTracks || busy)));
  disabled(ui.previous, !canControl || !playback.can_previous || playbackPending || busy);
  disabled(ui.next, !canControl || !playback.can_next || playbackPending || busy);
  disabled(ui.stop, !canStop || playbackPending);
  renderEditorialControls({ desktop, canControl, hasActiveAudio });
  for (const button of document.querySelectorAll("[data-play-track]")) {
    disabled(button, !canControl || playbackPending || busy);
  }
  const chooseLabels = { choose: "Выбор папки…", scan: "Сканирование…" };
  text(ui.chooseLabel, chooseLabels[libraryAction] ?? (localFolder ? "Сменить папку" : "Выбрать папку"));
  text(ui.refreshLabel, libraryAction === "refresh" ? "Сканирование…" : "Пересканировать");
}

function renderLibraryStatus() {
  const count = library?.tracks.length ?? 0;
  const error = libraryActionError || libraryReadError || (driveActionError && !count ? driveActionError : "");
  const driveFolder = selectedDriveFolder();
  const folder = driveFolder
    ? `На устройстве · ${driveFolder.name || "Google Drive"}`
    : (mobilePlatform ?? drive?.mobile) === false ? library?.folder ?? "" : "";

  text(ui.folder, folder || (count ? "На устройстве" : library ? "Коллекция не выбрана" : error ? "Медиатека недоступна" : "Загрузка медиатеки…"));
  ui.folder.title = folder;
  const countText = libraryView === "tracks" && trackPage && (ui.search.value.trim() || trackFilter !== "all")
    ? `Найдено: ${number.format(trackPage.total)} из ${number.format(count)}`
    : trackCount(count);
  optionalText(ui.trackCount, library ? countText : "");
  optionalText(ui.skippedCount, library?.skipped > 0 ? `Пропущено: ${number.format(library.skipped)}` : "");
  optionalText(ui.libraryError, error);
  ui.libraryEmpty.hidden = visibleTracks > 0 || (count > 0 && !trackPage) ||
    (!count && Boolean(downloadPage?.total));
  ui.columns.hidden = visibleTracks === 0;
  ui.tracks.hidden = visibleTracks === 0;
  ui.emptySettings.hidden = Boolean(count || !library || folder || error || libraryAction);

  if (visibleTracks > 0) return;
  if (count > 0) {
    text(ui.emptyTitle, "Ничего не найдено");
    optionalText(ui.emptyDetail, "Попробуйте другое название, имя исполнителя или альбом.");
  } else if (libraryAction === "drive_sync" || drive?.syncing) {
    text(ui.emptyTitle, "Проверяем файлы Google Drive…");
    optionalText(ui.emptyDetail, "");
  } else if (libraryAction === "scan" || libraryAction === "refresh") {
    text(ui.emptyTitle, "Сканируем папку");
    optionalText(ui.emptyDetail, "");
  } else if (!library) {
    text(ui.emptyTitle, error ? "Медиатека недоступна" : "Загружаем медиатеку");
    optionalText(ui.emptyDetail, "");
  } else if (!folder) {
    text(ui.emptyTitle, "Здесь появятся треки");
    optionalText(ui.emptyDetail, "");
  } else if (driveFolder) {
    text(ui.emptyTitle, "В коллекции нет доступных треков");
    optionalText(ui.emptyDetail, "Проверьте, есть ли в выбранной папке аудиофайлы.");
  } else {
    text(ui.emptyTitle, "В папке нет доступных треков");
    optionalText(ui.emptyDetail, "Добавьте аудиофайлы в папку и нажмите «Пересканировать».");
  }
}

function createDownloadRow(track) {
  const item = element("li", "download-row");
  item.dataset.id = track.id;
  const mark = element("span", "download-mark");
  mark.setAttribute("aria-hidden", "true");
  const name = element("span", "download-name", track.name);
  name.title = track.name;
  const status = element("span", "download-state");
  const bar = element("progress", "download-bar");
  bar.setAttribute("aria-label", track.name);
  item.append(mark, name, status, bar);
  return { item, mark, name, status, bar };
}

function renderDownloads(page) {
  downloadPage = page;
  ui.downloads.hidden = !page?.total;
  const tracks = page?.tracks ?? [];
  const ids = new Set(tracks.map(track => track.id));
  for (const [id, row] of downloadRows) {
    if (!ids.has(id)) {
      row.item.remove();
      downloadRows.delete(id);
    }
  }
  if (!page?.total) {
    downloadOffset = null;
    return;
  }
  text(ui.downloadCount, `Проверено: ${number.format(page.verified)} из ${number.format(page.total)}`);
  tracks.forEach((track, index) => {
    let row = downloadRows.get(track.id);
    if (!row) {
      row = createDownloadRow(track);
      downloadRows.set(track.id, row);
    }
    const current = ui.downloadList.children[index];
    if (current !== row.item) ui.downloadList.insertBefore(row.item, current ?? null);
    if (row.name.textContent !== track.name) {
      text(row.name, track.name);
      row.name.title = track.name;
      row.bar.setAttribute("aria-label", track.name);
    }
    row.item.dataset.phase = track.phase;
    const verified = track.phase === "verified";
    const queued = track.phase === "queued";
    const received = track.received_bytes;
    const size = track.total_bytes;
    const percent = size > 0 ? Math.floor(received / size * 100) : 0;
    const label = queued ? "В очереди" : verified ? "Скачан"
      : received === size ? "Проверка" : `${percent}%`;
    text(row.mark, queued ? "·" : verified ? "✓" : "↓");
    text(row.status, label);
    row.bar.max = size || 1;
    row.bar.value = verified ? row.bar.max : received;
    row.bar.setAttribute("aria-valuetext", label);
  });
  ui.downloadPages.hidden = page.total <= downloadPageSize;
  ui.downloadPrev.disabled = page.offset === 0;
  ui.downloadNext.disabled = page.offset + tracks.length >= page.total;
  ui.downloadFollow.hidden = downloadOffset === null;
}

// Read only the in-memory transfer queue, even while a sync command is pending.
async function pollDownloads() {
  if (!connected || document.hidden || !["library", "settings"].includes(view) || downloadPollPending) return;
  if (performance.now() - downloadStartedAt < 250) return;
  clearTimeout(downloadTimer);
  const epoch = downloadEpoch;
  const offset = downloadOffset;
  downloadPollPending = true;
  try {
    const page = await request("drive_downloads", { offset, limit: downloadPageSize });
    if (epoch !== downloadEpoch || offset !== downloadOffset) return;
    if (page.total && !page.tracks.length && offset !== null) {
      downloadOffset = null;
      return;
    }
    renderDownloads(page);
  } catch {
    if (epoch === downloadEpoch) renderDownloads(null);
  } finally {
    downloadPollPending = false;
    renderLibraryStatus();
    if (!document.hidden && ["library", "settings"].includes(view) && (downloadPage?.total || offset !== downloadOffset)) {
      downloadTimer = setTimeout(pollDownloads, offset === downloadOffset ? 350 : 0);
    }
  }
}

function changeDownloadPage(offset) {
  downloadOffset = offset;
  pollDownloads();
}

function online() {
  return navigator.onLine !== false;
}

function driveAvailable() {
  return drive?.connected && drive.configured && online();
}

function driveError(context, failure) {
  const detail = typeof failure === "string" ? failure : failure?.message ?? "";
  if (!online() || /сети|не удалось связаться с Google|не удалось подключиться к Google Drive|не ответил вовремя|offline|network|timed? out/i.test(detail)) {
    return `${context} Проверьте подключение к интернету.`;
  }
  if (/отменено|cancelled|canceled/i.test(detail)) return "Подключение к Google Drive отменено.";
  if (/доступ.*истёк|подключите.*снова|подключите Google Диск в FEOMS/i.test(detail)) {
    return `${context} Подключите Google Drive снова.`;
  }
  if (/лимит/i.test(detail)) return `${context} Достигнут лимит Google Drive. Повторите позже.`;
  if (/отказал в доступе/i.test(detail)) return `${context} Проверьте доступ к папке в Google Drive.`;
  if (/дождитесь завершения/i.test(detail)) return "Дождитесь завершения операции Google Drive.";
  return context;
}

function renderDrivePicker() {
  if (!ui.driveDialog.hasAttribute("open")) return;
  const atRoot = drivePath.length === 1;
  const folder = drivePath[drivePath.length - 1];
  const available = driveAvailable();
  const busy = sourceActionsBusy();
  const path = drivePath.map(({ name }) => name).join(" / ");
  text(ui.driveDialogHeading, confirmingFolder ? "Скачать музыку?" : "Выберите папку");
  text(ui.drivePath, path);
  ui.driveBack.hidden = atRoot && !confirmingFolder;
  text(ui.driveBack, confirmingFolder ? "← Изменить выбор" : "← Назад");
  ui.drivePicker.hidden = confirmingFolder;
  ui.driveConfirmation.hidden = !confirmingFolder;
  const pickerStatus = !online() ? "Нет подключения к интернету."
    : !drive?.connected ? "Подключите Google Drive, чтобы открыть папки."
    : folderLoading ? "Загружаем папки…"
    : folderError || (!ui.driveFolders.childElementCount ? "Вложенных папок нет." : "");
  optionalText(ui.driveFolderStatus, pickerStatus);
  ui.driveRetry.hidden = !folderError || !available;
  disabled(ui.driveSelect, !available || busy || folderLoading || Boolean(folderError));
  disabled(ui.driveConfirm, !available || busy);
  for (const button of ui.driveFolders.querySelectorAll("button")) disabled(button, !available);

  if (confirmingFolder) {
    const description = atRoot ? "Музыка со всего Моего диска будет скачана в FEOMS."
      : `Музыка из папки «${folder.name}» и её подпапок будет скачана в FEOMS.`;
    const status = !online() ? " Для загрузки нужен интернет."
      : !drive?.connected ? " Подключите Google Drive, чтобы продолжить."
      : busy ? " Дождитесь завершения текущей операции." : " Файлы будут доступны без интернета.";
    text(ui.driveConfirmCaption, description + status);
  }
}

function formatSyncTime(unixSecs) {
  if (!positive(unixSecs)) return "";
  try {
    return new Date(unixSecs * 1000).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
  } catch {
    return "";
  }
}

function renderDrive() {
  const busy = sourceActionsBusy();
  const desktop = (mobilePlatform ?? drive?.mobile) === false;
  const selected = Boolean(selectedDriveFolder());
  const needsReconnect = Boolean(drive?.needs_reconnect);
  const writableName = drive?.writable_folder_name || "FEOMS";
  let caption = "Проверяем подключение…";
  if (!connected) caption = "Подключение доступно в приложении FEOMS.";
  else if (!online()) caption = selected ? "Нет интернета. Загруженные треки доступны из кеша на устройстве." : "Нет интернета. Для синхронизации музыки нужно подключение.";
  else if (!drive && driveStatusError) caption = "Состояние Google Drive недоступно.";
  else if (drive && !drive.configured) caption = "В этой установке FEOMS не настроен вход через Google.";
  else if (needsReconnect) caption = "Требуется повторное подключение Google Drive для прав чтения и записи. Кеш на устройстве продолжает работать.";
  else if (selected && drive?.connected) caption = `Подключён (папка записи: ${writableName}). Фоновая синхронизация обновляет локальный кеш.`;
  else if (selected && drive) caption = "Google Drive отключён. Загруженные треки остались в кеше на устройстве.";
  else if (drive?.connected) caption = `Подключён. Добавьте треки в папку ${writableName} или выберите папку Google Drive.`;
  else if (drive) caption = "Подключите Google Drive, чтобы хранить и синхронизировать музыку в локальном кеше.";

  const bgSyncText = drive?.syncing && !driveAction ? "Фоновая синхронизация с Google Drive…" : "";
  const bgErrorText = !driveActionError && drive?.last_sync_error
    ? driveError("Фоновая синхронизация не выполнена.", drive.last_sync_error)
    : "";
  const lastSyncText = !bgSyncText && !bgErrorText && drive?.last_synced_at
    ? `Кеш синхронизирован в ${formatSyncTime(drive.last_synced_at)}.`
    : "";
  const status = driveProgress[driveAction] || (drive?.busy ? "Выполняется операция Google Drive…" : "")
    || bgSyncText
    || (folderLoading && !ui.driveDialog.hasAttribute("open") ? "Загружаем список папок…" : "")
    || driveActionError || driveStatusError || bgErrorText || driveNotice || lastSyncText;
  const isError = Boolean(status && (status === driveActionError || status === driveStatusError || status === bgErrorText));
  text(ui.driveCaption, caption);
  optionalText(ui.driveStatus, status);
  ui.driveStatus.classList.toggle("is-error", isError);
  const onFeomsFolder = Boolean(
    selected && drive?.writable_folder_id && selectedDriveFolder()?.id === drive.writable_folder_id,
  );
  text(ui.driveConnect, needsReconnect ? "Переподключить Google Drive" : "Подключить Google Drive");
  ui.driveConnect.hidden = !drive?.configured || (drive.connected && !needsReconnect);
  ui.driveUpload.hidden = !desktop || !drive?.connected;
  ui.driveUseFeoms.hidden = !drive?.connected || onFeomsFolder;
  ui.driveBrowse.hidden = !drive?.connected;
  ui.driveDisconnect.hidden = !drive?.connected && !needsReconnect;
  disabled(ui.driveConnect, !drive?.configured || (drive.connected && !needsReconnect) || !online() || busy);
  disabled(ui.driveUpload, !desktop || !driveAvailable() || busy);
  disabled(ui.driveUseFeoms, !driveAvailable() || onFeomsFolder || busy);
  disabled(ui.driveBrowse, !driveAvailable() || busy);
  disabled(ui.driveDisconnect, (!drive?.connected && !needsReconnect) || busy);
  ui.driveBrowse.classList.toggle("button-primary", !selected && !desktop);
  ui.driveBrowse.classList.toggle("button-quiet", selected || desktop);
  text(ui.driveBrowseLabel, selected ? "Сменить папку" : "Выбрать папку");
  renderDrivePicker();
}

async function readDriveStatus() {
  try {
    const status = await request("drive_status");
    if (driveAction || libraryAction || folderLoading) return;
    drive = status;
    driveStatusError = "";
  } catch {
    if (driveAction || libraryAction || folderLoading) return;
    drive = null;
    driveStatusError = "Не удалось проверить подключение к Google Drive.";
  }
  renderDrive();
  renderControls();
  renderLibraryStatus();
}

function pollDriveState(force = false) {
  if (!connected || document.hidden || driveAction || libraryAction || folderLoading || drivePoll) return;
  const now = performance.now();
  const cadence = drive?.syncing ? 3500 : 8000;
  if (!force && now - driveStatusAt < cadence) return;
  driveStatusAt = now;
  drivePoll = readDriveStatus().finally(() => {
    drivePoll = null;
  });
}

async function runDriveAction(op, fields) {
  if (driveAction || drive?.busy || libraryAction) return;
  const syncing = op === "drive_sync";
  const uploading = op === "drive_upload";
  driveAction = op;
  driveActionError = "";
  driveNotice = "";
  if (syncing) {
    libraryAction = op;
    libraryActionError = "";
  }
  renderAction();
  try {
    await Promise.all([drivePoll, syncing || uploading ? libraryPoll : null]);
    if (syncing) {
      setLibrary(await request(op, fields));
      libraryReadError = "";
      driveNotice = `Синхронизация завершена. В коллекции ${trackCount(library.tracks.length)}.`;
    } else if (uploading) {
      const report = await request(op, fields);
      const okCount = report.uploaded?.length ?? 0;
      const failCount = report.failed?.length ?? 0;
      if (okCount > 0 && failCount === 0) {
        driveNotice = report.published_to_library === false
          ? `Загружено в «${report.folder_name}»: ${trackCount(okCount)}. Текущая медиатека осталась активной.`
          : `Загружено в «${report.folder_name}»: ${trackCount(okCount)}.`;
      } else if (okCount > 0 && failCount > 0) {
        driveNotice = `Загружено ${trackCount(okCount)}, ошибок: ${number.format(failCount)}.`;
      } else if (failCount > 0) {
        driveActionError = report.failed[0]?.error || driveErrors.drive_upload;
      }
      if (report.sync_error) {
        driveActionError = driveError("Файлы загружены, но кеш не обновился.", report.sync_error);
      }
    } else if (op === "drive_ensure_folder") {
      const folder = await request(op);
      driveNotice = `Папка «${folder.name}» готова.`;
    } else {
      const { connected, configured, needs_reconnect } = await request(op);
      drive = { ...drive, connected, configured, needs_reconnect: Boolean(needs_reconnect) };
    }
    driveStatusError = "";
  } catch (failure) {
    driveActionError = driveError(driveErrors[op] || "Ошибка Google Drive.", failure);
  } finally {
    if (syncing) libraryAction = null;
    driveAction = null;
    pollDriveState(true);
    pollLibraryState();
    renderAction();
  }
}

async function loadDriveFolders() {
  const current = ++folderRequest;
  folderLoading = Boolean(driveAvailable());
  folderError = folderLoading ? "" : "Обновите список папок, чтобы продолжить.";
  ui.driveFolders.replaceChildren();
  renderDrivePicker();
  if (!folderLoading) return;
  try {
    await drivePoll;
    if (!ui.driveDialog.hasAttribute("open") || current !== folderRequest) return;
    if (!driveAvailable()) {
      folderError = "Обновите список папок, чтобы продолжить.";
      return;
    }
    const folders = await request("drive_folders", { parent: drivePath[drivePath.length - 1].id });
    if (!ui.driveDialog.hasAttribute("open") || current !== folderRequest) return;
    const list = document.createDocumentFragment();
    for (const folder of folders) {
      const item = element("li");
      const button = element("button", "folder-item");
      const icon = element("span", "icon icon-folder");
      const arrow = element("span", "folder-arrow", "›");
      icon.setAttribute("aria-hidden", "true");
      arrow.setAttribute("aria-hidden", "true");
      button.type = "button";
      button.append(icon, element("span", "folder-name", folder.name), arrow);
      button.addEventListener("click", () => {
        if (!driveAvailable()) return;
        drivePath.push(folder);
        ui.driveDialogHeading.focus();
        loadDriveFolders();
      });
      item.append(button);
      list.append(item);
    }
    ui.driveFolders.replaceChildren(list);
  } catch (failure) {
    if (!ui.driveDialog.hasAttribute("open") || current !== folderRequest) return;
    folderError = driveError("Не удалось открыть папку.", failure);
  } finally {
    if (current === folderRequest) {
      folderLoading = false;
      renderDrive();
      renderControls();
    }
  }
}

function hideAgentConnection() {
  agentRequest += 1;
  agentRequested = false;
  text(ui.agentReveal, "Показать адрес и токен");
  ui.agentReveal.setAttribute("aria-expanded", "false");
  optionalText(ui.agentStatus, "");
  ui.agentConnection.hidden = true;
  text(ui.agentUrl, "");
  text(ui.agentToken, "");
}

async function revealAgentConnection() {
  const current = ++agentRequest;
  agentRequested = true;
  text(ui.agentReveal, "Скрыть адрес и токен");
  optionalText(ui.agentStatus, "Получаем адрес подключения…");
  try {
    const { mcp_url, token } = await tauri.invoke("agent_connection");
    if (current !== agentRequest || !ui.agentOptions.open || document.hidden) return;
    text(ui.agentUrl, mcp_url);
    text(ui.agentToken, token);
    ui.agentConnection.hidden = false;
    ui.agentReveal.setAttribute("aria-expanded", "true");
    optionalText(ui.agentStatus, "");
  } catch {
    if (current !== agentRequest || !ui.agentOptions.open || document.hidden) return;
    hideAgentConnection();
    optionalText(ui.agentStatus, "Адрес подключения сейчас недоступен.");
  }
}

function makeRow(track, play, { key = track.id, marker, extra = [] } = {}) {
  const item = element("li", "track-row");
  const button = element("button", "track track-grid");
  button.type = "button";
  button.dataset.playTrack = track.id;
  button.dataset.focusKey = `${key}:play`;
  button.addEventListener("click", () => {
    if (button.getAttribute("aria-disabled") === "false") play(track.id);
  });
  disabled(button, !playback || localLibraryBusy() || playbackPending);

  const icon = element("span", "track-marker", marker);
  icon.setAttribute("aria-hidden", "true");
  if (marker == null) icon.append(element("span", "icon icon-play"));

  const info = element("span", "track-info");
  info.append(element("span", "track-title", track.title));
  const credits = trackCredits(track);
  if (credits) info.append(element("span", "track-artist", credits));

  const format = element("span", "track-format");
  format.append(element("span", "track-codec", track.codec || "—"));
  const details = [sampleRate(track), bitDepth(track)]
    .filter(Boolean)
    .map((value) => value.replace(" ", " "))
    .join(" · ");
  const rate = bitrate(track);
  if (details) format.append(element("span", "track-details", details));
  if (rate) format.append(element("span", "track-details", `${track.bitrate_estimated ? "≈ " : ""}${rate}`));

  const time = formatTime(track.duration_secs);
  button.append(icon, info, format, element("span", "track-time", time));
  const spokenRate = rate && `${track.bitrate_estimated ? "Около " : ""}${rate}`;
  const label = [`Воспроизвести «${track.title}»`, track.artist, track.album, track.codec, details, spokenRate, time === "—" ? "" : time];
  button.setAttribute("aria-label", label.filter(Boolean).join(", "));
  if (track.id === playback?.track_id) button.setAttribute("aria-current", "true");
  const actions = element("div", "track-actions");
  actions.setAttribute("role", "group");
  actions.setAttribute("aria-label", "Действия для «" + track.title + "»");
  actions.append(
    favoriteButton(track, key),
    action("В конец очереди", () => addToQueue([track.id], "end"), { glyph: "+", key: key + ":queue" }),
    action("Воспроизвести следующим", () => addToQueue([track.id], "next"), { glyph: "↪", key: key + ":next" }),
    action("Добавить в плейлист", (event) => openPlaylistForm("add", track, event.currentTarget),
      { glyph: "≡+", key: key + ":playlist" }),
    ...extra,
  );
  if (extra.length) item.classList.add("managed-row");
  item.append(button, actions);
  return item;
}

function setLibrary(nextLibrary) {
  const changed = !library || library.folder !== nextLibrary.folder ||
    JSON.stringify(nextLibrary.tracks) !== JSON.stringify(library.tracks);
  library = nextLibrary;
  // A publication can replace artwork and lyric sidecars without changing the track metadata.
  artworkCache.clear();
  artworkGeneration += 1;
  lyricsGeneration += 1;
  lyricsData = null;

  if (changed) {
    // The same relative track ID may belong to two different source folders.
    tracksById = new Map(library.tracks.map((track) => [track.id, track]));
    libraryGeneration += 1;
    history = null;
    historyRequest += 1;
    historyPending = false;
    editorialReads.delete("stats");
    renderHistory();
    renderSnapshot(byId("history-stats"), [libraryGeneration], () => []);
    favoriteIds.clear();
    playbackEpoch += 1;
    pollPlaybackState();
    refreshEditorial();
  }

  const currentTrack = tracksById.get(playback?.track_id);
  updateCurrentArtwork(currentTrack);
  renderLyrics(currentTrack);
  for (const wrapper of all(".card-art[data-artwork-track-id]")) {
    renderImage(wrapper.querySelector("img"), null);
    observeArtwork(wrapper);
  }
}

function renderSource(track) {
  if (track === displayedTrack) return;
  displayedTrack = track;
  ui.source.replaceChildren();
  ui.sourceDetails.hidden = !track;
  if (!track) return;

  const channels = positive(track.channels)
    ? countLabel(track.channels, { one: "канал", few: "канала", many: "каналов" })
    : "";
  const fields = [
    ["Кодек", track.codec],
    ["Частота дискретизации", sampleRate(track)],
    ["Разрядность", bitDepth(track)],
    [track.bitrate_estimated ? "Оценка битрейта" : "Битрейт",
      bitrate(track) && `${track.bitrate_estimated ? "≈ " : ""}${bitrate(track)}`],
    ["Каналы", channels],
    ["Год", track.year && number.format(track.year).replace(/[  ]/g, "")],
    ["Жанр", track.genre],
    ["ReplayGain", [
      gainLabel(track.replaygain_track_db, "трек"), gainLabel(track.replaygain_album_db, "альбом"),
    ].filter(Boolean).join(" · ")],
    ["Размер файла", formatBytes(track.file_size_bytes)],
  ];
  for (const [label, value] of fields) {
    if (!value) continue;
    const field = element("div");
    field.append(element("dt", "", label), element("dd", "", value));
    ui.source.append(field);
  }

}

function seekableTrack() {
  if (playbackReadError || !["playing", "paused"].includes(playback?.phase)) return null;
  const track = tracksById.get(playback.track_id);
  return positive(track?.duration_secs) ? track : null;
}

function renderPosition(track) {
  const duration = track?.duration_secs;
  const seekable = seekableTrack();
  const position = Number.isFinite(playback?.position_secs) ? Math.max(0, playback.position_secs) : 0;
  const preview = seekable && scrub?.trackId === seekable.id ? scrub.position : position;
  const value = positive(duration) ? Math.min(preview, duration) : 0;
  const max = positive(duration) ? duration : 1;
  const time = formatTime(positive(duration) ? value : position);
  const end = formatTime(duration);
  for (const timeline of timelines) {
    const { input, fill } = timeline;
    input.disabled = !seekable;
    disabled(input, !seekable || playbackPending);
    if (Number(input.max) !== max) input.max = max;
    if (input.valueAsNumber !== value) input.value = value;
    fill.max = max;
    fill.value = value;
    text(timeline.position, time);
    text(timeline.duration, end);
    input.setAttribute("aria-valuetext", `${time} из ${end}`);
  }
}

function previewSeek(input) {
  const track = seekableTrack();
  if (track && !playbackPending && !scrub?.committed) {
    scrub = { trackId: track.id, position: input.valueAsNumber };
  }
  renderPosition(tracksById.get(playback?.track_id));
}

function cancelSeek() {
  if (!scrub) return;
  scrub = null;
  renderPosition(tracksById.get(playback?.track_id));
}

function cancelUncommittedSeek() {
  if (!scrub?.committed) cancelSeek();
}

function renderPlayback() {
  const phase = playbackReadError ? "unavailable" : playback?.phase ?? "loading";
  const phaseLabel = phaseLabels[phase];
  const track = tracksById.get(playback?.track_id);
  const title = track?.title ?? (playback?.track_id ? "Трек вне медиатеки" : "Выберите трек");
  const playing = phase === "playing";

  if (renderedTrackId !== track?.id) {
    for (const button of document.querySelectorAll("[data-play-track][aria-current]")) {
      button.removeAttribute("aria-current");
    }
    for (const button of document.querySelectorAll("[data-play-track]")) {
      if (button.dataset.playTrack === track?.id) button.setAttribute("aria-current", "true");
    }
    renderedTrackId = track?.id;
  }

  ui.player.dataset.phase = phase;
  text(ui.phase, phaseLabel);
  text(byId("focus-phase"), phaseLabel);
  text(ui.nowTitle, title);
  optionalText(ui.nowArtist, trackCredits(track));
  text(ui.dockTitle, title);
  const contextName = displayContext(playback?.context_name);
  optionalText(ui.dockArtist, [track?.artist ?? track?.album, contextName].filter(Boolean).join(" · "));
  renderPosition(track);

  ui.toggleIcon.className = playing ? "icon icon-pause" : "icon icon-play";
  const toggleLabel = playing ? "Пауза" : phase === "paused" ? "Продолжить" : "Играть";
  if (ui.toggle.title !== toggleLabel) {
    ui.toggle.setAttribute("aria-label", toggleLabel);
    ui.toggle.title = toggleLabel;
  }
  const error = playbackActionError || playbackReadError || playback?.error || "";
  optionalText(ui.playbackError, error);
  optionalText(byId("focus-error"), error);
  text(ui.playbackAnnouncement, playback ? `${phaseLabel}${playback.track_id ? `. ${title}` : ""}` : "");
  renderSource(track);
  renderEditorialPlayback(track, title, contextName);
}

async function pollLibrary() {
  let revision;
  let error = "";
  try {
    revision = await request("revision");
  } catch (failure) {
    error = errorMessage("Не удалось проверить обновления медиатеки.", failure);
  }
  if (libraryAction) return;

  if (!library || (revision !== undefined && revision !== libraryRevision)) {
    try {
      const nextLibrary = await request("library");
      if (libraryAction) return;
      const changedByAgent = libraryRevision != null && revision !== libraryRevision;
      setLibrary(nextLibrary);
      // Keep the revision read before the library so a concurrent change is seen next time.
      libraryRevision = revision;
      renderDrive();
      if (changedByAgent) pollDriveState(true);
    } catch (failure) {
      error = errorMessage("Не удалось загрузить медиатеку.", failure);
    }
  }
  if (libraryAction) return;
  libraryReadError = error;
  renderLibraryStatus();
  renderPlayback();
  renderControls();
}

async function pollPlayback(epoch) {
  try {
    const state = await request("state");
    if (playbackPending || epoch !== playbackEpoch) return;
    if (state.phase !== "error" && (state.phase !== playback?.phase || state.track_id !== playback?.track_id)) {
      playbackActionError = "";
    }
    acceptPlayback(state);
    playbackReadError = "";
  } catch (failure) {
    if (playbackPending || epoch !== playbackEpoch) return;
    playbackReadError = errorMessage("Не удалось получить состояние плеера.", failure);
  }
  renderPlayback();
  renderControls();
}

function pollLibraryState() {
  if (!connected || libraryAction || libraryPoll) return;
  libraryPoll = pollLibrary().finally(() => {
    libraryPoll = null;
  });
}

function pollPlaybackState() {
  if (!connected || playbackPending || playbackPoll) return;
  const epoch = playbackEpoch;
  playbackPoll = pollPlayback(epoch).finally(() => {
    playbackPoll = null;
    if (epoch !== playbackEpoch) pollPlaybackState();
  });
}

function poll() {
  if (document.hidden) return;
  pollLibraryState();
  pollPlaybackState();
  pollDriveState();
  pollDownloads();
  refreshEditorial();
}

function renderAction() {
  renderControls();
  renderDrive();
  renderLibraryStatus();
  renderPlayback();
}

async function runLibraryAction(kind, perform) {
  if (!connected || libraryAction) return;
  libraryActionError = "";
  libraryAction = kind;
  renderAction();
  try {
    // User actions take priority once queued. Any in-flight poll drops its result.
    await Promise.all([libraryPoll, drivePoll]);
    await perform();
  } catch (failure) {
    const context = libraryAction === "choose" ? "Не удалось выбрать папку." : "Не удалось загрузить треки из папки.";
    libraryActionError = errorMessage(context, failure);
    text(ui.announcement, "");
  } finally {
    libraryAction = null;
    pollDriveState(true);
    renderAction();
    pollLibraryState();
  }
}

async function scan(op, fields) {
  text(ui.announcement, "Сканируем папку.");
  const nextLibrary = await request(op, fields);
  setLibrary(nextLibrary);
  libraryReadError = "";
  text(ui.announcement, `Медиатека обновлена. ${trackCount(library.tracks.length)}.`);
}

async function playCommand(op, fields) {
  if (!connected || playbackPending) return;
  playbackPending = true;
  playbackActionError = "";
  renderAction();
  try {
    await playbackPoll;
    const epoch = playbackEpoch;
    const state = await request(op, fields);
    if (epoch === playbackEpoch) {
      acceptPlayback(state);
      playbackReadError = "";
    }
  } catch (failure) {
    playbackActionError = errorMessage("Не удалось выполнить команду плеера.", failure);
  } finally {
    playbackPending = false;
    renderAction();
    pollPlaybackState();
  }
}

ui.choose.addEventListener("click", () => {
  if (ui.choose.getAttribute("aria-disabled") !== "false") return;
  runLibraryAction("choose", async () => {
    const path = await tauri.invoke("choose_folder");
    if (path === null) return;
    libraryAction = "scan";
    renderAction();
    await scan("set_folder", { path });
  });
});

ui.refresh.addEventListener("click", () => {
  if (ui.refresh.getAttribute("aria-disabled") === "false") runLibraryAction("refresh", () => scan("refresh"));
});

ui.driveConnect.addEventListener("click", () => {
  if (ui.driveConnect.getAttribute("aria-disabled") === "false") runDriveAction("drive_connect");
});

ui.driveUpload.addEventListener("click", async () => {
  if (ui.driveUpload.getAttribute("aria-disabled") !== "false") return;
  try {
    const paths = await tauri.invoke("choose_audio_files");
    if (!Array.isArray(paths) || paths.length === 0) return;
    await runDriveAction("drive_upload", { paths });
  } catch (failure) {
    driveActionError = driveError(driveErrors.drive_upload, failure);
    renderDrive();
  }
});

ui.driveDisconnect.addEventListener("click", () => {
  if (ui.driveDisconnect.getAttribute("aria-disabled") === "false") runDriveAction("drive_disconnect");
});

ui.driveUseFeoms.addEventListener("click", () => {
  if (ui.driveUseFeoms.getAttribute("aria-disabled") === "false") runDriveAction("drive_ensure_folder");
});

ui.driveBrowse.addEventListener("click", () => {
  if (ui.driveBrowse.getAttribute("aria-disabled") !== "false" || ui.driveDialog.hasAttribute("open")) return;
  drivePath = [driveRoot];
  confirmingFolder = false;
  openModalDialog(ui.driveDialog, ui.driveBrowse);
  loadDriveFolders();
});

ui.driveClose.addEventListener("click", () => closeModalDialog(ui.driveDialog));
ui.driveDialog.addEventListener("close", () => {
  renderDrive();
  renderControls();
});

ui.driveBack.addEventListener("click", () => {
  ui.driveDialogHeading.focus();
  if (confirmingFolder) {
    confirmingFolder = false;
    renderDrivePicker();
  } else if (drivePath.length > 1) {
    drivePath.pop();
    loadDriveFolders();
  }
});

ui.driveRetry.addEventListener("click", () => {
  if (driveAvailable() && !folderLoading) loadDriveFolders();
});

ui.driveSelect.addEventListener("click", () => {
  if (ui.driveSelect.getAttribute("aria-disabled") !== "false") return;
  confirmingFolder = true;
  renderDrivePicker();
  ui.driveDialogHeading.focus();
});

ui.driveConfirm.addEventListener("click", () => {
  if (!ui.driveDialog.hasAttribute("open") || !confirmingFolder || ui.driveConfirm.getAttribute("aria-disabled") !== "false") return;
  const folder = drivePath[drivePath.length - 1].id;
  closeModalDialog(ui.driveDialog);
  runDriveAction("drive_sync", { folder });
});

ui.agentReveal.addEventListener("click", () => {
  if (!connected || !ui.agentOptions.open || document.hidden) return;
  if (agentRequested) hideAgentConnection();
  else revealAgentConnection();
});

ui.agentOptions.addEventListener("toggle", () => {
  if (!ui.agentOptions.open) hideAgentConnection();
});

ui.navigation.addEventListener("click", (event) => {
  const button = event.target.closest("[data-view]");
  if (button) selectView(button.dataset.view);
});
ui.downloadPrev.addEventListener("click", () => changeDownloadPage(Math.max(0, downloadPage.offset - downloadPageSize)));
ui.downloadNext.addEventListener("click", () => changeDownloadPage(downloadPage.offset + downloadPageSize));
ui.downloadFollow.addEventListener("click", () => changeDownloadPage(null));
ui.emptySettings.addEventListener("click", () => selectView("settings"));

ui.sourceDetails.open = !narrowPlayer.matches;
narrowPlayer.addEventListener("change", (event) => {
  ui.sourceDetails.open = !event.matches;
});

ui.historyRetry.addEventListener("click", pollHistory);
ui.historyPrevious.addEventListener("click", () => {
  if (ui.historyPrevious.getAttribute("aria-disabled") === "false") loadHistory(historyOffset - historyPageSize);
});
ui.historyNext.addEventListener("click", () => {
  if (ui.historyNext.getAttribute("aria-disabled") === "false") loadHistory(historyOffset + historyPageSize);
});

const byId = (id) => document.getElementById(id);
const all = (selector) => [...document.querySelectorAll(selector)];
const snapshotKeys = new WeakMap();
const editorialReads = new Map();
const smartLists = [
  ["favorites", "♥ Избранное"],
  ["most_played", "Часто слушаемые"],
  ["recently_played", "Недавно играли"],
  ["unplayed", "Никогда не играли"],
  ["hi_res_lossless", "Hi-Res и Lossless"],
];
const trackPageSize = 50;
let libraryGeneration = 0;
let libraryView = "tracks";
let collectionDetail = null;
let collectionIndex = null;
let collectionIndexKey = null;
let trackFilter = "all";
let sortDirection = "asc";
let trackOffset = 0;
let trackPage = null;
let trackQueryTimer;
let statsPeriod = 7;
let historyQuery = "";
let historyQueryTimer;
let historyWriting = false;
let playlistId = null;
let playlistWriting = false;
let playlistForm = null;
let playlists = [];
let queue = null;
let queueContextLimit = trackPageSize;
let queueWrites = 0;
let queueLane = Promise.resolve();
let queueReadKey = null;
let playbackRevision = null;
let renderedTrackId;
const favoriteIds = new Set();
const favoriteWrites = new Set();

function action(label, onClick, { glyph, key, primary = false, blocked = false, className } = {}) {
  const button = element("button", className ?? (glyph ? "icon-button" : primary ? "button button-primary" : "button button-quiet"), glyph ?? label);
  button.type = "button";
  button.disabled = blocked;
  if (glyph) labelButton(button, label);
  if (key) button.dataset.focusKey = key;
  button.addEventListener("click", onClick);
  return button;
}

function labelButton(button, label) {
  if (button.getAttribute("aria-label") !== label) button.setAttribute("aria-label", label);
  if (button.title !== label) button.title = label;
}

function renderSnapshot(container, value, render) {
  const signature = JSON.stringify(value);
  if (snapshotKeys.get(container) === signature) return;
  const active = container.contains(document.activeElement) ? document.activeElement : null;
  const focusKey = active?.dataset.focusKey;
  const nodes = render();
  for (const wrapper of container.querySelectorAll(".card-art[data-artwork-track-id]")) {
    artworkObserver?.unobserve(wrapper);
  }
  container.replaceChildren(...nodes);
  snapshotKeys.set(container, signature);
  if (active) {
    const replacement = focusKey && [...container.querySelectorAll("[data-focus-key]")]
      .find((candidate) => candidate.dataset.focusKey === focusKey && !candidate.disabled);
    const fallback = replacement || container.querySelector("[data-focus-key]:not(:disabled)") ||
      container.closest(".page")?.querySelector("h1");
    fallback?.focus({ preventScroll: true });
  }
}

async function refreshData(key, read, apply, onError = showEditorialError) {
  if (!connected || editorialReads.has(key)) return;
  const token = Symbol(key);
  editorialReads.set(key, token);
  try {
    const value = await read();
    if (editorialReads.get(key) === token) apply(value);
  } catch (failure) {
    if (editorialReads.get(key) === token) onError(failure);
  } finally {
    if (editorialReads.get(key) === token) editorialReads.delete(key);
  }
}

function showEditorialError(failure) {
  setEditorialNotice(errorMessage("Не удалось выполнить действие.", failure), true);
}

function setEditorialNotice(message, error = false) {
  const notice = byId("editorial-notice");
  optionalText(notice, message);
  notice.classList.toggle("is-error", error);
}

function displayContext(name) {
  return name === "Library" || name === "Медиатека" ? "" : name ?? "";
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  const units = ["Б", "КиБ", "МиБ", "ГиБ", "ТиБ"];
  const unit = bytes ? Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024))) : 0;
  return `${number.format(Math.round(bytes / 1024 ** unit * 10) / 10)} ${units[unit]}`;
}

function gainLabel(db, scope) {
  return Number.isFinite(db) ? `${db > 0 ? "+" : ""}${number.format(db)} дБ · ${scope}` : "";
}

function knownLossless(track) {
  const codec = track.codec.toLowerCase();
  return /^(flac|alac|wavpack|ape|tta|tak|shorten|mlp|truehd|wmalossless|dsd_[lm]sbf(_planar)?)$/.test(codec)
    || (codec.startsWith("pcm_") && !["pcm_alaw", "pcm_mulaw", "pcm_vidc", "pcm_sga"].includes(codec));
}

function qualityLabel(track) {
  if (!track) return "";
  if (knownLossless(track)) return track.sample_rate_hz > 48000 || track.bit_depth >= 24 ? "Hi-Res" : "Lossless";
  return track.codec?.toUpperCase() ?? "";
}

function buttonGroup(className, buttons) {
  const group = element("div", className);
  group.append(...buttons);
  return group;
}

function rowList(tracks, play, options) {
  const list = element("ul", "tracks");
  list.setAttribute("aria-label", options?.label ?? "Треки");
  for (const track of tracks) {
    list.append(makeRow(track, play, { marker: options?.numbered ? track.track_number?.toString() : undefined }));
  }
  return list;
}

function favoriteButton(track, key) {
  const button = action("В избранное", () => toggleFavorite(track.id), {
    glyph: "♡", key: `${key}:favorite`, className: "icon-button heart",
  });
  button.dataset.favoriteTrack = track.id;
  setHeart(button, track.id === playback?.track_id ? playback.is_favorite : favoriteIds.has(track.id));
  return button;
}

function setHeart(button, favorite) {
  text(button, favorite ? "♥" : "♡");
  const pressed = String(Boolean(favorite));
  if (button.getAttribute("aria-pressed") !== pressed) button.setAttribute("aria-pressed", pressed);
  labelButton(button, favorite ? "Убрать из избранного" : "В избранное");
}

function renderFavoriteButtons() {
  for (const button of all("[data-favorite-track]")) {
    const id = button.dataset.favoriteTrack;
    setHeart(button, id === playback?.track_id ? playback.is_favorite : favoriteIds.has(id));
  }
}

async function toggleFavorite(id) {
  if (!connected || !id || favoriteWrites.has(id)) return;
  favoriteWrites.add(id);
  const generation = libraryGeneration;
  editorialReads.delete("favorites");
  try {
    const favorite = await request("toggle_favorite", { track_id: id });
    if (generation !== libraryGeneration) return;
    if (favorite) favoriteIds.add(id);
    else favoriteIds.delete(id);
    playbackEpoch += 1;
    if (playback?.track_id === id) playback = { ...playback, is_favorite: favorite };
    renderFavoriteButtons();
    renderPlayback();
  } catch (failure) {
    showEditorialError(failure);
  } finally {
    favoriteWrites.delete(id);
    pollPlaybackState();
    refreshEditorial();
  }
}

function refreshFavorites() {
  if (favoriteWrites.size || !library?.tracks.length) return;
  const generation = libraryGeneration;
  refreshData("favorites", () => request("get_favorites"), (tracks) => {
    if (generation !== libraryGeneration || favoriteWrites.size) return;
    const next = new Set(tracks.map((track) => track.id));
    if (next.size === favoriteIds.size && [...next].every((id) => favoriteIds.has(id))) return;
    favoriteIds.clear();
    for (const id of next) favoriteIds.add(id);
    renderFavoriteButtons();
  });
}

function trackQueryKey() {
  return JSON.stringify([libraryGeneration, trackFilter, ui.search.value, byId("library-sort").value,
    sortDirection, trackOffset]);
}

function refreshTracks() {
  if (!library?.tracks.length) {
    trackPage = null;
    visibleTracks = 0;
    renderSnapshot(ui.tracks, [], () => []);
    byId("track-pages").hidden = true;
    renderLibraryStatus();
    return;
  }
  const key = trackQueryKey();
  const query = ui.search.value;
  const sortBy = byId("library-sort").value;
  const live = ["recently_played", "most_played"].includes(sortBy) || trackFilter === "favorites";
  if (trackPage?.key === key && !live) return;
  const criteria = {
    query,
    favorites_only: trackFilter === "favorites",
    lossless_only: trackFilter === "lossless",
    hi_res_only: trackFilter === "hires",
    sort_by: sortBy, sort_dir: sortDirection,
  };
  refreshData("tracks", () => request("library_query", { ...criteria, offset: trackOffset, limit: trackPageSize }), (page) => {
    if (key !== trackQueryKey()) return;
    if (!page.tracks.length && trackOffset > 0) {
      trackOffset = Math.max(0, Math.ceil(page.total / trackPageSize) - 1) * trackPageSize;
      queueMicrotask(refreshTracks);
      return;
    }
    trackPage = { ...page, key };
    visibleTracks = page.tracks.length;
    const play = (id) => playCommand("play_library_query", { ...criteria, start_track_id: id });
    renderSnapshot(ui.tracks, [libraryGeneration, criteria, page.tracks], () =>
      page.tracks.map((track) => makeRow(track, play)));
    const pages = Math.ceil(page.total / trackPageSize);
    byId("track-pages").hidden = pages < 2;
    text(byId("tracks-page"), `${Math.floor(trackOffset / trackPageSize) + 1} / ${pages}`);
    byId("tracks-previous").disabled = trackOffset === 0;
    byId("tracks-next").disabled = page.next_offset == null;
    renderLibraryStatus();
    renderControls();
  });
}

function selectLibraryView(next) {
  if (libraryView !== next) {
    libraryView = next;
    collectionDetail = null;
    for (const button of byId("library-nav").querySelectorAll("[data-library-view]")) {
      if (button.dataset.libraryView === next) button.setAttribute("aria-current", "true");
      else button.removeAttribute("aria-current");
    }
    byId("library-tracks").hidden = next !== "tracks";
    byId("library-collection").hidden = next === "tracks";
  }
  if (next === "tracks") refreshTracks();
  else refreshCollection();
}

function albumKey(track) {
  const title = track.album?.trim();
  if (!title) return "";
  const album = searchText(title);
  const artist = searchText(track.album_artist?.trim() || track.artist?.trim() || "");
  return `${new TextEncoder().encode(album).length}:${album}${artist}`;
}

function matchesCatalogTag(track, kind, tag) {
  return searchText(track[kind]?.trim() ?? "") === tag ||
    (kind === "artist" && searchText(track.album_artist?.trim() ?? "") === tag);
}

function compareCatalogText(left, right) {
  // Rust string ordering compares UTF-8 bytes, in Unicode code point order.
  let index = 0;
  while (index < left.length && index < right.length) {
    const a = left.codePointAt(index);
    const b = right.codePointAt(index);
    if (a !== b) return a - b;
    index += a > 0xFFFF ? 2 : 1;
  }
  return left.length - right.length;
}

function selectedCollectionTracks(detail) {
  const tracks = library?.tracks ?? [];
  if (detail.kind === "album") {
    return tracks.filter((track) => albumKey(track) === detail.id).sort((a, b) =>
      (a.disc_number ?? 1) - (b.disc_number ?? 1) ||
      (a.track_number ?? Infinity) - (b.track_number ?? Infinity) ||
      compareCatalogText(searchText(a.title), searchText(b.title)) || compareCatalogText(a.id, b.id));
  }
  const tag = searchText(detail.id.trim());
  return tracks.filter((track) => matchesCatalogTag(track, detail.kind, tag));
}

function showCollectionDetail(detail) {
  collectionDetail = detail;
  refreshCollection();
}

function openCollectionFromHistory(kind, entry) {
  const name = kind === "album" ? entry.album : entry.artist;
  const normalized = searchText(name.trim());
  const track = library?.tracks.find((track) => {
    if (!matchesCatalogTag(track, kind, normalized)) return false;
    return kind === "artist" || !entry.artist ||
      [track.artist, track.album_artist].some((artist) => artist && searchText(artist) === searchText(entry.artist));
  });
  if (!track) {
    searchLibrary(name);
    return;
  }
  selectView("library");
  selectLibraryView(kind === "album" ? "albums" : "artists");
  showCollectionDetail({ kind, id: kind === "album" ? albumKey(track) : name,
    name, subtitle: kind === "album" ? entry.artist : undefined });
}

function collectionCard({ title, subtitle, cover, badge, onOpen, key }) {
  const card = action(title, onOpen, { key, className: "collection-card" });
  card.replaceChildren();
  if (cover !== undefined) {
    const art = element("span", "card-art");
    const image = element("img", "artwork-img");
    image.alt = "";
    image.loading = "lazy";
    image.hidden = true;
    art.append(image);
    card.append(art);
    if (cover) {
      art.dataset.artworkTrackId = cover;
      observeArtwork(art);
    }
  }
  const copy = element("span", "card-copy");
  copy.append(element("span", "card-title", title));
  if (subtitle) copy.append(element("span", "card-subtitle", subtitle));
  if (badge) copy.append(element("span", "status-chip", badge));
  card.append(copy);
  return card;
}

function renderCollectionIndex(items) {
  const root = byId("library-collection");
  renderSnapshot(root, [libraryGeneration, libraryView, items], () => {
    if (!items.length) return [element("p", "empty muted", "В медиатеке пока нет записей для этого раздела.")];
    const grid = element("div", libraryView === "genres" ? "collection-grid genre-grid" : "collection-grid");
    for (const item of items) {
      let detail;
      let card;
      if (libraryView === "albums") {
        detail = { kind: "album", id: item.key, name: item.title, subtitle: item.artist };
        card = { title: item.title, cover: item.cover_track_id,
          subtitle: [item.artist, item.year, trackCount(item.track_count), formatTime(item.total_duration_secs)].filter(Boolean).join(" · "),
          badge: item.hi_res ? "Hi-Res" : item.lossless ? "Lossless" : "" };
      } else if (libraryView === "smart") {
        detail = { kind: "smart_playlist", id: item[0], name: item[1] };
        card = { title: item[1] };
      } else {
        const albums = item.album_count == null ? null : countLabel(item.album_count, {
          one: "альбом", few: "альбома", many: "альбомов",
        });
        detail = { kind: libraryView === "artists" ? "artist" : "genre", id: item.name, name: item.name };
        card = { title: item.name, subtitle: [albums, trackCount(item.track_count)].filter(Boolean).join(" · ") };
      }
      grid.append(collectionCard({ ...card, onOpen: () => showCollectionDetail(detail), key: detail.id }));
    }
    return [grid];
  });
}

function renderCollectionDetail(detail, tracks) {
  const root = byId("library-collection");
  const backLabels = { album: "← Все альбомы", artist: "← Все исполнители", genre: "← Все жанры", smart_playlist: "← Все подборки" };
  const playLabels = { album: "Играть альбом", artist: "Играть всё", genre: "Играть жанр", smart_playlist: "Играть всё" };
  const play = (id) => playCommand("play_context", { kind: detail.kind, id: detail.id, start_track_id: id ?? null });
  renderSnapshot(root, [libraryGeneration, detail, tracks], () => {
    const back = action(backLabels[detail.kind], () => {
      collectionDetail = null;
      refreshCollection();
      root.querySelector("[data-focus-key]")?.focus({ preventScroll: true });
    }, { key: "collection-back", className: "text-button back-link" });
    const header = element("header", "detail-heading");
    header.append(element("h2", "detail-title", detail.name),
      element("p", "muted", [detail.subtitle, trackCount(tracks.length)].filter(Boolean).join(" · ")));
    const buttons = buttonGroup("page-actions", [
      action(playLabels[detail.kind], () => play(), { primary: true, key: "collection-play", blocked: !tracks.length }),
      action("В очередь", () => addToQueue(tracks.map((track) => track.id), "end"),
        { key: "collection-enqueue", blocked: !tracks.length }),
    ]);
    return [back, header, buttons, tracks.length
      ? rowList(tracks, play, { numbered: detail.kind === "album", label: detail.name })
      : element("p", "empty muted", "В этой подборке пока нет треков.")];
  });
  renderControls();
}

function refreshCollection() {
  const root = byId("library-collection");
  const detail = collectionDetail;
  if (detail) {
    if (detail.kind !== "smart_playlist") {
      renderCollectionDetail(detail, selectedCollectionTracks(detail));
      return;
    }
    refreshData("smart:" + detail.id, () => request("get_smart_playlist", { kind: detail.id }), (tracks) => {
      if (collectionDetail === detail && view === "library") renderCollectionDetail(detail, tracks);
    });
    return;
  }
  const category = libraryView;
  if (category === "smart") {
    renderCollectionIndex(smartLists);
    return;
  }
  const key = `${libraryGeneration}:${category}`;
  if (collectionIndexKey === key) {
    renderCollectionIndex(collectionIndex);
    return;
  }
  renderSnapshot(root, [key, "loading"], () => [element("p", "muted section-heading", "Загружаем…")]);
  const loaders = {
    albums: () => request("list_albums"),
    artists: () => request("list_artists"),
    genres: () => request("list_genres"),
  };
  refreshData(key, loaders[category], (items) => {
    if (libraryView !== category || collectionDetail || key !== `${libraryGeneration}:${category}`) return;
    collectionIndex = items;
    collectionIndexKey = key;
    renderCollectionIndex(items);
  });
}

function showPlaylist(id) {
  if (playlistId !== id) editorialReads.delete("playlists");
  playlistId = id;
  refreshPlaylists();
}

function renderPlaylists(items, selected) {
  const root = byId("playlist-content");
  if (!selected) {
    renderSnapshot(root, [libraryGeneration, items], () => {
      if (!items.length) return [element("p", "empty muted", "Здесь появятся созданные плейлисты.")];
      const grid = element("div", "collection-grid");
      for (const item of items) grid.append(collectionCard({
        title: item.name, subtitle: `${trackCount(item.track_count)} · ${formatTime(item.total_duration_secs)}`,
        key: item.id, onOpen: () => showPlaylist(item.id),
      }));
      return [grid];
    });
    return;
  }
  renderSnapshot(root, [libraryGeneration, selected, isDesktop()], () => {
    const id = selected.id;
    const available = selected.items.some((item) => item.available);
    const play = (itemId = null) => playCommand("play_playlist", { playlist_id: id, start_item_id: itemId });
    const back = action("← Все плейлисты", () => showPlaylist(null), { key: "playlist-back", className: "text-button back-link" });
    const header = element("header", "detail-heading");
    header.append(element("h2", "detail-title", selected.name));
    if (selected.description) header.append(element("p", "muted", selected.description));
    const buttons = buttonGroup("page-actions", [
      action("Играть плейлист", () => play(), { primary: true, key: "playlist-play", blocked: !available }),
      action("Редактировать", (event) => openPlaylistForm("edit", selected, event.currentTarget), { key: "playlist-edit" }),
      action("Экспорт M3U8", (event) => exportPlaylist(id, event.currentTarget), { key: "playlist-export" }),
      action("Удалить", async (event) => {
        if (await confirmRemoval("Удалить плейлист?", `«${selected.name}» будет удалён из ваших плейлистов.`, event.currentTarget)) {
          await changePlaylist(() => request("delete_playlist", { id }), () => { playlistId = null; });
        }
      }, { key: "playlist-delete", className: "text-button" }),
    ]);
    const list = element("ul", "tracks");
    list.setAttribute("aria-label", selected.name);
    for (const [index, item] of selected.items.entries()) {
      const extra = moveRemoveActions(item.item_id, index, selected.items.length, (delta) =>
        changePlaylist(() => request("reorder_playlist", { playlist_id: id, item_id: item.item_id, delta })),
      () => changePlaylist(() => request("remove_from_playlist", { playlist_id: id, item_id: item.item_id })));
      list.append(item.available && item.track
        ? makeRow(item.track, () => play(item.item_id), { key: item.item_id, extra })
        : unavailableRow(item.fallback_title, [item.fallback_artist, item.fallback_album].filter(Boolean).join(" · "), extra));
    }
    return [back, header, buttons, list.childElementCount ? list : element("p", "empty muted", "Этот плейлист пока пуст.")];
  });
  renderControls();
}

function unavailableRow(title, subtitle, buttons) {
  const row = element("li", "track-row unavailable-row");
  const copy = element("div", "unavailable-copy");
  copy.append(element("span", "track-title", title),
    element("span", "muted", subtitle ? subtitle + " · Трек недоступен" : "Трек недоступен"));
  row.append(copy, buttonGroup("track-actions", buttons));
  return row;
}

function moveRemoveActions(key, index, length, move, remove) {
  return [
    action("Переместить выше", () => move(-1), { glyph: "↑", key: `${key}:up`, blocked: index === 0 }),
    action("Переместить ниже", () => move(1), { glyph: "↓", key: `${key}:down`, blocked: index === length - 1 }),
    action("Удалить из списка", remove, { glyph: "×", key: `${key}:remove` }),
  ];
}

function refreshPlaylists() {
  if (playlistWriting || (view !== "playlists" && !byId("playlist-dialog").hasAttribute("open"))) return;
  const id = playlistId;
  const generation = libraryGeneration;
  refreshData("playlists", async () => {
    const list = await request("list_playlists");
    const selected = id && list.some((item) => item.id === id) ? await request("get_playlist", { id }) : null;
    return { list, selected };
  }, ({ list, selected }) => {
    if (id !== playlistId || playlistWriting || generation !== libraryGeneration) return;
    playlists = list;
    if (!selected) playlistId = null;
    if (view === "playlists") renderPlaylists(list, selected);
    updatePlaylistForm(false);
  });
}

async function changePlaylist(write, after) {
  if (!connected || playlistWriting) return;
  playlistWriting = true;
  editorialReads.delete("playlists");
  try {
    const result = await write();
    after?.(result);
  } catch (failure) {
    if (byId("playlist-dialog").hasAttribute("open")) {
      optionalText(byId("playlist-dialog-error"), errorMessage("Не удалось сохранить плейлист.", failure));
    }
    else showEditorialError(failure);
  } finally {
    playlistWriting = false;
    updatePlaylistForm(false);
    refreshPlaylists();
  }
}

function updatePlaylistForm(focusName) {
  const dialog = byId("playlist-dialog");
  if (!dialog.hasAttribute("open") || !playlistForm) return;
  const picker = byId("playlist-select");
  const selected = picker.value;
  renderSnapshot(picker, playlists.map(({ id, name }) => [id, name]), () => [
    ...playlists.map((playlist) => new Option(playlist.name, playlist.id)),
    new Option("+ Создать плейлист", ""),
  ]);
  if (selected && playlists.some((item) => item.id === selected)) picker.value = selected;
  if (playlistForm.kind === "add" && playlistForm.initial) {
    picker.selectedIndex = 0;
    playlistForm.initial = false;
  } else if (playlistForm.kind === "add" && !selected) picker.value = "";
  const adding = playlistForm.kind === "add";
  const createOrEdit = !adding || !picker.value;
  byId("playlist-select-label").hidden = !adding;
  byId("playlist-name-label").hidden = !createOrEdit;
  byId("playlist-description-label").hidden = !createOrEdit;
  byId("playlist-name").required = createOrEdit;
  byId("playlist-submit").disabled = playlistWriting;
  text(byId("playlist-submit"), adding ? "Добавить" : "Сохранить");
  if (focusName) (createOrEdit ? byId("playlist-name") : picker).focus();
}

function openPlaylistForm(kind, item, returnFocusEl) {
  const dialog = byId("playlist-dialog");
  playlistForm = { kind, item, initial: true, generation: libraryGeneration, createdId: null };
  byId("playlist-form").reset();
  optionalText(byId("playlist-dialog-error"), "");
  optionalText(byId("playlist-dialog-track"), kind === "add" ? item.title : "");
  text(byId("playlist-dialog-heading"), { add: "Добавить в плейлист", edit: "Редактировать плейлист", new: "Новый плейлист" }[kind]);
  if (kind === "edit") {
    byId("playlist-name").value = item.name;
    byId("playlist-description").value = item.description ?? "";
  }
  openModalDialog(dialog, returnFocusEl);
  updatePlaylistForm(!fallbackDialogs.includes(dialog));
  refreshPlaylists();
}

function savePlaylistForm(event) {
  event.preventDefault();
  const form = playlistForm;
  if (!form || playlistWriting) return;
  const name = byId("playlist-name").value.trim();
  const description = byId("playlist-description").value.trim() || null;
  const chosen = byId("playlist-select").value;
  if ((form.kind !== "add" || !chosen) && !name) {
    optionalText(byId("playlist-dialog-error"), "Введите название плейлиста.");
    byId("playlist-name").focus();
    return;
  }
  optionalText(byId("playlist-dialog-error"), "");
  byId("playlist-submit").disabled = true;
  changePlaylist(async () => {
    if (form.kind === "edit") return request("update_playlist", { id: form.item.id, name, description });
    if (form.kind === "new") return request("create_playlist", { name, description });
    if (form.generation !== libraryGeneration) throw new Error("Медиатека изменилась. Выберите трек снова.");
    let id = chosen || form.createdId;
    if (!id) {
      const playlist = await request("create_playlist", { name, description });
      id = form.createdId = playlist.id;
    }
    return request("add_to_playlist", { playlist_id: id, track_ids: [form.item.id] });
  }, (saved) => {
    if (form.kind === "new") playlistId = saved.id;
    if (form.kind === "add") setEditorialNotice("Трек добавлен в плейлист.");
    if (playlistForm === form) closeModalDialog(byId("playlist-dialog"));
  });
}

async function importPlaylist() {
  try {
    const selection = await tauri.invoke("pick_m3u_file");
    if (!selection) return;
    const { name, content, base_dir } = selection;
    await changePlaylist(() => request("import_playlist_m3u", { name, content, base_dir: base_dir ?? null }), (result) => {
      playlistId = result.playlist_id;
      const notice = `Добавлено: ${number.format(result.matched)} · Не найдено: ${number.format(result.unmatched)}`;
      optionalText(byId("playlist-notice"), notice);
    });
  } catch (failure) {
    showEditorialError(failure);
  }
}

async function exportPlaylist(id, returnFocusEl) {
  try {
    if (isDesktop()) {
      await tauri.invoke("save_playlist_m3u", { playlistId: id });
      return;
    }
    const exported = await request("export_playlist_m3u", { playlist_id: id });
    text(byId("playlist-export-name"), exported.filename);
    byId("playlist-export-content").value = exported.content;
    optionalText(byId("playlist-export-status"), "");
    openModalDialog(byId("playlist-export-dialog"), returnFocusEl);
  } catch (failure) {
    showEditorialError(failure);
  }
}

function confirmRemoval(title, message, returnFocusEl) {
  const dialog = byId("confirm-dialog");
  if (dialog.hasAttribute("open")) return Promise.resolve(false);
  text(byId("confirm-heading"), title);
  text(byId("confirm-message"), message);
  dialog.returnValue = "";
  return new Promise((resolve) => {
    dialog.addEventListener("close", () => resolve(dialog.returnValue === "confirm"), { once: true });
    openModalDialog(dialog, returnFocusEl);
  });
}

function acceptQueue(state) {
  if (queue && state.revision < queue.revision) return;
  queue = state;
  optionalText(byId("queue-count"), state.up_next.length ? number.format(state.up_next.length) : "");
  const nav = views.get("queue").button;
  labelButton(nav, state.up_next.length ? `Очередь · ${trackCount(state.up_next.length)}` : "Очередь");
  if (view === "queue") renderQueue();
}

function renderQueue() {
  if (!queue) return;
  const snapshot = queue;
  byId("queue-clear").disabled = !snapshot.up_next.length;
  const next = byId("queue-next");
  renderSnapshot(next, [libraryGeneration, snapshot.revision, snapshot.up_next], () => {
    if (!snapshot.up_next.length) return [element("p", "muted empty", "Очередь пуста.")];
    const list = element("ul", "tracks");
    list.setAttribute("aria-label", "Далее в очереди");
    for (const [index, item] of snapshot.up_next.entries()) {
      const extra = moveRemoveActions(item.item_id, index, snapshot.up_next.length,
        (delta) => moveQueueItem(item.item_id, delta),
        () => changeQueue(() => request("queue_remove", { item_id: item.item_id })));
      list.append(item.available && item.track
        ? makeRow(item.track, () => playCommand("queue_play_item", {
          item_id: item.item_id, expected_revision: snapshot.revision,
        }), { key: item.item_id, extra })
        : unavailableRow(item.track?.title || item.track_id, "", extra));
    }
    return [list];
  });
  const start = Number.isInteger(snapshot.next_context_index) ? snapshot.next_context_index
    : snapshot.current_index == null ? null : snapshot.current_index + 1;
  const ids = start == null ? [] : snapshot.context_tracks.slice(start);
  const upcoming = byId("queue-upcoming");
  renderSnapshot(upcoming, [libraryGeneration, snapshot.revision, snapshot.context_tracks, start, queueContextLimit], () => {
    const tracks = ids.map((id, offset) => ({ track: tracksById.get(id), index: start + offset }))
      .filter(({ track }) => track);
    if (!tracks.length) return [element("p", "muted empty", "В контексте больше нет треков.")];
    const list = element("ul", "tracks");
    list.setAttribute("aria-label", "Далее из контекста");
    for (const { track, index } of tracks.slice(0, queueContextLimit)) {
      list.append(makeRow(track, () => playCommand("queue_play_context_index", {
        index, expected_revision: snapshot.revision,
      }), { key: `context:${index}` }));
    }
    const nodes = [list];
    if (tracks.length > queueContextLimit) {
      nodes.push(action("Показать ещё", () => {
        const previousLimit = queueContextLimit;
        queueContextLimit += trackPageSize;
        renderQueue();
        upcoming.querySelectorAll("[data-play-track]")[previousLimit]?.focus();
      }, { key: "queue-more" }));
    }
    return nodes;
  });
  renderControls();
}

function refreshQueue() {
  if (queueWrites) return;
  const key = `${libraryGeneration}:${playbackRevision}`;
  if (queueReadKey === key && view !== "queue") return;
  const generation = libraryGeneration;
  refreshData("queue", () => request("get_queue"), (state) => {
    if (generation !== libraryGeneration || queueWrites) return;
    queueReadKey = key;
    acceptQueue(state);
    optionalText(byId("queue-context"), displayContext(playback?.context_name) || (state.context.kind === "library" ? "Медиатека" : state.context.name));
  });
}

function changeQueue(write) {
  if (!connected) return;
  queueWrites += 1;
  editorialReads.delete("queue");
  queueLane = queueLane.then(async () => {
    try {
      acceptQueue(await write());
    } catch (failure) {
      showEditorialError(failure);
    } finally {
      queueWrites -= 1;
      pollPlaybackState();
      refreshQueue();
    }
  });
}

function moveQueueItem(itemId, delta) {
  const revision = queue.revision;
  changeQueue(async () => {
    try {
      return await request("queue_move", { item_id: itemId, delta, expected_revision: revision });
    } catch (failure) {
      const message = typeof failure === "string" ? failure : failure?.message;
      if (message?.startsWith("Stale queue revision:")) return request("get_queue");
      throw failure;
    }
  });
}

function addToQueue(ids, position) {
  if (ids.length) changeQueue(() => request("queue_add", { track_ids: ids, position }));
}

let latestStatTotal = null;

function refreshStats() {
  const days = statsPeriod;
  const generation = libraryGeneration;
  refreshData("stats", () => request("listening_stats", { days, limit: 5 }), (stats) => {
    if (view !== "history" || days !== statsPeriod || generation !== libraryGeneration) return;
    latestStatTotal = stats.total_sessions;
    ui.historyTotals.hidden = false;
    text(ui.historyTotal, listeningTotal(stats.total_ms));
    text(ui.historySessions, number.format(stats.total_sessions));
    text(byId("history-unique"), number.format(stats.unique_tracks));
    text(byId("history-streak"), number.format(stats.streak_days));
    renderStats(stats);
  });
}

function renderStats(stats) {
  renderSnapshot(byId("history-stats"), [libraryGeneration, stats], () => {
    const daily = element("section", "stats-section");
    daily.append(element("h3", "", "По дням"));
    const days = stats.daily_activity;
    if (days.length) {
      const chart = element("ul", "activity");
      chart.setAttribute("aria-label", "Время прослушивания по дням");
      const max = days.reduce((peak, day) => Math.max(peak, day.total_ms), 1);
      for (const day of days) {
        const item = element("li");
        const label = day.date.split("-").slice(1).reverse().join(".");
        const date = element("time", "", label);
        date.dateTime = day.date;
        date.title = day.date;
        const bar = element("progress");
        const total = listeningTotal(day.total_ms);
        bar.max = max;
        bar.value = day.total_ms;
        bar.title = `${day.date} · ${total}`;
        bar.setAttribute("aria-label", bar.title);
        item.append(date, bar, element("span", "", total));
        chart.append(item);
      }
      daily.append(chart);
    } else daily.append(element("p", "muted", "За этот период прослушиваний пока нет."));

    const groups = element("div", "stats-top");
    const ranking = [
      ["Треки", stats.top_tracks, (entry) => entry.title, (entry) => entry.available_track_id
        ? () => playCommand("play", { id: entry.available_track_id, expected_source_key: entry.source_key }) : null],
      ["Исполнители", stats.top_artists, (entry) => entry.artist,
        (entry) => () => openCollectionFromHistory("artist", entry)],
      ["Альбомы", stats.top_albums, (entry) => entry.album,
        (entry) => () => openCollectionFromHistory("album", entry)],
    ];
    for (const [heading, entries, getTitle, getAction] of ranking) {
      const section = element("section", "stats-section");
      section.append(element("h3", "", heading));
      const list = element("ol", "ranked-list");
      entries.forEach((entry, index) => {
        const title = getTitle(entry);
        const row = element("li");
        const activate = getAction(entry);
        const name = activate ? action(title, activate, { className: "text-button", key: `${heading}:${index}` })
          : element("span", "ranked-title", title);
        name.title = title;
        row.append(name, element("span", "muted", listeningTotal(entry.total_ms)));
        list.append(row);
      });
      section.append(entries.length ? list : element("p", "muted", "Нет данных"));
      groups.append(section);
    }
    return [daily, groups];
  });
}

async function changeHistory(op, fields) {
  if (!connected || historyWriting) return;
  historyWriting = true;
  historyRequest += 1;
  historyPending = false;
  editorialReads.delete("stats");
  try {
    await request(op, fields);
    if (op === "clear_listening_history") historyOffset = 0;
  } catch (failure) {
    showEditorialError(failure);
  } finally {
    historyWriting = false;
    pollHistory();
  }
}

function searchLibrary(query = "") {
  selectView("library");
  selectLibraryView("tracks");
  if (query) {
    trackFilter = "all";
    renderTrackFilters();
    ui.search.value = query;
    changeTrackQuery();
  }
  ui.search.focus();
}

function renderTrackFilters() {
  for (const button of byId("library-filters").querySelectorAll("[data-filter]")) {
    button.setAttribute("aria-pressed", String(button.dataset.filter === trackFilter));
  }
}

function changeTrackQuery() {
  trackOffset = 0;
  editorialReads.delete("tracks");
  refreshTracks();
}

function acceptPlayback(state) {
  if (playbackRevision != null && state.state_revision < playbackRevision) return;
  const revisionChanged = state.state_revision !== playbackRevision;
  playback = state;
  playbackRevision = state.state_revision;
  if (revisionChanged) {
    editorialReads.delete("queue");
    refreshQueue();
    if (view === "settings") refreshAudioSettings();
  }
}

function isDesktop() {
  return (mobilePlatform ?? drive?.mobile) === false;
}

let storedInfoKey = null;

function refreshStorage() {
  const key = `${libraryGeneration}:${libraryRevision}:${drive?.last_synced_at}`;
  if (storedInfoKey === key) return;
  refreshData("storage", () => request("get_storage_info"), (info) => {
    storedInfoKey = key;
    const fields = [
      ["Размер медиатеки", formatBytes(info.logical_library_bytes)],
      ["Кеш на диске", formatBytes(info.cache_disk_bytes)],
      ["База данных", formatBytes(info.database_bytes)],
      ["Lossless", trackCount(info.lossless_count)],
      ["Hi-Res", trackCount(info.hi_res_count)],
      ["Lossy", trackCount(info.lossy_count)],
      ["Длительность", formatTime(info.total_duration_secs)],
    ];
    renderSnapshot(byId("storage-info"), fields, () => fields.map(([label, value]) => {
      const group = element("div");
      group.append(element("dt", "", label), element("dd", "", value));
      return group;
    }));
  });
}

let audioSettings = null;
let audioSettingsRevision = null;
let audioSettingsWrites = 0;
let audioSettingsLane = Promise.resolve();
let equalizerTimer;
let equalizerDraft = null;
let eqPointer = null;

const frequencyLabels = ["31 Гц", "62 Гц", "125 Гц", "250 Гц", "500 Гц", "1 кГц", "2 кГц", "4 кГц", "8 кГц", "16 кГц"];
const equalizerBands = frequencyLabels.map((frequency) => {
  const label = element("label", "eq-band");
  const readout = element("span", "eq-readout", "0 дБ");
  const slider = element("input");
  slider.type = "range";
  slider.min = -12;
  slider.max = 12;
  slider.step = "any";
  slider.value = 0;
  slider.disabled = true;
  slider.setAttribute("aria-label", `${frequency}, усиление в децибелах`);
  slider.addEventListener("pointerdown", (event) => { eqPointer = event.pointerId; });
  slider.addEventListener("input", () => {
    if (!audioSettings) return;
    const draft = {
      enabled: byId("eq-enabled").checked,
      preset: "custom",
      bands: equalizerBands.map(({ slider }) => slider.valueAsNumber),
    };
    byId("eq-preset").value = draft.preset;
    equalizerDraft = draft;
    renderBandValue(readout, slider.valueAsNumber, slider);
    clearTimeout(equalizerTimer);
    equalizerTimer = setTimeout(commitEqualizer, 180);
  });
  label.append(readout, slider, element("span", "eq-frequency", frequency));
  byId("eq-bands").append(label);
  return { slider, readout };
});

function renderBandValue(readout, value, slider) {
  const label = `${value > 0 ? "+" : ""}${number.format(value)} дБ`;
  text(readout, label);
  slider.setAttribute("aria-valuetext", label);
}

function renderAudioSettings() {
  if (!audioSettings) return;
  const gain = byId("replay-gain");
  const enabled = byId("eq-enabled");
  const preset = byId("eq-preset");
  gain.disabled = enabled.disabled = preset.disabled = false;
  if (audioSettingsWrites === 0) gain.value = audioSettings.replay_gain;
  if (equalizerDraft || eqPointer !== null || audioSettingsWrites) return;
  const equalizer = audioSettings.equalizer;
  enabled.checked = equalizer.enabled;
  preset.value = equalizer.preset;
  equalizerBands.forEach(({ slider, readout }, index) => {
    const value = equalizer.bands[index];
    slider.disabled = false;
    if (slider.valueAsNumber !== value) slider.value = value;
    renderBandValue(readout, value, slider);
  });
}

function refreshAudioSettings() {
  if (audioSettingsWrites || (audioSettings && audioSettingsRevision === playbackRevision)) return;
  const revision = playbackRevision;
  refreshData("audio-settings", () => request("get_audio_settings"), (settings) => {
    if (audioSettingsWrites) return;
    audioSettingsRevision = revision;
    audioSettings = settings;
    renderAudioSettings();
  });
}

function writeAudioSettings(write) {
  if (!connected || !audioSettings) return;
  audioSettingsWrites += 1;
  editorialReads.delete("audio-settings");
  audioSettingsLane = audioSettingsLane.then(async () => {
    try {
      audioSettings = await write();
    } catch (failure) {
      showEditorialError(failure);
    } finally {
      audioSettingsWrites -= 1;
      audioSettingsRevision = null;
      renderAudioSettings();
      pollPlaybackState();
    }
  });
}

function commitEqualizer() {
  clearTimeout(equalizerTimer);
  if (!equalizerDraft) return;
  const settings = equalizerDraft;
  equalizerDraft = null;
  writeAudioSettings(() => request("set_equalizer", settings));
}

function applyEqualizerPreset() {
  clearTimeout(equalizerTimer);
  const enabled = byId("eq-enabled").checked;
  const preset = byId("eq-preset").value;
  const bands = preset === "custom" ? equalizerBands.map(({ slider }) => slider.valueAsNumber) : null;
  equalizerDraft = null;
  writeAudioSettings(() => request("set_equalizer", { enabled, preset, bands }));
}

const artworkCache = new Map();
let artworkGeneration = 0;
let currentArtworkKey;
let lyricsGeneration = 0;
let lyricsRequest = null;
let lyricsData = null;
const lyricViews = new WeakMap();
let volumeDragging = false;
let volumePointer;
let sleepChoice = "off";
let lastTimer = null;

const artworkObserver = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver((entries) => {
  for (const entry of entries) {
    if (!entry.isIntersecting) continue;
    artworkObserver.unobserve(entry.target);
    if (entry.target.isConnected) loadArtworkImage(entry.target);
  }
}, { rootMargin: "170px" });

function observeArtwork(wrapper) {
  if (artworkObserver) artworkObserver.observe(wrapper);
  else loadArtworkImage(wrapper);
}

function loadArtworkImage(wrapper) {
  const image = wrapper.querySelector("img");
  const generation = artworkGeneration;
  artworkFor(wrapper.dataset.artworkTrackId).then((source) => {
    if (generation === artworkGeneration && image.isConnected) renderImage(image, source);
  });
}

function artworkFor(id) {
  if (artworkCache.has(id)) {
    const saved = artworkCache.get(id);
    artworkCache.delete(id);
    artworkCache.set(id, saved);
    return saved;
  }
  const task = request("get_track_artwork", { id, include_data: true }).then((artwork) =>
    artwork.track_id === id && artwork.available && /^image\/[a-z0-9.+-]+$/i.test(artwork.mime_type) && artwork.data_base64
      ? `data:${artwork.mime_type};base64,${artwork.data_base64}`
      : null,
  ).catch(() => null);
  artworkCache.set(id, task);
  if (artworkCache.size > 80) artworkCache.delete(artworkCache.keys().next().value);
  return task;
}

function renderImage(image, source) {
  if (source) {
    if (image.getAttribute("src") !== source) image.src = source;
  } else image.removeAttribute("src");
  image.hidden = !source;
}

function updateCurrentArtwork(track) {
  const key = `${artworkGeneration}:${track?.id ?? ""}`;
  if (key === currentArtworkKey) return;
  currentArtworkKey = key;
  const images = all("[data-current-art]");
  for (const image of images) renderImage(image, null);
  if (!track?.has_artwork) return;
  artworkFor(track.id).then((source) => {
    if (currentArtworkKey !== key) return;
    for (const image of images) renderImage(image, source);
  });
}

function lyricMessage(container, message) {
  if (lyricViews.get(container)?.message === message) return;
  lyricViews.set(container, { message });
  container.replaceChildren(element("p", "muted", message));
}

async function loadLyrics(track, key) {
  if (!connected || lyricsRequest?.key === key) return;
  const generation = lyricsGeneration;
  const pending = { key };
  lyricsRequest = pending;

  let data;
  try {
    const lyrics = await request("get_track_lyrics", { id: track.id });
    data = { key, lyrics };
  } catch (failure) {
    data = { key, error: errorMessage("Текст песни недоступен.", failure) };
  }
  if (lyricsRequest !== pending) return;
  lyricsRequest = null;
  if (lyricsGeneration !== generation || playback?.track_id !== track.id) return;
  lyricsData = data;
  renderLyrics(track);
}

function renderLyrics(track) {
  const containers = all("[data-lyrics]").filter((node) =>
    node.closest("#focus-dialog[open]") || !node.closest("[hidden], dialog"));
  if (!containers.length) return;
  if (!track) {
    for (const container of containers) lyricMessage(container, "Выберите трек.");
    return;
  }
  const key = `${lyricsGeneration}:${track.id}`;
  if (lyricsData?.key !== key) {
    for (const container of containers) lyricMessage(container, "Загружаем текст песни…");
    loadLyrics(track, key);
    return;
  }

  const { lyrics, error } = lyricsData;
  for (const container of containers) {
    if (!lyrics) {
      lyricMessage(container, error || "Для этого трека нет текста песни.");
      continue;
    }
    let rendered = lyricViews.get(container);
    if (rendered?.lyrics !== lyrics) {
      if (!lyrics.synced) {
        const plain = lyrics.plain || lyrics.lines.map((line) => line.text).join("\n");
        container.replaceChildren(element("p", "plain-lyrics", plain));
        rendered = { lyrics };
      } else {
        const list = element("ol", "lyric-lines");
        const timed = [];
        for (const line of lyrics.lines) {
          const item = element("li");
          if (Number.isFinite(line.time_secs)) {
            const button = action(line.text || formatTime(line.time_secs), () => seekTo(line.time_secs), {
              className: "lyric-line",
            });
            button.title = formatTime(line.time_secs);
            button.setAttribute("aria-label", `${button.title} · ${line.text}`);
            item.append(button);
            timed.push({ button, time: line.time_secs });
          } else item.append(element("p", "lyric-line", line.text));
          list.append(item);
        }
        container.replaceChildren(list);
        timed.sort((a, b) => a.time - b.time);
        rendered = { lyrics, timed, active: null };
      }
      lyricViews.set(container, rendered);
    }
    if (rendered.timed) highlightLyric(container, rendered);
  }
}

function findActiveLyricIndex(lines, position) {
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    if (lines[i].time <= position) return i;
  }
  return -1;
}

function highlightLyric(container, rendered) {
  const position = playback?.position_secs ?? 0;
  const index = findActiveLyricIndex(rendered.timed, position);
  const active = rendered.timed[index]?.button ?? null;
  if (active === rendered.active) return;
  rendered.active?.removeAttribute("aria-current");
  rendered.active = active;
  if (!active) return;
  active.setAttribute("aria-current", "true");
  if (container.contains(document.activeElement)) return;
  const area = container.getBoundingClientRect();
  const line = active.getBoundingClientRect();
  if (line.top < area.top || line.bottom > area.bottom) {
    container.scrollTo({
      top: container.scrollTop + line.top - area.top - (area.height - line.height) / 2,
      behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth",
    });
  }
}

function seekTo(position) {
  const track = seekableTrack();
  if (!track) return;
  playCommand("seek", { position_secs: Math.min(track.duration_secs, Math.max(0, position)) });
}

let bookmarkTrackKey;
let bookmarkWriting = false;

function refreshBookmarks() {
  if (byId("bookmarks-panel").hidden || bookmarkWriting) return;
  const track = tracksById.get(playback?.track_id);
  const list = byId("bookmark-list");
  const key = `${libraryGeneration}:${track?.id ?? ""}`;
  if (key !== bookmarkTrackKey) {
    bookmarkTrackKey = key;
    byId("bookmark-note").value = "";
    renderSnapshot(list, [key, "loading"], () => []);
  }
  byId("bookmark-form").hidden = !track;
  if (!track) return;
  refreshData("bookmarks:" + key, () => request("list_bookmarks", { track_id: track.id }), (bookmarks) => {
    if (key !== bookmarkTrackKey || bookmarkWriting) return;
    renderSnapshot(list, [key, bookmarks], () => {
      if (!bookmarks.length) return [element("li", "muted", "Закладок пока нет.")];
      return [...bookmarks].sort((a, b) => a.position_secs - b.position_secs).map((bookmark) => {
        const item = element("li", "bookmark-row");
        const time = formatTime(bookmark.position_secs);
        const label = bookmark.label ? `${time} · ${bookmark.label}` : time;
        item.append(
          action(label, () => seekTo(bookmark.position_secs), { className: "text-button", key: bookmark.id }),
          action("Удалить закладку", () => changeBookmarks(() => request("delete_bookmark", { id: bookmark.id })),
            { glyph: "×", key: bookmark.id + ":delete" }),
        );
        return item;
      });
    });
  });
}

async function changeBookmarks(write, onSuccess) {
  if (!connected || bookmarkWriting) return;
  bookmarkWriting = true;
  const key = bookmarkTrackKey;
  editorialReads.delete("bookmarks:" + key);
  try {
    await write();
    if (key === bookmarkTrackKey) onSuccess?.();
  } catch (failure) {
    showEditorialError(failure);
  } finally {
    bookmarkWriting = false;
    refreshBookmarks();
  }
}

function togglePlayerPanel(button, panelId) {
  const panel = byId(panelId);
  panel.hidden = !panel.hidden;
  button.setAttribute("aria-expanded", String(!panel.hidden));
  if (!panel.hidden) {
    if (panelId === "player-lyrics") renderLyrics(tracksById.get(playback?.track_id));
    else refreshBookmarks();
  }
}

function setLoopPoint() {
  if (!seekableTrack()) return;
  const loop = playback.ab_loop;
  if (loop?.end_secs != null) playCommand("clear_ab_loop");
  else if (loop) playCommand("set_ab_loop", { end_secs: playback.position_secs });
  else playCommand("set_ab_loop", { start_secs: playback.position_secs });
}

function sleepChanged(event) {
  const value = event.currentTarget.value;
  if (value === "custom") return;
  if (value === "off") playCommand("cancel_sleep_timer");
  else playCommand("set_sleep_timer", {
    minutes: value === "track" ? null : Number(value), after_current_track: value === "track",
  });
}

function renderLoopAndSleep() {
  const loop = playback?.ab_loop;
  const loopText = loop ? `A ${formatTime(loop.start_secs)}${loop.end_secs == null ? "" : ` — B ${formatTime(loop.end_secs)}`}` : "";
  for (const node of all("[data-loop-status]")) optionalText(node, loopText);
  const loopAction = !loop ? "Задать A" : loop.end_secs == null ? "Задать B" : "Сбросить A–B";
  for (const button of loopButtons) {
    text(button, loopAction);
    labelButton(button, "Петля A–B. " + loopAction);
  }

  const timer = playback?.sleep_timer;
  const remaining = timer?.remaining_secs;
  const sleepText = !timer ? "" : remaining != null ? `🌙 Пауза через ${formatTime(remaining)}` : "🌙 Остановка после трека";
  for (const node of all("[data-sleep-status]")) optionalText(node, sleepText);

  if (playbackPending) return;
  if (!timer) sleepChoice = "off";
  else if (remaining == null && timer.after_current_track) sleepChoice = "track";
  else if (lastTimer?.remaining_secs == null || Math.abs(remaining - lastTimer.remaining_secs) > 3 ||
    sleepChoice === "off" || sleepChoice === "track") {
    sleepChoice = ["15", "30", "45", "60"].find((value) =>
      remaining <= Number(value) * 60 && remaining >= Number(value) * 60 - 3) ?? "custom";
  }
  lastTimer = timer;
  for (const select of all("[data-sleep]")) if (select.value !== sleepChoice) select.value = sleepChoice;
}

const focusDialog = byId("focus-dialog");
const focusControls = byId("focus-controls");
const focusTimeline = ui.progress.closest(".timeline").cloneNode(true);
const focusTransport = ui.toggle.closest(".transport").cloneNode(true);
const focusTools = byId("volume").closest(".dock-tools").cloneNode(true);
const focusPlayerActions = element("div", "player-actions focus-actions");
for (const selector of ["[data-current-favorite]", "[data-loop]", ".sleep-control", "[data-loop-status]", "[data-sleep-status]"]) {
  focusPlayerActions.append(ui.player.querySelector(selector).cloneNode(true));
}
for (const button of focusTransport.querySelectorAll(":scope > button[id]")) button.dataset.transport = button.id;
const focusToggle = focusTransport.querySelector('[data-transport="toggle"]');
const focusToggleIcon = focusToggle.querySelector(".icon");
const focusSpeed = focusTools.querySelector("select");
const focusVolume = focusTools.querySelector("input");
focusTools.querySelector("label").remove();
focusSpeed.setAttribute("aria-label", "Скорость воспроизведения");
for (const root of [focusTransport, focusTimeline, focusTools]) {
  for (const node of root.querySelectorAll("[id]")) node.removeAttribute("id");
}
focusControls.append(focusPlayerActions, focusTimeline, focusTransport, focusTools);
const timelines = [
  { input: ui.progress, fill: ui.seekFill, position: ui.position, duration: ui.duration },
  { input: focusTimeline.querySelector("input"), fill: focusTimeline.querySelector("progress"),
    position: focusTimeline.firstElementChild, duration: focusTimeline.lastElementChild },
];
const volumeInputs = [byId("volume"), focusVolume];
const speedSelects = [byId("speed"), focusSpeed];
const currentHeartButtons = all("[data-current-favorite]");
const loopButtons = all("[data-loop]");
const sleepSelects = all("[data-sleep]");
const transportButtons = new Map(
  ["shuffle", "previous", "toggle", "next", "stop", "repeat", "mute"].map((name) =>
    [name, [...(ui[name] ? [ui[name]] : []), ...all('[data-transport="' + name + '"]')]]),
);

function setSpeedChoice(select, speed) {
  const value = String(speed);
  const custom = select.querySelector("[data-custom-speed]");
  if (![...select.options].some((option) => option.value === value)) {
    custom?.remove();
    const option = new Option(`${number.format(speed)}×`, value);
    option.dataset.customSpeed = "";
    select.append(option);
  } else if (custom && custom.value !== value) custom.remove();
  if (select.value !== value) select.value = value;
}

function renderEditorialControls({ desktop, canControl, hasActiveAudio }) {
  byId("reveal-track").hidden = !desktop || !tracksById.has(playback?.track_id);
  byId("playlist-import").hidden = !desktop;
  for (const button of all("[data-history-export]")) button.hidden = !desktop;
  byId("playlist-new").disabled = !connected;
  byId("history-clear").disabled = !connected || historyWriting || (historyQuery
    ? (statsPeriod === null && latestStatTotal === 0)
    : !history?.total_sessions);
  for (const name of ["previous", "toggle", "next", "stop"]) {
    const blocked = ui[name].getAttribute("aria-disabled") !== "false";
    for (const button of transportButtons.get(name)) disabled(button, blocked);
  }
  for (const name of ["shuffle", "repeat", "mute"]) {
    for (const button of transportButtons.get(name)) disabled(button, !canControl || playbackPending);
  }
  for (const button of currentHeartButtons) button.disabled = !canControl || !tracksById.has(playback.track_id);
  for (const button of loopButtons) button.disabled = !hasActiveAudio || !seekableTrack() || playbackPending;
  for (const select of sleepSelects) select.disabled = !canControl || playbackPending;
  for (const select of speedSelects) select.disabled = !canControl || playbackPending;
  for (const input of volumeInputs) input.disabled = !canControl || (playbackPending && !volumeDragging);
  for (const id of ["lyrics-toggle", "bookmarks-toggle"]) {
    byId(id).disabled = !canControl || !tracksById.has(playback.track_id);
  }
  byId("bookmark-note").disabled = !hasActiveAudio;
  byId("bookmark-form").querySelector("button").disabled = !hasActiveAudio;
  const offline = byId("offline-status");
  if (library?.tracks.length && library.drive) text(offline, "Коллекция Google Drive загружена и доступна без интернета.");
  else if (library?.tracks.length) text(offline, "Треки доступны из выбранной локальной папки.");
  else text(offline, library ? "В медиатеке пока нет загруженных треков." : "Проверяем коллекцию…");
}

function renderEditorialPlayback(track, title, contextName) {
  text(byId("focus-title"), title);
  optionalText(byId("focus-credits"), trackCredits(track));
  optionalText(byId("focus-quality"), qualityLabel(track));
  text(byId("queue-now-title"), track ? [title, track.artist].filter(Boolean).join(" · ") : title);
  optionalText(byId("queue-context"), contextName || (queue?.context.kind === "library"
    ? "Медиатека" : queue?.context.name ?? ""));
  const resumed = playback?.phase === "stopped" && tracksById.get(playback.last_track_id);
  const resumeButton = byId("resume-last");
  optionalText(resumeButton, resumed ? `Продолжить: ${resumed.title} · ${formatTime(playback.last_position_secs)}` : "");
  resumeButton.disabled = playbackPending || Boolean(playbackReadError) || localLibraryBusy();
  for (const button of currentHeartButtons) setHeart(button, playback?.is_favorite);
  renderFavoriteButtons();
  updateCurrentArtwork(track);
  renderLoopAndSleep();
  renderLyrics(track);
  focusToggleIcon.className = ui.toggleIcon.className;
  labelButton(focusToggle, ui.toggle.title);

  if (!playback) return;
  for (const button of transportButtons.get("shuffle")) {
    button.setAttribute("aria-pressed", String(playback.shuffle));
  }
  for (const button of transportButtons.get("mute")) {
    button.setAttribute("aria-pressed", String(playback.muted));
    labelButton(button, playback.muted ? "Включить звук" : "Выключить звук");
  }
  const repeatLabels = { off: "Повтор выключен", all: "Повтор контекста", one: "Повтор трека" };
  for (const button of transportButtons.get("repeat")) {
    const mode = playback.repeat_mode;
    button.setAttribute("aria-pressed", String(mode !== "off"));
    button.querySelector(".repeat-one").hidden = mode !== "one";
    labelButton(button, repeatLabels[mode]);
  }
  if (!playbackPending) for (const select of speedSelects) setSpeedChoice(select, playback.speed);
  if (!volumeDragging) showVolume(playback.volume * 100);
}

function togglePlayback() {
  if (ui.toggle.getAttribute("aria-disabled") !== "false") return;
  if (playback.phase === "playing") playCommand("pause");
  else if (playback.phase === "paused") playCommand("resume");
  else {
    const id = tracksById.has(playback.track_id) ? playback.track_id : library?.tracks[0]?.id;
    if (id) playCommand("play", { id });
  }
}

function flipShuffle() {
  if (playback && !playbackReadError) playCommand("set_shuffle", { enabled: !playback.shuffle });
}

function flipMute() {
  if (playback && !playbackReadError) playCommand("set_muted", { muted: !playback.muted });
}

function cycleRepeat() {
  if (!playback || playbackReadError) return;
  const modes = { off: "all", all: "one", one: "off" };
  playCommand("set_repeat_mode", { mode: modes[playback.repeat_mode] });
}

function showVolume(value) {
  const percent = Math.round(value);
  for (const input of volumeInputs) {
    if (input.valueAsNumber !== percent) input.value = percent;
    input.setAttribute("aria-valuetext", `${percent}%`);
  }
}

function moveVolume(delta) {
  if (!playback || playbackReadError) return;
  playCommand("set_volume", { volume: Math.max(0, Math.min(1, playback.volume + delta)) });
}

function applyTheme(theme) {
  if (theme === "dark" || theme === "light") document.documentElement.dataset.theme = theme;
  else delete document.documentElement.dataset.theme;
  for (const select of all("[data-theme-select]")) select.value = theme;
  try { localStorage.setItem("feoms-theme", theme); } catch { /* Theme applies to this session. */ }
}

function loadTheme() {
  try {
    const theme = localStorage.getItem("feoms-theme");
    return theme === "dark" || theme === "light" ? theme : "system";
  } catch {
    return "system";
  }
}

function refreshEditorial() {
  if (document.hidden) return;
  if (view === "history") pollHistory();
  if (!connected) {
    if (view === "queue" || view === "playlists") setEditorialNotice("Откройте приложение FEOMS.");
    return;
  }
  refreshQueue();
  if (view === "library") selectLibraryView(libraryView);
  if (view === "settings") {
    refreshAudioSettings();
    refreshStorage();
  }
  refreshFavorites();
  refreshPlaylists();
  refreshBookmarks();
}

function toggleShortcuts(returnFocusEl) {
  const dialog = byId("shortcuts-dialog");
  if (dialog.hasAttribute("open")) closeModalDialog(dialog);
  else if (!document.querySelector("dialog[open]:not(#focus-dialog)")) openModalDialog(dialog, returnFocusEl);
}

function shortcuts(event) {
  if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.isComposing ||
    event.target.closest("input, textarea, select, [contenteditable]")) return;
  const openDialog = document.querySelector("dialog[open]:not(#focus-dialog)") ||
    (focusDialog.hasAttribute("open") ? focusDialog : null);
  if (event.key === "?") {
    if (openDialog && openDialog !== focusDialog && openDialog.id !== "shortcuts-dialog") return;
    event.preventDefault();
    if (!event.repeat) toggleShortcuts();
    return;
  }
  // Keep playback shortcuts active in the focus view.
  if (openDialog && openDialog !== focusDialog) return;
  const key = event.key === "/" ? "/" : event.code;
  const handlers = {
    Space: togglePlayback,
    ArrowLeft: () => seekTo((playback?.position_secs ?? 0) - (event.shiftKey ? 30 : 5)),
    ArrowRight: () => seekTo((playback?.position_secs ?? 0) + (event.shiftKey ? 30 : 5)),
    ArrowUp: () => moveVolume(.05),
    ArrowDown: () => moveVolume(-.05),
    KeyM: flipMute,
    KeyN: () => ui.next.click(),
    KeyP: () => ui.previous.click(),
    KeyS: flipShuffle,
    KeyR: cycleRepeat,
    KeyL: () => toggleFavorite(tracksById.get(playback?.track_id)?.id),
    KeyF: () => toggleFavorite(tracksById.get(playback?.track_id)?.id),
    "/": () => { closeModalDialog(focusDialog); searchLibrary(); },
    KeyQ: () => { closeModalDialog(focusDialog); selectView("queue"); },
  };
  if (!handlers[key] || (key === "Space" && event.target.closest("button, summary, a"))) return;
  event.preventDefault();
  if (!event.repeat || key.startsWith("Arrow")) handlers[key]();
}

const transportActions = {
  toggle: togglePlayback,
  shuffle: flipShuffle,
  repeat: cycleRepeat,
  mute: flipMute,
  previous: () => playCommand("previous"),
  next: () => playCommand("next"),
  stop: () => playCommand("stop"),
};
for (const [name, buttons] of transportButtons) {
  for (const button of buttons) button.addEventListener("click", () => {
    if (button.getAttribute("aria-disabled") !== "true") transportActions[name]();
  });
}
for (const { input } of timelines) {
  input.addEventListener("pointerdown", (event) => {
    if (input.getAttribute("aria-disabled") !== "false") event.preventDefault();
    else previewSeek(input);
  });
  input.addEventListener("input", () => previewSeek(input));
  input.addEventListener("change", () => {
    const track = seekableTrack();
    if (!track || scrub?.trackId !== track.id || playbackPending) {
      if (!scrub?.committed) cancelSeek();
      return;
    }
    const position = scrub.position;
    scrub.committed = true;
    playCommand("seek", { position_secs: position }).finally(cancelSeek);
  });
  input.addEventListener("pointercancel", cancelUncommittedSeek);
  input.addEventListener("blur", cancelUncommittedSeek);
}
for (const input of volumeInputs) {
  input.addEventListener("pointerdown", (event) => {
    volumeDragging = true;
    volumePointer = event.pointerId;
  });
  input.addEventListener("input", () => {
    volumeDragging = true;
    showVolume(input.valueAsNumber);
  });
  input.addEventListener("change", () => {
    const volume = input.valueAsNumber / 100;
    volumePointer = null;
    playCommand("set_volume", { volume }).finally(() => {
      volumeDragging = false;
      if (playback) showVolume(playback.volume * 100);
    });
  });
}
function releasePointer(event) {
  if (volumePointer === event.pointerId) {
    volumePointer = null;
    volumeDragging = false;
    if (playback) showVolume(playback.volume * 100);
  }
  if (eqPointer === event.pointerId) {
    eqPointer = null;
    commitEqualizer();
    renderAudioSettings();
  }
  cancelUncommittedSeek();
}
for (const type of ["pointerup", "pointercancel"]) {
  window.addEventListener(type, (event) => requestAnimationFrame(() => releasePointer(event)));
}
for (const select of speedSelects) select.addEventListener("change", () =>
  playCommand("set_playback_speed", { speed: Number(select.value) }));
for (const button of currentHeartButtons) button.addEventListener("click", () =>
  toggleFavorite(tracksById.get(playback?.track_id)?.id));
for (const button of loopButtons) button.addEventListener("click", setLoopPoint);
for (const select of sleepSelects) select.addEventListener("change", sleepChanged);
for (const select of all("[data-theme-select]")) select.addEventListener("change", () => applyTheme(select.value));
applyTheme(loadTheme());

byId("replay-gain").addEventListener("change", (event) => {
  const mode = event.currentTarget.value;
  writeAudioSettings(() => request("set_replay_gain", { mode }));
});
byId("eq-enabled").addEventListener("change", applyEqualizerPreset);
byId("eq-preset").addEventListener("change", applyEqualizerPreset);
byId("focus-open").addEventListener("click", (event) => {
  openModalDialog(focusDialog, event.currentTarget);
  renderPlayback();
});
focusDialog.addEventListener("close", cancelUncommittedSeek);
byId("shortcuts-open").addEventListener("click", (event) => toggleShortcuts(event.currentTarget));
byId("resume-last").addEventListener("click", () => playCommand("resume_last_playback"));
byId("lyrics-toggle").addEventListener("click", (event) => togglePlayerPanel(event.currentTarget, "player-lyrics"));
byId("bookmarks-toggle").addEventListener("click", (event) => togglePlayerPanel(event.currentTarget, "bookmarks-panel"));
byId("bookmark-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const track = tracksById.get(playback?.track_id);
  if (!track) return;
  const note = byId("bookmark-note");
  const label = note.value.trim();
  const position = Math.min(playback.position_secs, track.duration_secs ?? Infinity);
  changeBookmarks(() => request("add_bookmark", {
    track_id: track.id, position_secs: position, label,
  }), () => { if (note.value.trim() === label) note.value = ""; });
});
byId("reveal-track").addEventListener("click", () => {
  const trackId = tracksById.get(playback?.track_id)?.id;
  if (trackId && isDesktop()) tauri.invoke("reveal_in_folder", { trackId }).catch(showEditorialError);
});
byId("library-nav").addEventListener("click", (event) => {
  const button = event.target.closest("[data-library-view]");
  if (button) selectLibraryView(button.dataset.libraryView);
});
byId("library-filters").addEventListener("click", (event) => {
  const button = event.target.closest("[data-filter]");
  if (!button || trackFilter === button.dataset.filter) return;
  trackFilter = button.dataset.filter;
  renderTrackFilters();
  changeTrackQuery();
});
ui.search.addEventListener("input", () => {
  clearTimeout(trackQueryTimer);
  trackQueryTimer = setTimeout(changeTrackQuery, 150);
});
byId("library-sort").addEventListener("change", (event) => {
  sortDirection = ["quality", "recently_played", "most_played"].includes(event.currentTarget.value) ? "desc" : "asc";
  renderSortDirection();
  changeTrackQuery();
});
function renderSortDirection() {
  const ascending = sortDirection === "asc";
  const button = byId("library-direction");
  text(button, ascending ? "↑" : "↓");
  labelButton(button, (ascending ? "По возрастанию" : "По убыванию") + ". Изменить порядок");
}
byId("library-direction").addEventListener("click", () => {
  sortDirection = sortDirection === "asc" ? "desc" : "asc";
  renderSortDirection();
  changeTrackQuery();
});
byId("tracks-previous").addEventListener("click", () => {
  trackOffset = Math.max(0, trackOffset - trackPageSize);
  editorialReads.delete("tracks");
  refreshTracks();
});
byId("tracks-next").addEventListener("click", () => {
  if (trackPage?.next_offset == null) return;
  trackOffset = trackPage.next_offset;
  editorialReads.delete("tracks");
  refreshTracks();
});
byId("playlist-new").addEventListener("click", (event) => openPlaylistForm("new", null, event.currentTarget));
byId("playlist-import").addEventListener("click", importPlaylist);
for (const button of all("[data-close-dialog]")) {
  button.addEventListener("click", () => {
    const dialog = button.closest("dialog");
    dialog.returnValue = button.dataset.closeDialog;
    closeModalDialog(dialog);
  });
}
byId("playlist-dialog").addEventListener("close", () => { playlistForm = null; });
byId("playlist-select").addEventListener("change", () => updatePlaylistForm(false));
byId("playlist-form").addEventListener("submit", savePlaylistForm);
byId("playlist-export-copy").addEventListener("click", async () => {
  const content = byId("playlist-export-content");
  const status = byId("playlist-export-status");
  try {
    await navigator.clipboard.writeText(content.value);
    optionalText(status, "Скопировано.");
  } catch {
    content.focus();
    content.select();
    optionalText(status, "Текст выделен. Скопируйте его средствами устройства.");
  }
});
byId("queue-clear").addEventListener("click", () => changeQueue(() => request("queue_clear")));
byId("history-search").addEventListener("input", (event) => {
  const input = event.currentTarget;
  clearTimeout(historyQueryTimer);
  historyQueryTimer = setTimeout(() => {
    historyQuery = input.value.trim();
    if (connected && view === "history") loadHistory(0);
    else historyOffset = 0;
  }, 150);
});
byId("history-period").addEventListener("change", (event) => {
  const value = event.currentTarget.value;
  statsPeriod = value ? Number(value) : null;
  editorialReads.delete("stats");
  refreshStats();
});
byId("history-clear").addEventListener("click", async (event) => {
  if (await confirmRemoval("Очистить историю?", "Будут удалены все сохранённые прослушивания.", event.currentTarget)) {
    await changeHistory("clear_listening_history");
  }
});
for (const button of all("[data-history-export]")) {
  button.addEventListener("click", () => {
    tauri.invoke("save_history_export", {
      format: button.dataset.historyExport, query: byId("history-search").value.trim(),
    }).catch(showEditorialError);
  });
}
document.addEventListener("keydown", handleFallbackDialogKey);
document.addEventListener("keydown", shortcuts);
document.addEventListener("click", (event) => {
  if (!event.target.closest("#editorial-notice") && !byId("editorial-notice").hidden) setEditorialNotice("");
});

const audioExtension = /\.(aac|ac3|aif|aifc|aiff|alac|amr|ape|au|caf|dsf|dff|flac|m4a|m4b|mka|mp2|mp3|oga|ogg|opus|tak|tta|wav|weba|webm|wma|wv)$/i;
function handleAudioDrop({ payload }) {
  const paths = payload?.paths?.filter((path) => typeof path === "string" && audioExtension.test(path));
  if (!isDesktop() || !paths?.length || !driveAvailable()) return;
  if (sourceActionsBusy()) {
    setEditorialNotice("Дождитесь завершения операции Google Drive.", true);
    return;
  }
  selectView("settings");
  runDriveAction("drive_upload", { paths });
}

if (connected) {
  window.__TAURI__.event?.listen("drive-downloads-started", ({ payload }) => {
    downloadEpoch++;
    downloadOffset = null;
    downloadStartedAt = performance.now();
    renderDownloads(payload);
    renderLibraryStatus();
    clearTimeout(downloadTimer);
    downloadTimer = setTimeout(pollDownloads, 350);
  }, { target: "main" }).catch(() => {}); // Polling also works if event registration is unavailable.
  window.__TAURI__.event?.listen("tauri://drag-drop", handleAudioDrop, { target: "main" }).catch(() => {});
  request("is_mobile").then((value) => {
    mobilePlatform = value;
    renderControls();
    renderLibraryStatus();
    renderDrive();
  }).catch(() => {});
  ui.agentOptions.hidden = false;
  renderControls();
  renderDrive();
  poll();
  window.setInterval(poll, 1200);
  window.setInterval(() => {
    if (!document.hidden && (playback?.phase === "playing" || playback?.sleep_timer)) pollPlaybackState();
  }, 450);
  window.addEventListener("focus", poll);
  window.addEventListener("online", () => {
    renderDrive();
    request("drive_check").catch(() => {}).finally(() => pollDriveState(true));
  });
  window.addEventListener("offline", renderDrive);
  window.addEventListener("pagehide", hideAgentConnection);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) hideAgentConnection();
    else poll();
  });
} else {
  libraryReadError = "Откройте приложение FEOMS.";
  playbackReadError = "Нет соединения с приложением.";
  renderDrive();
  renderLibraryStatus();
  renderPlayback();
}
