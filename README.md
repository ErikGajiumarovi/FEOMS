# FEOMS

**Fuck every other music service** — плеер для личной музыкальной коллекции на компьютере, Android и iOS. FEOMS получает оригиналы через Google Drive API v3 и воспроизводит их из собственного хранилища на устройстве. И человек, и его ИИ-агент управляют одним экземпляром плеера и видят одну медиатеку.

## Сборка на компьютере

1. Установите Rust, Node.js с npm и системные зависимости для своей ОС по [инструкции Tauri 2](https://v2.tauri.app/start/prerequisites/).
2. Установите библиотеку воспроизведения **libmpv** и утилиту **ffprobe** из FFmpeg. На macOS с Homebrew достаточно `brew install mpv ffmpeg`. На Debian/Ubuntu установите `libmpv2` и `ffmpeg`. На Windows 10 (1803 и новее) или Windows 11 добавьте каталоги с `ffprobe.exe`, `libmpv-2.dll` (или `mpv-2.dll`) и её зависимостями в `PATH`. Разрядность libmpv должна совпадать с разрядностью FEOMS. Нужна сборка ffprobe с протоколом чтения `fd` или `handle`. Список выводит `ffprobe -protocols`.
3. В корне проекта выполните `npm ci`, затем `npm run dev`. Для сборки настольного приложения используйте `npm run build`. Для сборки только пакета macOS — `npm run build -- --bundles app`. Библиотека и утилита из шага 2 нужны также на машине, где будет запущен готовый плеер.
На компьютере также можно открыть обычную локальную папку и обновлять её индекс. Существующий локальный индекс продолжает работать.

## Музыка из Google Drive

Откройте Google Drive в плеере и подключите аккаунт. FEOMS создаёт (или переиспользует) выделенную папку **`FEOMS`** в корне Google Drive с правами чтения и записи (`https://www.googleapis.com/auth/drive`), а также позволяет выбрать любую другую папку для чтения. На компьютере оригиналы треков можно загружать прямо из FEOMS (кнопка «Добавить треки» или команда `drive_upload`), а на телефонах — добавлять их в папку `FEOMS` через Google Drive или с компьютера (прямой выбор локальных файлов для загрузки на Android/iOS пока не поддерживается); приложение найдёт и те, и другие.

FEOMS сохраняет исходные байты музыкальных файлов в постоянный локальный кеш в приватном каталоге приложения и запускает **фоновый процесс синхронизации**: приложение отслеживает расхождения с Google Drive (через Drive Changes API), докачивает только новые или изменённые треки, переиспользует неизменённые файлы без повторной загрузки и удаляет устаревшие поколения после атомарной публикации нового индекса. Воспроизведение неизменённого трека не прерывается при фоновом обновлении кеша. На телефонах фоновая сверка выполняется при запуске и возврате приложения на экран (полноценная синхронизация в полностью свёрнутом состоянии ОС требует отдельного нативного планировщика `BGAppRefreshTask` / `WorkManager`). После кеширования коллекция доступна без сети и без входа в Google. Отключение аккаунта сохраняет локальный кеш.

Идентификаторы треков учитывают аккаунт и ID файла Drive, поэтому одинаковые имена и переименования поддерживаются. При синхронизации FEOMS проверяет размер и доступную контрольную сумму или ревизию. Новая версия медиатеки становится активной после скачивания и построения индекса. При ошибке можно продолжать слушать предыдущую коллекцию. [Google Drive API v3](https://developers.google.com/workspace/drive/api/guides/manage-downloads)

### Однократная настройка Google Cloud для своей сборки

В проекте Google Cloud включите **Google Drive API**, настройте OAuth consent screen, добавьте тестовые аккаунты для режима Testing и зарегистрируйте клиент каждого используемого типа. Для чтения и записи в выделенную папку FEOMS запрашивает `https://www.googleapis.com/auth/drive`. Это restricted scope; в режиме Testing для личного использования (до 100 тестовых пользователей) настройка бесплатна и не требует привязки биллинга (refresh-токен действует 7 дней). Для публичного распространения применяются требования Google к проверке приложения. [Области доступа Google Drive](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)

| Платформа | Привязка OAuth-клиента к FEOMS |
| --- | --- |
| Desktop | Создайте клиент **Desktop app**. Скачанный JSON с полем `installed` сохраните как `google-client.json` рядом с `agent.json` или задайте путь через `FEOMS_GOOGLE_CLIENT_CONFIG` при запуске. FEOMS открывает системный браузер, использует PKCE и принимает ответ на временном loopback-порту. |
| Android | Создайте клиент **Android** с пакетом `app.feoms.player` и SHA-1 сертификата, которым подписана сборка. Для debug и release могут потребоваться разные клиенты. После регистрации собирайте с `ORG_GRADLE_PROJECT_feomsGoogleDriveConfigured=true`. Google Play services запрашивает согласие и выдаёт доступ приложению по пакету и подписи. |
| iOS | Создайте клиент **iOS** с Bundle ID `app.feoms.player`. Укажите публичный client ID и его обратную URL-схему в `src-tauri/gen/apple/FEOMS.local.xcconfig` через `FEOMS_GOOGLE_IOS_CLIENT_ID` и `FEOMS_GOOGLE_IOS_REVERSED_CLIENT_ID`. Пересоберите приложение. |

Google выдаёт разрешение только после согласия владельца аккаунта. Долгоживущий токен desktop хранится в приватном файле `google-token.json` (`0600` на Unix) рядом с `google-client.json` и `agent.json`, на iOS используется Keychain, на Android — Google Play services. При переходе со старой сборки desktop (где токен хранился в Keychain) потребуется однократное повторное подключение Google Drive с `google-client.json`; уже скачанный офлайн-кеш при этом остаётся доступен для воспроизведения. Агент приложения получает отдельный токен для локальных команд FEOMS. [Google OAuth для установленных приложений](https://developers.google.com/identity/protocols/oauth2/native-app) · [Авторизация на Android](https://developer.android.com/identity/authorization)

### Сборка на телефоны

Установите мобильные SDK по инструкции Tauri и выполните `npm ci` в корне репозитория. Нативные проекты уже находятся в `src-tauri/gen/`.

- **Android** — JDK 21, Android SDK/NDK, Android 8.0 (API 26) и новее. Для debug APK на arm64 выполните `npm run tauri -- android build --debug --apk --target aarch64 --ci`. Для входа в Google нужны Google Play services.
- **iOS** — Xcode на macOS. Сборка для симулятора не требует пользовательского согласия Google. Для прямой сборки симулятора из корня проекта выполните `FEOMS_DIRECT_BUILD=1 xcodebuild -project src-tauri/gen/apple/feoms.xcodeproj -scheme feoms_iOS -configuration debug -sdk iphonesimulator -destination "generic/platform=iOS Simulator" build`. Для установки на физический iPhone настройте подпись приложения своей командой Apple.

## Форматы и качество звука

Плеер распознаёт файлы по содержимому. Для музыкального файла с несколькими аудиодорожками выбирается первая. На компьютере набор читаемых форматов определяется установленными сборками FFmpeg и libmpv. На мобильных платформах в приложение встроены декодеры Symphonia и аудиовыход через Rodio/CPAL; набор поддерживаемых кодеков зависит от движка. FEOMS не создаёт промежуточную копию в формате с потерями. Итоговая частота на выходе зависит также от ОС, устройства и подключения.

Параметры в медиатеке относятся к **исходному аудио**. Частота дискретизации измеряется в кГц, битрейт — в кбит/с. Для переменного битрейта значение может быть средним по треку. Плеер помечает знаком ≈ расчётный битрейт и средний битрейт MP3. На desktop, если в файле есть обложка и поток не сообщает битрейт, плеер рассчитывает его по объёму аудиопакетов и длительности записи. Плеер также показывает кодек, длительность, число каналов и доступную разрядность. Неизвестные параметры остаются без числового значения.

## Управление из агента

MCP даёт доступ к тому же плееру и медиатеке, что и окно FEOMS. Агент может читать параметры исходного аудио и состояние синхронизации, выбирать источник, управлять воспроизведением и выполнять доступные операции с Google Drive.

### Desktop через stdio

Добавьте `feoms-mcp` как локальный stdio-сервер в настройках MCP-клиента. В примере для macOS укажите абсолютный путь к своей сборке.

```json
{
  "mcpServers": {
    "feoms": {
      "command": "/absolute/path/to/FEOMS.app/Contents/MacOS/feoms-mcp"
    }
  }
}
```

На Linux и Windows укажите путь к `feoms-mcp` или `feoms-mcp.exe` из desktop-сборки. Список инструментов доступен сразу. Для команд и ресурсов откройте FEOMS. Адаптер перечитывает адрес и токен перед каждой командой, поэтому переживает перезапуск плеера. На macOS и Linux для отдельного профиля можно задать абсолютный путь в `FEOMS_DATA_DIR`.

Для подключения Google Drive, скачивания и загрузки коллекции настройте тайм-аут инструментов в MCP-клиенте. Адаптер ждёт ответ до часа. Значение `FEOMS_MCP_TIMEOUT_SECS` меняет этот предел в секундах. Если ответ пропал во время выполнения команды, сначала проверьте состояние плеера или синхронизации.

### Streamable HTTP на компьютере и телефоне

Откройте в FEOMS «Подключить ИИ-агента», затем «Показать адрес и токен». Укажите показанный адрес MCP и заголовок `Authorization: Bearer <token>` в клиенте с поддержкой Streamable HTTP. Сервер слушает `127.0.0.1`, поэтому клиент должен работать на устройстве с запущенным FEOMS. После перезапуска FEOMS обновите адрес и токен. На мобильных устройствах держите плеер открытым.

HTTP поддерживает версии MCP `2025-11-25`, `2025-06-18` и `2025-03-26`. Клиент отправляет запросы на `/mcp` с `Content-Type: application/json` и `Accept: application/json, text/event-stream`. После инициализации современные клиенты передают согласованную версию в `MCP-Protocol-Version`. Сервер возвращает ответы JSON и принимает уведомления с пустым ответом `202`. Для desktop stdio также доступна версия `2024-11-05`.

### Инструменты и ресурсы

| Задача | Инструменты MCP |
| --- | --- |
| Плеер | `get_playback_state`, `play_track`, `pause_playback`, `resume_playback`, `stop_playback` |
| Медиатека | `get_library`, `get_library_revision`, `set_local_folder` (desktop), `refresh_library`, `is_mobile` |
| Google Drive | `get_drive_status`, `connect_google_drive`, `disconnect_google_drive`, `list_drive_folders`, `ensure_feoms_drive_folder`, `sync_drive`, `upload_tracks_to_drive` (desktop) |

`get_library` ищет по названию и исполнителю через `query`. Для продолжения передайте `next_offset` как `offset`. Размер страницы задаётся через `limit` от 1 до 200, по умолчанию 50. Возьмите `id` трека из этой выдачи для вызова `play_track`. Загрузка файлов принимает абсолютные пути на устройстве FEOMS и возвращает результат для каждого файла и возможную ошибку последующей синхронизации.

Ресурсы `feoms://state`, `feoms://library` и `feoms://drive/status` дают полные снимки в JSON.

### JSON API

Прежний JSON API по адресу `url` продолжает работать. На компьютере `agent.json` содержит `url`, `mcp_url` и временный `token`.

| ОС | Файл |
| --- | --- |
| macOS | `~/Library/Application Support/app.feoms.player/agent.json` |
| Linux | `$XDG_DATA_HOME/app.feoms.player/agent.json` (по умолчанию `~/.local/share/app.feoms.player/agent.json`) |
| Windows | `%LOCALAPPDATA%\app.feoms.player\agent.json` |

Отправьте JSON методом `POST` на значение поля `url` с заголовками `Authorization: Bearer <token>` и `Content-Type: application/json`. Перечитывайте файл подключения после перезапуска плеера. Пример чтения состояния на macOS с Python 3:

```python
import json
from pathlib import Path
from urllib.request import Request, urlopen

path = Path.home() / "Library/Application Support/app.feoms.player/agent.json"
connection = json.loads(path.read_text())
request = Request(connection["url"], data=b'{"op":"state"}', headers={
    "Authorization": "Bearer " + connection["token"],
    "Content-Type": "application/json",
})
with urlopen(request) as response:
    print(json.load(response))
```

| Команда | Результат |
| --- | --- |
| `{"op":"drive_status"}` | Готовность OAuth, подключение, `needs_reconnect`, активная папка, папка записи `FEOMS`, состояние фоновой синхронизации (`syncing`, `last_synced_at`, `last_sync_error`). |
| `{"op":"drive_connect"}` / `{"op":"drive_disconnect"}` | Запрос согласия через системный интерфейс / отключение аккаунта. |
| `{"op":"drive_ensure_folder"}` | Находит или создаёт выделенную папку `FEOMS` в корне Google Drive и синхронизирует её (если не выбрана локальная папка). |
| `{"op":"drive_upload","paths":["/abs/path/track.flac"]}` | Загружает локальные аудиофайлы (resumable upload) в выделенную папку `FEOMS` и обновляет локальный кеш. Возвращает отчёт по каждому файлу. |
| `{"op":"drive_folders","parent":"root"}` | Список дочерних папок с ID и именами. Для следующего уровня передайте ID папки в `parent`. |
| `{"op":"drive_sync","folder":"<folder_id>"}` | Синхронизировать выбранную папку с локальным кешем. Значение `null` синхронизирует активную папку (или создаёт/выбирает `FEOMS`, если папка ещё не выбрана). |
| `{"op":"set_folder","path":"/absolute/path/to/music"}` | На desktop выбирает локальную папку, индексирует её и возвращает медиатеку. |
| `{"op":"library"}` / `{"op":"refresh"}` | Читает сохранённую медиатеку / заново сканирует папку. Ответ содержит `folder`, `tracks` и число пропущенных файлов или недоступных записей `skipped`. |
| `{"op":"revision"}` | Номер версии индекса в текущем сеансе. |
| `{"op":"play","id":"…"}` | Играет трек из текущей медиатеки. Передайте `id` из ответа `library`. |
| `{"op":"pause"}` / `{"op":"resume"}` / `{"op":"stop"}` | Управляет воспроизведением и возвращает его состояние. |
| `{"op":"state"}` | Возвращает фазу, ID трека, позицию в секундах и возможную ошибку. |

## Архитектура

| Слой | Ответственность |
| --- | --- |
| **Presentation** — `ui/` и `src-tauri/src/presentation/` | Окно Tauri, системный диалог выбора папки и локальный HTTP API. Оба интерфейса вызывают один сервис приложения. |
| **Application** — `src-tauri/src/application/` | Команды, обновление медиатеки, согласование состояния и порты авторизации, Drive, локальной коллекции и воспроизведения. |
| **Domain** — `src-tauri/src/domain.rs` | Трек, параметры записи, медиатека и состояние воспроизведения. |
| **Infrastructure** — `src-tauri/src/infrastructure/` | Авторизация Google, Drive REST API, хранилище оригиналов и индекса, платформенные аудиоадаптеры. Нативная мобильная авторизация подключается через `src-tauri/plugins/drive-native/`. |

Адаптеры подключаются в `src-tauri/src/lib.rs`. Для проверки Rust-кода выполните `cargo test --manifest-path src-tauri/Cargo.toml`. Правила проекта собраны в [AGENTS.md](AGENTS.md).

## Лицензия

Автор FEOMS — Erik Gajiumarovi. Copyright © 2026 Erik Gajiumarovi.

Код FEOMS распространяется на условиях [GNU Affero General Public License v3.0](LICENSE), SPDX `AGPL-3.0-only`. Сторонние компоненты сохраняют свои лицензии.

При распространении производной работы условия AGPL распространяются на всю работу. Пользователям, взаимодействующим с изменённой версией по сети, нужно предоставить доступ к её соответствующему исходному коду. Для самостоятельных программ, взаимодействующих с FEOMS через API или MCP, применимость copyleft зависит от того, образуют ли они с FEOMS единую производную работу. [Текст лицензии](LICENSE) · [Разъяснения GNU](https://www.gnu.org/licenses/gpl-faq.html#MereAggregation)
