#[cfg(desktop)]
use std::path::Path;
use tauri::Manager;
use tauri_plugin_clipboard_manager::ClipboardExt;

const INTRO: &str = "Подключись к открытому FEOMS на этом устройстве через MCP. Если подключение уже настроено, используй его.";
const VERIFY: &str =
    "Проверь подключение через `tools/list` и вызови `get_playback_state` через `tools/call`. Кратко сообщи состояние плеера.";

fn http_steps() -> String {
    format!(
        "Отправляй JSON-RPC 2.0 запросы POST на адрес MCP с заголовками `Content-Type: application/json`, `Accept: application/json, text/event-stream` и `Authorization: Bearer <token>`. Начни с `initialize` и передай `protocolVersion` со значением `{}`, пустой объект `capabilities` и `clientInfo` с `name` и `version`. Затем отправь уведомление `notifications/initialized`. После инициализации передавай согласованную версию в заголовке `MCP-Protocol-Version`.",
        super::mcp::LATEST
    )
}

#[tauri::command]
pub async fn copy_agent_setup(app: tauri::AppHandle) -> Result<(), String> {
    let data_dir = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    let connection = super::discovery::read(&data_dir)
        .map_err(|_| "Подключение FEOMS пока недоступно.".to_string())?;
    #[cfg(desktop)]
    let result = {
        if connection.mcp_url.is_none() {
            return Err("Адрес MCP пока недоступен.".into());
        }
        let helper = std::env::current_exe().ok().map(|exe| {
            let name = if cfg!(windows) {
                "feoms-mcp.exe"
            } else {
                "feoms-mcp"
            };
            exe.with_file_name(name)
        });
        let prompt = desktop_prompt(&data_dir, helper.as_deref().filter(|path| path.is_file()))?;
        app.clipboard().write_text(prompt)
    };
    #[cfg(mobile)]
    let result = {
        let prompt = mobile_prompt(
            connection
                .mcp_url
                .as_deref()
                .ok_or("Адрес MCP пока недоступен.")?,
            &connection.token,
        );
        app.clipboard().write_secret(prompt)
    };
    result.map_err(|_| "Системный буфер обмена недоступен.".to_string())
}

#[cfg(desktop)]
fn desktop_prompt(data_dir: &Path, helper: Option<&Path>) -> Result<String, String> {
    use serde_json::json;

    let data_dir_text = data_dir
        .to_str()
        .ok_or("Путь к профилю FEOMS содержит неподдерживаемые символы.")?;
    let mut prompt = format!("{INTRO}\n\n");
    if let Some(command) = helper.and_then(Path::to_str) {
        let mut server = json!({ "command": command });
        if !cfg!(windows) {
            server["env"] = json!({ "FEOMS_DATA_DIR": data_dir_text });
        }
        let config = serde_json::to_string_pretty(&json!({ "mcpServers": { "feoms": server } }))
            .map_err(|e| e.to_string())?;
        prompt.push_str(&format!(
            "Если нужно, сам добавь сервер `feoms` через настройки MCP твоего клиента. Используй транспорт stdio и эту конфигурацию.\n\n```json\n{config}\n```\n\n"
        ));
    }
    let discovery = data_dir.join("agent.json");
    let http = http_steps();
    prompt.push_str(&format!(
        "Если stdio недоступен или подключение нельзя добавить в текущую сессию, используй локальный HTTP из этой же сессии. Прочитай файл `{}` на этом устройстве. Возьми из него `mcp_url` и `token`. Используй токен только в заголовке запроса к FEOMS и не выводи его в чат.\n\n{http}\n\n{VERIFY}",
        discovery.display()
    ));
    Ok(prompt)
}

#[cfg(mobile)]
fn mobile_prompt(url: &str, token: &str) -> String {
    let http = http_steps();
    format!(
        "{INTRO}\n\nОставь FEOMS открытым и подключись по Streamable HTTP.\n\nАдрес MCP `{url}`\nЗаголовок `Authorization: Bearer {token}`\n\nИспользуй токен только для локальных запросов к FEOMS и не выводи его в ответе.\n\n{http}\n\n{VERIFY}"
    )
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;

    #[test]
    fn setup_uses_the_packaged_helper_and_falls_back_to_local_discovery() {
        let profile = Path::new("/profile/FEOMS Data");
        let helper = Path::new("/Applications/FEOMS Player/feoms-mcp");
        let prompt = desktop_prompt(profile, Some(helper)).unwrap();
        let config = prompt
            .split("```json\n")
            .nth(1)
            .unwrap()
            .split("\n```")
            .next()
            .unwrap();
        let config: serde_json::Value = serde_json::from_str(config).unwrap();
        assert_eq!(
            config["mcpServers"]["feoms"]["command"],
            helper.to_str().unwrap()
        );
        if !cfg!(windows) {
            assert_eq!(
                config["mcpServers"]["feoms"]["env"]["FEOMS_DATA_DIR"],
                profile.to_str().unwrap()
            );
        }
        assert!(prompt.contains(&profile.join("agent.json").display().to_string()));
        assert!(prompt.contains("get_playback_state"));

        let direct = desktop_prompt(profile, None).unwrap();
        assert!(!direct.contains("mcpServers"));
        assert!(direct.contains("mcp_url"));
        assert!(direct.contains("notifications/initialized"));
    }
}
