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
  navigation: document.querySelector(".navigation"),
  libraryHeading: document.getElementById("library-heading"),
  search: document.getElementById("search"),
  libraryError: document.getElementById("library-error"),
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
const nativeDriveDialog = typeof ui.driveDialog.showModal === "function" && typeof ui.driveDialog.close === "function";
const narrowPlayer = window.matchMedia("(max-width: 45rem)");
const number = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 3 });
const plural = new Intl.PluralRules("ru-RU");
const historyDate = new Intl.DateTimeFormat("ru-RU", {
  day: "numeric", month: "short", hour: "2-digit", minute: "2-digit",
});
const historyPageSize = 20;
const historyPollInterval = 5000;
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
let searchTerms = [];
let visibleTracks = 0;
let history = null;
let historyOffset = 0;
let historyRequest = 0;
let historyPending = false;
let historyCheckedAt = -Infinity;
let historyError = "";
let playback = null;
let rows = new Map();
let displayedTrack = null;
let currentRow = null;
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
  return value.normalize("NFC").toLocaleLowerCase("ru-RU").replaceAll("ё", "е");
}

function updateSearch() {
  searchTerms = searchText(ui.search.value).trim().split(/\s+/).filter(Boolean);
  filterRows();
  renderLibraryStatus();
}

function filterRows() {
  visibleTracks = 0;
  for (const row of rows.values()) {
    row.item.hidden = !searchTerms.every((term) => row.searchText.includes(term));
    if (!row.item.hidden) visibleTracks += 1;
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
  for (const [name, { button, panel }] of views) {
    panel.hidden = name !== view;
    if (name === view) button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
  ui.main.scrollTop = 0;
  views.get(view).panel.querySelector("h1").focus({ preventScroll: true });
  if (view === "history") pollHistory(true);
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
  item.append(track, session);
  return item;
}

function renderHistory() {
  const page = history?.offset === historyOffset ? history : null;
  const entries = page?.entries ?? [];
  const total = history?.total_sessions ?? 0;
  const status = historyError || (!page ? "Загружаем историю…" : total === 0 ? "Здесь появятся ваши прослушивания." : "");
  optionalText(ui.historyMessage, status);
  ui.historyStatus.hidden = !status;
  ui.historyRetry.hidden = !historyError || !connected;
  disabled(ui.historyRetry, historyPending);
  ui.historyTotals.hidden = !history;
  if (history) {
    text(ui.historyTotal, listeningTotal(history.total_ms));
    text(ui.historySessions, countLabel(total, {
      one: "прослушивание", few: "прослушивания", many: "прослушиваний",
    }));
  }
  ui.historyList.hidden = entries.length === 0;
  const pages = Math.ceil(total / historyPageSize);
  ui.historyPages.hidden = pages <= 1;
  if (pages > 1) {
    text(ui.historyPage, `${Math.floor(historyOffset / historyPageSize) + 1} / ${pages}`);
    disabled(ui.historyPrevious, historyOffset === 0 || (historyPending && !page));
    disabled(ui.historyNext, historyOffset + historyPageSize >= total || (historyPending && !page));
  }
}

async function loadHistory(offset) {
  const current = ++historyRequest;
  const pageChanged = offset !== historyOffset;
  historyOffset = offset;
  historyCheckedAt = performance.now();
  historyPending = true;
  renderHistory();
  try {
    const result = await request("listening_history", { offset, limit: historyPageSize });
    if (current !== historyRequest) return;
    if (offset > 0 && offset >= result.total_sessions) {
      const lastPage = Math.max(0, Math.ceil(result.total_sessions / historyPageSize) - 1);
      loadHistory(lastPage * historyPageSize);
      return;
    }
    historyError = "";
    if (history?.offset !== offset || JSON.stringify(result.entries) !== JSON.stringify(history.entries)) {
      ui.historyList.replaceChildren(...result.entries.map(historyRow));
    }
    history = { ...result, offset };
  } catch (failure) {
    if (current !== historyRequest) return;
    historyError = errorMessage("Не удалось загрузить историю.", failure);
  } finally {
    if (current === historyRequest) {
      historyPending = false;
      renderHistory();
      if (pageChanged && !historyError) {
        ui.main.scrollTop = 0;
        views.get("history").panel.querySelector("h1").focus({ preventScroll: true });
      }
    }
  }
}

function pollHistory(force = false) {
  if (view !== "history" || document.hidden) return;
  if (!connected) {
    historyError = "Откройте приложение FEOMS, чтобы просмотреть историю.";
    renderHistory();
  } else if (!historyPending && (force || performance.now() - historyCheckedAt >= historyPollInterval)) {
    loadHistory(historyOffset);
  }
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
  const activeIndex = rows.get(playback?.track_id)?.index;
  const canStop = canControl && playback.track_id && playback.phase !== "stopped";
  const desktop = (mobilePlatform ?? drive?.mobile) === false;
  const localFolder = desktop && !selectedDriveFolder() ? library?.folder : null;
  const sourcesBusy = sourceActionsBusy();
  ui.localOptions.hidden = !desktop;
  ui.refresh.hidden = !localFolder;
  disabled(ui.choose, !desktop || sourcesBusy);
  disabled(ui.refresh, !localFolder || sourcesBusy);
  disabled(ui.toggle, !canControl || playbackPending || (!hasActiveAudio && (!hasTracks || busy)));
  disabled(ui.previous, !canControl || !(activeIndex > 0) || playbackPending || busy);
  disabled(ui.next, !canControl || activeIndex === undefined || activeIndex + 1 >= library.tracks.length || playbackPending || busy);
  disabled(ui.stop, !canStop || playbackPending);
  const chooseLabels = { choose: "Выбор папки…", scan: "Сканирование…" };
  text(ui.chooseLabel, chooseLabels[libraryAction] ?? (localFolder ? "Сменить папку" : "Выбрать папку"));
  text(ui.refreshLabel, libraryAction === "refresh" ? "Сканирование…" : "Пересканировать");
}

function renderLibraryStatus() {
  const count = library?.tracks.length ?? 0;
  const error = libraryActionError || libraryReadError;
  const driveFolder = selectedDriveFolder();
  const folder = driveFolder
    ? `На устройстве · ${driveFolder.name || "Google Drive"}`
    : (mobilePlatform ?? drive?.mobile) === false ? library?.folder ?? "" : "";

  text(ui.folder, folder || (count ? "На устройстве" : library ? "Коллекция не выбрана" : error ? "Медиатека недоступна" : "Загрузка медиатеки…"));
  ui.folder.title = folder;
  const countText = searchTerms.length ? `Найдено: ${number.format(visibleTracks)} из ${number.format(count)}` : trackCount(count);
  optionalText(ui.trackCount, library ? countText : "");
  optionalText(ui.skippedCount, library?.skipped > 0 ? `Пропущено: ${number.format(library.skipped)}` : "");
  optionalText(ui.libraryError, error);
  ui.libraryEmpty.hidden = visibleTracks > 0;
  ui.columns.hidden = visibleTracks === 0;
  ui.tracks.hidden = visibleTracks === 0;
  ui.emptySettings.hidden = Boolean(count || !library || folder || error || libraryAction);

  if (visibleTracks > 0) return;
  if (count > 0) {
    text(ui.emptyTitle, "Ничего не найдено");
    optionalText(ui.emptyDetail, "Попробуйте другое название, имя исполнителя или альбом.");
  } else if (libraryAction === "drive_sync" || drive?.syncing) {
    text(ui.emptyTitle, "Скачиваем музыку");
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
      libraryRevision = null;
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
      libraryRevision = null;
    } else if (op === "drive_ensure_folder") {
      const folder = await request(op);
      driveNotice = `Папка «${folder.name}» готова.`;
      libraryRevision = null;
    } else {
      const { connected, configured, needs_reconnect } = await request(op);
      drive = { ...drive, connected, configured, needs_reconnect: Boolean(needs_reconnect) };
      if (op === "drive_connect" && connected) {
        libraryRevision = null;
      }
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

function makeRow(track, index) {
  const item = element("li");
  const button = element("button", "track track-grid");
  button.type = "button";
  button.dataset.trackId = track.id;
  disabled(button, localLibraryBusy() || playbackPending);

  const marker = element("span", "track-marker");
  marker.setAttribute("aria-hidden", "true");
  marker.append(element("span", "icon icon-play"));

  const info = element("span", "track-info");
  info.append(element("span", "track-title", track.title));
  const credits = trackCredits(track);
  if (credits) info.append(element("span", "track-artist", credits));

  const format = element("span", "track-format");
  format.append(element("span", "track-codec", track.codec || "—"));
  const details = [sampleRate(track), bitDepth(track)]
    .filter(Boolean)
    .map((value) => value.replace(" ", "\u00a0"))
    .join(" · ");
  const rate = bitrate(track);
  if (details) format.append(element("span", "track-details", details));
  if (rate) format.append(element("span", "track-details", `${track.bitrate_estimated ? "≈ " : ""}${rate}`));

  const time = formatTime(track.duration_secs);
  button.append(marker, info, format, element("span", "track-time", time));
  const spokenRate = rate && `${track.bitrate_estimated ? "Около " : ""}${rate}`;
  const label = [`Воспроизвести «${track.title}»`, track.artist, track.album, track.codec, details, spokenRate, time === "—" ? "" : time];
  button.setAttribute("aria-label", label.filter(Boolean).join(", "));
  item.append(button);
  return { item, button, track, index, searchText: searchText([track.title, track.artist, track.album].filter(Boolean).join(" ")) };
}

function setLibrary(nextLibrary) {
  const folderChanged = library?.folder !== nextLibrary.folder;
  const changed = !library || JSON.stringify(nextLibrary.tracks) !== JSON.stringify(library.tracks);
  library = nextLibrary;
  if (folderChanged || changed) {
    // A library change can stop the current track, even when no transport command ran.
    playbackEpoch += 1;
    pollPlaybackState();
  }
  if (!changed) return;

  const focusedId = ui.tracks.contains(document.activeElement) ? document.activeElement.dataset.trackId : undefined;
  const list = document.createDocumentFragment();
  rows = new Map();
  for (const [index, track] of library.tracks.entries()) {
    const row = makeRow(track, index);
    rows.set(track.id, row);
    list.append(row.item);
  }
  filterRows();
  ui.tracks.replaceChildren(list);
  if (focusedId !== undefined) {
    const focusedRow = rows.get(focusedId);
    (focusedRow && !focusedRow.item.hidden ? focusedRow.button : ui.libraryHeading).focus();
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
    [track.bitrate_estimated ? "Оценка битрейта" : "Битрейт", bitrate(track)],
    ["Каналы", channels],
  ];
  for (const [label, value] of fields) {
    if (!value) continue;
    const field = element("div");
    field.append(element("dt", "", label), element("dd", "", value));
    ui.source.append(field);
  }
  ui.sourceDetails.hidden = !ui.source.childElementCount;
}

function seekableTrack() {
  if (playbackReadError || !["playing", "paused"].includes(playback?.phase)) return null;
  const track = rows.get(playback.track_id)?.track;
  return positive(track?.duration_secs) ? track : null;
}

function renderPosition(track) {
  const duration = track?.duration_secs;
  const seekable = seekableTrack();
  const position = Number.isFinite(playback?.position_secs) ? Math.max(0, playback.position_secs) : 0;
  const preview = seekable && scrub?.trackId === seekable.id ? scrub.position : position;
  const value = positive(duration) ? Math.min(preview, duration) : 0;
  const max = positive(duration) ? duration : 1;
  ui.progress.disabled = !seekable;
  disabled(ui.progress, !seekable || playbackPending);
  if (Number(ui.progress.max) !== max) ui.progress.max = max;
  if (ui.progress.valueAsNumber !== value) ui.progress.value = value;
  ui.seekFill.max = max;
  ui.seekFill.value = value;
  const time = formatTime(positive(duration) ? value : position);
  const end = formatTime(duration);
  text(ui.position, time);
  text(ui.duration, end);
  ui.progress.setAttribute("aria-valuetext", `${time} из ${end}`);
}

function previewSeek() {
  const track = seekableTrack();
  if (track && !playbackPending && (!scrub || scrub.trackId === track.id)) {
    scrub = { trackId: track.id, position: ui.progress.valueAsNumber };
  }
  renderPosition(rows.get(playback?.track_id)?.track);
}

function cancelSeek() {
  if (!scrub) return;
  scrub = null;
  renderPosition(rows.get(playback?.track_id)?.track);
}

function cancelUncommittedSeek() {
  if (!scrub?.committed) cancelSeek();
}

function renderPlayback() {
  const phase = playbackReadError ? "unavailable" : playback?.phase ?? "loading";
  const phaseLabel = phaseLabels[phase];
  const row = rows.get(playback?.track_id) ?? null;
  const track = row?.track ?? null;
  const title = track?.title ?? (playback?.track_id ? "Трек вне медиатеки" : "Выберите трек");
  const playing = phase === "playing";

  if (row !== currentRow) {
    currentRow?.button.removeAttribute("aria-current");
    row?.button.setAttribute("aria-current", "true");
    currentRow = row;
  }

  ui.player.dataset.phase = phase;
  text(ui.phase, phaseLabel);
  text(ui.nowTitle, title);
  optionalText(ui.nowArtist, trackCredits(track));
  text(ui.dockTitle, title);
  optionalText(ui.dockArtist, track?.artist ?? track?.album ?? "");
  renderPosition(track);

  ui.toggleIcon.className = playing ? "icon icon-pause" : "icon icon-play";
  const toggleLabel = playing ? "Пауза" : phase === "paused" ? "Продолжить" : "Играть";
  if (ui.toggle.title !== toggleLabel) {
    ui.toggle.setAttribute("aria-label", toggleLabel);
    ui.toggle.title = toggleLabel;
  }
  optionalText(ui.playbackError, playbackActionError || playbackReadError || playback?.error || "");
  text(ui.playbackAnnouncement, playback ? `${phaseLabel}${playback.track_id ? `. ${title}` : ""}` : "");
  renderSource(track);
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
    playback = state;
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
  pollHistory();
}

function renderAction() {
  for (const { button } of rows.values()) disabled(button, localLibraryBusy() || playbackPending);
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
  libraryRevision = null;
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
      playback = state;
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
  if (nativeDriveDialog) {
    ui.driveDialog.showModal();
  } else {
    ui.driveDialog.setAttribute("open", "");
    document.body.classList.add("folder-picker-open");
    ui.driveDialogHeading.focus();
  }
  loadDriveFolders();
});

function closeDriveDialog() {
  if (nativeDriveDialog) {
    ui.driveDialog.close();
  } else {
    ui.driveDialog.removeAttribute("open");
    document.body.classList.remove("folder-picker-open");
    ui.driveDialog.dispatchEvent(new Event("close"));
    ui.driveBrowse.focus();
  }
}
ui.driveClose.addEventListener("click", closeDriveDialog);
ui.driveDialog.addEventListener("keydown", (event) => {
  if (event.key !== "Escape" || !document.body.classList.contains("folder-picker-open")) return;
  event.preventDefault();
  closeDriveDialog();
});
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
  closeDriveDialog();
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
ui.emptySettings.addEventListener("click", () => selectView("settings"));
ui.search.addEventListener("input", updateSearch);

ui.sourceDetails.open = !narrowPlayer.matches;
narrowPlayer.addEventListener("change", (event) => {
  ui.sourceDetails.open = !event.matches;
});

ui.historyRetry.addEventListener("click", () => pollHistory(true));
ui.historyPrevious.addEventListener("click", () => {
  if (ui.historyPrevious.getAttribute("aria-disabled") === "false") loadHistory(historyOffset - historyPageSize);
});
ui.historyNext.addEventListener("click", () => {
  if (ui.historyNext.getAttribute("aria-disabled") === "false") loadHistory(historyOffset + historyPageSize);
});

ui.tracks.addEventListener("click", (event) => {
  const button = event.target.closest("button[data-track-id]");
  if (button?.getAttribute("aria-disabled") === "false") playCommand("play", { id: button.dataset.trackId });
});

ui.toggle.addEventListener("click", () => {
  if (ui.toggle.getAttribute("aria-disabled") !== "false") return;
  if (playback.phase === "playing") playCommand("pause");
  else if (playback.phase === "paused") playCommand("resume");
  else {
    const id = rows.has(playback.track_id) ? playback.track_id : library.tracks[0]?.id;
    if (id) playCommand("play", { id });
  }
});

for (const op of ["previous", "next", "stop"]) {
  ui[op].addEventListener("click", () => {
    if (ui[op].getAttribute("aria-disabled") === "false") playCommand(op);
  });
}

ui.progress.addEventListener("pointerdown", (event) => {
  if (ui.progress.getAttribute("aria-disabled") !== "false") {
    event.preventDefault();
    return;
  }
  previewSeek();
});
ui.progress.addEventListener("input", previewSeek);
ui.progress.addEventListener("change", () => {
  const track = seekableTrack();
  if (!track || scrub?.trackId !== track.id || playbackPending) {
    if (!scrub?.committed) cancelSeek();
    return;
  }
  const position = scrub.position;
  scrub.committed = true;
  playCommand("seek", { position_secs: position }).finally(cancelSeek);
});
window.addEventListener("pointerup", () => {
  if (scrub && !scrub.committed) requestAnimationFrame(cancelUncommittedSeek);
});
ui.progress.addEventListener("pointercancel", cancelUncommittedSeek);
ui.progress.addEventListener("blur", cancelUncommittedSeek);

if (connected) {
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
