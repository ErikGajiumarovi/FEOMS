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
  driveSync: document.getElementById("drive-sync"),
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
  libraryHeading: document.getElementById("library-heading"),
  libraryError: document.getElementById("library-error"),
  libraryEmpty: document.getElementById("library-empty"),
  emptyTitle: document.getElementById("empty-title"),
  emptyDetail: document.getElementById("empty-detail"),
  trackCount: document.getElementById("track-count"),
  skippedCount: document.getElementById("skipped-count"),
  columns: document.getElementById("column-labels"),
  tracks: document.getElementById("tracks"),
  player: document.getElementById("player"),
  phase: document.getElementById("phase"),
  nowTitle: document.getElementById("now-title"),
  nowArtist: document.getElementById("now-artist"),
  position: document.getElementById("position"),
  duration: document.getElementById("duration"),
  progress: document.getElementById("progress"),
  progressPlaceholder: document.getElementById("progress-placeholder"),
  toggle: document.getElementById("toggle"),
  toggleIcon: document.getElementById("toggle-icon"),
  toggleLabel: document.getElementById("toggle-label"),
  stop: document.getElementById("stop"),
  playbackError: document.getElementById("playback-error"),
  source: document.getElementById("source"),
  announcement: document.getElementById("announcement"),
  playbackAnnouncement: document.getElementById("playback-announcement"),
};

