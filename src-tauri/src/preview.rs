use crate::{config::AppState, launcher};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// Browser preview exposes only read-only commands to the local UI server.
async fn dispatch(app: &AppHandle, command: &str) -> Value {
    let state = app.state::<AppState>();
    let result = match command {
        "get_init_data" => launcher::get_init_data(state),
        "get_config" => launcher::get_config(state),
        "get_saved_data" => launcher::get_saved_data(state),
        "get_launcher_settings" => launcher::get_launcher_settings(state),
        "get_profiles" => launcher::get_profiles(state),
        "get_launch_method" => launcher::get_launch_method(state),
        "get_read_news_ids" => launcher::get_read_news_ids(state),
        "is_gta_running" => launcher::is_gta_running(Some(false)).await,
        "get_moonloader_scripts" => launcher::get_moonloader_scripts(state),
        "get_wallpapers" => launcher::get_wallpapers(),
        "get_system_fonts" => launcher::get_system_fonts(),
        "get_servers" => launcher::get_servers(app.clone(), state).await,
        "get_servers_and_news" => launcher::get_servers_and_news(app.clone(), state).await,
        _ => return json!({"success": false, "message": "Команда недоступна в браузере"}),
    };
    result.unwrap_or_else(|message| json!({"success": false, "message": message}))
}

pub fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:8766").await {
            Ok(listener) => listener,
            Err(error) => {
                log::warn!("Browser preview unavailable: {error}");
                return;
            }
        };
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let app = app.clone();
            tokio::spawn(async move {
                let mut buffer = [0u8; 8192];
                let Ok(Ok(size)) = tokio::time::timeout(
                    std::time::Duration::from_secs(3), stream.read(&mut buffer)
                ).await else { return };
                let request = String::from_utf8_lossy(&buffer[..size]);
                let mut lines = request.lines();
                let first = lines.next().unwrap_or_default();
                let origin = lines.find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("origin").then_some(value.trim())
                });
                if origin != Some("http://127.0.0.1:8765") { return; }
                let command = first.strip_prefix("GET /api/").and_then(|s| s.strip_suffix(" HTTP/1.1"));
                let body = match command {
                    Some(command) if command.bytes().all(|c| c.is_ascii_lowercase() || c == b'_') =>
                        dispatch(&app, command).await.to_string(),
                    _ => json!({"success": false, "message": "Invalid request"}).to_string(),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: http://127.0.0.1:8765\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
}