const tauri = window.__TAURI__?.core;
let mobilePlatform = null;
const connected = typeof tauri?.invoke === "function";
const nativeDriveDialog = typeof ui.driveDialog.showModal === "function" && typeof ui.driveDialog.close === "function";
const number = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 3 });
const plural = new Intl.PluralRules("ru-RU");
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
  const canPlay = playback?.track_id && !playbackReadError;
  const hasActiveAudio = canPlay && (playback.phase === "playing" || playback.phase === "paused");
  const canStop = canPlay && playback.phase !== "stopped";
  const desktop = (mobilePlatform ?? drive?.mobile) === false;
  const localFolder = desktop && !selectedDriveFolder() ? library?.folder : null;
  const sourcesBusy = sourceActionsBusy();
  ui.localOptions.hidden = !desktop;
  ui.refresh.hidden = !localFolder;
  disabled(ui.choose, !desktop || sourcesBusy);
  disabled(ui.refresh, !localFolder || sourcesBusy);
  disabled(ui.toggle, !canPlay || playbackPending || (busy && !hasActiveAudio));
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
  optionalText(ui.trackCount, library ? trackCount(count) : "");
  optionalText(ui.skippedCount, library?.skipped > 0 ? `Пропущено: ${number.format(library.skipped)}` : "");
  optionalText(ui.libraryError, error);
  ui.libraryEmpty.hidden = count > 0;
  ui.columns.hidden = count === 0;
  ui.tracks.hidden = count === 0;

  if (count > 0) return;
  if (libraryAction === "drive_sync") {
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
  ui.driveSync.hidden = !drive?.connected;
  ui.driveDisconnect.hidden = !drive?.connected && !needsReconnect;
  disabled(ui.driveConnect, !drive?.configured || (drive.connected && !needsReconnect) || !online() || busy);
  disabled(ui.driveUpload, !desktop || !driveAvailable() || busy);
  disabled(ui.driveUseFeoms, !driveAvailable() || onFeomsFolder || busy);
  disabled(ui.driveBrowse, !driveAvailable() || busy);
  disabled(ui.driveSync, !driveAvailable() || busy);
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

function makeRow(track) {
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
  if (track.artist) info.append(element("span", "track-artist", track.artist));

  const format = element("span", "track-format");
  format.append(element("span", "track-codec", track.codec || "—"));
  const details = [sampleRate(track), bitDepth(track)].filter(Boolean).join(" · ");
  const rate = bitrate(track);
  if (details) format.append(element("span", "track-details", details));
  if (rate) format.append(element("span", "track-details", `${track.bitrate_estimated ? "≈ " : ""}${rate}`));

  const time = formatTime(track.duration_secs);
  button.append(marker, info, format, element("span", "track-time", time));
  const spokenRate = rate && `${track.bitrate_estimated ? "Около " : ""}${rate}`;
  const label = [`Воспроизвести «${track.title}»`, track.artist, track.codec, details, spokenRate, time === "—" ? "" : time];
  button.setAttribute("aria-label", label.filter(Boolean).join(", "));
  item.append(button);
  return { item, button, track };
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
  for (const track of library.tracks) {
    const row = makeRow(track);
    rows.set(track.id, row);
    list.append(row.item);
  }
  ui.tracks.replaceChildren(list);
  if (focusedId !== undefined) {
    (rows.get(focusedId)?.button ?? ui.libraryHeading).focus();
  }
}

function renderSource(track) {
  if (track === displayedTrack) return;
  displayedTrack = track;
  ui.source.replaceChildren();
  ui.source.hidden = !track;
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
  ui.source.hidden = !ui.source.childElementCount;
}

function renderPlayback() {
  const phase = playbackReadError ? "unavailable" : playback?.phase ?? "loading";
  const phaseLabel = phaseLabels[phase];
  const row = rows.get(playback?.track_id) ?? null;
  const track = row?.track ?? null;
  const title = track?.title ?? (playback?.track_id ? "Трек вне медиатеки" : "Выберите трек");
  const position = Number.isFinite(playback?.position_secs) ? Math.max(0, playback.position_secs) : 0;
  const duration = track?.duration_secs;
  const playing = phase === "playing";

  if (row !== currentRow) {
    currentRow?.button.removeAttribute("aria-current");
    row?.button.setAttribute("aria-current", "true");
    currentRow = row;
  }

  ui.player.dataset.phase = phase;
  text(ui.phase, phaseLabel);
  text(ui.nowTitle, title);
  optionalText(ui.nowArtist, track?.artist ?? "");
  text(ui.position, formatTime(position));
  text(ui.duration, formatTime(duration));
  ui.progress.hidden = !positive(duration);
  ui.progressPlaceholder.hidden = !ui.progress.hidden;
  if (!ui.progress.hidden) {
    ui.progress.max = duration;
    ui.progress.value = Math.min(position, duration);
    ui.progress.setAttribute("aria-valuetext", `${formatTime(position)} из ${formatTime(duration)}`);
  }

  ui.toggleIcon.className = playing ? "icon icon-pause" : "icon icon-play";
  text(ui.toggleLabel, playing ? "Пауза" : phase === "paused" ? "Продолжить" : "Играть");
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

ui.driveSync.addEventListener("click", () => {
  if (ui.driveSync.getAttribute("aria-disabled") === "false") runDriveAction("drive_sync", { folder: null });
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

ui.tracks.addEventListener("click", (event) => {
  const button = event.target.closest("button[data-track-id]");
  if (button?.getAttribute("aria-disabled") === "false") playCommand("play", { id: button.dataset.trackId });
});

ui.toggle.addEventListener("click", () => {
  if (ui.toggle.getAttribute("aria-disabled") !== "false") return;
  if (playback.phase === "playing") playCommand("pause");
  else if (playback.phase === "paused") playCommand("resume");
  else playCommand("play", { id: playback.track_id });
});

ui.stop.addEventListener("click", () => {
  if (ui.stop.getAttribute("aria-disabled") === "false") playCommand("stop");
});

if (connected) {
  request("is_mobile").then((value) => {
    mobilePlatform = value;
    renderControls();
    renderLibraryStatus();
  }).catch(() => {});
  ui.agentOptions.hidden = false;
  renderControls();
  renderDrive();
  poll();
  window.setInterval(poll, 1200);
  window.addEventListener("focus", poll);
  window.addEventListener("online", () => {
    renderDrive();
    pollDriveState();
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
