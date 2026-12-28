use crate::config::{AppState, LauncherConfig};
use crate::util;
use std::fs;
use std::path::{Path, PathBuf};
use tauri::{Emitter, Manager, State};

// ==================== Config Commands ====================

#[tauri::command(async)]
pub fn get_config(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    get_config_impl(&state)
}

/// Тело get_config без Tauri-обёртки `State` — чтобы регрессионный тест
/// (`get_config_does_not_deadlock`) мог вызвать его напрямую.
fn get_config_impl(state: &AppState) -> Result<serde_json::Value, String> {
    // Копируем всё нужное и РАСТЕМ гвард: detect_launcher_version внутри
    // снова лочит config, а std Mutex не реентерабелен. Раньше (b052dfd)
    // гвард жил до конца функции — получался самодедлок, и из-за него
    // висла кнопка «Играть» (её префлайт — единственный вызов get_config),
    // а все конфиг-команды умирали до рестарта.
    let (launcher_path, game_path, last_nickname, last_server, launch_params) = {
        let cfg = util::lock_config(state)?;
        (
            cfg.launcher_path.clone(),
            cfg.game_path.clone(),
            cfg.last_nickname.clone(),
            cfg.last_server,
            cfg.launch_params.clone(),
        )
    };
    // Достаточно папки игры: лаунчер Air не обязателен — при нативном запуске
    // он не используется, а при Air его отсутствие покажет кнопка «Установить».
    let paths_ok = !game_path.is_empty()
        && std::path::Path::new(&game_path).exists();
    // Гвард уже отпущен — вложенный lock() внутри безопасен.
    let launcher_version = detect_launcher_version(state);
    Ok(serde_json::json!({
        "launcher_path": launcher_path,
        "game_path": game_path,
        "last_nickname": last_nickname,
        "last_server": last_server,
        "launch_params": launch_params,
        "paths_configured": paths_ok,
        // Реальная версия из папки игры (как get_launcher_version), а не
        // константа "v8"
        "launcher_version": launcher_version
    }))
}

#[tauri::command]
pub fn get_saved_data(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    // Достаточно папки игры: лаунчер Air не обязателен — при нативном запуске
    // он не используется, а при Air его отсутствие покажет кнопка «Установить».
    let paths_ok = !cfg.game_path.is_empty();
    Ok(serde_json::json!({
        "success": true,
        "nickname": cfg.last_nickname,
        "server": cfg.last_server,
        "game_path": cfg.game_path,
        "paths_configured": paths_ok
    }))
}

#[tauri::command]
pub fn get_init_data(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    // Достаточно папки игры (см. get_saved_data)
    let paths_ok = !cfg.game_path.is_empty();
    Ok(serde_json::json!({
        "success": true,
        "saved": {
            "success": true,
            "nickname": cfg.last_nickname,
            "server": cfg.last_server,
            "game_path": cfg.game_path,
            "paths_configured": paths_ok
        }
    }))
}

#[tauri::command(async)]
pub fn update_nickname(state: State<'_, AppState>, nickname: String) -> Result<serde_json::Value, String> {
    util::update_config(&state, |cfg| {
        cfg.last_nickname = nickname;
        Ok(())
    })
}

#[tauri::command(async)]
pub fn update_server(state: State<'_, AppState>, server_number: u32) -> Result<serde_json::Value, String> {
    util::update_config(&state, |cfg| {
        cfg.last_server = server_number;
        Ok(())
    })
}

// ==================== IPC-граница фронт ↔ бэк ====================
//
// Фронт (и легаси-версия на Python) говорит в `snake_case`, а структуры
// конфига помечены `#[serde(rename_all = "camelCase")]`. Без конвертации:
//   * `update_launch_params` падал с «missing field `textureMode`» —
//     параметры запуска не сохранялись вообще;
//   * `save_launcher_settings` молча обнулял поля (неизвестные ключи
//     serde игнорирует) — например, выбранные обои не переживали рестарт.
const IPC_KEY_PAIRS: &[(&str, &str)] = &[
    ("texture_mode", "textureMode"),
    ("color_depth_16", "colorDepth16"),
    ("allow_hdr", "allowHdr"),
    ("enable_grass", "enableGrass"),
    ("auth_cef_enable", "authCefEnable"),
    ("window_mode", "windowMode"),
    ("enable_new_grass", "enableNewGrass"),
    ("old_window", "oldWindow"),
    ("use_d3dx9_43", "useD3dx943"),
    ("show_dialog_ids", "showDialogIds"),
    ("modern_scale", "modernScale"),
    ("trees_new", "treesNew"),
    ("bg_image", "bgImage"),
    ("window_title", "windowTitle"),
    ("window_size", "windowSize"),
    ("window_frame", "windowFrame"),
    ("layout_order", "layoutOrder"),
];

fn map_ipc_keys(value: serde_json::Value, to_camel: bool) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.into_iter()
                .map(|(key, val)| {
                    let renamed = IPC_KEY_PAIRS
                        .iter()
                        .find(|(snake, camel)| if to_camel { *snake == key.as_str() } else { *camel == key.as_str() })
                        .map(|(snake, camel)| if to_camel { (*camel).to_string() } else { (*snake).to_string() })
                        .unwrap_or(key);
                    (renamed, map_ipc_keys(val, to_camel))
                })
                .collect(),
        ),
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(|v| map_ipc_keys(v, to_camel)).collect())
        }
        other => other,
    }
}

/// Ключи из фронта (snake_case) → в формат структур конфига (camelCase).
fn ipc_keys_to_camel(value: serde_json::Value) -> serde_json::Value {
    map_ipc_keys(value, true)
}

/// Ключи из структур конфига (camelCase) → в формат фронта (snake_case).
fn ipc_keys_to_snake(value: serde_json::Value) -> serde_json::Value {
    map_ipc_keys(value, false)
}

#[tauri::command(async)]
pub fn update_launch_params(state: State<'_, AppState>, params: serde_json::Value) -> Result<serde_json::Value, String> {
    util::update_config(&state, |cfg| {
        cfg.launch_params =
            serde_json::from_value(ipc_keys_to_camel(params)).map_err(|e| e.to_string())?;
        Ok(())
    })
}

#[tauri::command(async)]
pub fn read_launch_params(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let value = serde_json::to_value(&cfg.launch_params).map_err(|e| e.to_string())?;
    Ok(ipc_keys_to_snake(value))
}

/// Способ запуска: "native" (напрямую gta_sa.exe) или "air" (через Air-лаунчер).
#[tauri::command]
pub fn get_launch_method(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    Ok(serde_json::json!({"success": true, "method": cfg.launch_method}))
}

#[tauri::command]
pub fn set_launch_method(state: State<'_, AppState>, method: String) -> Result<serde_json::Value, String> {
    if method != "native" && method != "air" {
        return Ok(serde_json::json!({"success": false, "message": format!("Неизвестный способ запуска: {method}")}));
    }
    util::update_config(&state, |cfg| {
        cfg.launch_method = method.clone();
        Ok(())
    })
}

// ==================== Game Path Commands ====================

/// Ищет exe лаунчера в папке по ресурсу версии (не по имени файла):
/// подойдёт любой exe, у которого ProductName/OriginalFilename указывает
/// на лаунчер Arizona. Если их несколько — возвращает самый новый.
fn find_launcher_exe(folder: &std::path::Path) -> Option<(PathBuf, u32)> {
    let entries = std::fs::read_dir(folder).ok()?;
    let mut best: Option<(PathBuf, u32)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_exe = path
            .extension()
            .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        if !is_exe || !util::is_arizona_launcher(&path) {
            continue;
        }
        let major = util::exe_major_version(&path);
        if best.as_ref().map(|(_, m)| major > *m).unwrap_or(true) {
            best = Some((path, major));
        }
    }
    best
}

/// Мажорная версия лаунчера → "v6" / "v7" / "v8" (неизвестное и новее 8 → "v8").
fn major_to_version(major: u32) -> &'static str {
    match major {
        6 => "v6",
        7 => "v7",
        _ => "v8",
    }
}

/// gta_sa.exe в папке: сам корень либо bin\arizona (раскладки старого лаунчера и нашей установки).
fn find_gta_in(dir: &Path) -> Option<PathBuf> {
    let gta = dir.join("gta_sa.exe");
    if gta.is_file() {
        return Some(gta);
    }
    let gta = dir.join("bin").join("arizona").join("gta_sa.exe");
    if gta.is_file() {
        return Some(gta);
    }
    None
}

/// Папки установок из реестра: ключи Uninstall, у которых «Arizona» в имени
/// ключа или DisplayName, берём InstallLocation.
fn registry_install_locations() -> Vec<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let mut out = Vec::new();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for base in [
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ] {
            let Ok(item) = RegKey::predef(hive).open_subkey(base) else {
                continue;
            };
            for key in item.enum_keys().filter_map(|k| k.ok()) {
                let sub = key.to_lowercase();
                if !sub.contains("arizona") {
                    // В имени ключа Arizona нет — проверяем DisplayName
                    let Ok(k) = item.open_subkey(&key) else { continue };
                    let display: String = k
                        .get_value::<String, _>("DisplayName")
                        .unwrap_or_default()
                        .to_lowercase();
                    if !display.contains("arizona") {
                        continue;
                    }
                    if let Ok(loc) = k.get_value::<String, _>("InstallLocation") {
                        if !loc.trim().is_empty() {
                            out.push(PathBuf::from(loc.trim()));
                        }
                    }
                    continue;
                }
                let Ok(k) = item.open_subkey(&key) else { continue };
                if let Ok(loc) = k.get_value::<String, _>("InstallLocation") {
                    if !loc.trim().is_empty() {
                        out.push(PathBuf::from(loc.trim()));
                    }
                }
            }
        }
    }
    out
}

/// Корневые папки дисков A..Z.
fn drive_roots() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .filter_map(|c| {
            let root = PathBuf::from(format!("{}:\\", c as char));
            root.is_dir().then_some(root)
        })
        .collect()
}

/// Ограниченный обход каталогов: сначала проверяем папки с игровыми именами,
/// затем типичные папки-родители. Не переходим по ссылкам и точкам подключения.
fn scan_game_roots(roots: Vec<PathBuf>, deadline: std::time::Instant) -> Option<PathBuf> {
    use std::collections::VecDeque;
    fn game_name(name: &str) -> bool {
        let n = name.to_lowercase();
        ["arizona", "аризона", "samp", "sa-mp", "gta", "grand theft auto"].iter().any(|key| n.contains(key))
    }
    fn container_name(name: &str) -> bool {
        let n = name.to_lowercase();
        ["games", "game", "игры", "игра", "program files", "rockstar"].iter().any(|key| n.contains(key))
    }
    let mut queue = VecDeque::new();
    for root in roots {
        if std::time::Instant::now() >= deadline { return None; }
        if let Some(game) = find_gta_in(&root) { return Some(game); }
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                if std::time::Instant::now() >= deadline { return None; }
                let Ok(kind) = entry.file_type() else { continue };
                if !kind.is_dir() || kind.is_symlink() { continue; }
                let name = entry.file_name().to_string_lossy().into_owned();
                if game_name(&name) { queue.push_front((entry.path(), 0, true)); }
                else if container_name(&name) { queue.push_back((entry.path(), 0, false)); }
            }
        }
    }
    let mut visited = 0;
    while let Some((dir, depth, relevant)) = queue.pop_front() {
        if std::time::Instant::now() >= deadline || visited >= 2000 { break; }
        visited += 1;
        if let Some(game) = find_gta_in(&dir) { return Some(game); }
        if depth >= 3 { continue; }
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if std::time::Instant::now() >= deadline { return None; }
                let Ok(kind) = entry.file_type() else { continue };
                if !kind.is_dir() || kind.is_symlink() { continue; }
                let name = entry.file_name().to_string_lossy().into_owned();
                let matches = game_name(&name);
                if relevant || matches || container_name(&name) {
                    queue.push_back((entry.path(), depth + 1, relevant || matches));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod game_search_tests {
    use super::*;
    #[test]
    fn finds_supported_names_and_layouts() {
        for name in ["Arizona Games Launcher", "Аризона", "SAMP", "SA-MP", "GTA San Andreas", "Grand Theft Auto"] {
            for layout in ["gta_sa.exe", "bin/arizona/gta_sa.exe"] {
                let tmp = tempfile::tempdir().unwrap();
                let game = tmp.path().join(name).join(layout);
                fs::create_dir_all(game.parent().unwrap()).unwrap();
                fs::write(&game, b"").unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                assert_eq!(scan_game_roots(vec![tmp.path().into()], deadline), Some(game), "{name}: {layout}");
            }
        }
    }

    #[test]
    fn expired_deadline_stops_search() {
        let tmp = tempfile::tempdir().unwrap();
        let game = tmp.path().join("GTA").join("gta_sa.exe");
        fs::create_dir_all(game.parent().unwrap()).unwrap();
        fs::write(&game, b"").unwrap();
        assert!(scan_game_roots(vec![tmp.path().into()], std::time::Instant::now()).is_none());
    }

    #[test]
    fn directory_named_exe_is_not_a_game() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("GTA").join("gta_sa.exe")).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        assert!(scan_game_roots(vec![tmp.path().into()], deadline).is_none());
    }
    #[test]
    fn finds_game_in_named_folders_and_ignores_unrelated_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let hidden = tmp.path().join("Other").join("gta_sa.exe");
        fs::create_dir_all(hidden.parent().unwrap()).unwrap();
        fs::write(&hidden, b"").unwrap();
        let deadline = || std::time::Instant::now() + std::time::Duration::from_secs(2);
        assert!(scan_game_roots(vec![tmp.path().into()], deadline()).is_none());
        let game = tmp.path().join("Games").join("SAMP").join("Arizona").join("gta_sa.exe");
        fs::create_dir_all(game.parent().unwrap()).unwrap();
        fs::write(&game, b"").unwrap();
        assert_eq!(scan_game_roots(vec![tmp.path().into()], deadline()), Some(game));
    }
}

/// Ищет gta_sa.exe (старый лаунчер → реестр → корни дисков) без касания конфига,
/// чтобы гонять в блокирующем потоке. Возвращает (gta_sa.exe, launcher-клиент).
fn auto_detect_game_find() -> Option<(PathBuf, Option<PathBuf>)> {
    let home = dirs::home_dir().unwrap_or_default();
    let game_subpath = std::path::PathBuf::from("bin").join("arizona");

    let base_candidates: Vec<PathBuf> = vec![
        home.join("AppData").join("Local").join("Programs").join("Arizona Games Launcher"),
        PathBuf::from("C:/Program Files/Arizona Games Launcher"),
        PathBuf::from("C:/Program Files (x86)/Arizona Games Launcher"),
    ];

    for base in &base_candidates {
        let game_dir = base.join(&game_subpath);
        if let Some(gta) = find_gta_in(&game_dir) {
            return Some((gta.clone(), find_launcher_exe(&game_dir).map(|(p, _)| p)));
        }
    }

    // Реестр: ключи Uninstall со словом Arizona → InstallLocation
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for base in registry_install_locations() {
        // InstallLocation может указывать до корня установки либо сразу до клиента
        for dir in [base.join(&game_subpath), base] {
            if let Some(gta) = find_gta_in(&dir) {
                let dir = gta.parent().unwrap().to_path_buf();
                return Some((gta, find_launcher_exe(&dir).map(|(p, _)| p)));
            }
            if std::time::Instant::now() > deadline {
                return None;
            }
        }
    }

    // Корни дисков: G:\Arizona Games Launcher\... (у других игроков игра может лежать где угодно)
    if let Some(gta) = scan_game_roots(drive_roots(), deadline) {
        let dir = gta.parent().unwrap().to_path_buf();
        return Some((gta, find_launcher_exe(&dir).map(|(p, _)| p)));
    }
    None
}

#[tauri::command]
pub async fn auto_detect_paths(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    // Реестр и корни дисков — IO в блокирующем потоке, UI не морозим
    let found = tauri::async_runtime::spawn_blocking(auto_detect_game_find)
        .await
        .map_err(|e| format!("не удалось запустить поток поиска: {e}"))?;

    if let Some((game, launcher)) = &found {
        util::update_config(&state, |cfg| {
            cfg.game_path = game.to_string_lossy().to_string();
            if let Some(l) = launcher {
                cfg.launcher_path = l.to_string_lossy().to_string();
            }
            Ok(())
        })?;
        state.save_config()?;
    }

    let cfg = util::lock_config(&state)?;
    Ok(serde_json::json!({
        "success": found.is_some(),
        "message": if found.is_some() { "Found" } else { "Not found" },
        "game_path": cfg.game_path,
        "launcher_path": cfg.launcher_path
    }))
}

/// Ручная установка путей (легаси-команда, фронт её не зовёт). Те же ворота,
/// что у select_game_path/auto_detect: game должен существовать как gta_sa.exe,
/// лаунчер — по ресурсу версии (util::is_arizona_launcher, как в find_launcher_exe).
#[tauri::command(async)]
pub fn set_game_paths(state: State<'_, AppState>, game: String, launcher: String) -> Result<serde_json::Value, String> {
    let game_exe = std::path::Path::new(&game);
    let is_game_exe = game_exe
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("gta_sa.exe"))
        .unwrap_or(false);
    if !is_game_exe || !game_exe.is_file() {
        return util::fail_message("Путь к игре должен указывать на существующий gta_sa.exe");
    }
    if !launcher.is_empty() {
        let launcher_exe = std::path::Path::new(&launcher);
        if !launcher_exe.is_file() || !util::is_arizona_launcher(launcher_exe) {
            return util::fail_message("Путь к лаунчеру должен указывать на exe лаунчера Arizona (проверка по ресурсу версии)");
        }
    }
    util::update_config(&state, |cfg| {
        cfg.game_path = game;
        cfg.launcher_path = launcher;
        Ok(())
    })?;
    Ok(serde_json::json!({"success": true, "message": "Paths set"}))
}

/// Нативный диалог выбора папки игры: проверяем gta_sa.exe, сохраняем пути,
/// возвращаем {success, message, folder, install_info} — как Python.
#[tauri::command]
pub async fn select_game_path(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;

    let picked = app
        .dialog()
        .file()
        .set_title("Выберите папку с игрой (где находится gta_sa.exe)")
        .blocking_pick_folder();

    let Some(picked) = picked else {
        return util::fail_message("Папка не выбрана");
    };
    let folder = match picked {
        tauri_plugin_dialog::FilePath::Path(p) => p,
        tauri_plugin_dialog::FilePath::Url(u) => u
            .to_file_path()
            .map_err(|_| "Некорректный путь".to_string())?,
    };
    let folder_str = folder.to_string_lossy().to_string();

    let game_exe = folder.join("gta_sa.exe");
    let has_game = match game_exe.metadata() {
        Ok(meta) => meta.is_file(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("Проверка {}: {e}", game_exe.display())),
    };
    if !has_game {
        // Папка без игры: маркер для фронта — подтверждение и установка сюда.
        // Запоминаем выбор: install_game_to_folder примет только папку,
        // реально выбранную пользователем в этом нативном диалоге.
        if let Ok(mut picked) = state.last_picked_empty_folder.lock() {
            *picked = Some(canonicalize_norm(&folder).unwrap_or_else(|_| folder.clone()));
        }
        return Ok(serde_json::json!({
            "success": false,
            "code": "EMPTY_FOLDER",
            "folder": folder_str,
            "message": "В выбранной папке нет gta_sa.exe"
        }));
    }

    // Сохраняем пути: лаунчер ищем по ресурсу версии среди всех exe папки
    let launcher_exe = find_launcher_exe(&folder)
        .map(|(p, _)| p.to_string_lossy().to_string())
        .unwrap_or_default();
    {
        let mut cfg = util::lock_config(&state)?;
        let mut next = cfg.clone();
        next.game_path = game_exe.to_string_lossy().to_string();
        next.launcher_path = launcher_exe;
        state.write_config(&next).map_err(|error| {
            log::error!("select_game_path: {error}");
            error
        })?;
        *cfg = next;
    }

    let install_info = get_install_action(state, folder_str.clone())?;
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Путь установлен: {}", folder_str),
        "folder": folder_str,
        "install_info": install_info
    }))
}

// ==================== Game Launch ====================

/// Python `get_launcher_version`: v8 > v7 > v6 среди exe в папке игры
/// (по ресурсу версии, не по имени файла), иначе v8.
fn detect_launcher_version(state: &AppState) -> String {
    let Some(game_dir) = util::game_dir(state) else {
        return "v8".to_string();
    };
    let plugins_dir = game_dir.join("preloading_plugins");
    let has_plugins = std::fs::read_dir(&plugins_dir)
        .map(|mut rd| rd.next().is_some())
        .unwrap_or(false);
    if has_plugins {
        if let Some((_, major)) = find_launcher_exe(&game_dir) {
            return major_to_version(major).to_string();
        }
    }
    "v8".to_string()
}

/// Python `kill_all_launchers`: убивает точные имена exe (не substring — чтобы не убить себя).
fn kill_all_launchers() {
    const LAUNCHER_EXES: [&str; 3] = [
        "arizonalauncher6_byair.exe",
        "arizonalauncher7.0_byair.exe",
        "arizonalauncher8.0_byair.exe",
    ];
    let my_pid = std::process::id();
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let mut killed = 0u32;
    let mut denied = 0u32;
    for (pid, proc) in sys.processes() {
        if pid.as_u32() == my_pid {
            continue;
        }
        let name = proc
            .name()
            .to_string_lossy()
            .to_lowercase();
        if LAUNCHER_EXES.contains(&name.as_str()) {
            if proc.kill() {
                killed += 1;
            } else {
                denied += 1;
                log::warn!("kill_all_launchers: AccessDenied pid={} name={}", pid, name);
            }
        }
    }
    if denied > 0 {
        log::warn!("kill_all_launchers: {} процессов не удалось убить (нет прав)", denied);
    }
    log::info!("kill_all_launchers: killed={}, denied={}", killed, denied);
    std::thread::sleep(std::time::Duration::from_secs(1));
}

/// Python: санитайзер ника — убрать control-символы, обрезать до 20.
fn sanitize_nickname(nick: &str) -> String {
    let stripped: String = nick
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    stripped.chars().take(20).collect()
}

/// Python: валидация CDN, формат `\d+,\d+,\d+`, иначе fallback "1,1,1".
fn validate_cdn(raw: &str) -> String {
    let re = match regex::Regex::new(r"^\d+,\d+,\d+$") {
        Ok(r) => r,
        Err(_) => return "1,1,1".to_string(),
    };
    if re.is_match(raw) {
        raw.to_string()
    } else {
        log::warn!("launch_game: некорректный CDN '{}', использую '1,1,1'", raw);
        "1,1,1".to_string()
    }
}

// ==================== Авто-CDN (как в оригинальном лаунчере) ====================
//
// Пары зеркал [main, reserve] по трём группам; живость — GET <зеркало>/ping.json
// с валидацией hash (handoff/original-launcher/02 §«Пинг зеркал»). Индексы уходят
// в игру флагом `-cdn i,i,i`: 0 = main, 1 = reserve.

const PING_HASH: &str = "5aa4731d5d84e09e2f7e7141e560104f";
const CDN_AUTO_GROUPS: [&[&str]; 3] = [
    // [контент]: main, reserve
    &["https://cdn.azresources.cloud", "https://resources.azgames-cdn.ru"],
    // [звук]
    &["https://cdn.azsounds.net", "https://azgamesound-cdn.ru"],
    // [серверное API]
    &["https://server-api.arizona.games", "https://server-api.azgames-cdn.ru"],
];
const CDN_AUTO_TTL: std::time::Duration = std::time::Duration::from_secs(600); // 10 мин

/// Живость зеркала: ping.json отвечает 200 и содержит наш hash.
/// В ответе ~220 КБ болтовни (plug_text) — читаем целиком, лимит по таймауту.
async fn ping_mirror(base: &str) -> bool {
    let url = format!("{}/ping.json", base.trim_end_matches('/'));
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("ArizonaLauncher/2.0"),
    );
    let resp = match util::http_request(
        reqwest::Method::GET,
        &url,
        headers,
        std::time::Duration::from_secs(5),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return false,
    };
    if resp.status() != reqwest::StatusCode::OK {
        return false;
    }
    match resp.bytes().await {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("hash")
                    .and_then(|h| h.as_str())
                    .map(|h| h == PING_HASH)
            })
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// Выбор индекса группы: main жив → "0", иначе reserve жив → "1",
/// иначе "0" (фоллбэк оригинала —main, даже если пинг не прошёл).
fn pick_cdn_index(main_alive: bool, reserve_alive: bool) -> &'static str {
    if main_alive {
        "0"
    } else if reserve_alive {
        "1"
    } else {
        "0"
    }
}

/// Актуальное значение авто-CDN: кэш 10 мин, иначе пингуем все 6 зеркал
/// параллельно (худший случай ~5 с). Кэш в AppState.cdn_auto_cache.
async fn resolve_cdn_auto(state: &State<'_, AppState>) -> String {
    if let Ok(cache) = state.cdn_auto_cache.lock() {
        if let Some(c) = cache.as_ref() {
            if c.ts.elapsed() < CDN_AUTO_TTL {
                return c.value.clone();
            }
        }
    }
    let g = CDN_AUTO_GROUPS;
    let (a0, a1, b0, b1, c0, c1) = tokio::join!(
        ping_mirror(g[0][0]),
        ping_mirror(g[0][1]),
        ping_mirror(g[1][0]),
        ping_mirror(g[1][1]),
        ping_mirror(g[2][0]),
        ping_mirror(g[2][1]),
    );
    let value = format!(
        "{},{},{}",
        pick_cdn_index(a0, a1),
        pick_cdn_index(b0, b1),
        pick_cdn_index(c0, c1)
    );
    log::info!(
        "resolve_cdn_auto: {} (cdn main/reserve: {}/{} sound: {}/{} api: {}/{})",
        value,
        a0, a1, b0, b1, c0, c1
    );
    if let Ok(mut cache) = state.cdn_auto_cache.lock() {
        *cache = Some(crate::config::CdnAutoCache {
            ts: std::time::Instant::now(),
            value: value.clone(),
        });
    }
    value
}

/// Включён ли авто-CDN в настройках (launcher_settings.extra.cdn_auto).
fn cdn_auto_enabled(state: &State<'_, AppState>) -> bool {
    state
        .config
        .lock()
        .ok()
        .and_then(|c| {
            c.launcher_settings
                .extra
                .get("cdn_auto")
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(false)
}

/// Ручная проверка зеркал из настроек (кнопка «Проверить» рядом с «Авто»).
#[tauri::command]
pub async fn get_cdn_auto(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let cdn = resolve_cdn_auto(&state).await;
    Ok(serde_json::json!({"success": true, "cdn": cdn}))
}

/// Паритет с оригиналом (03 §1, 04 §1): при запуске игры пишем ник и память
/// в HKCU\Software\SAMP — тот же ключ, который читает сам клиент SA-MP.
/// `cdn` не пишем: его DWORD-семантика в разборе лаунчера «не проверена».
fn write_samp_registry(nickname: &str, mem_mb: u32) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey("Software\\SAMP") else {
        log::warn!("write_samp_registry: не удалось открыть HKCU\\Software\\SAMP");
        return;
    };
    if let Err(e) = key.set_value("PlayerName", &nickname) {
        log::warn!("write_samp_registry: PlayerName: {e}");
    }
    if let Err(e) = key.set_value("mem", &mem_mb) {
        log::warn!("write_samp_registry: mem: {e}");
    }
}

/// Собирает аргументы запуска. База одинакова, хвост отличается
/// (03 §3 — так командную строку получает игра от Air-ретранслятора):
///   нативно:  ... -cdn <n,n,n> -arizona [доп. флаги]
///   через Air: ... -arizona [доп. флаги] -cdn <n,n,n>  (порядок легаси worteng)
fn build_launch_args(
    native: bool,
    is_v7plus: bool,
    srv_ip: &str,
    srv_port: &str,
    nick: &str,
    params: &crate::config::LaunchParams,
) -> Vec<String> {
    let cdn_value = validate_cdn(&params.cdn);
    let mut cmd: Vec<String> = vec![
        "-c".to_string(),
        "-h".to_string(),
        srv_ip.to_string(),
        "-p".to_string(),
        srv_port.to_string(),
        "-mem".to_string(),
        params.memory.to_string(),
        "-n".to_string(),
        nick.to_string(),
    ];
    if native {
        cmd.push("-cdn".to_string());
        cmd.push(cdn_value.clone());
    }
    cmd.push("-arizona".to_string());

    // Общие флаги для всех версий (v6/v7/v8)
    let common_flags: [(&bool, &str); 9] = [
        (&params.widescreen, "-widescreen"),
        (&params.texture_mode, "-t"),
        (&params.color_depth_16, "-16bpp"),
        (&params.allow_hdr, "-allow_hdr"),
        (&params.enable_grass, "-enable_grass"),
        (&params.ldo, "-ldo"),
        (&params.seasons, "-seasons"),
        (&params.auth_cef_enable, "-auth_cef_enable"),
        (&params.autologin, "-x"),
    ];
    for (flag_on, name) in &common_flags {
        if **flag_on {
            cmd.push(name.to_string());
        }
    }

    // Оконный режим: -window и -old_window взаимоисключающие
    if is_v7plus && params.old_window {
        cmd.push("-old_window".to_string());
    } else if params.window_mode {
        cmd.push("-window".to_string());
    }

    // Доп. флаги v7+
    if is_v7plus {
        let v7plus_flags: [(&bool, &str); 6] = [
            (&params.enable_new_grass, "-enable_new_grass"),
            (&params.use_d3dx9_43, "-use_d3dx9_43"),
            (&params.show_dialog_ids, "-show_dialog_ids"),
            (&params.offcef, "-offcef"),
            (&params.modern_scale, "-modern_scale"),
            (&params.trees_new, "-trees_new"),
        ];
        for (flag_on, name) in &v7plus_flags {
            if **flag_on {
                cmd.push(name.to_string());
            }
        }
    }

    if !native {
        cmd.push("-cdn".to_string());
        cmd.push(cdn_value);
    }
    cmd
}

#[cfg(test)]
mod config_deadlock_tests {
    use super::*;
    use std::sync::Arc;

    /// Регрессия b052dfd: get_config держал гвард `config` Mutex и в том же
    /// выражении звал `detect_launcher_version`, который вторично лочит тот
    /// же std Mutex (не реентерабельный) — самодедлок. Единственный вызов
    /// get_config во фронте — префлайт перед стартом игры, поэтому симптом:
    /// нажатие «Играть» висит вечно, а все конфиг-команды умирают до рестарта.
    #[test]
    fn get_config_does_not_deadlock() {
        let tmp = std::env::temp_dir().join(format!("azl-deadlock-test-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = Arc::new(AppState {
            config: std::sync::Mutex::new(crate::config::LauncherConfig::default()),
            config_path: tmp.join("config.json"),
            documents_path: tmp,
            servers_cache: std::sync::Mutex::new(None),
            servers_revalidating: std::sync::atomic::AtomicBool::new(false),
            news_revalidating: std::sync::atomic::AtomicBool::new(false),
            game_update_cancel: std::sync::Mutex::new(None),
            game_update_pause: std::sync::Mutex::new(None),
            last_picked_empty_folder: std::sync::Mutex::new(None),
            heavy_job_busy: std::sync::atomic::AtomicBool::new(false),
            cdn_auto_cache: std::sync::Mutex::new(None),
            arizona_news_revalidating: std::sync::atomic::AtomicBool::new(false),
            arizona_mods_revalidating: std::sync::atomic::AtomicBool::new(false),
        });

        // Если дедлок — вызов никогда не вернётся; гоняем в отдельном потоке
        // и ждём с таймаутом, чтобы тест упал, а не завис.
        let st = state.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(get_config_impl(&st));
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("get_config_impl не вернулся за 10 с — самодедлок на config Mutex");
        let cfg = res.expect("get_config_impl вернул Err");
        // Дефолтный конфиг: game_path пуст → пути не настроены.
        assert_eq!(cfg["paths_configured"], serde_json::json!(false));
        assert!(cfg["launcher_version"].is_string());
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    /// Дефолтные параметры: autologin → "-x", window_mode → "-window".
    #[test]
    fn native_args_order() {
        let p = crate::config::LaunchParams::default();
        let args = build_launch_args(true, true, "host.example", "7777", "Nick", &p);
        let got: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            got,
            vec![
                "-c", "-h", "host.example", "-p", "7777", "-mem", "4096", "-n", "Nick",
                "-cdn", "1,1,1", "-arizona", "-x", "-window"
            ]
        );
    }

    #[test]
    fn air_args_order() {
        let p = crate::config::LaunchParams::default();
        let args = build_launch_args(false, true, "host.example", "7777", "Nick", &p);
        let got: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            got,
            vec![
                "-c", "-h", "host.example", "-p", "7777", "-mem", "4096", "-n", "Nick",
                "-arizona", "-x", "-window", "-cdn", "1,1,1"
            ]
        );
    }
}

/// Быстрый чек ключевых файлов перед запуском (пункт 3 плана):
/// только наличие и ненулевой размер — без MD5, миллисекунды.
/// Список покрывает ядро установки по манифесту CDN (exe, крупные .img,
/// SAMP, фронтенд): частично скачанная или порушенная папка поймается.
/// Возвращает относительные пути отсутствующих файлов.
fn quick_game_check(game_dir: &std::path::Path) -> Vec<String> {
    const CRITICAL: &[&str] = &[
        "gta_sa.exe",
        "arizona.asi",
        "anim/cuts.img",
        "models/gta3.img",
        "models/peds.img",
        "models/vehs_7.img",
        "SAMP/SAMP.img",
        "frontend.zip",
        "data/script/script.img",
    ];
    CRITICAL
        .iter()
        .filter(|rel| {
            !std::fs::metadata(game_dir.join(rel))
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
        })
        .map(|rel| rel.to_string())
        .collect()
}

#[tauri::command]
pub async fn start_game(
    state: State<'_, AppState>,
    nickname: String,
    server_data: Option<serde_json::Value>,
    launch_params: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    // Валидации (порядок как в Python)
    let (launcher_path, game_path, launch_method) = {
        let cfg = util::lock_config(&state)?;
        (
            cfg.launcher_path.clone(),
            cfg.game_path.clone(),
            cfg.launch_method.clone(),
        )
    };
    // "native" — запускаем gta_sa.exe напрямую; "air" — через ArizonaLauncher*.exe
    let native = launch_method != "air";
    if !native && (launcher_path.is_empty() || !std::path::Path::new(&launcher_path).exists()) {
        return Ok(serde_json::json!({"success": false, "message": "Launcher not found", "code": "LAUNCHER_MISSING"}));
    }
    if game_path.is_empty() || !std::path::Path::new(&game_path).exists() {
        return Ok(serde_json::json!({"success": false,
            "message": "Game path is missing or invalid — set it in Settings", "code": "GAME_MISSING"}));
    }
    // Быстрый чек перед spawn (пункт 3): без MD5, только наличие ключевых
    // файлов — неполная установка не должна долетать до запуска. Фронт по
    // коду FILES_MISSING сам запускает авто-починку.
    if let Some(game_dir) = resolve_game_target(&game_path) {
        let missing = quick_game_check(&game_dir);
        if !missing.is_empty() {
            log::warn!("start_game: {} файлов не хватает в {}", missing.len(), game_dir.display());
            return Ok(serde_json::json!({
                "success": false,
                "code": "FILES_MISSING",
                "missing": missing,
                "message": format!("Не хватает файлов игры ({})", missing.len())
            }));
        }
    }
    if nickname.trim().is_empty() {
        return Ok(serde_json::json!({"success": false, "message": "Enter nickname", "code": "NICKNAME_EMPTY"}));
    }
    let nickname = sanitize_nickname(&nickname);
    if nickname.is_empty() {
        return Ok(serde_json::json!({"success": false,
            "message": "Nickname contains only invalid characters", "code": "NICKNAME_INVALID"}));
    }

    let srv_ip = server_data
        .as_ref()
        .and_then(|s| s.get("ip"))
        .and_then(|v| v.as_str())
        .unwrap_or("payson.arizona-rp.com")
        .to_string();
    let srv_port = server_data
        .as_ref()
        .and_then(|s| s.get("port"))
        .map(|v| v.to_string().trim_matches('"').to_string())
        .unwrap_or_else(|| "7777".to_string());

    let params = match launch_params {
        Some(p) => serde_json::from_value::<crate::config::LaunchParams>(p).ok(),
        None => None,
    };
    let mut params = match params {
        Some(p) => p,
        None => util::lock_config(&state)?.launch_params.clone(),
    };

    // Авто-CDN: зеркала пингуются сами (кэш 10 мин), пользователь не выбирает
    if cdn_auto_enabled(&state) {
        params.cdn = resolve_cdn_auto(&state).await;
    }

    let launcher_ver = detect_launcher_version(&state);
    // При нативном запуске поддержка только v8 → все доп. флаги без проверок
    let is_v7plus = native || launcher_ver == "v7" || launcher_ver == "v8";
    let cmd = build_launch_args(native, is_v7plus, &srv_ip, &srv_port, &nickname, &params);

    // kill_all_launchers перед стартом (в Python — синхронно с sleep 1s)
    tokio::task::spawn_blocking(kill_all_launchers).await.ok();

    let (exe, cwd) = if native {
        // Реестр — паритет с оригиналом (03 §1, 04): SA-MP читает оттуда ник
        write_samp_registry(&nickname, params.memory);
        let game = std::path::PathBuf::from(&game_path);
        let dir = game
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        (game, dir)
    } else {
        let exe = std::path::PathBuf::from(&launcher_path);
        let cwd = exe
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        (exe, cwd)
    };
    log::info!(
        "start_game[{}]: {:?} {:?}",
        if native { "native" } else { "air" },
        exe,
        cmd
    );

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let child = std::process::Command::new(&exe)
        .args(&cmd)
        .current_dir(&cwd)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    let mut proc = match child {
        Ok(p) => p,
        Err(e) => {
            log::error!("launch_game: {e}");
            return Ok(serde_json::json!({"success": false, "message": e.to_string(), "code": "EXCEPTION"}));
        }
    };

    // Poll до 2 секунд: stub-лаунчеры (Air v6/v7/v8) могут завершиться с кодом 0
    // сразу после спавна дочернего процесса игры — это НЕ краш.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        match proc.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            Err(_) => break,
        }
    }
    let rc_now = proc.try_wait().ok().flatten().and_then(|st| st.code());

    if rc_now.is_none() || rc_now == Some(0) {
        // Сохраняем ник/сервер/параметры
        util::update_config(&state, |cfg| {
            cfg.last_nickname = nickname.clone();
            if let Some(ref sd) = server_data {
                if let Some(num) = sd.get("number").and_then(|v| v.as_u64()) {
                    cfg.last_server = num as u32;
                }
            }
            cfg.launch_params = params.clone();
            Ok(())
        })?;
        let pid = proc.id();
        // Drop closes the process handle without terminating the child.
        Ok(serde_json::json!({"success": true, "message": format!("Launching for {}", nickname), "pid": pid}))
    } else {
        Ok(serde_json::json!({"success": false,
            "message": format!("Launcher crashed (exit code {})", rc_now.unwrap_or(-1)),
            "code": "LAUNCHER_CRASHED"}))
    }
}

/// `consume_exit: false` — «съесть» edge выхода нельзя (так опрашивает
/// статус-бар); edge тогда останется для GTA-watcher'а, который по нему
/// разворачивает окно лаунчера после закрытия игры.
#[tauri::command]
pub async fn is_gta_running(consume_exit: Option<bool>) -> Result<serde_json::Value, String> {
    static GTA_WAS_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    // Кэш снапшота ~1.2 с: статус-бар (5 с) и GTA-watcher (3 с) опрашивают
    // независимо — близкие по времени вызовы делят один проход перечисления
    // процессов вместо двух
    static GTA_SNAPSHOT: std::sync::Mutex<Option<(std::time::Instant, bool)>> =
        std::sync::Mutex::new(None);

    let cached = (|| {
        let g = GTA_SNAPSHOT.lock().ok()?;
        let (t, r) = g.as_ref()?;
        (t.elapsed() < std::time::Duration::from_millis(1200)).then_some(*r)
    })();
    let running = match cached {
        Some(r) => r,
        None => {
            // Полный снапшот процессов — десятки мс; фронт опрашивает раз в 3 с,
            // поэтому уводим его со main-потока (sync-команды в Tauri 2 исполняются
            // на нём) в blocking-пул
            let r = tauri::async_runtime::spawn_blocking(|| {
                let mut sys = sysinfo::System::new();
                sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
                sys.processes()
                    .values()
                    .any(|p| p.name().to_string_lossy().eq_ignore_ascii_case("gta_sa.exe"))
            })
            .await
            .map_err(|e| e.to_string())?;
            if let Ok(mut g) = GTA_SNAPSHOT.lock() {
                *g = Some((std::time::Instant::now(), r));
            }
            r
        }
    };
    // was_running: игра была запущена на прошлый вызов, а сейчас вышла —
    // фронт по этому флагу возвращает окно лаунчера после выхода из GTA.
    if consume_exit.unwrap_or(true) {
        let was_running = GTA_WAS_RUNNING.swap(running, std::sync::atomic::Ordering::Relaxed);
        Ok(serde_json::json!({"running": running, "was_running": was_running && !running}))
    } else {
        let was_running = GTA_WAS_RUNNING.load(std::sync::atomic::Ordering::Relaxed);
        Ok(serde_json::json!({"running": running, "was_running": was_running && !running}))
    }
}

// ==================== Server / News ====================

use crate::config::ServersCache;
use base64::Engine as _;

/// Директория кэша иконок серверов: %LOCALAPPDATA%\ArizonaLauncher\icons
fn icon_cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(dirs::cache_dir)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default());
    let dir = base.join("ArizonaLauncher").join("icons");
    std::fs::create_dir_all(&dir).ok();
    dir
}

/// Расширение файла иконки из URL (как в Python: Path(url).suffix.split('?')[0]).
/// Допустимые значения — как в Python, иначе '.png'.
fn icon_file_ext(url: &str) -> String {
    let no_query = url.split('?').next().unwrap_or("");
    let ext = no_query.rsplit('.').next().unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "ico" => format!(".{}", ext.to_ascii_lowercase()),
        _ => ".png".to_string(),
    }
}

fn icon_mime(ext: &str) -> &'static str {
    match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        _ => "image/png",
    }
}

/// Безопасное имя файла кэша иконки из `number` сервера.
/// `number` приходит извне (каталог серверов) и подставляется в имя файла,
/// поэтому допускаем только ASCII-буквы/цифры/`-`/`_` и ограничиваем длину —
/// это исключает path traversal (`../`), разделители путей и спецсимволы ФС.
/// None — id недопустим, кэшировать такой сервер нельзя (фоллбэк покажет номер).
fn icon_cache_stem(server_id: &str) -> Option<String> {
    if server_id.is_empty() || server_id.len() > 64 {
        return None;
    }
    if !server_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(format!("server_{}", server_id))
}

/// Python `_download_icon`: читает из кэша (b64 или исходный файл) и возвращает data: URI.
/// Ничего не качает — скачивание делает prefetch в фоне.
fn icon_data_uri(icon_url: &str, server_id: &str) -> String {
    if icon_url.is_empty() {
        return String::new();
    }
    let cache = icon_cache_dir();
    let ext = icon_file_ext(icon_url);

    // 1) Готовый base64 data URI
    let Some(stem) = icon_cache_stem(server_id) else {
        return String::new(); // Недопустимый id — не выходим за пределы кэша
    };
    let b64_path = cache.join(format!("{}.b64", stem));
    if let Ok(s) = std::fs::read_to_string(&b64_path) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }

    // 2) Локальный файл — кодируем и сохраняем data URI
    let local_path = cache.join(format!("{}{}", stem, ext));
    if let Ok(bytes) = std::fs::read(&local_path) {
        if !bytes.is_empty() {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let data_uri = format!("data:{};base64,{}", icon_mime(&ext), b64);
            std::fs::write(&b64_path, &data_uri).ok();
            return data_uri;
        }
    }

    String::new() // Нет в кэше — фоллбэк покажет номер
}

/// Python `_prefetch_all_icons`: фоновая докачка недостающих иконок в файловый кэш.
async fn prefetch_icons(servers: Vec<serde_json::Value>) {
    // Таймауты обязательны: один зависший хост навсегда останавливал
    // последовательный prefetch — иконки остальных серверов не качались
    let client = match reqwest::Client::builder()
        .no_proxy() // см. game_update::downloader::client
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    for s in &servers {
        let icon_url = s
            .get("original_icon")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if icon_url.is_empty() {
            continue;
        }
        let server_id = s
            .get("number")
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        if server_id.is_empty() {
            continue;
        }
        // Конфиним имя файла кэша к строгому набору символов
        let Some(stem) = icon_cache_stem(&server_id) else {
            continue;
        };

        let local_path =
            icon_cache_dir().join(format!("{}{}", stem, icon_file_ext(icon_url)));
        if let Ok(md) = std::fs::metadata(&local_path) {
            if md.len() > 0 {
                continue;
            }
        }

        if let Ok(resp) = client.get(icon_url).send().await {
            if resp.status().is_success() {
                if let Ok(bytes) = resp.bytes().await {
                    // 2 МБ с запасом на любую иконку сервера
                    if !bytes.is_empty() && bytes.len() <= 2 * 1024 * 1024 {
                        std::fs::write(&local_path, &bytes).ok();
                    }
                }
            }
        }
    }
}

/// Python-семантика truthy для подбора полей (`a or b or c`).
fn truthy(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

/// Первое truthy-значение среди ключей, как `s.get('a') or s.get('b', default)`.
fn pick<'a>(v: &'a serde_json::Value, keys: &[&str]) -> Option<&'a serde_json::Value> {
    let obj = v.as_object()?;
    keys.iter().find_map(|k| obj.get(*k).filter(|x| truthy(x)))
}

fn jstr(v: &serde_json::Value, keys: &[&str], default: &str) -> String {
    pick(v, keys)
        .and_then(|x| x.as_str())
        .unwrap_or(default)
        .to_string()
}

fn jnum(v: &serde_json::Value, keys: &[&str], default: serde_json::Value) -> serde_json::Value {
    pick(v, keys).cloned().unwrap_or(default)
}

/// Нормализация списка серверов Python `get_servers` (number/name/online/queue/...).
fn normalize_servers(server_list: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut servers = Vec::new();
    for s in server_list {
        if !s.is_object() {
            continue;
        }
        let server_id = pick(s, &["number", "serverNumber", "id"])
            .cloned()
            .unwrap_or_else(|| serde_json::json!(1));
        let id_str = match &server_id {
            serde_json::Value::String(x) => x.clone(),
            other => other.to_string(),
        };
        let icon_url = jstr(s, &["icon"], "");
        let icon = if icon_url.is_empty() {
            String::new()
        } else {
            icon_data_uri(&icon_url, &id_str)
        };
        servers.push(serde_json::json!({
            "number": server_id,
            "name": jstr(s, &["name"], "Server"),
            "online": jnum(s, &["online", "playersOnline"], serde_json::json!(0)),
            "queue": jnum(s, &["queue", "queueLength"], serde_json::json!(0)),
            "recommended": pick(s, &["recomend", "recommended"]).is_some(),
            "ip": jstr(s, &["ip"], &format!("server{}.arizona-rp.com", id_str)),
            "port": jnum(s, &["port"], serde_json::json!(7777)),
            "maxplayers": jnum(s, &["maxplayers", "maxPlayers"], serde_json::json!(1000)),
            "original_icon": icon_url,
            "icon": icon,
        }));
    }
    servers
}

// ==================== Disk cache (stale-while-revalidate) ====================
// Дисковый кэш переживает перезапуск: на старте отдаём его мгновенно,
// а свежие данные тянем фоном. Иначе каждый запуск ждёт 160-700ms сети.

fn disk_cache_path(state: &AppState, name: &str) -> PathBuf {
    state.documents_path.join("cache").join(name)
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Атомарная запись кэш-файла: tmp → rename (паттерн save_config).
fn write_cache_file(state: &AppState, name: &str, payload: &serde_json::Value) {
    let dir = state.documents_path.join("cache");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(name);
    let tmp = dir.join(format!("{name}.tmp"));
    let Ok(json) = serde_json::to_string(payload) else { return };
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn read_cache_file(state: &AppState, name: &str) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(disk_cache_path(state, name)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Дисковый кэш серверов: (servers, etag, last_modified).
fn read_disk_servers(state: &AppState) -> Option<(Vec<serde_json::Value>, Option<String>, Option<String>)> {
    let v = read_cache_file(state, "servers.json")?;
    let servers = v.get("servers")?.as_array()?.clone();
    let etag = v.get("etag").and_then(|x| x.as_str()).map(str::to_string);
    let lm = v.get("last_modified").and_then(|x| x.as_str()).map(str::to_string);
    Some((servers, etag, lm))
}

fn write_disk_servers(state: &AppState, servers: &[serde_json::Value], etag: Option<&str>, last_modified: Option<&str>) {
    write_cache_file(
        state,
        "servers.json",
        &serde_json::json!({
            "ts_ms": now_ms(),
            "etag": etag,
            "last_modified": last_modified,
            "servers": servers,
        }),
    );
}

fn read_disk_news(state: &AppState) -> Option<String> {
    let v = read_cache_file(state, "news.json")?;
    v.get("text").and_then(|x| x.as_str()).map(str::to_string)
}

fn write_disk_news(state: &AppState, text: &str) {
    write_cache_file(state, "news.json", &serde_json::json!({ "ts_ms": now_ms(), "text": text }));
}

/// Обновить серверы в фоне — не более одной задачи за раз.
fn spawn_servers_revalidate(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    if app.state::<AppState>().servers_revalidating.swap(true, Ordering::SeqCst) {
        return; // уже обновляется
    }
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = app2.state::<AppState>();
        fetch_servers(&st).await;
        st.servers_revalidating.store(false, Ordering::SeqCst);
    });
}

/// Обновить новости в фоне — не более одной задачи за раз и не чаще
/// раза в 60s (частые вызовы команды не должны сыпать запросами в GitHub).
fn spawn_news_revalidate(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    if app.state::<AppState>().news_revalidating.swap(true, Ordering::SeqCst) {
        return;
    }
    // Диск свежий (<60s) — обновлять нечего
    if let Some(v) = read_cache_file(&app.state::<AppState>(), "news.json") {
        let ts = v.get("ts_ms").and_then(|x| x.as_u64()).unwrap_or(0u64);
        let age = now_ms().saturating_sub(ts as u128);
        if age < 60_000 {
            app.state::<AppState>().news_revalidating.store(false, Ordering::SeqCst);
            return;
        }
    }
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = app2.state::<AppState>();
        let r = fetch_launcher_news().await;
        if r.get("success").and_then(|v| v.as_bool()).unwrap_or(false) {
            if let Some(text) = r.get("text").and_then(|v| v.as_str()) {
                write_disk_news(&st, text);
            }
        }
        st.news_revalidating.store(false, Ordering::SeqCst);
    });
}

/// stale-while-revalidate для серверов:
/// - память есть (TTL 60s) → обычная логика fetch_servers;
/// - памяти нет, но есть диск → отдаём диск мгновенно, фоном fetch_servers;
/// - ничего нет (первый запуск) → ждём сеть, как раньше.
async fn fetch_servers_sw(app: &tauri::AppHandle, state: &AppState) -> serde_json::Value {
    let memory_empty = {
        let guard = match state.servers_cache.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        guard.is_none()
    };
    log::info!("fetch_servers_sw: memory_empty={memory_empty}");

    if !memory_empty {
        return fetch_servers(state).await;
    }
    if let Some((servers, _, _)) = read_disk_servers(state) {
        spawn_servers_revalidate(app);
        log::info!("servers: дисковый кэш отдан мгновенно ({} серверов)", servers.len());
        return serde_json::Value::Array(servers);
    }
    log::info!("servers: ни памяти, ни диска — сетевой запрос");
    fetch_servers(state).await
}

/// stale-while-revalidate для новостей: диск → сразу + фоновое обновление,
/// иначе — сеть (первый запуск).
async fn fetch_news_sw(app: &tauri::AppHandle, state: &AppState) -> serde_json::Value {
    if let Some(text) = read_disk_news(state) {
        spawn_news_revalidate(app);
        log::info!("news: дисковый кэш отдан мгновенно ({} байт)", text.len());
        return serde_json::json!({"success": true, "text": text});
    }
    let r = fetch_launcher_news().await;
    if r.get("success").and_then(|v| v.as_bool()).unwrap_or(false) {
        if let Some(text) = r.get("text").and_then(|v| v.as_str()) {
            write_disk_news(state, text);
        }
    }
    r
}

/// Тело `get_servers`: кэш 60s, ETag/If-Modified-Since, 304 → кэш, нормализация, prefetch.
async fn fetch_servers(state: &AppState) -> serde_json::Value {
    const TTL: std::time::Duration = std::time::Duration::from_secs(60);

    // Читаем состояние кэша (не держим лок через await)
    let (cached_data, etag, last_modified, fresh) = {
        let guard = match state.servers_cache.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(), // отравленный мьютекс — данные всё ещё читаемы
        };
        match guard.as_ref() {
            Some(c) => (
                Some(c.data.clone()),
                c.etag.clone(),
                c.last_modified.clone(),
                c.ts.elapsed() < TTL,
            ),
            None => (None, None, None, false),
        }
    };

    log::info!("fetch_servers: fresh={fresh}, has_cached_data={}", cached_data.is_some());

    if fresh {
        // Обновляем иконки в кэшированных данных, если они теперь доступны локально
        if let Some(mut servers) = cached_data {
            for s in servers.iter_mut() {
                let has_icon = s.get("icon").and_then(|v| v.as_str()).map(|x| !x.is_empty()).unwrap_or(false);
                if !has_icon {
                    let icon_url = s.get("original_icon").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let id = pick(s, &["number", "serverNumber", "id"])
                        .map(|v| match v {
                            serde_json::Value::String(x) => x.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    if !icon_url.is_empty() && !id.is_empty() {
                        let uri = icon_data_uri(&icon_url, &id);
                        if let Some(obj) = s.as_object_mut() {
                            obj.insert("icon".into(), serde_json::Value::String(uri));
                        }
                    }
                }
            }
            return serde_json::Value::Array(servers);
        }
    }

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("ArizonaLauncher/1.0"),
    );
    if let Some(ref e) = etag {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(e) {
            headers.insert(reqwest::header::IF_NONE_MATCH, v);
        }
    }
    if let Some(ref lm) = last_modified {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(lm) {
            headers.insert(reqwest::header::IF_MODIFIED_SINCE, v);
        }
    }

    let resp = match util::http_request(
        reqwest::Method::GET,
        "https://arizona-ping.react.group/desktop/ping/Arizona/ping.json",
        headers,
        std::time::Duration::from_secs(10),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            log::error!("Server fetch error: {e}");
            return cached_data.map(serde_json::Value::Array).unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        }
    };

    let now = std::time::Instant::now();

    // 304 Not Modified — отдаём кэшированные данные
    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        if let Some(mut guard) = state.servers_cache.lock().ok() {
            if let Some(ref mut c) = guard.as_mut() {
                c.ts = now;
            }
        }
        return cached_data.map(serde_json::Value::Array).unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    }

    if !resp.status().is_success() {
        log::error!("Server fetch HTTP {}", resp.status());
        return cached_data.map(serde_json::Value::Array).unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    }

    let etag_new = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let lm_new = resp
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let data: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            log::error!("Server fetch parse error: {e}");
            return cached_data.map(serde_json::Value::Array).unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        }
    };

    let server_list: &Vec<serde_json::Value> = if data.is_object() {
        match data.get("query") {
            Some(q) if q.is_array() => q.as_array().unwrap(),
            _ => match data.as_array() {
                Some(a) => a,
                None => {
                    return cached_data.map(serde_json::Value::Array).unwrap_or_else(|| serde_json::Value::Array(Vec::new()))
                }
            },
        }
    } else if let Some(a) = data.as_array() {
        a
    } else {
        return cached_data.map(serde_json::Value::Array).unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    };

    let servers = normalize_servers(server_list);

    if let Ok(mut guard) = state.servers_cache.lock() {
        *guard = Some(ServersCache {
            ts: now,
            data: servers.clone(),
            etag: etag_new.clone(),
            last_modified: lm_new.clone(),
        });
    }
    // Дублируем на диск — переживёт перезапуск (мгновенный старт)
    write_disk_servers(state, &servers, etag_new.as_deref(), lm_new.as_deref());

    // Предзагружаем иконки в фоне
    let spawn_servers = servers.clone();
    tauri::async_runtime::spawn(async move {
        prefetch_icons(spawn_servers).await;
    });

    serde_json::Value::Array(servers)
}

#[tauri::command]
pub async fn get_servers(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    Ok(fetch_servers_sw(&app, &state).await)
}

#[tauri::command]
pub async fn get_servers_and_news(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let (servers, news) = tokio::join!(fetch_servers_sw(&app, &state), fetch_news_sw(&app, &state));
    Ok(serde_json::json!({
        "success": true,
        "servers": if servers.is_null() { serde_json::json!([]) } else { servers },
        "news": news,
    }))
}

/// Тело `get_launcher_news`: 3 fallback URL на GitHub, utf-8 → windows-1251.
/// Зеркала опрашиваются ПАРАЛЛЕЛЬНО: при лежащем GitHub последовательный
/// перебор держал загрузку до ~60 с (3 × 20 с таймаут) — теперь worst case 20 с.
async fn fetch_launcher_news() -> serde_json::Value {
    let urls = [
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/updatenews.txt",
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/refs/heads/main/updatenews.txt",
        "https://github.com/halfik24/ArzLaunchRepo/raw/main/updatenews.txt",
    ];

    let fetch_one = |url: &'static str| async move {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CACHE_CONTROL,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::PRAGMA,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        match util::http_request(
            reqwest::Method::GET,
            url,
            headers,
            std::time::Duration::from_secs(20),
        )
        .await
        {
            Ok(resp) => {
                let status = resp.status();
                match resp.bytes().await {
                    Ok(b) => Some((status, util::decode_text_bytes(&b))),
                    Err(e) => {
                        log::error!("Новости {url}: чтение — {e}");
                        None
                    }
                }
            }
            Err(e) => {
                log::error!("Новости {url}: {e}");
                None
            }
        }
    };
    let (a, b, c) = tokio::join!(fetch_one(urls[0]), fetch_one(urls[1]), fetch_one(urls[2]));
    // Приоритет результата — как порядок зеркал
    for res in [a, b, c] {
        if let Some((status, text)) = res {
            if status == reqwest::StatusCode::OK && !text.trim().is_empty() {
                return serde_json::json!({"success": true, "text": text});
            }
        }
    }

    serde_json::json!({
        "success": false,
        "message": "Не удалось загрузить новости (проверьте интернет или блокировку GitHub)"
    })
}

#[tauri::command]
pub async fn get_launcher_news(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    Ok(fetch_news_sw(&app, &state).await)
}

#[tauri::command]
pub fn get_read_news_ids(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    Ok(serde_json::json!({"success": true, "ids": cfg.read_news_ids}))
}

#[tauri::command(async)]
pub fn save_read_news_ids(state: State<'_, AppState>, ids: Vec<String>) -> Result<serde_json::Value, String> {
    {
        let mut cfg = util::lock_config(&state)?;
        cfg.read_news_ids = ids;
    }
    state.save_config()?;
    util::ok_true()
}

// ==================== Новости Arizona RP (оригинальный API) ====================
//
// Источник — как в оригинальном лаунчере (handoff/original-launcher/04):
// GET <api>/launcher/projects → массив проектов, берём gameId="arizona",
// news: [{title, imageUrl, url}]. Файлы картинок отдаём как есть — фронт
// грузит их через fetch_image_as_base64 (no_proxy). Кэш: диск cache/arizona_news.json,
// ревалидация не чаще 30 мин (новости меняются редко).

const ARIZONA_NEWS_TTL_MS: u128 = 30 * 60 * 1000;
const ARIZONA_NEWS_URLS: [&str; 2] = [
    "https://api.arizona-five.com/",
    "https://arz-api-reserve.s-amp.com/",
];

/// Достать новости проекта arizona из ответа launcher/projects.
fn parse_arizona_projects(body: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    let arr = body.as_array()?;
    let project = arr
        .iter()
        .find(|p| p.get("gameId").and_then(|g| g.as_str()) == Some("arizona"))?;
    let news = project.get("news")?.as_array()?.clone();
    let mapped: Vec<serde_json::Value> = news
        .iter()
        .filter_map(|n| {
            let title = n.get("title")?.as_str()?.to_string();
            let image = n.get("imageUrl").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let url = n.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if url.is_empty() {
                return None;
            }
            Some(serde_json::json!({"title": title, "image_url": image, "url": url}))
        })
        .collect();
    if mapped.is_empty() {
        None
    } else {
        Some(mapped)
    }
}

/// Сеть: launcher/projects с main → при пустом/битом ответе Reserve.
async fn fetch_arizona_news_network() -> Option<Vec<serde_json::Value>> {
    for base in ARIZONA_NEWS_URLS {
        let url = format!("{base}launcher/projects");
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            &url,
            headers,
            std::time::Duration::from_secs(20),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => continue,
        };
        if resp.status() != reqwest::StatusCode::OK {
            continue;
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(_) => continue,
        };
        let body: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(news) = parse_arizona_projects(&body) {
            return Some(news);
        }
    }
    None
}

/// Фоновая ревалидация: swap-guard + возраст кэша (не чаще 30 мин).
fn spawn_arizona_news_revalidate(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    let state = app.state::<AppState>();
    if state.arizona_news_revalidating.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(v) = read_cache_file(&state, "arizona_news.json") {
        let ts = v.get("ts_ms").and_then(|t| t.as_u64()).unwrap_or(0u64);
        let age = now_ms().saturating_sub(ts as u128);
        if age < ARIZONA_NEWS_TTL_MS {
            state.arizona_news_revalidating.store(false, Ordering::SeqCst);
            return;
        }
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = fetch_arizona_news_network().await;
        let state = app.state::<AppState>();
        if let Some(news) = result {
            write_cache_file(
                &state,
                "arizona_news.json",
                &serde_json::json!({"ts_ms": now_ms(), "news": news}),
            );
        }
        state
            .arizona_news_revalidating
            .store(false, Ordering::SeqCst);
    });
}

/// Новости Arizona RP: диск мгновенно (+ фоновая ревалидация), при пустом
/// кэше — сеть синхронно.
#[tauri::command]
pub async fn get_arizona_news(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    if let Some(v) = read_cache_file(&state, "arizona_news.json") {
        if let Some(news) = v.get("news").cloned() {
            spawn_arizona_news_revalidate(&app);
            return Ok(serde_json::json!({"success": true, "news": news}));
        }
    }
    match fetch_arizona_news_network().await {
        Some(news) => {
            write_cache_file(
                &state,
                "arizona_news.json",
                &serde_json::json!({"ts_ms": now_ms(), "news": news}),
            );
            Ok(serde_json::json!({"success": true, "news": news}))
        }
        None => util::fail_message(
            "Не удалось загрузить новости Arizona RP (проверьте интернет)".to_string(),
        ),
    }
}

// ==================== Каталог модов из оригинального лаунчера Аризоны ====================
//
// Источник (handoff/original-launcher/08): GET <mods-api>/arizona →
// {topOfMonth, mods}; JSON одного мода — {data:[дерево]} в формате game.json;
// файлы — <modsCDN>/<modId>/<rel> (main 302→pc2, резерв arz-pc.react-group.tech).
// Установка: md5-верификация каждого файла, запись в game_dir/<rel>,
// состояние — config.installed_arizona_mods (отдельное поле: фронтовые
// save_launcher_settings затирают extra целиком).

const ARIZONA_MODS_URLS: [&str; 2] = [
    "https://api-samp.arizona-five.com/launcher/mods/arizona",
    "https://arz-api-reserve.s-amp.com/launcher/mods/arizona",
];
const ARIZONA_MODS_TTL_MS: u128 = 30 * 60 * 1000;
const ARIZONA_MOD_MAX_FILE: u64 = 64 * 1024 * 1024; // 64 МБ на файл
const ARIZONA_MOD_TOTAL_MAX: u64 = 512 * 1024 * 1024; // 512 МБ на мод

/// Плоское дерево файлов из {data:[...]}: (rel_path, hash, size, date_change).
fn flatten_mod_tree(
    nodes: &[serde_json::Value],
    prefix: &str,
    out: &mut Vec<(String, String, u64, i64)>,
) {
    for n in nodes {
        let name = match n.get("name").and_then(|v| v.as_str()) {
            Some(x) => x,
            None => continue,
        };
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        match n.get("type").and_then(|v| v.as_str()) {
            Some("dir") => {
                if let Some(data) = n.get("data").and_then(|v| v.as_array()) {
                    flatten_mod_tree(data, &rel, out);
                }
            }
            _ => {
                out.push((
                    rel,
                    n.get("hash").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    n.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                    n.get("date_change").and_then(|v| v.as_i64()).unwrap_or(0),
                ));
            }
        }
    }
}

/// Относительный путь мода безопасен (внутри папки игры): без `..`,
/// абсолютных путей, дисков и `.exe`. Возвращает Ok(()) либо Err с причиной.
fn validate_mod_rel_path(rel: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("Недопустимый путь файла мода ({why}): {rel}"));
    let p = std::path::Path::new(rel);
    if p.is_absolute() || rel.starts_with('/') || rel.starts_with('\\') {
        return bad("абсолютный путь");
    }
    if rel.contains('\0') {
        return bad("null-байт");
    }
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => return bad(".."),
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return bad("выход за пределы папки игры")
            }
            _ => {}
        }
    }
    for seg in rel.split(['/', '\\']) {
        if seg.contains(':') {
            return bad("двоеточие в сегменте");
        }
    }
    if rel.to_ascii_lowercase().ends_with(".exe") {
        return bad("исполняемый файл .exe");
    }
    Ok(())
}

/// Скачать файл мода с md5-верификацией: main CDN → резерв.
async fn download_mod_file(url_main: String, url_reserve: String, expected: &str) -> Result<Vec<u8>, String> {
    use md5::{Digest, Md5};
    for url in [url_main, url_reserve] {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            &url,
            headers,
            std::time::Duration::from_secs(120),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => continue,
        };
        if resp.status() != reqwest::StatusCode::OK {
            continue;
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(_) => continue,
        };
        if !expected.is_empty() {
            let mut h = Md5::new();
            h.update(&bytes);
            let hash = format!("{:x}", h.finalize());
            if hash != expected {
                return Err(format!("MD5 не совпал у {url}"));
            }
        }
        return Ok(bytes.to_vec());
    }
    Err("Зеркала не ответили".to_string())
}

/// Сеть: каталог модов (main → reserve), слитый {topOfMonth + mods} дедупом по id.
async fn fetch_arizona_mods_network() -> Option<serde_json::Value> {
    for base in ["https://api-samp.arizona-five.com/launcher/mods", "https://arz-api-reserve.s-amp.com/launcher/mods"] {
        let url = format!("{base}/arizona");
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            &url,
            headers,
            std::time::Duration::from_secs(20),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => continue,
        };
        if resp.status() != reqwest::StatusCode::OK {
            continue;
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(_) => continue,
        };
        let body: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let top = body.get("topOfMonth").cloned().unwrap_or(serde_json::Value::Null);
        let mods = body.get("mods").cloned().unwrap_or(serde_json::Value::Null);
        if top.is_null() && mods.is_null() {
            continue;
        }
        // Слить, дедуп по id (topOfMonth частично дублирует mods)
        let mut seen = std::collections::HashSet::new();
        let mut all = Vec::new();
        for item in [&top, &mods] {
            if let Some(arr) = item.as_array() {
                for m in arr {
                    if let Some(id) = m.get("id").and_then(|v| v.as_i64()) {
                        if seen.insert(id) {
                            all.push(m.clone());
                        }
                    }
                }
            }
        }
        return Some(serde_json::Value::Array(all));
    }
    None
}

/// Фоновая ревалидация каталога (swap-guard + TTL 30 мин).
fn spawn_arizona_mods_revalidate(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    let state = app.state::<AppState>();
    if state.arizona_mods_revalidating.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(v) = read_cache_file(&state, "arizona_mods.json") {
        let ts = v.get("ts_ms").and_then(|t| t.as_u64()).unwrap_or(0u64);
        let age = now_ms().saturating_sub(ts as u128);
        if age < ARIZONA_MODS_TTL_MS {
            state.arizona_mods_revalidating.store(false, Ordering::SeqCst);
            return;
        }
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = fetch_arizona_mods_network().await;
        let state = app.state::<AppState>();
        if let Some(mods) = result {
            write_cache_file(
                &state,
                "arizona_mods.json",
                &serde_json::json!({"ts_ms": now_ms(), "mods": mods}),
            );
        }
        state
            .arizona_mods_revalidating
            .store(false, Ordering::SeqCst);
    });
}

/// Честная проверка MoonLoader в папке игры: runtime пишет лог
/// `moonloader/moonloader.log` со строкой `MoonLoader v.026.5-beta loaded`
/// (стандартный способ детекта, blast.hk/threads/155245). Файл MoonLoader.asi
/// в корне у сборок Аризоны может отсутствовать — рантайм встроен в их asi-набор,
/// поэтому ориентируемся на лог + папку moonloader/.
#[tauri::command(async)]
pub fn check_moonloader(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let game_dir = match util::game_dir(&state) {
        Some(d) => d,
        None => return Ok(serde_json::json!({"success": true, "installed": false, "version": "", "reason": "no-game-path"})),
    };
    // Кандидаты лога: стандартное место + корень (старые установки)
    let candidates = [
        game_dir.join("moonloader").join("moonloader.log"),
        game_dir.join("moonloader.log"),
    ];
    let mut installed = false;
    let mut version = String::new();
    for log_path in &candidates {
        if !log_path.is_file() {
            continue;
        }
        installed = true;
        use std::io::Read;
        match std::fs::File::open(log_path).and_then(|f| {
            let mut head = Vec::new();
            f.take(4096).read_to_end(&mut head)?;
            Ok(head)
        }) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                // MoonLoader v.026.5-beta / MoonLoader v.0.26 / v.27 ...
                if let Some(caps) = regex::Regex::new(r"MoonLoader\s+v\.([0-9]+(?:\.[0-9]+)*)(-[a-z]+)?")
                    .ok()
                    .and_then(|re| re.captures(&text))
                {
                    // Нормализуем: 026.5 → 26.5 (срезаем ведущие нули сегментов)
                    let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                    let norm: Vec<String> = raw
                        .split('.')
                        .map(|seg| seg.trim_start_matches('0').to_string())
                        .map(|seg| if seg.is_empty() { "0".to_string() } else { seg })
                        .collect();
                    version = norm.join(".");
                    if let Some(beta) = caps.get(2) {
                        version.push_str(beta.as_str());
                    }
                }
                break;
            }
            Err(_) => continue,
        }
    }
    // Папка moonloader/ без лога (лог пишется при первом запуске игры) —
    // считаем установленным, но без версии
    if !installed && game_dir.join("moonloader").is_dir() {
        installed = true;
    }
    Ok(serde_json::json!({"success": true, "installed": installed, "version": version}))
}

/// Каталог модов Аризоны: диск мгновенно (+ фоновая ревалидация), пусто — сеть.
#[tauri::command]
pub async fn get_arizona_mods(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    if let Some(v) = read_cache_file(&state, "arizona_mods.json") {
        // Только массив: битая форма (объект после правки формата) = стейл
        if let Some(mods) = v.get("mods").cloned() {
            if mods.is_array() {
                spawn_arizona_mods_revalidate(&app);
                return Ok(serde_json::json!({"success": true, "mods": mods}));
            }
        }
    }
    match fetch_arizona_mods_network().await {
        Some(mods) => {
            write_cache_file(
                &state,
                "arizona_mods.json",
                &serde_json::json!({"ts_ms": now_ms(), "mods": mods}),
            );
            Ok(serde_json::json!({"success": true, "mods": mods}))
        }
        None => util::fail_message(
            "Не удалось загрузить каталог модов Аризоны (проверьте интернет)".to_string(),
        ),
    }
}

/// Установленные моды Аризоны (для рендера состояния на фронте).
#[tauri::command]
pub fn get_installed_arizona_mods(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    Ok(serde_json::json!({"success": true, "mods": cfg.installed_arizona_mods}))
}

/// Кэш деревьев модов (id:version → плоское дерево): проверка «какие скрипты
/// стоят» не должна ходить в сеть на каждую карточку.
static AZ_MOD_TREE_CACHE: std::sync::Mutex<Option<std::collections::HashMap<String, Vec<(String, String, u64, i64)>>>> =
    std::sync::Mutex::new(None);

/// Дерево мода из сети → плоское дерево с валидацией путей.
async fn fetch_mod_tree(mod_id: i64) -> Result<Vec<(String, String, u64, i64)>, String> {
    let json_url = format!("https://api-samp.arizona-five.com/launcher/mods/arizona/{mod_id}");
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
    );
    let resp = util::http_request(reqwest::Method::GET, &json_url, headers, std::time::Duration::from_secs(20))
        .await
        .map_err(|e| format!("Не удалось получить дерево мода: {e}"))?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("Мод {mod_id} недоступен (HTTP {})", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let tree: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("Битый JSON мода: {e}"))?;
    let data = tree
        .get("data")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "В дереве мода нет файлов".to_string())?;
    let mut files: Vec<(String, String, u64, i64)> = Vec::new();
    flatten_mod_tree(data, "", &mut files);
    for (rel, _, _, _) in &files {
        validate_mod_rel_path(rel)?;
    }
    Ok(files)
}

/// Дерево мода с кэшем (ключ id:version — версия из меты каталога).
async fn get_mod_tree_cached(mod_id: i64, version: &str) -> Result<Vec<(String, String, u64, i64)>, String> {
    let key = format!("{mod_id}:{version}");
    if let Ok(cache) = AZ_MOD_TREE_CACHE.lock() {
        if let Some(map) = cache.as_ref() {
            if let Some(list) = map.get(&key) {
                return Ok(list.clone());
            }
        }
    }
    let files = fetch_mod_tree(mod_id).await?;
    if let Ok(mut cache) = AZ_MOD_TREE_CACHE.lock() {
        let map = cache.get_or_insert_with(std::collections::HashMap::new);
        map.insert(key, files.clone());
    }
    Ok(files)
}

/// Какие файлы мода уже есть в папке игры: для детекта скриптов,
/// установленных оригинальным лаунчером/вручную.
#[tauri::command(async)]
pub async fn check_arizona_mod(
    state: State<'_, AppState>,
    mod_id: i64,
    version: Option<String>,
) -> Result<serde_json::Value, String> {
    let game_dir = util::game_dir(&state).ok_or_else(|| "Путь к игре не установлен".to_string())?;
    let version = version.unwrap_or_default();
    let files = get_mod_tree_cached(mod_id, &version).await?;
    let mut present = 0usize;
    for (rel, _, _, _) in &files {
        if game_dir.join(rel).is_file() {
            present += 1;
        }
    }
    Ok(serde_json::json!({
        "success": true,
        "installed": !files.is_empty() && present == files.len(),
        "present": present,
        "total": files.len(),
    }))
}

/// Установка мода из каталога Аризоны по id: JSON дерева → файлы с CDN
/// (md5) → в папку игры. Прогресс — событие `arizona-mod-progress`.
#[tauri::command(async)]
pub async fn install_arizona_mod(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    mod_id: i64,
    version: Option<String>,
    title: Option<String>,
) -> Result<serde_json::Value, String> {
    use tauri::Emitter;
    let _job = match HeavyJobGuard::try_acquire(&state.heavy_job_busy) {
        Ok(g) => g,
        Err(e) => return util::fail_message(e),
    };
    // Обновление/установка игры уже идёт? Папку игры не трогаем параллельно.
    if let Ok(g) = state.game_update_cancel.lock() {
        if g.is_some() {
            return util::fail_message("Идёт установка/обновление игры — подожди завершения".to_string());
        }
    }
    let game_dir = util::game_dir(&state).ok_or_else(|| "Путь к игре не установлен".to_string())?;

    // 1-2. Дерево мода (кэш по версии) + лимиты
    let version_str = version.clone().unwrap_or_default();
    let files = get_mod_tree_cached(mod_id, &version_str).await?;
    if files.is_empty() {
        return util::fail_message("В дереве мода нет файлов".to_string());
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    if total > ARIZONA_MOD_TOTAL_MAX {
        return util::fail_message("Мод слишком большой".to_string());
    }
    for (rel, _, size, _) in &files {
        validate_mod_rel_path(rel)?;
        if *size > ARIZONA_MOD_MAX_FILE {
            return util::fail_message("Файл мода слишком большой".to_string());
        }
    }

    // 3. Скачивание с md5 + запись в папку игры; прогресс — событие
    let emit = |stage: &str, done: usize, total_n: usize, bytes_done: u64, bytes_total: u64| {
        let _ = app.emit(
            "arizona-mod-progress",
            serde_json::json!({
                "modId": mod_id, "stage": stage,
                "filesDone": done, "filesTotal": total_n,
                "bytesDone": bytes_done, "bytesTotal": bytes_total,
            }),
        );
    };
    let bytes_total = total;
    let mut bytes_done: u64 = 0;
    let mut added: Vec<String> = {
        let cfg = util::lock_config(&state)?;
        serde_json::from_value(cfg.installed_arizona_mods[mod_id.to_string()]["files"].clone())
            .unwrap_or_default()
    };
    let mut replaced: Vec<String> = Vec::new();
    // MoonLoader contains runtime files and user scripts. Preserve every
    // overwritten file before writing, including on an interrupted update.
    let moon_backup = if mod_id == 1 {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?.as_nanos();
        Some(game_dir.join(".launcher-backups").join(format!("moonloader-{stamp}")))
    } else {
        None
    };
    let n = files.len();
    for (i, (rel, hash, size, date_change)) in files.iter().enumerate() {
        emit("dl", i, n, bytes_done, bytes_total);
        let url_main = format!("https://pc.az-ins.com/resource/mods/{mod_id}/{}", f_encode_rel(rel));
        let url_reserve = format!("https://arz-pc.react-group.tech/resource/mods/{mod_id}/{}", f_encode_rel(rel));
        let body = download_mod_file(url_main, url_reserve, hash)
            .await
            .map_err(|e| format!("Файл «{rel}»: {e}"))?;
        let dest = game_dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let existed = dest.exists();
        if existed {
            if let Some(backup) = &moon_backup {
                let saved = backup.join(rel);
                if let Some(parent) = saved.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("Создание резервной копии: {e}"))?;
                }
                std::fs::copy(&dest, &saved).map_err(|e| format!("Резервная копия {}: {e}", dest.display()))?;
            }
        }
        std::fs::write(&dest, &body).map_err(|e| format!("write {}: {e}", dest.display()))?;
        if !added.contains(rel) {
            if existed {
                replaced.push(rel.clone());
            } else {
                added.push(rel.clone());
            }
        }
        util::update_config(&state, |cfg| {
            if !cfg.installed_arizona_mods.is_object() {
                cfg.installed_arizona_mods = serde_json::json!({});
            }
            let record = &mut cfg.installed_arizona_mods[mod_id.to_string()];
            record["files"] = serde_json::json!(added);
            record["replaced"] = serde_json::json!(replaced);
            Ok(())
        })?;
        // mtime = date_change из дерева (инкрементальные проверки дешевле)
        if *date_change > 0 {
            let _ = crate::game_update::downloader::set_mtime(&dest, *date_change);
        }
        bytes_done += *size;
    }
    emit("done", n, n, bytes_done, bytes_total);

    // 4. Запись в конфиг: полное описание (версия/название — из меты каталога,
    //    фронт передаёт их при вызове)
    util::update_config(&state, |cfg| {
        let mut obj = if cfg.installed_arizona_mods.is_object() {
            cfg.installed_arizona_mods.clone()
        } else {
            serde_json::json!({})
        };
        obj[mod_id.to_string()] = serde_json::json!({
            "version": version.unwrap_or_default(),
            "title": title.unwrap_or_default(),
            "files": added,
            "replaced": replaced,
        });
        cfg.installed_arizona_mods = obj;
        Ok(())
    })?;
    Ok(serde_json::json!({"success": true, "files": n, "bytes": bytes_total, "backup": moon_backup.map(|p| p.display().to_string())}))
}

/// Кодирование сегментов относительного пути для URL (пробелы и кириллица).
fn f_encode_rel(rel: &str) -> String {
    rel.split('/')
        .map(|seg| seg.replace('%', "%25").replace(' ', "%20"))
        .collect::<Vec<_>>()
        .join("/")
}

/// Деинсталляция: удаляем ТОЛЬКО добавленные модом файлы; заменённые файлы
/// игры не трогаем — их вернёт обновление игры при несовпадении хэшей
/// (безопаснее оригинала, который сносит всё).
#[tauri::command(async)]
pub async fn uninstall_arizona_mod(
    state: State<'_, AppState>,
    mod_id: i64,
    version: Option<String>,
) -> Result<serde_json::Value, String> {
    let _job = match HeavyJobGuard::try_acquire(&state.heavy_job_busy) {
        Ok(g) => g,
        Err(e) => return util::fail_message(e),
    };
    let game_dir = util::game_dir(&state).ok_or_else(|| "Путь к игре не установлен".to_string())?;
    let record = {
        let cfg = util::lock_config(&state)?;
        cfg.installed_arizona_mods
            .get(mod_id.to_string())
            .cloned()
    };
    let files: Vec<String> = match record {
        Some(r) => r
            .get("files")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        None => {
            // Записи нет (мод поставлен оригинальным лаунчером/вручную) —
            // удаляем по дереву из каталога: фронт передаёт версию из меты.
            let v = version.unwrap_or_default();
            if v.is_empty() {
                return util::fail_message("Мод не установлен".to_string());
            }
            get_mod_tree_cached(mod_id, &v).await?
                .into_iter()
                .map(|(rel, _, _, _)| rel)
                .collect()
        }
    };
    let mut removed = 0usize;
    for rel in &files {
        validate_mod_rel_path(rel)?;
        let dest = game_dir.join(rel);
        if dest.is_file() {
            match std::fs::remove_file(&dest) {
                Ok(_) => removed += 1,
                Err(e) => log::warn!("uninstall_arizona_mod: {}: {e}", dest.display()),
            }
        }
    }
    util::update_config(&state, |cfg| {
        let mut obj = if cfg.installed_arizona_mods.is_object() {
            cfg.installed_arizona_mods.clone()
        } else {
            serde_json::json!({})
        };
        if let Some(o) = obj.as_object_mut() {
            o.remove(&mod_id.to_string());
        }
        cfg.installed_arizona_mods = obj;
        Ok(())
    })?;
    Ok(serde_json::json!({"success": true, "removed": removed}))
}

// ==================== Launcher Version ====================

#[tauri::command(async)]
pub fn get_launcher_version(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({"success": true, "version": detect_launcher_version(&state)}))
}

/// Проверка обновления лаунчера (Python check_launcher_update): сравнивает
/// состояние папки игры с требуемым и сообщает, нужна ли установка/апгрейд.
#[tauri::command(async)]
pub fn check_launcher_update(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let (game_path, launcher_path, launch_method) = {
        let cfg = util::lock_config(&state)?;
        (
            cfg.game_path.clone(),
            cfg.launcher_path.clone(),
            cfg.launch_method.clone(),
        )
    };
    // Нативный запуск не использует Air — установка/обновление не требуется.
    // Раньше проверка была чисто файловой и показывала «Обновить» даже тем,
    // кому Air не нужен.
    if launch_method != "air" {
        return Ok(serde_json::json!({
            "success": true, "needs_update": false,
            "message": "Нативный запуск — лаунчер Air не требуется",
            "folder": serde_json::Value::Null
        }));
    }
    if game_path.is_empty() || launcher_path.is_empty() {
        return Ok(serde_json::json!({
            "success": true, "needs_update": false,
            "message": "Путь к игре не настроен", "folder": serde_json::Value::Null
        }));
    }
    let Some(folder_path) = std::path::Path::new(&game_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
    else {
        return Ok(serde_json::json!({
            "success": true, "needs_update": false,
            "message": "Путь к игре не настроен", "folder": serde_json::Value::Null
        }));
    };
    let info = match install_action_for_folder(&folder_path) {
        Ok(v) => v,
        Err(e) => return Ok(serde_json::json!({"success": false, "needs_update": false, "message": e})),
    };
    let action = info.get("action").and_then(|a| a.as_str()).unwrap_or("none");
    if action == "none" {
        return Ok(serde_json::json!({
            "success": true, "needs_update": false,
            "message": "Лаунчер v8 уже установлен", "folder": folder_path
        }));
    }
    let launcher_version = info
        .get("launcher_version")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let message = match action {
        "choose_version" | "install_launcher_only" => "Требуется установка лаунчера v8",
        "install_preloading_only" => "Требуется установка патчей",
        "upgrade_to_v8" => return Ok(serde_json::json!({
            "success": true, "needs_update": true,
            "message": format!("Доступно обновление v{launcher_version} → v8"),
            "folder": folder_path, "action": action
        })),
        // gta_sa.exe не найден — это не «обновление», а неверная папка
        "error" => {
            let m = info.get("message").and_then(|v| v.as_str()).unwrap_or("Папка игры не найдена");
            return Ok(serde_json::json!({
                "success": true, "needs_update": false,
                "message": m, "folder": folder_path, "action": action
            }));
        }
        _ => "Доступно обновление",
    };
    Ok(serde_json::json!({
        "success": true, "needs_update": true,
        "message": message, "folder": folder_path, "action": action
    }))
}

/// Установлена ли `preloading_plugins`: папка существует и содержит хоть один
/// файл, кроме конфига патчера и его бэкапов. Иначе один
/// `#ArizonaPatches.json`, сохранённый заранее, выдавал бы «патчи установлены».
fn preloading_installed(dir: &std::path::Path) -> bool {
    let plugins = dir.join("preloading_plugins");
    let Ok(entries) = std::fs::read_dir(&plugins) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "#ArizonaPatches.json" || name.starts_with("patches_") {
            continue;
        }
        return true;
    }
    false
}

/// Python `get_install_action`, но лаунчер определяется по ресурсу версии среди
/// всех exe папки (не по имени файла):
/// - action: 'none' | 'choose_version' | 'install_launcher_only'
///           | 'install_preloading_only' | 'upgrade_to_v8' | 'error'
///
/// Чистая файловая логика (без учёта способа запуска) — используется и
/// `start_launcher_install` для проверки «уже установлен?».
fn install_action_for_folder(folder_path: &str) -> Result<serde_json::Value, String> {
    let folder = std::path::Path::new(folder_path);
    if !folder.join("gta_sa.exe").exists() {
        return Ok(serde_json::json!({"action": "error", "message": "gta_sa.exe не найден"}));
    }
    // Что реально лежит в папке: найденный лаунчер и его версия
    let launcher = find_launcher_exe(folder); // Option<(PathBuf, major)>
    let has_launcher = launcher.is_some();
    let launcher_version: Option<&'static str> =
        launcher.as_ref().map(|(_, major)| major_to_version(*major));
    let has_v8 = launcher_version == Some("v8");
    let has_preloading = preloading_installed(folder);

    // 1. preloading + v8 → ничего делать не надо
    if has_preloading && has_v8 {
        return Ok(serde_json::json!({
            "action": "none",
            "message": "Лаунчер v8 уже установлен",
            "has_launcher": true,
            "has_preloading": true,
            "launcher_version": "v8"
        }));
    }
    // 2/3. preloading + старый лаунчер (v7/v6) → обновление до v8
    if has_preloading && has_launcher && !has_v8 {
        return Ok(serde_json::json!({
            "action": "upgrade_to_v8",
            "message": "Доступно обновление до v8",
            "has_launcher": true,
            "has_preloading": true,
            "launcher_version": launcher_version
        }));
    }
    // 4. нет preloading, но лаунчер есть
    if !has_preloading && has_launcher {
        // Для v8 тоже предлагаем доустановить preloading: без него патчи и
        // плагины не работают. Раньше здесь был "none" — тупик без выхода.
        return Ok(serde_json::json!({
            "action": "install_preloading_only",
            "message": "Требуется установка папки preloading_plugins",
            "has_launcher": true,
            "has_preloading": false,
            "launcher_version": launcher_version
        }));
    }
    // 5. preloading есть, лаунчера нет
    if has_preloading && !has_launcher {
        return Ok(serde_json::json!({
            "action": "install_launcher_only",
            "message": "Требуется установка лаунчера v8",
            "has_launcher": false,
            "has_preloading": true,
            "launcher_version": null
        }));
    }
    // 6. Полная установка: нет ни лаунчера, ни preloading_plugins
    Ok(serde_json::json!({
        "action": "choose_version",
        "message": "Выберите версию лаунчера для установки",
        "has_launcher": false,
        "has_preloading": false,
        "launcher_version": null
    }))
}

/// Команда для фронта: какое действие по установке требуется с учётом
/// способа запуска. При нативном запуске лаунчер Air и preloading не нужны —
/// всегда 'none', чтобы не пилить «Установить» без причины.
#[tauri::command(async)]
pub fn get_install_action(state: State<'_, AppState>, folder_path: String) -> Result<serde_json::Value, String> {
    let method = { util::lock_config(&state)?.launch_method.clone() };
    if method != "air" {
        return Ok(serde_json::json!({
            "action": "none",
            "message": "Нативный запуск — лаунчер Air не требуется",
            "launch_method": "native"
        }));
    }
    install_action_for_folder(&folder_path)
}

/// API-обёртка для JS: {success, install_info} (как в Python get_install_action_api)
#[tauri::command(async)]
pub fn get_install_action_api(state: State<'_, AppState>, folder_path: String) -> Result<serde_json::Value, String> {
    match get_install_action(state, folder_path) {
        Ok(install_info) => Ok(serde_json::json!({"success": true, "install_info": install_info})),
        Err(e) => Ok(serde_json::json!({"success": false, "message": e})),
    }
}

/// API-обёртка для JS поверх check_patches_available (как в Python check_patches_available_api)
#[tauri::command]
pub async fn check_patches_available_api(version: Option<String>) -> Result<serde_json::Value, String> {
    match check_patches_available(version).await {
        Ok(v) => Ok(v),
        Err(e) => Ok(serde_json::json!({"success": false, "available": false, "message": e})),
    }
}

/// SSRF-защита для картинок: адрес обязан быть http/https и публичным —
/// без loopback/приватных/Link-local/резервных диапазонов (как ограничение
/// назначения в `http_request`, но для произвольных URL каталога).
fn is_forbidden_image_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    // Url::host_str() отдаёт IPv6 в квадратных скобках — снимаем их для парсинга.
    let h = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h)
        .to_string();
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") || h.ends_with(".internal") {
        return true;
    }
    let ip: std::net::IpAddr = match h.parse() {
        Ok(ip) => ip,
        // Не IP — считаем доменом, ограничиваем только схемой.
        Err(_) => return false,
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()          // 127.0.0.0/8
                || v4.is_private()     // 10/8, 172.16/12, 192.168/16
                || v4.is_link_local()  // 169.254/16 (metadata AWS/GCP)
                || v4.is_unspecified() // 0.0.0.0
                || o[0] == 0           // 0.0.0.0/8
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64/10 (CGNAT)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
                || (o[0] == 198 && (o[1] & 0xfe) == 18)  // 198.18/15 (benchmark)
        }
        std::net::IpAddr::V6(v6) => {
            let b = v6.octets();
            // Разрешаем только глобальный unicast 2000::/3; loopback, unspecified,
            // unique-local (fc00::/7), link-local (fe80::/10), multicast и прочие
            // специальные диапазоны — запрещаем.
            let is_global_unicast = b[0] & 0xe0 == 0x20;
            !is_global_unicast
                || v6.to_ipv4_mapped()
                    .map(|v4| is_forbidden_image_host(&v4.to_string()))
                    .unwrap_or(false)
        }
    }
}

/// Проверка URL картинки перед запросом: только http/https и не запрещённый хост.
fn check_image_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "Недопустимый адрес".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("Недопустимый адрес".to_string()),
    }
    let host = parsed.host_str().ok_or_else(|| "Недопустимый адрес".to_string())?;
    if is_forbidden_image_host(host) {
        return Err("Недопустимый адрес".to_string());
    }
    Ok(())
}

/// Лимит размера скачиваемой картинки (защита от OOM на data: URL).
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024; // 10 MB

/// Лимиты для скачивания из внешних каталогов (пресеты/скрипты/либы/«другое»).
const MAX_PRESET_BYTES: u64 = 5 * 1024 * 1024; // JSON пресета
const MAX_SCRIPT_BYTES: u64 = 20 * 1024 * 1024; // .lua скрипт
const MAX_LIB_BYTES: u64 = 256 * 1024 * 1024; // zip библиотеки (ассеты бывают большими)
const MAX_OTHER_BYTES: u64 = 128 * 1024 * 1024; // dll «другого» (DxVK и пр.)

/// DNS-имя резолвится и КАЖДЫЙ адрес проверяется: публичная A-запись может
/// вести на 127.0.0.1/169.254.169.254 (DNS-rebinding). Резолв блокирующий —
/// в spawn_blocking (аудит Б1). IP-литерал проверяется статически.
async fn validate_host_resolves_public(host: &str) -> Result<Vec<std::net::SocketAddr>, String> {
    let host = host.trim_matches(['[', ']']);
    let addresses: Vec<_> = tokio::net::lookup_host((host, 0)).await
        .map_err(|e| format!("DNS: {e}"))?.collect();
    if addresses.is_empty() || addresses.iter().any(|a| is_forbidden_image_host(&a.ip().to_string())) {
        return Err("Недопустимый адрес".into());
    }
    Ok(addresses)
}

/// Максимум хопов ручного следования редиректам.
const MAX_REDIRECT_HOPS: usize = 5;

/// GET с SSRF-валидацией КАЖДОГО хопа: схема + хост (статически) + DNS
/// (резолв всех адресов). Редиректы следуем вручную из Location, в т.ч.
/// относительные. Заменяет «голый» client.get/send для любых URL, пришедших
/// из вебвью (аудит Б1/Б2).
async fn validated_get(
    url: &str,
    headers: reqwest::header::HeaderMap,
    timeout: std::time::Duration,
) -> Result<reqwest::Response, String> {
    let mut current = url.to_string();
    for _hop in 0..=MAX_REDIRECT_HOPS {
        let parsed = reqwest::Url::parse(&current).map_err(|_| "Недопустимый адрес".to_string())?;
        match parsed.scheme() {
            "http" | "https" => {}
            _ => return Err("Недопустимый адрес".to_string()),
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| "Недопустимый адрес".to_string())?
            .to_string();
        if is_forbidden_image_host(&host) {
            return Err("Недопустимый адрес".to_string());
        }
        let addresses = validate_host_resolves_public(&host).await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(15))
            .resolve_to_addrs(&host, &addresses)
            .build().map_err(|e| e.to_string())?;
        let resp = client
            .get(parsed.clone())
            .headers(headers.clone())
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Недопустимый адрес".to_string())?
                .to_string();
            current = parsed
                .join(&loc)
                .map_err(|_| "Недопустимый адрес".to_string())?
                .to_string();
            continue;
        }
        return Ok(resp);
    }
    Err("Слишком много перенаправлений".to_string())
}

/// Скачивание URL из внешних каталогов: та же SSRF-политика, что у картинок
/// (http/https, публичный хост), плюс жёсткий лимит размера с стримингом.
/// Раньше эти команды читали ответ целиком в память без ограничения —
/// скомпрометированный вебвью мог уйти в OOM или дернуть внутренние адреса.
async fn fetch_catalog_url(url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    check_image_url(url)?;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
    );
    // 600 с на весь запрос: сюда попадают и библиотеки до 256 МБ — 60 с
    // гарантированно падали на соединениях медленнее ~34 Мбит/с (аудит Б4;
    // у патчей/лаунчера и так 600 с).
    let resp = validated_get(url, headers, std::time::Duration::from_secs(600)).await?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("HTTP {}", resp.status()));
    }
    if resp.content_length().unwrap_or(0) > max_bytes {
        return Err("Файл слишком большой".to_string());
    }
    let mut resp = resp;
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() as u64 + chunk.len() as u64 > max_bytes {
            return Err("Файл слишком большой".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Скачивать картинку по URL и отдавать как data: URL в base64.
/// SSRF-защита: схема только http/https, хост не из приватных диапазонов,
/// каждый хоп редиректа валидируется заново (validated_get), ответ читается
/// с лимитом размера.
#[tauri::command]
pub async fn fetch_image_as_base64(url: String) -> Result<serde_json::Value, String> {
    if let Err(msg) = check_image_url(&url) {
        return Ok(serde_json::json!({"success": false, "message": msg}));
    }
    let resp = match validated_get(
        &url,
        reqwest::header::HeaderMap::new(),
        std::time::Duration::from_secs(30),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return Ok(serde_json::json!({"success": false, "message": e})),
    };
    if !resp.status().is_success() {
        return Ok(serde_json::json!({"success": false, "message": format!("HTTP {}", resp.status())}));
    }
    if resp.content_length().unwrap_or(0) > MAX_IMAGE_BYTES {
        return Ok(serde_json::json!({"success": false, "message": "Файл слишком большой"}));
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/png")
        .to_string();
    let mut resp = resp;
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len() as u64 + chunk.len() as u64 > MAX_IMAGE_BYTES {
                    return Ok(serde_json::json!({"success": false, "message": "Файл слишком большой"}));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => return Ok(serde_json::json!({"success": false, "message": e.to_string()})),
        }
    }
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(serde_json::json!({"success": true, "data_url": format!("data:{};base64,{}", mime, b64)}))
}

/// Компактное изображение для карточек каталога. Оригинал остаётся доступен галерее.
#[tauri::command]
pub async fn fetch_catalog_thumbnail(url: String) -> Result<serde_json::Value, String> {
    let response = fetch_image_as_base64(url).await?;
    let Some(data_url) = response.get("data_url").and_then(|v| v.as_str()) else { return Ok(response) };
    let Some((_, encoded)) = data_url.split_once(',') else { return Ok(serde_json::json!({"success": false})) };
    use base64::Engine;
    let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(serde_json::json!({"success": false})),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let image = image::load_from_memory(&bytes).map_err(|e| e.to_string())?.thumbnail(600, 600);
        let mut output = std::io::Cursor::new(Vec::new());
        image.write_to(&mut output, image::ImageFormat::WebP).map_err(|e| e.to_string())?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(output.into_inner());
        Ok(serde_json::json!({"success": true, "data_url": format!("data:image/webp;base64,{}", encoded)}))
    }).await.map_err(|e| e.to_string())?
}

/// Имена семейств шрифтов, установленных для системы и текущего пользователя.
#[tauri::command]
pub fn get_system_fonts() -> Result<serde_json::Value, String> {
    let mut fonts = std::collections::BTreeSet::new();
    #[cfg(windows)]
    {
        use winreg::{enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE}, RegKey};
        for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
            if let Ok(key) = RegKey::predef(hive).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts") {
                for (name, _) in key.enum_values().flatten() {
                    let name = name.split(" (TrueType)").next().unwrap_or(&name)
                        .split(" (OpenType)").next().unwrap_or(&name).trim();
                    // Registry entries can contain multiple font families for a collection.
                    for family in name.split(" & ") {
                        let mut family = family.trim();
                        for suffix in [" Полужирный Курсив", " Полужирный", " Курсив", " Обычный", " Bold Italic", " Bold Oblique", " SemiBold Italic", " Bold", " Italic", " Oblique", " Regular"] {
                            if let Some(base) = family.strip_suffix(suffix) { family = base.trim(); break; }
                        }
                        if !family.is_empty() && family.len() <= 80 && !family.starts_with('@') {
                            fonts.insert(family.to_string());
                        }
                    }
                }
            }
        }
    }
    Ok(serde_json::json!({"success": true, "fonts": fonts}))
}

// ==================== Debug ====================

/// Название ОС для отладочной вкладки: как Python `platform.system()` —
/// с заглавной («Windows», а не «windows» из `env::consts::OS`).
fn os_display_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// Версия ОС через RtlGetVersion (ntdll) — GetVersionEx вырезан манифестом.
#[cfg(windows)]
fn os_version_string() -> String {
    #[repr(C)]
    struct OsVersionInfoEx {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
        w_service_pack_major: u16,
        w_service_pack_minor: u16,
        w_suite_mask: u16,
        w_product_type: u8,
        w_reserved: u8,
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoEx) -> i32;
    }
    unsafe {
        let mut info: OsVersionInfoEx = std::mem::zeroed();
        info.dw_os_version_info_size = std::mem::size_of::<OsVersionInfoEx>() as u32;
        if RtlGetVersion(&mut info) == 0 {
            return format!(
                "Windows {}.{} build {}",
                info.dw_major_version, info.dw_minor_version, info.dw_build_number
            );
        }
    }
    "—".to_string()
}

#[cfg(not(windows))]
fn os_version_string() -> String {
    "—".to_string()
}

/// Диагностическая информация для Debug-вкладки (Python get_debug_info).
#[tauri::command(async)]
pub fn get_debug_info(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let (config_path, docs_path, game_path, launcher_path, last_nickname, last_server, memory, profiles) = {
        let cfg = util::lock_config(&state)?;
        (
            state.config_path.to_string_lossy().to_string(),
            state.documents_path.to_string_lossy().to_string(),
            cfg.game_path.clone(),
            cfg.launcher_path.clone(),
            cfg.last_nickname.clone(),
            cfg.last_server,
            cfg.launch_params.memory,
            cfg.profiles.clone().unwrap_or_default(),
        )
    };
    let active_profile_name = {
        let cfg = util::lock_config(&state)?;
        cfg.active_profile_id
            .as_ref()
            .and_then(|id| {
                profiles
                    .iter()
                    .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
                    .and_then(|p| p.get("name").and_then(|v| v.as_str()))
            })
            .unwrap_or("нет")
            .to_string()
    };

    // Включённые параметры запуска (bool-поля LaunchParams со значением true)
    let launch_params = {
        let cfg = util::lock_config(&state)?;
        serde_json::to_value(&cfg.launch_params).unwrap_or_default()
    };
    let params_enabled: Vec<String> = launch_params
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, v)| v.as_bool() == Some(true) && k.as_str() != "memory")
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();

    // Бэкапы патчей
    let backups_dir = state.documents_path.join("backups");
    let backups_count = std::fs::read_dir(&backups_dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    n.starts_with("patches_") && n.ends_with(".json")
                })
                .count()
        })
        .unwrap_or(0);

    // Moonloader
    let ml_found = moonloader_dir(&state).is_ok();
    let ml_scripts = moonloader_scripts_count(&state);

    Ok(serde_json::json!({
        "success": true,
        "data": {
            "config_path": config_path,
            "docs_path": docs_path,
            "game_path": game_path,
            "launcher_path": launcher_path,
            "patches_path": patches_json_path(&state).to_string_lossy(),
            "profiles_count": profiles.len(),
            "active_profile_name": active_profile_name,
            "app_version": format!("v{}", env!("CARGO_PKG_VERSION")),
            "launcher_version": detect_launcher_version(&state),
            "last_nickname": last_nickname,
            "last_server": last_server,
            "launch_params_count": params_enabled.len(),
            "launch_params_list": if params_enabled.is_empty() {
                "нет".to_string()
            } else {
                params_enabled.join(", ")
            },
            "memory": memory,
            "backups_count": backups_count,
            "moonloader_status": if ml_found { "найдена" } else { "не найдена" },
            "moonloader_scripts": ml_scripts,
            "python_version": "— (Tauri/Rust)",
            "os_name": os_display_name(),
            "os_version": os_version_string(),
            "architecture": std::env::consts::ARCH,
        }
    }))
}

/// Количество скриптов (.lua/.luac/.cs/.asi) в папке moonloader.
fn moonloader_scripts_count(state: &AppState) -> usize {
    let Ok(dir) = moonloader_dir(state) else {
        return 0;
    };
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_lowercase();
                    n.ends_with(".lua") || n.ends_with(".luac") || n.ends_with(".cs") || n.ends_with(".asi")
                })
                .count()
        })
        .unwrap_or(0)
}

// ==================== Window ====================

#[tauri::command]
pub fn minimize_window(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    if let Some(window) = app.get_webview_window("main") {
        window.minimize().map_err(|e| e.to_string())?;
    }
    util::ok_true()
}

#[tauri::command]
pub fn minimize_to_tray(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    if let Some(window) = app.get_webview_window("main") {
        window.hide().map_err(|e| e.to_string())?;
    }
    util::ok_true()
}

#[tauri::command]
pub fn restore_window(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    if let Some(window) = app.get_webview_window("main") {
        // Минимизированное окно иначе показывалось свёрнутым: show+focus не
        // поднимают его из таскбара (аудит Б10; трей и single-instance
        // разворачивают явно — привели restore_window к ним)
        window.unminimize().ok();
        window.show().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())?;
    }
    util::ok_true()
}

#[tauri::command]
pub fn open_game_folder(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    if cfg.game_path.is_empty() {
        return Ok(serde_json::json!({"success": false, "message": "Path not set"}));
    }
    let game_dir = std::path::Path::new(&cfg.game_path)
        .parent()
        .ok_or("Invalid game path")?;
    open::that(game_dir).map_err(|e| e.to_string())?;
    util::ok_true()
}

#[tauri::command]
pub fn open_data_folder(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    std::fs::create_dir_all(&state.documents_path).ok();
    open::that(&state.documents_path).map_err(|e| e.to_string())?;
    util::ok_true()
}

#[tauri::command]
pub fn open_log_file() -> Result<serde_json::Value, String> {
    let path = util::log_file_path();
    if !path.exists() {
        return util::fail_message("Лог-файл ещё не создан — запустите лаунчер и повторите");
    }
    open::that(&path).map_err(|e| e.to_string())?;
    util::ok_true()
}

/// Диагностика из фронтенда: uncaught-ошибки JS и проглоченные catch-блоки
/// попадают в общий launcher.log. В релизе devtools никто не открывает —
/// без этой команды ошибки фронта были невидимы. Фронт троттлит повторы
/// сам (поллинг статус-строки и т.п.), здесь только защита от засорения
/// лога: срез по символам, не байтам (чтобы не порвать UTF-8 посередине).
/// `level`: "info" | "warn" | "error" (иное — warn), `scope` — источник.
#[tauri::command]
pub async fn log_event(
    level: Option<String>,
    scope: Option<String>,
    message: String,
) -> Result<serde_json::Value, String> {
    let text: String = message.chars().take(4000).collect();
    let tag = match scope.as_deref() {
        Some(s) if !s.is_empty() => format!("[front:{s}]"),
        _ => "[front]".to_string(),
    };
    match level.as_deref().unwrap_or("warn") {
        "error" => log::error!("{tag} {text}"),
        "info" => log::info!("{tag} {text}"),
        _ => log::warn!("{tag} {text}"),
    }
    util::ok_true()
}

/// Открыть ссылку во внешнем браузере (новости, релизы, Telegram).
/// WebView2 не даёт фронту `window.open`, поэтому это делает бэкенд.
#[tauri::command]
pub fn open_url(url: String) -> Result<serde_json::Value, String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Ok(serde_json::json!({"success": false, "message": "Недопустимый адрес"}));
    }
    open::that(url).map_err(|e| e.to_string())?;
    util::ok_true()
}

// ==================== Settings ====================

#[tauri::command(async)]
pub fn get_launcher_settings(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let mut ls = cfg.launcher_settings.clone();
    // Не везём base64-обои, которые и так лежат файлом: 2.8 МБ по IPC
    // стоили старта ~35–95 мс (см. bg_data_is_redundant).
    strip_redundant_bg_data(&mut ls);
    let data = serde_json::to_value(&ls).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({"success": true, "data": ipc_keys_to_snake(data)}))
}

#[tauri::command(async)]
pub fn save_launcher_settings(state: State<'_, AppState>, settings: serde_json::Value) -> Result<serde_json::Value, String> {
    {
        let mut cfg = util::lock_config(&state)?;
        let mut ls: crate::config::LauncherSettings =
            serde_json::from_value(ipc_keys_to_camel(settings)).map_err(|e| e.to_string())?;
        // Фронт присылает bg_data обратно после get_wallpaper_full —
        // без этого конфиг раздувался бы до 2.8 МБ при каждом сохранении.
        strip_redundant_bg_data(&mut ls);
        cfg.launcher_settings = ls;
    }
    state.save_config()?;
    util::ok_true()
}

#[tauri::command]
pub fn get_window_title(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let title = cfg.launcher_settings.window_title.clone().unwrap_or_else(|| "Arizona RP Launcher".to_string());
    Ok(serde_json::json!({"success": true, "title": title}))
}

#[tauri::command(async)]
pub fn set_window_title(state: State<'_, AppState>, title: String) -> Result<serde_json::Value, String> {
    {
        let mut cfg = util::lock_config(&state)?;
        cfg.launcher_settings.window_title = Some(title);
    }
    state.save_config()?;
    util::ok_true()
}

#[tauri::command]
pub fn get_window_size(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let size = cfg.launcher_settings.window_size.clone().unwrap_or_else(|| vec![1285, 732]);
    Ok(serde_json::json!(size))
}

// ==================== Рамка окна (system / custom) ====================

/// Windows 11: скруглить углы окна (DWMWA_WINDOW_CORNER_PREFERENCE = 33,
/// DWMWCP_ROUND = 2). На Windows 10 вызов молча не сработает — ок.
#[cfg(windows)]
pub fn apply_rounded_corners(window: &tauri::WebviewWindow) {
    use winapi::shared::minwindef::DWORD;
    use winapi::um::dwmapi::DwmSetWindowAttribute;
    if let Ok(hwnd) = window.hwnd() {
        let preference: DWORD = 2; // DWMWCP_ROUND
        unsafe {
            DwmSetWindowAttribute(
                hwnd.0 as _,
                33, // DWMWA_WINDOW_CORNER_PREFERENCE
                &preference as *const _ as *const _,
                std::mem::size_of::<DWORD>() as u32,
            );
        }
    }
}

#[cfg(not(windows))]
pub fn apply_rounded_corners(_window: &tauri::WebviewWindow) {}

/// Добавить окну стиль WS_THICKFRAME (как у обычных окон Windows).
/// Без него frameless-окно при перетаскивании рисует мусор/чёрные полосы
/// (WebView2 не перерисовывается в стандартном drag-loop), а с ним —
/// всё перерисовывается нормально + бесплатно даёт нативный ресайз
/// по краям и снап к краям экрана.
#[cfg(windows)]
pub fn add_thick_frame(window: &tauri::WebviewWindow) {
    use winapi::um::winuser::{
        SetWindowLongPtrW, SetWindowPos, GetWindowLongPtrW, GWL_STYLE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_THICKFRAME,
    };
    if let Ok(hwnd) = window.hwnd() {
        unsafe {
            let hwnd = hwnd.0 as _;
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_THICKFRAME as isize);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

#[cfg(not(windows))]
pub fn add_thick_frame(_window: &tauri::WebviewWindow) {}

/// Применить режим рамки к окну: custom = без системной рамки + скруглённые
/// углы + WS_THICKFRAME (против чёрных полос при drag), system = стандартная
/// рамка Windows (углы её own).
pub fn apply_window_frame(window: &tauri::WebviewWindow, mode: &str) {
    let custom = mode == "custom";
    let _ = window.set_decorations(!custom);
    if custom {
        apply_rounded_corners(window);
        add_thick_frame(window);
    }
}

#[tauri::command]
pub fn get_window_frame(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let mode = cfg
        .launcher_settings
        .window_frame
        .clone()
        .unwrap_or_else(|| "system".to_string());
    Ok(serde_json::json!({"success": true, "mode": mode}))
}

/// Переключить рамку окна на лету (без перезапуска) и сохранить выбор.
#[tauri::command]
pub fn set_window_frame(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    mode: String,
) -> Result<serde_json::Value, String> {
    let mode = if mode == "custom" { "custom" } else { "system" };
    {
        let mut cfg = util::lock_config(&state)?;
        cfg.launcher_settings.window_frame = Some(mode.to_string());
    }
    state.save_config()?;
    if let Some(window) = app.get_webview_window("main") {
        apply_window_frame(&window, mode);
    }
    util::ok_true()
}

#[tauri::command]
pub fn toggle_maximize(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_maximized().unwrap_or(false) {
            window.unmaximize().map_err(|e| e.to_string())?;
        } else {
            window.maximize().map_err(|e| e.to_string())?;
        }
    }
    util::ok_true()
}

#[tauri::command]
pub fn is_maximized(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let maximized = app
        .get_webview_window("main")
        .and_then(|w| w.is_maximized().ok())
        .unwrap_or(false);
    Ok(serde_json::json!({"success": true, "maximized": maximized}))
}

/// Перетаскивание окна из JS (вызывается по mousedown на фоне).
/// JS-вызов window.startDragging() блокируется capabilities, а Rust — нет.
#[tauri::command]
pub fn start_dragging(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    if let Some(window) = app.get_webview_window("main") {
        window.start_dragging().map_err(|e| e.to_string())?;
    }
    util::ok_true()
}

/// Резайз frameless-окна по краю/углу: edge = left|right|top|bottom|
/// top-left|top-right|bottom-left|bottom-right. Windows сама ловит
/// WM_NCLBUTTONDOWN с кодом HT* и уходит в режим ресайза.
#[tauri::command]
pub fn start_resize(app: tauri::AppHandle, edge: String) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        use winapi::shared::minwindef::LPARAM;
        use winapi::shared::minwindef::WPARAM;
        use winapi::um::winuser::{
            ReleaseCapture, SendMessageW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT,
            HTTOP, HTTOPLEFT, HTTOPRIGHT, WM_NCLBUTTONDOWN,
        };
        let Some(window) = app.get_webview_window("main") else {
            return util::ok_true();
        };
        let Ok(hwnd) = window.hwnd() else {
            return util::ok_true();
        };
        let ht = match edge.as_str() {
            "left" => HTLEFT,
            "right" => HTRIGHT,
            "top" => HTTOP,
            "bottom" => HTBOTTOM,
            "top-left" => HTTOPLEFT,
            "top-right" => HTTOPRIGHT,
            "bottom-left" => HTBOTTOMLEFT,
            _ => HTBOTTOMRIGHT,
        };
        unsafe {
            ReleaseCapture();
            SendMessageW(hwnd.0 as _, WM_NCLBUTTONDOWN, ht as WPARAM, 0 as LPARAM);
        }
    }
    #[cfg(not(windows))]
    let _ = (app, edge);
    util::ok_true()
}

#[tauri::command(async)]
pub fn save_layout_order(state: State<'_, AppState>, order: Vec<String>) -> Result<serde_json::Value, String> {
    {
        let mut cfg = util::lock_config(&state)?;
        cfg.launcher_settings.layout_order = Some(order);
    }
    state.save_config()?;
    util::ok_true()
}

#[tauri::command]
pub fn get_layout_order(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let order = cfg.launcher_settings.layout_order.clone().unwrap_or_default();
    Ok(serde_json::json!(order))
}

// ==================== Profiles ====================

#[tauri::command]
pub fn get_profiles(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    Ok(serde_json::json!({
        "success": true,
        "profiles": cfg.profiles,
        "active_id": cfg.active_profile_id
    }))
}

#[tauri::command(async)]
pub fn save_profiles(state: State<'_, AppState>, profiles: Vec<serde_json::Value>, active_id: Option<String>) -> Result<serde_json::Value, String> {
    {
        let mut cfg = util::lock_config(&state)?;
        cfg.profiles = Some(profiles);
        cfg.active_profile_id = active_id.filter(|s| !s.is_empty());
    }
    state.save_config()?;
    util::ok_true()
}

// ==================== Patches ====================

/// Папка preloading_plugins рядом с игрой (пустой путь, если game_path не задан).
fn plugins_dir(state: &AppState) -> PathBuf {
    util::game_dir(state)
        .map(|d| d.join("preloading_plugins"))
        .unwrap_or_default()
}

/// Дескриптор плагина (`plugin.json`) или значения v1 по умолчанию.
fn plugin_descriptor(state: &AppState) -> crate::plugin::PluginDescriptor {
    let dir = plugins_dir(state);
    if dir.as_os_str().is_empty() {
        return crate::plugin::PluginDescriptor::default();
    }
    let (desc, warning) = crate::plugin::load(&dir);
    if let Some(w) = warning {
        log::warn!("plugin.json: {w}");
    }
    desc
}

fn patches_json_path(state: &AppState) -> PathBuf {
    plugin_descriptor(state).settings_path(&plugins_dir(state))
}

/// Дескриптор плагина для фронта: как рисовать панель и совпадает ли
/// `plugin.json` с реально установленной версией DLL.
#[tauri::command(async)]
pub fn get_plugin_descriptor(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let dir = plugins_dir(&state);
    if dir.as_os_str().is_empty() {
        return Ok(serde_json::json!({
            "success": false,
            "message": "Путь к игре не установлен"
        }));
    }
    let (desc, warning) = crate::plugin::load(&dir);
    let dll_path = desc.dll_path(&dir);
    // Ищем версию и у выключенного плагина (`.disabled`) и у основного
    // v1-DLL: иначе панель не отрисуется, пока плагин выключен, или после
    // ручного переименования файла.
    let disabled_path = desc.dll_disabled_path(&dir);
    let dll_version = get_dll_version(&dll_path)
        .or_else(|| get_dll_version(&disabled_path))
        .or_else(|| get_dll_version(&dir.join(crate::plugin::DEFAULT_DLL_FILE)));
    let matches = crate::plugin::version_matches(desc.plugin_version.as_deref(), dll_version.as_deref());
    Ok(serde_json::json!({
        "success": true,
        "descriptor": desc,
        "dll_version": dll_version,
        "version_match": matches,
        "enabled": !disabled_path.is_file(),
        "warning": warning,
        "plugins_dir": dir.to_string_lossy()
    }))
}

/// Python: версия DLL через win32api.GetFileVersionInfo → "1.0.0.0" | None.
#[cfg(windows)]
fn get_dll_version(path: &std::path::Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::winver::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

    // Layout VS_FIXEDFILEINFO (winver.h) — определяем локально, чтобы не тянуть структуру winapi
    #[repr(C)]
    #[derive(Default)]
    struct FixedFileInfo {
        signature: u32,
        struc_version: u32,
        file_version_ms: u32,
        file_version_ls: u32,
        product_ms: u32,
        product_ls: u32,
        file_flags_mask: u32,
        file_flags: u32,
        file_os: u32,
        file_type: u32,
        file_subtype: u32,
        file_date_ms: u32,
        file_date_ls: u32,
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let root: Vec<u16> = "\\".encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, buf.as_mut_ptr() as *mut _) == 0 {
            return None;
        }
        let mut out: *mut winapi::ctypes::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr() as *const _, root.as_ptr(), &mut out, &mut len) == 0
            || out.is_null()
        {
            return None;
        }
        let ffi = out as *const FixedFileInfo;
        let ms = (*ffi).file_version_ms;
        let ls = (*ffi).file_version_ls;
        Some(format!(
            "{}.{}.{}.{}",
            ms >> 16,
            ms & 0xFFFF,
            ls >> 16,
            ls & 0xFFFF
        ))
    }
}

#[cfg(not(windows))]
fn get_dll_version(_path: &std::path::Path) -> Option<String> {
    None
}

/// Diff кандидата патчей (импортируемого файла/бэкапа) против текущего
/// #ArizonaPatches.json. Возвращает {changed:[{key,from,to}], added:[{key,to}],
/// removed:[{key,from}], same_count}. Плоский и вложенный формат нормализуются.
fn diff_vs_current_patches(state: &AppState, candidate: &serde_json::Value) -> serde_json::Value {
    // Текущий конфиг → плоский map
    let current_flat = util::read_patches_file(&patches_json_path(state))
        .ok()
        .and_then(|d| patches_flat(&d))
        .unwrap_or_default();
    // Кандидат → плоский map
    let cand_flat = patches_flat(candidate).unwrap_or_default();

    let mut changed = Vec::new();
    let mut added = Vec::new();
    let mut same_count = 0usize;
    for (k, v) in &cand_flat {
        match current_flat.get(k) {
            Some(cur) if cur == v => same_count += 1,
            Some(cur) => changed.push(serde_json::json!({
                "key": k,
                "from": cur,
                "to": v,
            })),
            None => added.push(serde_json::json!({"key": k, "to": v})),
        }
    }
    let mut removed = Vec::new();
    for (k, v) in &current_flat {
        if !cand_flat.contains_key(k) {
            removed.push(serde_json::json!({"key": k, "from": v}));
        }
    }

    serde_json::json!({
        "changed": changed,
        "added": added,
        "removed": removed,
        "same_count": same_count,
        "current_exists": !current_flat.is_empty(),
    })
}

/// Нормализация данных патчей к плоскому map: вложенный формат
/// {"patches": {...}} разворачивается, плоский — как есть.
/// (нет файла/пусто → None)
fn patches_flat(data: &serde_json::Value) -> Option<serde_json::Map<String, serde_json::Value>> {
    let obj = data.as_object()?;
    if let Some(nested) = obj.get("patches").and_then(|p| p.as_object()) {
        return Some(nested.clone());
    }
    Some(obj.clone())
}

/// Краткая сводка конфига патчей из плоского map: {total, on, off}.
fn patches_summary(flat: &serde_json::Map<String, serde_json::Value>) -> serde_json::Value {
    let total = flat.len();
    let on = flat.values().filter(|v| v.as_bool().unwrap_or(false)).count();
    serde_json::json!({"total": total, "on": on, "off": total - on})
}

/// Python: _create_patches_backup — бэкап перед записью, максимум 15 штук.
fn create_patches_backup(state: &AppState, label: &str) -> Option<PathBuf> {
    let src = patches_json_path(state);
    if !src.exists() {
        return None;
    }
    let backup_dir = state.documents_path.join("backups");
    std::fs::create_dir_all(&backup_dir).ok()?;

    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let suffix = if label.is_empty() {
        String::new()
    } else {
        format!("_{}", label)
    };
    let mut dst = backup_dir.join(format!("patches_{}{}.json", ts, suffix));
    // Два бэкапа в одну секунду не должны молча перезаписывать друг друга
    let mut n = 1u32;
    while dst.exists() {
        dst = backup_dir.join(format!("patches_{}{}_{}.json", ts, suffix, n));
        n += 1;
    }
    std::fs::copy(&src, &dst).ok()?;

    // Чистим старые бэкапы: максимум 15. Сортировка по имени (timestamp в имени =
    // момент создания): по mtime нельзя — fs::copy сохраняет время источника, и
    // свежий бэкап выглядел бы «старейшим» и первым удалялся бы.
    const MAX_BACKUPS: usize = 15;
    let mut backups: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&backup_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("patches_") && name.ends_with(".json") {
                backups.push(e.path());
            }
        }
    }
    backups.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    while backups.len() > MAX_BACKUPS {
        if let Some(p) = backups.first() {
            std::fs::remove_file(p).ok();
        }
        backups.remove(0);
    }
    Some(dst)
}

#[tauri::command(async)]
pub fn check_patches_status(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let files = check_patches_files_inner(&state);
    let installed_version = state
        .config
        .lock()
        .map(|c| c.patches_version.clone())
        .unwrap_or_default();
    let url_v2 = patches_download_url("v2");

    let both_exist = files
        .get("both_exist")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 1. Плагин отключён вручную (DLL переименован в `.disabled`).
    let dll_disabled = files
        .get("dll_disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if dll_disabled {
        return Ok(serde_json::json!({
            "status": "disabled",
            "version": serde_json::Value::Null,
            "message": "Плагин отключён",
            "message_detail": "DLL переименован в .disabled — игра запускается без патчей. Включите плагин переключателем выше.",
            "can_update": false,
            "download_url": serde_json::Value::Null,
            "installed_version": installed_version,
            "enabled": false
        }));
    }

    // 2. Missing: нет json ИЛИ нет dll
    if !both_exist {
        let plugins = plugins_dir(&state);
        let desc = plugin_descriptor(&state);
        let mut missing: Vec<String> = Vec::new();
        if !desc.settings_path(&plugins).exists() {
            missing.push(desc.settings_file.clone());
        }
        if !desc.dll_path(&plugins).exists() {
            missing.push(desc.dll_file.clone());
        }
        return Ok(serde_json::json!({
            "status": "missing",
            "version": serde_json::Value::Null,
            "message": format!("Патчи недоступны: отсутствуют файлы: {}", missing.join(", ")),
            "message_detail": "Файлы патчей не найдены в папке preloading_plugins. Необходимо скачать патчи.",
            "can_update": true,
            "download_url": url_v2,
            "installed_version": serde_json::Value::Null,
            "enabled": true
        }));
    }

    // 3. Версия не задана, но файлы на месте
    let dll_version = files
        .get("dll_version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if installed_version.is_none() {
        if dll_version.is_some() {
            return Ok(serde_json::json!({
                "status": "current",
                "version": "v2",
                "message": "Патчи актуальны",
                "message_detail": "Патчи установлены и работают корректно.",
                "can_update": false,
                "download_url": serde_json::Value::Null,
                "installed_version": "v2",
                "enabled": true
            }));
        }
        return Ok(serde_json::json!({
            "status": "missing",
            "version": serde_json::Value::Null,
            "message": "Патчи не установлены",
            "message_detail": "Патчи не были установлены через лаунчер. Необходимо скачать и установить патчи.",
            "can_update": true,
            "download_url": url_v2,
            "installed_version": serde_json::Value::Null,
            "enabled": true
        }));
    }

    let installed = installed_version.unwrap();

    // 4. outdated_v1
    if installed == "v1" {
        return Ok(serde_json::json!({
            "status": "outdated_v1",
            "version": "v1",
            "message": "Патчи v1 не работают после глобальной обновы игры",
            "message_detail": "У вас установлены патчи v1 — они не работают после глобальной обновы игры (февраль 2026). EIR выпустил исправленную версию v2.",
            "can_update": true,
            "download_url": url_v2,
            "installed_version": "v1",
            "enabled": true
        }));
    }

    // current
    Ok(serde_json::json!({
        "status": "current",
        "version": installed,
        "message": "Патчи актуальны",
        "message_detail": "Патчи v2 установлены и работают корректно.",
        "can_update": false,
        "download_url": serde_json::Value::Null,
        "installed_version": installed,
        "enabled": true
    }))
}

/// Включает/выключает плагин: выключение переименовывает DLL в
/// `<файл>.disabled`, включение — обратно. Игра видит только активный файл.
#[tauri::command(async)]
pub fn set_plugin_enabled(state: State<'_, AppState>, enabled: bool) -> Result<serde_json::Value, String> {
    if util::game_dir(&state).is_none() {
        return Ok(serde_json::json!({
            "success": false,
            "enabled": !enabled,
            "message": "Путь к игре не установлен"
        }));
    }
    let plugins = plugins_dir(&state);
    let desc = plugin_descriptor(&state);
    let active = desc.dll_path(&plugins);
    let disabled = desc.dll_disabled_path(&plugins);

    let result = if enabled {
        if active.is_file() {
            Ok(())
        } else if disabled.is_file() {
            std::fs::rename(&disabled, &active)
        } else {
            return Ok(serde_json::json!({
                "success": false,
                "enabled": false,
                "message": format!("Файл {} не найден", desc.dll_file)
            }));
        }
    } else if disabled.is_file() {
        Ok(())
    } else if active.is_file() {
        std::fs::rename(&active, &disabled)
    } else {
        return Ok(serde_json::json!({
            "success": false,
            "enabled": false,
            "message": format!("Файл {} не найден", desc.dll_file)
        }));
    };

    match result {
        Ok(()) => {
            log::info!(
                "Плагин {}: {}",
                desc.id,
                if enabled { "включён" } else { "выключен" }
            );
            Ok(serde_json::json!({
                "success": true,
                "enabled": enabled,
                "file": if enabled { desc.dll_file.clone() } else { format!("{}{}", desc.dll_file, crate::plugin::DLL_DISABLED_SUFFIX) },
                "message": if enabled { "Плагин включён" } else { "Плагин выключен" }
            }))
        }
        Err(e) => Ok(serde_json::json!({
            "success": false,
            "enabled": !enabled,
            "message": format!(
                "Не удалось {} плагин: {e}",
                if enabled { "включить" } else { "выключить" }
            )
        })),
    }
}

fn patches_download_url(version: &str) -> String {
    format!(
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/patches/arizonapatches_{}.zip",
        version
    )
}

/// Все зеркала архива патчей: primary — ArzLaunchRepo, fallback — репозиторий
/// лаунчера (halfik24/ArizonaLauncher).
fn patches_download_urls(version: &str) -> Vec<String> {
    vec![
        patches_download_url(version),
        format!(
            "https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/patches/arizonapatches_{}.zip",
            version
        ),
    ]
}

/// Версия патчей подставляется в шаблон URL зеркал — только безопасный
/// фрагмент: `v` + цифры/точки/подчёркивания, без `/`, `\`, `..` и схем,
/// иначе аргумент выводит запрос за пределы закреплённого репозитория
/// (нормализация dot-сегментов в URL). Реальные значения: "v1", "v2".
fn is_safe_patches_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 16
        && version.starts_with('v')
        && !version.contains("..")
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

fn check_patches_files_inner(state: &AppState) -> serde_json::Value {
    if util::game_path(state).is_empty() {
        return serde_json::json!({
            "json_exists": false, "dll_exists": false, "dll_version": serde_json::Value::Null,
            "dll_disabled": false, "enabled": true,
            "message": "game_path не установлен", "both_exist": false
        });
    }
    let plugins = plugins_dir(state);
    if !plugins.is_dir() {
        return serde_json::json!({
            "json_exists": false, "dll_exists": false, "dll_version": serde_json::Value::Null,
            "dll_disabled": false, "enabled": true,
            "message": "preloading_plugins не найдена", "both_exist": false
        });
    }

    let desc = plugin_descriptor(state);
    let json_path = desc.settings_path(&plugins);
    let dll_path = desc.dll_path(&plugins);
    let json_exists = json_path.exists();
    let dll_disabled = desc.is_disabled(&plugins);

    // Ищем DLL: основной файл или любой бэкап (.1, .1.1, .1.2, etc.).
    // `.disabled` — выключенный плагин, его за установленный не считаем.
    let mut dll_candidates: Vec<PathBuf> = Vec::new();
    if dll_path.exists() {
        dll_candidates.push(dll_path.clone());
    }
    if let Ok(rd) = std::fs::read_dir(&plugins) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(&desc.dll_file)
                && name != desc.dll_file
                && !name.ends_with(crate::plugin::DLL_DISABLED_SUFFIX)
            {
                dll_candidates.push(e.path());
            }
        }
    }

    let mut dll_exists = false;
    let mut dll_version: Option<String> = None;
    let mut dll_path_checked: Option<PathBuf> = None;
    for cand in dll_candidates {
        if let Some(ver) = get_dll_version(&cand) {
            dll_exists = true;
            dll_version = Some(ver);
            dll_path_checked = Some(cand);
            break;
        }
    }

    serde_json::json!({
        "json_exists": json_exists,
        "dll_exists": dll_exists,
        "dll_version": dll_version,
        "dll_disabled": dll_disabled,
        "enabled": !dll_disabled,
        "json_path": if json_exists { serde_json::json!(json_path.to_string_lossy()) } else { serde_json::Value::Null },
        "dll_path": dll_path_checked.map(|p| serde_json::json!(p.to_string_lossy())).unwrap_or(serde_json::Value::Null),
        "plugins_dir": dll_path.parent().map(|p| serde_json::json!(p.to_string_lossy())).unwrap_or(serde_json::Value::Null),
        "both_exist": json_exists && dll_exists
    })
}

#[tauri::command(async)]
pub fn check_patches_files(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    Ok(check_patches_files_inner(&state))
}

#[tauri::command(async)]
pub fn read_patches(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    // Без game_path относительный путь указывал бы в CWD приложения — файл
    // из рабочей папки не должен считаться конфигом игры.
    let Some(game_dir) = util::game_dir(&state) else {
        return Ok(serde_json::json!({
            "success": false,
            "message": "Путь к игре не установлен",
            "path": ""
        }));
    };
    let path = plugin_descriptor(&state).settings_path(&game_dir.join("preloading_plugins"));
    let path_str = path.to_string_lossy().to_string();
    if !path.exists() {
        // Конфига ещё нет — пока v2 не установлены, это нормальное состояние:
        // настройки можно редактировать, файл создастся при сохранении.
        return Ok(serde_json::json!({
            "success": true,
            "data": {},
            "path": path_str,
            "keys_count": 0,
            "exists": false
        }));
    }
    match util::read_patches_file(&path) {
        Ok(data) => {
            let keys_count = data.as_object().map(|o| o.len()).unwrap_or(0);
            Ok(serde_json::json!({
                "success": true, "data": data, "path": path_str,
                "keys_count": keys_count, "exists": true
            }))
        }
        Err(e) => Ok(serde_json::json!({"success": false, "message": e, "path": path_str})),
    }
}

#[tauri::command(async)]
pub fn write_patches(state: State<'_, AppState>, data: serde_json::Value) -> Result<serde_json::Value, String> {
    Ok(write_patches_inner(&state, &data))
}

fn modern_core_path(state: &AppState) -> Result<std::path::PathBuf, String> {
    let cfg = util::lock_config(state)?;
    let candidates = [&cfg.game_path, &cfg.launcher_path];
    for candidate in candidates {
        if candidate.is_empty() { continue; }
        if let Some(dir) = std::path::Path::new(candidate).parent() {
            let path = dir.join("ModernCore.ini");
            if path.is_file() { return Ok(path); }
        }
    }
    Err("ModernCore.ini не найден рядом с игрой или лаунчером".into())
}

const MODERN_CORE_KEYS: &[&str] = &[
    "Enabled", "AllowTearing", "AsyncPresent", "Borderless", "ExclusiveFullscreen",
    "FontAtlas", "D3dxGpuCopy", "MouseMoveThrottle", "RetainedStatic",
    "RetainedDynamic", "RetainedIm3D", "HiZCulling", "AmbientOcclusion",
    "ShaderFog", "DecoupledTick", "RawInput1000Hz", "CameraInterp", "WorldTextGpu",
    "RefPoolFix", "StaticShadowCache", "OcclusionOff", "MathSse2", "ArizonaCpuOpt",
    "HudEnabled", "HudToggleKey", "MaxFps", "SimHz", "PedTick", "ServerFps",
    "LogEnabled", "Telemetry", "Language", "English",
];

#[tauri::command]
pub fn read_modern_core(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let path = modern_core_path(&state)?;
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut section = false;
    let mut values = serde_json::Map::new();
    for line in content.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.starts_with('[') { section = line.eq_ignore_ascii_case("[ModernCore]"); continue; }
        if section {
            if let Some((key, value)) = line.split_once('=') {
                if MODERN_CORE_KEYS.contains(&key.trim()) {
                    values.insert(key.trim().into(), value.trim().into());
                }
            }
        }
    }
    Ok(serde_json::Value::Object(values))
}

// Ищем активный и отключённый файл по тем же правилам, что и при переключении.
fn modern_core_plugin(cfg: &LauncherConfig) -> Result<Option<(PathBuf, bool)>, String> {
    let mut dirs = Vec::new();
    let mut plugin = None;
    for candidate in [&cfg.game_path, &cfg.launcher_path] {
        if candidate.is_empty() { continue; }
        let path = Path::new(candidate);
        let Some(dir) = (if path.is_dir() { Some(path) } else { path.parent() }) else { continue };
        if dir.as_os_str().is_empty() || dirs.contains(&dir) { continue; }
        dirs.push(dir);
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Не удалось проверить папку ModernCore: {e}")),
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.starts_with("moderncore") { continue; }
            let enabled = name.ends_with(".asi");
            if !enabled && !name.ends_with(".asi.disabled") { continue; }
            if !entry.file_type().map_err(|e| e.to_string())?.is_file() { continue; }
            if plugin.is_some() {
                return Err("Найдено несколько файлов ModernCore. Оставьте один .asi или .asi.disabled.".into());
            }
            plugin = Some((entry.path(), enabled));
        }
    }
    Ok(plugin)
}

#[tauri::command]
pub fn modern_core_status(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cfg = util::lock_config(&state)?;
    let plugin = modern_core_plugin(&cfg)?;
    Ok(serde_json::json!({
        "installed": plugin.is_some(),
        "enabled": plugin.is_some_and(|(_, enabled)| enabled)
    }))
}

#[tauri::command(async)]
pub fn set_modern_core_enabled(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    let cfg = util::lock_config(&state)?;
    let (source, active) = modern_core_plugin(&cfg)?
        .ok_or("Файл ModernCore не найден. Откройте настройки заново.")?;
    if active == enabled { return Ok(()); }

    let target = if enabled {
        source.with_extension("")
    } else {
        let mut name = source.as_os_str().to_owned();
        name.push(".disabled");
        PathBuf::from(name)
    };
    // MoveFileW отказывает, если целевой файл уже существует, даже при гонке.
    #[cfg(windows)]
    let result = {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let from: Vec<u16> = source.as_os_str().encode_wide().chain([0]).collect();
        let to: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
        // Оба буфера завершаются нулём и живут до возврата из MoveFileW.
        if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    #[cfg(not(windows))]
    let result = std::fs::rename(&source, &target);
    result.map_err(|e| {
        if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && gta_process_running() {
            return "Закройте игру и повторите попытку. Пока игра запущена, файл ModernCore может быть занят.".into();
        }
        format!("Не удалось переименовать {}: {e}", source.display())
    })
}

#[tauri::command]
pub fn write_modern_core(state: State<'_, AppState>, data: std::collections::HashMap<String, String>) -> Result<(), String> {
    let path = modern_core_path(&state)?;
    for (key, value) in &data {
        if !MODERN_CORE_KEYS.contains(&key.as_str()) || value.len() > 16 ||
            !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("Недопустимый параметр ModernCore".into());
        }
    }
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut section = false;
    let mut seen = std::collections::HashSet::new();
    let mut output = String::new();
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if trimmed.starts_with('[') { section = trimmed.eq_ignore_ascii_case("[ModernCore]"); }
        if section {
            if let Some((key, _)) = trimmed.split_once('=') {
                if let Some(value) = data.get(key.trim()) {
                    seen.insert(key.trim().to_string());
                    let ending = if line.ends_with("\r\n") { "\r\n" } else if line.ends_with('\n') { "\n" } else { "" };
                    output.push_str(&format!("{}={}{}", key.trim(), value, ending));
                    continue;
                }
            }
        }
        output.push_str(line);
    }
    if seen.len() != data.len() { return Err("Некоторые параметры отсутствуют в INI".into()); }
    std::fs::copy(&path, path.with_extension("ini.bak")).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut tmp, output.as_bytes()).map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Дата бэкапа: из timestamp в имени файла (момент создания), fallback — mtime.
/// mtime у копии = время источника (`std::fs::copy`/`shutil.copy2` сохраняют его),
/// поэтому имя файла надёжнее.
fn backup_display_date(name: &str, mtime: Option<std::time::SystemTime>) -> String {
    let from_name = name
        .strip_prefix("patches_")
        .and_then(|rest| rest.get(..15))
        .and_then(|ts| chrono::NaiveDateTime::parse_from_str(ts, "%Y%m%d_%H%M%S").ok())
        .and_then(|ndt| ndt.and_local_timezone(chrono::Local).single());
    let fallback = mtime.map(|m| chrono::DateTime::<chrono::Utc>::from(m).with_timezone(&chrono::Local));
    match from_name.or(fallback) {
        Some(dt) => dt.format("%d.%m.%Y %H:%M:%S").to_string(),
        None => "—".to_string(),
    }
}

#[tauri::command(async)]
pub fn list_patches_backups(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let backup_dir = state.documents_path.join("backups");
    if !backup_dir.exists() {
        return Ok(serde_json::json!([]));
    }

    let mut items: Vec<serde_json::Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&backup_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !(name.starts_with("patches_") && name.ends_with(".json")) {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let date = backup_display_date(&name, md.modified().ok());

            // Сводка бэкапа: сколько патчей вкл/выкл и сколько отличий
            // от текущего конфига (для бейджа в списке).
            let flat = util::read_patches_file(&e.path())
                .ok()
                .and_then(|d| patches_flat(&d));
            let (summary, diff_count) = match &flat {
                Some(f) => {
                    let diff = diff_vs_current_patches(&state, &serde_json::Value::Object(f.clone()));
                    let n = diff["changed"].as_array().map(|a| a.len()).unwrap_or(0)
                        + diff["added"].as_array().map(|a| a.len()).unwrap_or(0)
                        + diff["removed"].as_array().map(|a| a.len()).unwrap_or(0);
                    (patches_summary(f), serde_json::json!(n))
                }
                None => (serde_json::Value::Null, serde_json::Value::Null),
            };
            let r#type = if name.contains("before_import") {
                "before_import"
            } else if name.contains("before_restore") {
                "before_restore"
            } else {
                "save"
            };

            items.push(serde_json::json!({
                "filename": name,
                "path": e.path().to_string_lossy(),
                "date": date,
                "size": md.len(),
                "type": r#type,
                "summary": summary,
                "diff_count": diff_count,
            }));
        }
    }
    // Новые первыми: сортируем по имени (в нем timestamp создания Local::now()).
    // По mtime нельзя — std::fs::copy сохраняет время источника (#ArizonaPatches.json),
    // и у свежего бэкапа mtime оказывается старым (в Python была та же особенность).
    items.sort_by(|a, b| {
        let na = a.get("filename").and_then(|v| v.as_str()).unwrap_or("");
        let nb = b.get("filename").and_then(|v| v.as_str()).unwrap_or("");
        nb.cmp(na)
    });
    Ok(serde_json::Value::Array(items))
}

#[tauri::command(async)]
pub fn restore_patches_backup(state: State<'_, AppState>, filename: String) -> Result<serde_json::Value, String> {
    let backup_path = match util::safe_backup_path(&state, &filename) {
        Ok(p) => p,
        Err(m) => return util::fail_message(m),
    };
    if !backup_path.exists() {
        return Ok(serde_json::json!({"success": false, "message": format!("Бэкап не найден: {}", filename)}));
    }
    let data = match util::read_patches_file(&backup_path) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };

    // Бэкап текущего перед восстановлением
    let patches_path = patches_json_path(&state);
    if patches_path.exists() {
        create_patches_backup(&state, "before_restore");
    }
    let result = write_patches_inner(&state, &data);
    if result.get("success").and_then(|v| v.as_bool()).unwrap_or(false) {
        log::info!("restore_patches_backup: восстановлен {}", filename);
        return Ok(serde_json::json!({"success": true, "data": data, "message": format!("Восстановлен: {}", filename)}));
    }
    Ok(result)
}

/// Общая тело записи патчей (используется и write_patches, и restore).
fn write_patches_inner(state: &AppState, data: &serde_json::Value) -> serde_json::Value {
    // Без game_path patches_json_path() даёт относительный путь
    // "preloading_plugins/#ArizonaPatches.json" — и запись ушла бы в CWD
    // приложения. Проверяем папку игры явно.
    let Some(game_dir) = util::game_dir(state) else {
        return serde_json::json!({"success": false, "message": "Путь к игре не установлен"});
    };
    let path = plugin_descriptor(state).settings_path(&game_dir.join("preloading_plugins"));
    // Бэкап обязателен: если он не создался (файл залочен), старый конфиг
    // не затираем — пользователь не теряет настройки из-за транзиентного сбоя
    if path.exists() {
        if create_patches_backup(state, "").is_none() {
            return serde_json::json!({
                "success": false,
                "message": "Не удалось создать бэкап (файл занят?) — запись отменена"
            });
        }
    }
    let mut buf: Vec<u8> = Vec::new();
    {
        use serde::Serialize;
        let mut ser = serde_json::Serializer::with_formatter(
            &mut buf,
            serde_json::ser::PrettyFormatter::with_indent(b"    "),
        );
        if let Err(e) = data.serialize(&mut ser) {
            return serde_json::json!({"success": false, "message": e.to_string()});
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    // Атомарная запись (tmp + rename): обрыв по питанию/крэшу не оставляет
    // битый #ArizonaPatches.json — как у config.json
    let tmp = path.with_extension("json.tmp");
    match std::fs::write(&tmp, &buf).and_then(|_| std::fs::rename(&tmp, &path)) {
        Ok(_) => serde_json::json!({"success": true, "message": "Saved"}),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            serde_json::json!({"success": false, "message": e.to_string()})
        }
    }
}

#[tauri::command(async)]
pub fn delete_patches_backup(state: State<'_, AppState>, filename: String) -> Result<serde_json::Value, String> {
    let backup_path = match util::safe_backup_path(&state, &filename) {
        Ok(p) => p,
        Err(m) => return util::fail_message(m),
    };
    if !backup_path.exists() {
        return Ok(serde_json::json!({"success": false, "message": "Файл не найден"}));
    }
    match std::fs::remove_file(&backup_path) {
        Ok(_) => util::ok_true(),
        Err(e) => Ok(serde_json::json!({"success": false, "message": e.to_string()})),
    }
}

#[tauri::command(async)]
pub fn preview_patches_backup(state: State<'_, AppState>, filename: String) -> Result<serde_json::Value, String> {
    let backup_path = match util::safe_backup_path(&state, &filename) {
        Ok(p) => p,
        Err(m) => return util::fail_message(m),
    };
    if !backup_path.exists() {
        return Ok(serde_json::json!({"success": false, "message": "Файл не найден"}));
    }
    let size = std::fs::metadata(&backup_path).map(|m| m.len()).unwrap_or(0);
    let data = match util::read_patches_file(&backup_path) {
        Ok(d) => d,
        Err(_) => return Ok(serde_json::json!({"success": false, "message": "Файл повреждён (не JSON)"})),
    };

    // Бэкап может быть плоским (bool-значения сверху) или вложенным ({"patches": {...}})
    let obj = data.as_object();
    let is_nested = obj
        .map(|o| o.get("patches").map(|p| p.is_object()).unwrap_or(false))
        .unwrap_or(false);
    let mut patches: Vec<(String, bool)> = Vec::new();
    let mut launch_params = serde_json::json!({});
    if is_nested {
        let o = obj.unwrap();
        for (k, v) in o["patches"].as_object().unwrap() {
            patches.push((k.clone(), v.as_bool().unwrap_or(false)));
        }
        launch_params = o.get("launch_params").cloned().unwrap_or_else(|| serde_json::json!({}));
    } else if let Some(o) = obj {
        for (k, v) in o {
            if let Some(b) = v.as_bool() {
                patches.push((k.clone(), b));
            } else {
                launch_params[k] = v.clone();
            }
        }
    }
    let enabled: Vec<&String> = patches.iter().filter(|(_, b)| *b).map(|(k, _)| k).collect();
    let disabled: Vec<&String> = patches.iter().filter(|(_, b)| !*b).map(|(k, _)| k).collect();

    let r#type = if filename.contains("before_import") {
        "before_import"
    } else if filename.contains("before_restore") {
        "before_restore"
    } else {
        "save"
    };

    // Diff против текущего конфига — фронт показывает «что изменится при
    // восстановлении» прямо в превью.
    let diff = diff_vs_current_patches(&state, &data);

    Ok(serde_json::json!({
        "success": true,
        "filename": filename,
        "type": r#type,
        "size": size,
        "patches_total": patches.len(),
        "patches_enabled": enabled,
        "patches_disabled": disabled,
        "launch_params": launch_params,
        "diff": diff,
        "saved_at": obj.and_then(|o| o.get("saved_at")).cloned().unwrap_or_else(|| serde_json::json!("")),
    }))
}

/// Прогресс установки патчей: событие `patches-install-progress` →
/// `window._onPatchesInstallProgress` (слушатель в src/tauri-bridge.js).
/// stage: 'download' | 'extract' | 'done' | 'error', progress 0-100.
fn emit_patches_progress(app: &tauri::AppHandle, stage: &str, progress: u32, message: &str) {
    use tauri::Emitter;
    if let Err(e) = app.emit(
        "patches-install-progress",
        serde_json::json!({
            "stage": stage,
            "progress": progress,
            "message": message,
        }),
    ) {
        log::warn!("emit_patches_progress({stage}): {e}");
    }
}

/// Скачивает архив патчей во временный файл, шлёт прогресс `download` 0..80%.
/// Пробует зеркала по очереди; понятный текст для 404 (архив ещё не выложен).
async fn download_patches_zip(
    app: &tauri::AppHandle,
    urls: &[String],
) -> Result<tempfile::NamedTempFile, String> {
    let client = reqwest::Client::builder()
        .no_proxy() // см. game_update::downloader::client
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(600))
        .user_agent("Mozilla/5.0")
        .build()
        .map_err(|e| format!("Не удалось создать HTTP-клиент: {e}"))?;

    let mut last_err = "Архив патчей не найден (404)".to_string();
    let mut resp = None;
    let mut used_url = String::new();
    for (i, url) in urls.iter().enumerate() {
        if i > 0 {
            emit_patches_progress(app, "download", 0, "Пробую зеркало...");
        }
        match client.get(url).send().await {
            Ok(r) if r.status().is_success() => {
                used_url = url.clone();
                resp = Some(r);
                break;
            }
            Ok(r) if r.status().as_u16() == 404 => {
                last_err = "Архив патчей не найден на GitHub (404) — возможно, обновление патчей ещё не вышло. Попробуйте позже.".to_string();
            }
            Ok(r) => {
                last_err = format!("Ошибка загрузки: HTTP {}", r.status());
            }
            Err(e) => {
                last_err = format!("Ошибка загрузки: {e}");
            }
        }
    }
    let Some(mut resp) = resp else {
        return Err(last_err);
    };
    let total = resp.content_length().unwrap_or(0);

    let mut tmp = tempfile::Builder::new()
        .prefix("arizonapatches_install_")
        .suffix(".zip")
        .tempfile()
        .map_err(|e| format!("Не удалось создать временный файл: {e}"))?;

    let mut downloaded: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                use std::io::Write;
                tmp.write_all(&chunk)
                    .map_err(|e| format!("Не удалось записать временный файл: {e}"))?;
                downloaded += chunk.len() as u64;
                if last_emit.elapsed() >= std::time::Duration::from_millis(250) {
                    last_emit = std::time::Instant::now();
                    let mb = downloaded as f64 / 1_048_576.0;
                    let pct = if total > 0 {
                        (downloaded * 80 / total) as u32
                    } else {
                        10
                    };
                    emit_patches_progress(app, "download", pct.min(80), &format!("Скачано {mb:.1} МБ..."));
                }
            }
            Ok(None) => break,
            Err(e) => return Err(format!("Ошибка загрузки: {e}")),
        }
    }
    log::info!("download_patches_zip: {used_url} → {downloaded} байт");
    emit_patches_progress(app, "download", 80, "Скачивание завершено");
    Ok(tmp)
}

/// Распаковывает из архива патчей только `#ArizonaPatches.json` и `#ArizonaPatches.dll`
/// (по basename, из любой вложенности — как в Python) в plugins. Защита от zip-slip.
fn extract_patches_zip(
    zip_path: &std::path::Path,
    plugins: &std::path::Path,
) -> Result<usize, String> {
    let file =
        std::fs::File::open(zip_path).map_err(|e| format!("Не удалось открыть архив: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Некорректный архив: {e}"))?;
    if archive.len() > MAX_ZIP_FILES {
        return Err(format!("Слишком много файлов в архиве: {}", archive.len()));
    }
    const WANT: [&str; 2] = ["#ArizonaPatches.json", "#ArizonaPatches.dll"];
    // Суммарный лимит распаковки: от zip-бомбы защищал только лимит числа
    // записей — архив с двумя гигантскими файлами заполнил бы диск
    const MAX_TOTAL: u64 = 64 * 1024 * 1024;
    let mut total: u64 = 0;
    let plugins_real = plugins
        .canonicalize()
        .map_err(|e| format!("preloading_plugins не найдена: {e}"))?;
    let mut extracted = 0;
    for i in 0..archive.len() {
        let (name, is_dir) = {
            let f = archive.by_index(i).map_err(|e| e.to_string())?;
            (f.name().to_string(), f.is_dir())
        };
        if is_dir {
            continue;
        }
        let norm = name.replace('\\', "/");
        if norm.split('/').any(|s| s == "..") {
            return Err(format!("Недопустимый путь в архиве: {name}"));
        }
        let Some(base) = std::path::Path::new(&norm)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
        else {
            continue;
        };
        if !WANT.contains(&base.as_str()) {
            continue;
        }
        let dest = plugins_real.join(&base);
        if !dest.starts_with(&plugins_real) {
            return Err(format!("Zip-slip обнаружен: {name}"));
        }
        let mut src = archive
            .by_index(i)
            .map_err(|e| format!("Ошибка чтения архива: {e}"))?;
        total += src.size();
        if total > MAX_TOTAL {
            return Err("Архив слишком большой".to_string());
        }
        let mut dst = std::fs::File::create(&dest)
            .map_err(|e| format!("Не удалось записать файл: {e}"))?;
        std::io::copy(&mut src, &mut dst)
            .map_err(|e| format!("Ошибка распаковки '{base}': {e}"))?;
        log::info!("download_and_install_patches: извлечён {base}");
        extracted += 1;
    }
    Ok(extracted)
}

/// Скачивает архив патчей с GitHub и ставит `#ArizonaPatches.json`/`#ArizonaPatches.dll`
/// в preloading_plugins (Python download_and_install_patches, v1: стадии
/// download 0-80 → extract 82 → done 100).
#[tauri::command]
pub async fn download_and_install_patches(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    version: Option<String>,
) -> Result<serde_json::Value, String> {
    let _job = match HeavyJobGuard::try_acquire(&state.heavy_job_busy) {
        Ok(g) => g,
        Err(e) => return util::fail_message(e),
    };
    let version = version.unwrap_or_else(|| "v2".to_string());
    // Версия вставляется в URL архива — без проверки ею можно вывести запрос
    // за пределы закреплённого репозитория (см. is_safe_patches_version).
    if !is_safe_patches_version(&version) {
        return util::fail_message(format!("Недопустимая версия патчей: {version}"));
    }
    if util::game_path(&state).is_empty() {
        return util::fail_message("game_path не установлен");
    }
    let plugins = plugins_dir(&state);
    if let Err(e) = std::fs::create_dir_all(&plugins) {
        return util::fail_message(format!("Не удалось создать preloading_plugins: {e}"));
    }
    let urls = patches_download_urls(&version);

    emit_patches_progress(&app, "download", 0, "Подключение к GitHub...");

    // 1. Скачивание во временный файл (зеркала пробуются по очереди)
    let tmp = match download_patches_zip(&app, &urls).await {
        Ok(t) => t,
        Err(e) => {
            emit_patches_progress(&app, "error", 0, &e);
            return util::fail_message(e);
        }
    };

    emit_patches_progress(&app, "extract", 82, "Распаковка архива...");

    // 2. Распаковка: только два файла патчей
    match extract_patches_zip(tmp.path(), &plugins) {
        Ok(0) => {
            let m = "В архиве нет файлов патчей".to_string();
            emit_patches_progress(&app, "error", 0, &m);
            return util::fail_message(m);
        }
        Ok(n) => log::info!("download_and_install_patches: извлечено {n} файл(ов)"),
        Err(e) => {
            emit_patches_progress(&app, "error", 0, &e);
            return util::fail_message(e);
        }
    }

    // 3. Убираем старые копии DLL: `.1` (легаси-переименование) и `.disabled`
    //    (выключенный плагин) — установлена свежая версия, она активна.
    let desc = plugin_descriptor(&state);
    let dll = desc.dll_path(&plugins);
    for stale in [
        std::path::PathBuf::from(format!("{}.1", dll.to_string_lossy())),
        desc.dll_disabled_path(&plugins),
    ] {
        if stale.exists() {
            std::fs::remove_file(&stale).ok();
            log::info!("Removed old disabled DLL: {}", stale.display());
        }
    }

    // 4. Версия в конфиг
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    util::update_config(&state, |cfg| {
        cfg.patches_version = Some(version.clone());
        cfg.patches_last_check = Some(now);
        Ok(())
    })?;

    emit_patches_progress(&app, "done", 100, "Патчи успешно установлены!");
    log::info!("download_and_install_patches: патчи {version} установлены в {}", plugins.display());
    Ok(serde_json::json!({
        "success": true,
        "message": "Патчи успешно установлены",
        "version": version,
    }))
}

#[tauri::command]
pub async fn get_patches_latest_version() -> Result<serde_json::Value, String> {
    // Чтение patches/version.txt с GitHub (primary ArzLaunchRepo, fallback ArizonaLauncher)
    let urls = [
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/patches/version.txt",
        "https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/patches/version.txt",
    ];
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
    );
    let mut last_msg = "HTTP 404".to_string();
    for url in urls {
        let resp = match util::http_request(
            reqwest::Method::GET,
            url,
            headers.clone(),
            std::time::Duration::from_secs(15),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                last_msg = e;
                continue;
            }
        };
        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_msg = e.to_string();
                continue;
            }
        };
        let version = util::decode_text_bytes(&bytes).trim().to_string();
        // Версия из version.txt идёт из закреплённого репозитория, но всё
        // равно подставляется в URL — проверяем тем же правилом.
        if status == reqwest::StatusCode::OK && is_safe_patches_version(&version) {
            return Ok(serde_json::json!({
                "success": true,
                "version": version,
                "download_url": patches_download_url(&version)
            }));
        }
        last_msg = format!("HTTP {status}");
    }
    Ok(serde_json::json!({"success": false, "message": last_msg}))
}

#[tauri::command]
pub async fn check_patches_available(version: Option<String>) -> Result<serde_json::Value, String> {
    let version = version.unwrap_or_else(|| "v2".to_string());
    // Аргумент вебвью подставляется в URL зеркал — та же проверка, что в
    // download_and_install_patches.
    if !is_safe_patches_version(&version) {
        return util::fail_message(format!("Недопустимая версия патчей: {version}"));
    }
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
    );
    // Пробуем все зеркала; различаем «не выпущено» и «нет сети».
    let mut any_http_response = false;
    for url in patches_download_urls(&version) {
        match util::http_request(
            reqwest::Method::HEAD,
            &url,
            headers.clone(),
            std::time::Duration::from_secs(10),
        )
        .await
        {
            Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
                return Ok(serde_json::json!({"success": true, "available": true, "url": url, "version": version}));
            }
            Ok(resp) => {
                log::info!("check_patches_available: {url} → HTTP {}", resp.status());
                any_http_response = true;
            }
            Err(e) => log::warn!("check_patches_available: {url}: {e}"),
        }
    }
    if any_http_response {
        Ok(serde_json::json!({"success": true, "available": false,
            "message": format!("Патчи {} пока недоступны. Следите за обновлениями!", version)}))
    } else {
        Ok(serde_json::json!({"success": true, "available": false,
            "message": "Не удалось проверить доступность. Проверьте подключение к интернету."}))
    }
}

#[tauri::command]
pub async fn check_patches_update_status() -> Result<serde_json::Value, String> {
    // Python: манифест updates/patches.json на GitHub
    let url = "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/updates/patches.json";
    let resp = match util::http_request(
        reqwest::Method::GET,
        url,
        reqwest::header::HeaderMap::new(),
        std::time::Duration::from_secs(15),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return Ok(serde_json::json!({"success": false, "message": e.to_string()})),
    };
    if resp.status() != reqwest::StatusCode::OK {
        return Ok(serde_json::json!({"success": false, "message": format!("HTTP {}", resp.status())}));
    }
    let text = match resp.text().await {
        Ok(t) => t,
        Err(e) => return Ok(serde_json::json!({"success": false, "message": e.to_string()})),
    };
    let data: serde_json::Value = match serde_json::from_str(text.trim()) {
        Ok(d) => d,
        Err(_) => return Ok(serde_json::json!({"success": false, "message": "Некорректный манифест"})),
    };
    Ok(serde_json::json!({
        "success": true,
        "released": data.get("released").and_then(|v| v.as_bool()).unwrap_or(false),
        "latest_version": data.get("latest_version").map(|v| v.to_string().trim_matches('"').to_string()).unwrap_or_default(),
        "notes": data.get("notes").map(|v| v.to_string().trim_matches('"').to_string()).unwrap_or_default(),
    }))
}

/// Экспорт настроек патчей в JSON-файл через системный диалог сохранения.
/// async: blocking_save_file из sync-команды исполняется на main-потоке и
/// блокирует его на всё время открытого диалога (окно «Не отвечает»).
#[tauri::command]
pub async fn export_patches(app: tauri::AppHandle, data: serde_json::Value) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;

    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let picked = app
        .dialog()
        .file()
        .set_title("Сохранить настройки патчей")
        .set_file_name(&format!("ArizonaPatches_{}.json", ts))
        .add_filter("JSON файл", &["json"])
        .blocking_save_file();

    let Some(picked) = picked else {
        return util::fail_message("Отменено");
    };
    let path = match picked {
        tauri_plugin_dialog::FilePath::Path(p) => p,
        tauri_plugin_dialog::FilePath::Url(u) => u
            .to_file_path()
            .map_err(|_| "Некорректный путь".to_string())?,
    };

    // Pretty JSON — тем же сериализатором, что и write_patches_inner
    let mut buf: Vec<u8> = Vec::new();
    {
        use serde::Serialize;
        let mut ser = serde_json::Serializer::with_formatter(
            &mut buf,
            serde_json::ser::PrettyFormatter::with_indent(b"    "),
        );
        data.serialize(&mut ser).map_err(|e| e.to_string())?;
    }
    match std::fs::write(&path, &buf) {
        Ok(_) => {
            log::info!("export_patches: сохранён {}", path.display());
            Ok(serde_json::json!({"success": true, "message": format!("Сохранено: {}", path.to_string_lossy())}))
        }
        Err(e) => Ok(serde_json::json!({"success": false, "message": e.to_string()})),
    }
}

/// Импорт настроек патчей из JSON-файла через системный диалог открытия.
/// Только читает и валидирует файл — запись делает фронтенд (после показа
/// diff-подтверждения), бэкап перед записью создаёт write_patches_inner.
#[tauri::command]
pub async fn import_patches(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;

    let picked = app
        .dialog()
        .file()
        .set_title("Открыть файл настроек патчей")
        .add_filter("JSON файл", &["json"])
        .blocking_pick_file();

    let Some(picked) = picked else {
        return util::fail_message("Отменено");
    };
    let path = match picked {
        tauri_plugin_dialog::FilePath::Path(p) => p,
        tauri_plugin_dialog::FilePath::Url(u) => u
            .to_file_path()
            .map_err(|_| "Некорректный путь".to_string())?,
    };

    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            return Ok(serde_json::json!({"success": false, "message": format!("Не удалось прочитать файл: {}", e)}))
        }
    };
    // Python: уб строки, начинающиеся с // (JSON с комментариями)
    let cleaned: String = raw
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    let data: serde_json::Value = match serde_json::from_str(&cleaned) {
        Ok(d) => d,
        Err(e) => return Ok(serde_json::json!({"success": false, "message": format!("Ошибка JSON: {}", e)})),
    };
    let Some(obj) = data.as_object() else {
        return util::fail_message("Файл не содержит настроек патчей");
    };

    // Вложенный формат {"patches": {...}} — разворачиваем до плоского:
    // в #ArizonaPatches.json пишется только плоский map патчей.
    let is_nested = obj.get("patches").map(|p| p.is_object()).unwrap_or(false);
    let flat: serde_json::Map<String, serde_json::Value> = if is_nested {
        obj["patches"].as_object().cloned().unwrap_or_default()
    } else {
        obj.clone()
    };
    // Считаем именно bool-ключи, а не только true: конфиг «всё выключено» —
    // валиден (как в install_patches_file).
    let bool_count = flat.values().filter(|v| v.as_bool().is_some()).count();
    if bool_count == 0 {
        return util::fail_message("Файл не содержит настроек патчей");
    }

    let flat_val = serde_json::Value::Object(flat);
    let diff = diff_vs_current_patches(&state, &flat_val);
    log::info!(
        "import_patches: выбран {}, настроек {}, diff changed={} added={} removed={}",
        path.display(),
        bool_count,
        diff["changed"].as_array().map(|a| a.len()).unwrap_or(0),
        diff["added"].as_array().map(|a| a.len()).unwrap_or(0),
        diff["removed"].as_array().map(|a| a.len()).unwrap_or(0),
    );
    Ok(serde_json::json!({
        "success": true,
        "data": flat_val,
        "keys_count": bool_count,
        "filename": path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
        "diff": diff
    }))
}

/// Максимум размера JSON-файла патчей — лимит фронта на drag&drop (5 МБ).
const MAX_PATCHES_JSON_BYTES: usize = 5 * 1024 * 1024;

/// Принимает .json файл (base64 из drag&drop) и кладёт его как
/// #ArizonaPatches.json в preloading_plugins. Политика как у import_patches:
/// только JSON-объект с настройками (bool-значения), вложенный формат
/// {"patches": {...}} разворачивается до плоского map — иначе файл сломает
/// редактор патчей. Запись через write_patches_inner: бэкап + pretty-сериализация.
#[tauri::command(async)]
pub fn install_patches_file(
    state: State<'_, AppState>,
    filename: String,
    content_b64: String,
) -> Result<serde_json::Value, String> {
    if util::game_path(&state).is_empty() {
        return util::fail_message("Путь к игре не установлен");
    }
    use base64::Engine;
    let content = match base64::engine::general_purpose::STANDARD.decode(content_b64.trim()) {
        Ok(b) => b,
        Err(e) => return util::fail_message(format!("Некорректный base64: {e}")),
    };
    if content.len() > MAX_PATCHES_JSON_BYTES {
        return util::fail_message(format!(
            "Файл слишком большой: {} байт (лимит {} МБ)",
            content.len(),
            MAX_PATCHES_JSON_BYTES / 1024 / 1024
        ));
    }
    let raw = match String::from_utf8(content) {
        Ok(s) => s,
        Err(_) => return util::fail_message("Файл не является текстом UTF-8"),
    };
    let cleaned = match util::clean_patches_text(&raw) {
        Ok(c) => c,
        Err(e) => return util::fail_message(format!("Неверный формат JSON: {e}")),
    };
    let data: serde_json::Value = match serde_json::from_str(&cleaned) {
        Ok(d) => d,
        Err(e) => return util::fail_message(format!("Неверный формат JSON: {e}")),
    };
    // Та же политика, что у import_patches/install_patch_preset: только объект
    // с настройками (bool-значения), в #ArizonaPatches.json пишется плоский map.
    let Some(flat) = patches_flat(&data) else {
        return util::fail_message("Файл не содержит настроек патчей");
    };
    let bool_count = flat.values().filter(|v| v.as_bool().is_some()).count();
    if bool_count == 0 {
        return util::fail_message("Файл не содержит настроек патчей");
    }
    let flat_val = serde_json::Value::Object(flat);
    let written = write_patches_inner(&state, &flat_val);
    if written.get("success").and_then(|s| s.as_bool()) != Some(true) {
        return Ok(written);
    }
    log::info!("install_patches_file: установлено {bool_count} настроек из {filename}");
    Ok(serde_json::json!({"success": true, "message": format!("Патчи обновлены из {filename}")}))
}

// ==================== Presets ====================

/// Пресеты патчей: `configs.txt` с GitHub (fallback-репозитории, как у moonloader).
#[tauri::command]
pub async fn fetch_patch_presets() -> Result<serde_json::Value, String> {
    let urls = [
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/configs.txt",
        "https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/configs.txt",
    ];
    let mut last_err = "Неизвестная ошибка".to_string();
    for url in urls {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CACHE_CONTROL,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            url,
            headers,
            std::time::Duration::from_secs(10),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let text = util::decode_text_bytes(&bytes);
        if status == 404 {
            last_err = format!("Файл configs.txt не найден (404): {url}");
            continue;
        }
        if status != 200 {
            last_err = format!("HTTP {status}: {url}");
            continue;
        }
        let data = parse_catalog_txt(&text);
        log::info!("fetch_patch_presets: {} пресетов с {url}", data.len());
        if data.is_empty() {
            last_err = format!("configs.txt не содержит блоков [config] ({url})");
            continue;
        }
        return Ok(serde_json::json!({"success": true, "data": data}));
    }
    util::fail_message(format!("Не удалось загрузить список пресетов: {last_err}"))
}

/// Скачивает JSON-конфиг пресета по ссылке и пишет в #ArizonaPatches.json.
#[tauri::command]
pub async fn install_patch_preset(
    state: State<'_, AppState>,
    url: String,
) -> Result<serde_json::Value, String> {
    let _job = match HeavyJobGuard::try_acquire(&state.heavy_job_busy) {
        Ok(g) => g,
        Err(e) => return util::fail_message(e),
    };
    if util::game_path(&state).is_empty() {
        return util::fail_message("Путь к патчам не установлен. Сначала укажи путь к игре.");
    }
    let bytes = match fetch_catalog_url(&url, MAX_PRESET_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            return Ok(serde_json::json!({"success": false, "message": format!("Ошибка загрузки: {e}"), "stage": "downloading"}))
        }
    };
    let raw = util::decode_text_bytes(&bytes);
    let cleaned = match util::clean_patches_text(&raw) {
        Ok(c) => c,
        Err(e) => return util::fail_message(format!("Неверный формат JSON: {e}")),
    };
    let data: serde_json::Value = match serde_json::from_str(&cleaned) {
        Ok(d) => d,
        Err(e) => return util::fail_message(format!("Неверный формат JSON: {e}")),
    };
    let Some(obj) = data.as_object() else {
        return util::fail_message("Файл не содержит настроек патчей");
    };
    // Вложенный формат {"patches": {...}} — разворачиваем до плоского (как import_patches)
    let is_nested = obj.get("patches").map(|p| p.is_object()).unwrap_or(false);
    let flat: serde_json::Map<String, serde_json::Value> = if is_nested {
        obj["patches"].as_object().cloned().unwrap_or_default()
    } else {
        obj.clone()
    };
    let bool_count = flat.values().filter(|v| v.as_bool().is_some()).count();
    if bool_count == 0 {
        return util::fail_message("Файл не содержит настроек патчей");
    }
    let flat_val = serde_json::Value::Object(flat);
    let written = write_patches_inner(&state, &flat_val);
    if written.get("success").and_then(|s| s.as_bool()) != Some(true) {
        return Ok(written);
    }
    log::info!("install_patch_preset: установлено {bool_count} настроек из {url}");
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Установлено {bool_count} настроек"),
        "keys_count": bool_count,
    }))
}

/// Кэш схемы патчей в памяти (Python _patches_schema_cache). Храним пару
/// «ключ запроса → схема»: вызов с кастомным schema_url не должен
/// отравлять кэш для дефолтных вызовов без него (аудит Б2).
static PATCHES_SCHEMA_CACHE: std::sync::Mutex<Option<(String, serde_json::Value)>> =
    std::sync::Mutex::new(None);

/// Схема патчей V2 с GitHub (categories/settings); при ошибке фронт падает
/// на зашитый FALLBACK_PATCHES_SCHEMA.
///
/// `schema_url` — необязательный адрес из `plugin.json`: плагин может
/// обновлять свою панель отдельно от лаунчера. Если он не задан или битый —
/// используются прежние адреса.
#[tauri::command]
pub async fn fetch_patches_schema(schema_url: Option<String>) -> Result<serde_json::Value, String> {
    // Ключ кэша: кастомный URL или «default» — кэш общий, но срабатывает
    // только для того же варианта запроса
    let cache_key = schema_url.clone().unwrap_or_default();
    if let Ok(cache) = PATCHES_SCHEMA_CACHE.lock() {
        if let Some((k, data)) = cache.as_ref() {
            if *k == cache_key {
                return Ok(serde_json::json!({"success": true, "data": data, "cached": true}));
            }
        }
    }
    let mut urls: Vec<String> = Vec::new();
    if let Some(url) = schema_url {
        let url = url.trim();
        // Аудит Б2: URL из plugin.json — это URL вебвью, поэтому та же
        // SSRF-политика, что у картинок/каталогов (только https префикс —
        // недостаточно: 127.0.0.1/приватные хосты проходили).
        if url.starts_with("https://") && url.len() <= 2048 {
            if let Err(msg) = check_image_url(url) {
                log::warn!("fetch_patches_schema: schema_url отклонён ({msg}): {url}");
            } else if validate_host_resolves_public(&reqwest::Url::parse(url)
                .map_err(|_| "Недопустимый адрес".to_string())?
                .host_str()
                .unwrap_or_default())
            .await
            .is_ok()
            {
                urls.push(url.to_string());
            } else {
                log::warn!("fetch_patches_schema: schema_url отклонён (DNS/хост): {url}");
            }
        }
    }
    urls.push("https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/patches_schema.json".to_string());
    urls.push("https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/patches_schema.json".to_string());
    let mut last_err = "Неизвестная ошибка".to_string();
    for url in urls {
        let url = url.as_str();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CACHE_CONTROL,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match validated_get(url, headers, std::time::Duration::from_secs(10)).await {
            Ok(r) => r,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if status == 404 {
            last_err = format!("patches_schema.json не найден (404): {url}");
            continue;
        }
        if status != 200 {
            last_err = format!("HTTP {status}: {url}");
            continue;
        }
        let text = util::decode_text_bytes(&bytes);
        let parsed: serde_json::Value = match serde_json::from_str(text.trim()) {
            Ok(d) => d,
            Err(e) => {
                last_err = format!("Некорректный JSON ({url}): {e}");
                continue;
            }
        };
        // Минимальная валидация структуры (как в Python)
        let ok = parsed.get("settings").map(|s| s.is_array()).unwrap_or(false)
            && parsed.get("categories").map(|c| c.is_array()).unwrap_or(false);
        if !ok {
            last_err = format!("Схема должна содержать массивы 'categories' и 'settings' ({url})");
            continue;
        }
        log::info!("fetch_patches_schema: загружена схема с {url}");
        if let Ok(mut cache) = PATCHES_SCHEMA_CACHE.lock() {
            *cache = Some((cache_key.clone(), parsed.clone()));
        }
        return Ok(serde_json::json!({"success": true, "data": parsed}));
    }
    util::fail_message(format!("Не удалось загрузить схему патчей: {last_err}"))
}

// ==================== Update ====================

// ==================== Установка / обновление / починка игры ====================
//
// Ядро — модуль game_update (порт az-proto): манифест game.json с CDN,
// правила проверки официального лаунчера (нет файла / размер / mtime /
// md5 с кэшем), качка по одному файлу с фоллбэком на резервный CDN.

use crate::game_update::engine::{self, Event, Job, Mode};

/// Вариант графики из настроек (`game_update_future` в launcher_settings,
/// default true) — ручной переключатель пользователя.
fn game_update_future(state: &AppState) -> bool {
    state
        .config
        .lock()
        .ok()
        .and_then(|c| {
            c.launcher_settings
                .extra
                .get("game_update_future")
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(true)
}

/// Лимит скорости качки в байтах/с из настроек. Основной ключ —
/// «game_update_limit_bps» (байт/с, ровно то, что выбрал юзер; 0/нет =
/// без ограничения); старые конфиги, где был лишь «game_update_limit_mb»
/// (МБ/с), конвертируем — там 0 тоже «без лимита», а 1+ МБ/с прижимаем
/// к 1 МБ/с, чтобы дробные значения не превращались в ноль.
fn game_update_limit(state: &AppState) -> u64 {
    let (bps, mb) = state
        .config
        .lock()
        .ok()
        .map(|c| {
            (
                c.launcher_settings.extra.get("game_update_limit_bps").cloned(),
                c.launcher_settings.extra.get("game_update_limit_mb").cloned(),
            )
        })
        .unwrap_or((None, None));
    // JSON мог сохранить дробь/отрицательное — каст в u64 в Rust
    // сатурируется (NaN и минус → 0)
    let to_u64 = |v: Option<serde_json::Value>| -> Option<u64> {
        v.and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
    };
    if let Some(bps) = to_u64(bps) {
        return bps;
    }
    match to_u64(mb).unwrap_or(0) {
        0 => 0,
        // saturating: значение из extra-настроек может быть любым —
        // переполнение в debug паниковало бы всю команду
        n => n.max(1).saturating_mul(1_048_576),
    }
}

/// canonicalize без verbatim-префикса `\\?\` (и `\\?\UNC\`): canonicalize на
/// Windows возвращает именно его, а такие пути ломают explorer/open и режут
/// глаз в конфиге/логах. Используется для путей, попадающих в config.json
/// и сравнение consent (обе стороны обязаны нормализоваться одинаково).
fn canonicalize_norm(p: &Path) -> std::io::Result<PathBuf> {
    let c = p.canonicalize()?;
    let s = c.as_os_str().to_string_lossy();
    if let Some(x) = s.strip_prefix(r"\\?\UNC\") {
        return Ok(PathBuf::from(format!(r"\\{x}")));
    }
    if let Some(x) = s.strip_prefix(r"\\?\") {
        return Ok(PathBuf::from(x.to_string()));
    }
    Ok(c)
}

/// Целевая папка игры: game_path в конфиге — путь до exe, файлы манифеста
/// лежат рядом с ним. Если game_path — папка, используем её как есть.
/// Если путь вообще не существует (файл переименовали/удалили), но он с
/// расширением — считаем это путём до exe и берём родителя, иначе все
/// файлы манифеста «не найдутся» и проверка потребует качать всё.
type Exclusions = std::collections::BTreeMap<String, Vec<String>>;

fn exclusion_key(target: &std::path::Path) -> String {
    target.canonicalize().unwrap_or_else(|_| target.to_owned())
        .to_string_lossy().to_lowercase()
}

fn read_exclusions(state: &AppState) -> Result<Exclusions, String> {
    match std::fs::read(state.config_path.with_file_name("game-exclusions.json")) {
        Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Exclusions::new()),
        Err(e) => Err(e.to_string()),
    }
}

fn excluded_paths(state: &AppState, target: &std::path::Path) -> Result<Vec<String>, String> {
    Ok(read_exclusions(state)?.remove(&exclusion_key(target)).unwrap_or_default())
}

#[tauri::command]
pub async fn game_exclusions(
    state: State<'_, AppState>, action: String, paths: Option<Vec<String>>,
    path: Option<String>, root: Option<String>,
) -> Result<serde_json::Value, String> {
    let target = resolve_game_target(&util::game_path(&state))
        .ok_or("Сначала выберите папку игры")?;
    let key = exclusion_key(&target);
    if action != "list" && root.as_deref() != Some(&key) {
        return Err("Папка игры изменилась. Откройте список заново".into());
    }
    let base = target.canonicalize().map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    if action == "list" || action == "browse" {
        let dir = base.join(path.as_deref().unwrap_or_default())
            .canonicalize().map_err(|e| e.to_string())?;
        if !dir.starts_with(&base) {
            return Err("Папка за пределами сборки".into());
        }
        for item in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            let kind = item.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() || kind.is_file() {
                entries.push(serde_json::json!({
                    "name": item.file_name().to_string_lossy(), "dir": kind.is_dir()
                }));
            }
        }
    } else if action != "save" {
        return Err("Неизвестное действие".into());
    }
    let guard = state.game_update_cancel.lock().map_err(|e| e.to_string())?;
    if action == "save" && guard.is_some() {
        return Err("Дождитесь окончания обновления".into());
    }
    let mut all = read_exclusions(&state)?;
    let list = all.entry(key.clone()).or_default();
    if action == "save" {
        let selected = paths.ok_or("Нет списка исключений")?;
        // Нового файла из плана обновления ещё может не быть на диске.
        for entry in &selected {
            if entry.is_empty() || entry.contains('\\') || entry.contains(':')
                || entry.split('/').any(|part| matches!(part, "" | "." | "..")) {
                return Err("Некорректный путь".into());
            }
        }
        *list = selected;
    }
    let result = serde_json::json!({"root":key,"folder":target,"paths":list,"entries":entries});
    if action == "save" {
        let file = state.config_path.with_file_name("game-exclusions.json");
        let temp = file.with_extension("tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        std::fs::rename(temp, file).map_err(|e| e.to_string())?;
    }
    Ok(result)
}

fn resolve_game_target(gp: &str) -> Option<PathBuf> {
    if gp.is_empty() {
        return None;
    }
    let p = PathBuf::from(gp);
    if p.is_file() {
        return p.parent().map(|x| x.to_path_buf());
    }
    if p.is_dir() || p.extension().is_none() {
        return Some(p);
    }
    p.parent()
        .filter(|x| !x.as_os_str().is_empty())
        .map(|x| x.to_path_buf())
}

/// Захватить единственную задачу установки/обновления. Повторный вызов
/// до завершения — ошибка. Возвращает (флаг отмены, флаг паузы).
fn claim_game_job(
    state: &AppState,
) -> Result<
    (
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ),
    String,
> {
    use std::sync::atomic::AtomicBool;
    let mut g = state
        .game_update_cancel
        .lock()
        .map_err(|e| e.to_string())?;
    if g.is_some() {
        return Err("Установка/обновление игры уже выполняется".into());
    }
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    *g = Some(flag.clone());
    let pause = std::sync::Arc::new(AtomicBool::new(false));
    if let Ok(mut p) = state.game_update_pause.lock() {
        *p = Some(pause.clone());
    }
    Ok((flag, pause))
}

fn release_game_job(state: &AppState) {
    if let Ok(mut g) = state.game_update_cancel.lock() {
        *g = None;
    }
    if let Ok(mut p) = state.game_update_pause.lock() {
        *p = None;
    }
}

/// Отпускает задачу при выходе из scope — в том числе при панике движка:
/// без этого паника между claim и release навсегда оставляла слот
/// занятым («Установка/обновление уже выполняется» до перезапуска).
struct GameJobGuard<'a>(&'a AppState);

impl Drop for GameJobGuard<'_> {
    fn drop(&mut self) {
        release_game_job(self.0);
    }
}

/// Слот единственной «тяжёлой» установки (патчи / лаунчер / пресет патчей):
/// общий AtomicBool в AppState, освобождается при выходе из scope, в т.ч.
/// при панике. Раньше двойной клик «Установить» вёл к параллельной
/// распаковке двух zip в один dll (аудит Б9).
struct HeavyJobGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> HeavyJobGuard<'a> {
    fn try_acquire(flag: &'a std::sync::atomic::AtomicBool) -> Result<Self, String> {
        use std::sync::atomic::Ordering;
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map(|_| Self(flag))
            .map_err(|_| "Установка уже выполняется — подожди завершения".to_string())
    }
}

impl Drop for HeavyJobGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Проверка: манифест + план (только чтение). Фронт ждёт ответ синхронно
/// и показывает кнопку «Обновить» при needs_update.
#[tauri::command]
pub async fn check_update_api(
    state: State<'_, AppState>,
    game_path: Option<String>,
    preview: Option<bool>,
) -> Result<serde_json::Value, String> {
    let gp = game_path
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| util::game_path(&state));
    let target = resolve_game_target(&gp)
        .ok_or_else(|| "game_path не установлен".to_string())?;
    let documents = state.documents_path.clone();

    let job = Job {
        mode: Mode::Check,
        cdn_main: engine::DEFAULT_CDN_MAIN.into(),
        cdn_reserve: engine::DEFAULT_CDN_RESERVE.into(),
        excluded: excluded_paths(&state, &target)?,
        target,
        // Вариант графики: ручной переключатель из настроек.
        future: game_update_future(&state),
        documents,
        speed_limit: game_update_limit(&state),
    };

    let (_flat, plan) = crate::game_update::engine::build_plan(
        &job,
        &crate::game_update::downloader::client(),
        &|ev| {
            if let Event::Log(m) = ev {
                log::info!("[game-check] {m}");
            }
        },
        &std::sync::atomic::AtomicBool::new(false),
    )
    .await
    .map_err(|e| format!("{e:#}"))?;

    let mut changes = Vec::new();
    if preview == Some(true) {
        use crate::game_update::verify::Action;
        for item in &plan.items {
            let action = match item.action {
                Action::Download => "download",
                Action::Delete => "delete",
                Action::DateFix => "date",
                Action::Mkdir => "mkdir",
            };
            changes.push(serde_json::json!({
                "path": item.entry.rel.replace('\\', "/"),
                "action": action,
                "size": item.entry.size,
                "reason": item.reason,
            }));
        }
    }

    let needs_update = plan.download_count > 0;
    let message = if needs_update {
        format!(
            "Требуется обновление: {} файлов ({:.2} ГБ)",
            plan.download_count,
            engine::gb(plan.download_bytes)
        )
    } else {
        "Игра в актуальном состоянии".to_string()
    };
    log::info!(
        "check_update_api: {message} (дат поправить {}, папок создать {})",
        plan.date_fix,
        plan.mkdir_count
    );

    Ok(serde_json::json!({
        "success": true,
        "needs_update": needs_update,
        "message": message,
        "files": plan.download_count,
        "root": exclusion_key(&job.target),
        "changes": changes,
        "bytes": plan.download_bytes,
        "date_fix": plan.date_fix,
        "mkdir": plan.mkdir_count,
        "deletes": plan.delete_count,
    }))
}

/// Игра запущена? (независимая проверка — не трогает edge выхода
/// was_running из is_gta_running, чтобы watcher статуса-строки
/// по-прежнему увидел «игра вышла» сам).
fn gta_process_running() -> bool {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys.processes()
        .values()
        .any(|p| p.name().to_string_lossy().eq_ignore_ascii_case("gta_sa.exe"))
}

/// Запуск Apply/Repair в фоне. События — `launcher-install-progress`
/// (stage: 'dl' | 'done' | 'error'), фронт уже слушает этот хаб.
/// `target_override` — установка в выбранную папку (не из game_path);
/// после успеха путь пишется в конфиг.
fn spawn_game_job(
    app: tauri::AppHandle,
    state: &AppState,
    mode: Mode,
    future: bool,
    target_override: Option<PathBuf>,
) -> Result<serde_json::Value, String> {
    let target = match &target_override {
        Some(t) => t.clone(),
        None => {
            let gp = util::game_path(state);
            resolve_game_target(&gp)
                .ok_or_else(|| "game_path не установлен".to_string())?
        }
    };
    if gta_process_running() {
        return Ok(serde_json::json!({
            "success": false,
            "message": "Игра запущена — закрой её перед установкой/обновлением"
        }));
    }
    let excluded = excluded_paths(state, &target)?;
    let (cancel, pause) = claim_game_job(state)?;

    let job = Job {
        mode,
        cdn_main: engine::DEFAULT_CDN_MAIN.into(),
        cdn_reserve: engine::DEFAULT_CDN_RESERVE.into(),
        target: target.clone(),
        excluded,
        future,
        documents: state.documents_path.clone(),
        // Лимит качки из настроек (0 — без лимита).
        speed_limit: game_update_limit(state),
    };
    let write_path_target = target_override.is_some();

    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        // Отпустит задачу при любом выходе из таска, включая панику engine::run
        let _job_guard = GameJobGuard(&state);
        let started = std::time::Instant::now();
        log::info!("game_update: старт ({})", job.mode.title());

        let on_event = |ev: Event| match ev {
            Event::Log(m) => log::info!("[game] {m}"),
            Event::Progress {
                files_done,
                files_total,
                bytes_done,
                bytes_total,
                current,
                speed,
            } => {
                let pct = if bytes_total > 0 {
                    ((bytes_done as f64 / bytes_total as f64) * 100.0) as u32
                } else {
                    0
                };
                let speed_mb = speed as f64 / 1_048_576.0;
                // files_* = 0 на стадии проверки — тогда не показываем счётчик.
                let files = if files_total > 0 {
                    format!("файлы {files_done}/{files_total}, ")
                } else {
                    String::new()
                };
                let message = if speed > 0 {
                    format!("{files}{current} — {speed_mb:.1} МБ/с")
                } else {
                    format!("{files}{current}")
                };
                if let Err(e) = app.emit(
                    "launcher-install-progress",
                    serde_json::json!({
                        "stage": "dl",
                        "progress": pct.min(99),
                        "message": message,
                    }),
                ) {
                    // горячий цикл — debug, чтобы не заспамить лог частыми отказами
                    log::debug!("emit launcher-install-progress(dl): {e}");
                }
            }
            Event::Finished { ok, text } => {
                if let Err(e) = app.emit(
                    "launcher-install-progress",
                    serde_json::json!({
                        "stage": if ok { "done" } else { "error" },
                        "progress": if ok { 100 } else { 0 },
                        "message": text,
                    }),
                ) {
                    log::warn!("emit launcher-install-progress(finish): {e}");
                }
            }
        };

        let result = engine::run(&job, &on_event, &cancel, &pause).await;
        let (ok, text) = match &result {
            Ok(text) => {
                log::info!(
                    "game_update: готово за {:.1} с — {text}",
                    started.elapsed().as_secs_f64()
                );
                (true, text.clone())
            }
            Err(e) => {
                let msg = format!("{e:#}");
                log::warn!(
                    "game_update: ошибка за {:.1} с — {msg}",
                    started.elapsed().as_secs_f64()
                );
                (false, msg)
            }
        };
        // Свежая установка: путь до exe пишем в конфиг, чтобы лаунчер
        // «ожил» (проверка, кнопка Обновить, запуск). Заодно закрываем
        // связку «установка → запуск» (пункт 3): ищем Air-лаунчер в папке
        // и выставляем метод запуска, работающий из коробки — лаунчер
        // есть → «air» (иначе прелоады не внедряются), нет → «native».
        if ok && write_path_target {
            let exe = job.target.join("gta_sa.exe");
            if exe.is_file() {
                let st = app.state::<AppState>();
                let p = exe.to_string_lossy().to_string();
                let launcher = find_launcher_exe(&job.target);
                match util::update_config(&st, |cfg| {
                    cfg.game_path = p.clone();
                    match &launcher {
                        Some((lp, _)) => {
                            cfg.launcher_path = lp.to_string_lossy().to_string();
                            cfg.launch_method = "air".to_string();
                        }
                        None => {
                            cfg.launcher_path = String::new();
                            cfg.launch_method = "native".to_string();
                        }
                    }
                    Ok(())
                }) {
                    Ok(_) => log::info!(
                        "game_update: game_path → {p}; launcher: {}; method: {}",
                        launcher.as_ref().map(|(lp, _)| lp.display().to_string()).unwrap_or_else(|| "не найден".into()),
                        if launcher.is_some() { "air" } else { "native" }
                    ),
                    Err(e) => log::warn!("game_update: не удалось записать game_path в конфиг: {e}"),
                }
            }
        }
        on_event(Event::Finished { ok, text });
    });

    Ok(serde_json::json!({"success": true, "started": true}))
}

#[tauri::command]
pub async fn download_update_api(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    spawn_game_job(app, &state, Mode::Apply, game_update_future(&state), None)
}

/// Починка: MD5 у всех файлов + res-записи.
#[tauri::command]
pub async fn repair_game_api(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    future: Option<bool>,
) -> Result<serde_json::Value, String> {
    let future = future.unwrap_or_else(|| game_update_future(&state));
    spawn_game_job(app, &state, Mode::Repair, future, None)
}

/// Установка игры в выбранную папку: системный диалог выбора папки,
/// затем тот же движок Apply (создаёт папки + качает все файлы манифеста).
/// После успеха game_path пишется в конфиг (см. spawn_game_job).
#[tauri::command]
pub async fn install_game_api(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    future: Option<bool>,
) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;

    let busy = state
        .game_update_cancel
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    if busy {
        return util::fail_message("Установка/обновление уже выполняется");
    }

    let picked = app
        .dialog()
        .file()
        .set_title("Куда установить игру? Выбери папку")
        .blocking_pick_folder();

    let Some(picked) = picked else {
        return util::fail_message("Папка не выбрана");
    };
    let target = match picked {
        tauri_plugin_dialog::FilePath::Path(p) => p,
        tauri_plugin_dialog::FilePath::Url(u) => u
            .to_file_path()
            .map_err(|_| "Некорректный путь".to_string())?,
    };
    let future = future.unwrap_or_else(|| game_update_future(&state));
    log::info!("game_update: выбрана папка установки {}", target.display());
    spawn_game_job(app, &state, Mode::Apply, future, Some(target))
}

/// Установка игры в конкретную папку без диалога выбора
/// (для «Указать путь вручную» → пустая папка → подтверждение).
/// Принимается только папка, выбранная пользователем в нативном диалоге
/// select_game_path (код EMPTY_FOLDER) — consent хранится в AppState,
/// как у install_game_api (там его даёт сам диалог).
#[tauri::command]
pub async fn install_game_to_folder(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    folder: String,
    future: Option<bool>,
) -> Result<serde_json::Value, String> {
    let busy = state
        .game_update_cancel
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    if busy {
        return util::fail_message("Установка/обновление уже выполняется");
    }

    let target = PathBuf::from(&folder);
    if !target.is_dir() {
        return util::fail_message("Папка не существует");
    }
    let target = match canonicalize_norm(&target) {
        Ok(t) => t,
        Err(e) => return util::fail_message(format!("Не удалось разрешить путь папки: {e}")),
    };
    // Consent: папка должна совпадать с последним выбором в нативном диалоге.
    let consented = state
        .last_picked_empty_folder
        .lock()
        .map(|picked| picked.as_ref() == Some(&target))
        .unwrap_or(false);
    if !consented {
        return util::fail_message("Папка не подтверждена выбором в диалоге — укажите её через «Указать путь вручную»");
    }
    // Пустая папка, как в маркере EMPTY_FOLDER: папка с игрой обновляется
    // или чинится, а не переустанавливается насквозь.
    if target.join("gta_sa.exe").exists() {
        return util::fail_message("В папке уже есть gta_sa.exe — используйте обновление или починку игры");
    }
    let future = future.unwrap_or_else(|| game_update_future(&state));
    log::info!("game_update: установка в указанную папку {}", target.display());
    spawn_game_job(app, &state, Mode::Apply, future, Some(target))
}

/// Отмена активной установки/обновления/починки.
#[tauri::command]
pub fn cancel_game_update(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let flag = state
        .game_update_cancel
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    match flag {
        Some(f) => {
            f.store(true, std::sync::atomic::Ordering::Relaxed);
            log::info!("game_update: запрошена отмена");
            Ok(serde_json::json!({"success": true}))
        }
        None => Ok(serde_json::json!({"success": false, "message": "Нечего отменять"})),
    }
}

/// Поставить/снять паузу качки. `paused=true` — качка ждёт, false — продолжает.
#[tauri::command]
pub fn pause_game_update(
    state: State<'_, AppState>,
    paused: bool,
) -> Result<serde_json::Value, String> {
    let flag = state
        .game_update_pause
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    match flag {
        Some(f) => {
            f.store(paused, std::sync::atomic::Ordering::Relaxed);
            log::info!("game_update: пауза={paused}");
            Ok(serde_json::json!({"success": true, "paused": paused}))
        }
        None => Ok(serde_json::json!({"success": false, "message": "Нечего ставить на паузу"})),
    }
}

/// Статус: выполняется ли сейчас установка/обновление игры и на паузе ли она.
#[tauri::command]
pub fn game_update_status(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let busy = state
        .game_update_cancel
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    let paused = state
        .game_update_pause
        .lock()
        .map(|g| g.as_ref().map(|f| f.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(false))
        .unwrap_or(false);
    Ok(serde_json::json!({"busy": busy, "paused": paused}))
}

// ==================== Установка лаунчера Air v8 ====================
//
// Архив лаунчера: единственный ArizonaLauncher8.0_byAIR.exe, метод Store,
// шифрование ZipCrypto (пароль 1111) — распаковка через
// `ZipArchive::by_index_decrypt` (crate zip 2.x, ZipCrypto не требует
// фичи aes-crypto). Отдельный архив preloading_plugins.zip — без пароля.

/// Архив лаунчера Air v8 (ZipCrypto, пароль `LAUNCHER_V8_ZIP_PASSWORD`).
const LAUNCHER_V8_ZIP_URL: &str =
    "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/others/ArizonaLauncher8.0_byAIR.zip";
const LAUNCHER_V8_ZIP_PASSWORD: &[u8] = b"1111";
/// Архив папки прелоадинга (без пароля, содержит `preloading_plugins/...`).
const PRELOADING_ZIP_URL: &str =
    "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/others/preloading_plugins.zip";
/// Максимум файлов в архиве (аналог `_MAX_ZIP_FILES` в Python).
const MAX_ZIP_FILES: usize = 5000;

/// Прогресс для фронта: событие `launcher-install-progress` →
/// `window._onLauncherInstallProgress` (слушатель в src/tauri-bridge.js).
/// stage: 'dl' | 'extract' | 'install' | 'done' | 'error', progress 0-100.
fn emit_install_progress(app: &tauri::AppHandle, stage: &str, progress: u32, message: &str) {
    use tauri::Emitter;
    if let Err(e) = app.emit(
        "launcher-install-progress",
        serde_json::json!({
            "stage": stage,
            "progress": progress,
            "message": message,
        }),
    ) {
        log::warn!("emit_install_progress({stage}): {e}");
    }
}

/// Скачивает URL во временный zip-файл, эмитя прогресс `pct_from..=pct_to`
/// не чаще раза в ~200мс. HTTP-таймауты: connect 15с, весь запрос 600с.
async fn download_to_temp(
    app: &tauri::AppHandle,
    url: &str,
    pct_from: u32,
    pct_to: u32,
    message: &str,
) -> Result<tempfile::NamedTempFile, String> {
    let client = reqwest::Client::builder()
        .no_proxy() // см. game_update::downloader::client
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(600))
        .user_agent("Mozilla/5.0")
        .build()
        .map_err(|e| format!("Не удалось создать HTTP-клиент: {e}"))?;

    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Ошибка загрузки: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Ошибка загрузки: HTTP {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);

    let mut tmp = tempfile::Builder::new()
        .prefix("arizona_launcher_install_")
        .suffix(".zip")
        .tempfile()
        .map_err(|e| format!("Не удалось создать временный файл: {e}"))?;

    emit_install_progress(app, "dl", pct_from, message);

    let span = (pct_to - pct_from) as u64;
    const LIMIT: u64 = 1024 * 1024 * 1024;
    if total > LIMIT { return Err("Архив слишком большой".into()); }
    let mut downloaded: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                use std::io::Write;
                downloaded += chunk.len() as u64;
                if downloaded > LIMIT { return Err("Архив слишком большой".into()); }
                tmp.write_all(&chunk)
                    .map_err(|e| format!("Не удалось записать временный файл: {e}"))?;
                if last_emit.elapsed() >= std::time::Duration::from_millis(200) {
                    last_emit = std::time::Instant::now();
                    let mb = downloaded as f64 / 1_048_576.0;
                    let pct = if total > 0 {
                        (pct_from + (downloaded * span / total) as u32).min(pct_to)
                    } else {
                        pct_from
                    };
                    emit_install_progress(app, "dl", pct, &format!("Скачано {mb:.1} МБ..."));
                }
            }
            Ok(None) => break,
            Err(e) => return Err(format!("Ошибка загрузки: {e}")),
        }
    }
    log::info!("download_to_temp: {url} → {downloaded} байт");
    emit_install_progress(app, "dl", pct_to, message);
    Ok(tmp)
}

/// Что распаковывать из архива лаунчера.
#[derive(Clone, Copy)]
enum ZipExtractMode {
    /// Полная установка — все файлы.
    All,
    /// Только exe (установка/обновление лаунчера).
    ExeOnly,
    /// Только записи внутри preloading_plugins/ (сохранением структуры).
    PreloadingOnly,
}

/// Распаковка zip во folder_path. `password` — Some для ZipCrypto-архива
/// (для незашифрованных записей пароль игнорируется). Защита от zip-slip:
/// в путях архива не бывает "..", итоговый путь обязан быть внутри folder.
fn extract_launcher_zip(
    app: &tauri::AppHandle,
    zip_path: &std::path::Path,
    folder: &std::path::Path,
    password: Option<&[u8]>,
    mode: ZipExtractMode,
    progress: (u32, u32),
) -> Result<usize, String> {
    let file =
        std::fs::File::open(zip_path).map_err(|e| format!("Не удалось открыть архив: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Некорректный архив: {e}"))?;
    if archive.len() > MAX_ZIP_FILES {
        return Err(format!(
            "Слишком много файлов в архиве: {} > {MAX_ZIP_FILES}",
            archive.len()
        ));
    }
    let folder_real = folder
        .canonicalize()
        .map_err(|e| format!("Папка игры недоступна: {e}"))?;

    // Узнаём суммарный размер выбранных файлов, чтобы показывать живой
    // прогресс, пока большой exe копируется из архива.
    let mut total_bytes = 0u64;
    for i in 0..archive.len() {
        let f = archive
            .by_index_raw(i)
            .map_err(|e| format!("Не удалось прочитать запись архива: {e}"))?;
        let norm = f.name().replace('\\', "/");
        let selected = match mode {
            ZipExtractMode::All => true,
            ZipExtractMode::ExeOnly => norm.to_ascii_lowercase().ends_with(".exe"),
            ZipExtractMode::PreloadingOnly => norm.contains("preloading_plugins"),
        };
        if !f.is_dir() && selected {
            total_bytes = total_bytes.saturating_add(f.size());
        }
    }

    let stage = tempfile::tempdir_in(&folder_real).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    let mut has_exe = false;
    let mut extracted = 0usize;
    let mut copied_total = 0u64;
    let mut last_progress = std::time::Instant::now();
    for i in 0..archive.len() {
        // Имя/тип записи — в отдельном блоке, чтобы не держить мут-заем архива
        let (name, is_dir) = {
            let f = archive
                // by_index пытается открыть запись без пароля и на ZipCrypto
                // завершается PasswordRequiredToDecrypt ещё до вызова decrypt ниже.
                // Для метаданных используем raw-доступ без распаковки.
                .by_index_raw(i)
                .map_err(|e| format!("Не удалось прочитать запись архива: {e}"))?;
            (f.name().to_string(), f.is_dir())
        };
        if is_dir {
            continue;
        }
        let norm = name.replace('\\', "/");
        if norm.split('/').any(|seg| seg == "..") || norm.starts_with('/') {
            return Err(format!("Недопустимый путь в архиве: {name}"));
        }

        let is_preloading = norm.contains("preloading_plugins");
        let is_exe = norm.to_ascii_lowercase().ends_with(".exe");
        let should = match mode {
            ZipExtractMode::All => true,
            ZipExtractMode::ExeOnly => is_exe,
            ZipExtractMode::PreloadingOnly => is_preloading,
        };
        if !should {
            continue;
        }

        // preloading_plugins — сохраняем структуру каталогов, остальное — basename
        let rel = if is_preloading {
            norm[norm.find("preloading_plugins").unwrap()..].to_string()
        } else {
            match std::path::Path::new(&norm).file_name() {
                Some(base) => base.to_string_lossy().to_string(),
                None => continue,
            }
        };
        if rel.contains(':') || rel.starts_with('/') { return Err("Недопустимый путь".into()); }
        let dest = stage.path().join(&rel);
        has_exe |= is_exe && !is_preloading;
        files.push(rel.clone());
        if !dest.starts_with(stage.path()) {
            return Err(format!("Zip-slip обнаружен: {name}"));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Не удалось создать папку: {e}"))?;
        }
        let mut src = match password {
            Some(pw) => archive
                .by_index_decrypt(i, pw)
                .map_err(|e| format!("Не удалось распаковать '{name}': {e}"))?,
            None => archive
                .by_index(i)
                .map_err(|e| format!("Не удалось распаковать '{name}': {e}"))?,
        };
        let mut dst =
            std::fs::File::create(&dest).map_err(|e| format!("Не удалось записать файл: {e}"))?;
        let file_size = src.size();
        let mut copied_file = 0u64;
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            use std::io::{Read, Write};
            let n = src
                .read(&mut buffer)
                .map_err(|e| format!("Ошибка чтения '{name}': {e}"))?;
            if n == 0 {
                break;
            }
            if copied_total + copied_file + n as u64 > 2 * 1024 * 1024 * 1024 {
                return Err("Превышен лимит распаковки".into());
            }
            dst.write_all(&buffer[..n])
                .map_err(|e| format!("Ошибка распаковки '{name}': {e}"))?;
            copied_file += n as u64;
            if last_progress.elapsed() >= std::time::Duration::from_millis(200) {
                last_progress = std::time::Instant::now();
                let (from, to) = progress;
                let span = to.saturating_sub(from) as u64;
                let done = copied_total.saturating_add(copied_file);
                let pct = if total_bytes > 0 {
                    (from + (done.saturating_mul(span) / total_bytes) as u32).min(to)
                } else {
                    from
                };
                let mb = done as f64 / 1_048_576.0;
                let total_mb = total_bytes as f64 / 1_048_576.0;
                emit_install_progress(
                    app,
                    "extract",
                    pct,
                    &format!("Распаковка: {mb:.0} из {total_mb:.0} МБ..."),
                );
            }
        }
        copied_total = copied_total.saturating_add(copied_file);
        if file_size > 0 && copied_file < file_size {
            return Err(format!("Файл '{name}' распакован не полностью"));
        }
        if last_progress.elapsed() >= std::time::Duration::from_millis(200)
            || copied_total >= total_bytes
        {
            let (from, to) = progress;
            let span = to.saturating_sub(from) as u64;
            let pct = if total_bytes > 0 {
                (from + (copied_total.saturating_mul(span) / total_bytes) as u32).min(to)
            } else {
                to
            };
            emit_install_progress(app, "extract", pct, "Распаковка архива...");
            last_progress = std::time::Instant::now();
        }
        log::info!("extract_launcher_zip: {}", dest.display());
        extracted += 1;
    }
    if !matches!(mode, ZipExtractMode::PreloadingOnly) && !has_exe {
        return Err("В архиве отсутствует EXE".into());
    }
    publish_archive(&folder_real, stage.path(), &files)?;
    Ok(extracted)
}

/// Публикуем только полностью распакованные файлы. При ошибке восстанавливаем
/// заменённые файлы в обратном порядке.
fn publish_archive(root: &Path, stage: &Path, files: &[String]) -> Result<(), String> {
    let backup = tempfile::tempdir_in(root).map_err(|e| e.to_string())?;
    let mut changes = Vec::new();
    let result = (|| -> std::io::Result<()> {
        for (i, rel) in files.iter().enumerate() {
            let dest = crate::game_update::engine::confined_join(root, rel)
                .map_err(std::io::Error::other)?;
            std::fs::create_dir_all(dest.parent().unwrap())?;
            let old = backup.path().join(i.to_string());
            let exists = dest.try_exists()?;
            if exists {
                if !dest.is_file() {
                    return Err(std::io::Error::other("Ожидался файл"));
                }
                std::fs::rename(&dest, &old)?;
            }
            changes.push((dest.clone(), exists.then_some(old)));
            std::fs::rename(stage.join(rel), dest)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        for (dest, old) in changes.into_iter().rev() {
            let restored = match old {
                Some(path) => std::fs::rename(path, dest),
                None if dest.exists() => std::fs::remove_file(dest),
                None => Ok(()),
            };
            if let Err(e) = restored {
                return Err(format!("{error}. Ошибка восстановления: {e}. Копии: {}", backup.keep().display()));
            }
        }
        return Err(error.to_string());
    }
    Ok(())
}

/// Папка preloading_plugins установлена (как в get_install_action): есть хоть
/// один файл, кроме конфига патчера и его бэкапов.
fn has_preloading_plugins(folder: &std::path::Path) -> bool {
    preloading_installed(folder)
}

/// Тело установки: скачивание → распаковка → обновление launcher_path.
/// Ошибка — текст для фронта (эмит 'error' делает вызывающая команда).
async fn launcher_install_run(
    app: &tauri::AppHandle,
    state: &AppState,
    folder_path: &str,
    install_type: &str,
) -> Result<(), String> {
    let folder = std::path::Path::new(folder_path);
    // preloading ставим при полной установке и по запросу; upgrade_to_v8 —
    // только если папки вдруг нет (по action её быть не должно)
    let install_launcher = install_type != "install_preloading_only";
    let need_preloading = matches!(install_type, "choose_version" | "install_preloading_only")
        || !has_preloading_plugins(folder);

    if install_type == "upgrade_to_v8" {
        // Старые процессы лаунчеров блокируют удаление их exe — но убиваем
        // их только ПОСЛЕ успешной загрузки нового архива (см. ниже)
        log::info!("launcher_install_run: upgrade_to_v8, отложенное завершение старых процессов");
    }

    // ── Этап 1: архив лаунчера (ZipCrypto, пароль) ──
    if install_launcher {
        emit_install_progress(app, "dl", 1, "Подключение к GitHub...");
        let zip = download_to_temp(
            app,
            LAUNCHER_V8_ZIP_URL,
            0,
            80,
            "Скачивание архива лаунчера...",
        )
        .await?;
        if install_type == "upgrade_to_v8" {
            tauri::async_runtime::spawn_blocking(kill_all_launchers)
                .await.map_err(|e| e.to_string())?;
        }
        emit_install_progress(app, "extract", 82, "Распаковка архива...");
        let mode = if install_type == "choose_version" {
            ZipExtractMode::All
        } else {
            ZipExtractMode::ExeOnly
        };
        let app_owned = app.clone();
        let folder_owned = folder.to_path_buf();
        let extracted = tauri::async_runtime::spawn_blocking(move || {
            extract_launcher_zip(
                &app_owned,
                zip.path(),
                &folder_owned,
                Some(LAUNCHER_V8_ZIP_PASSWORD),
                mode,
                (82, 84),
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        log::info!("start_launcher_install: извлечено файлов лаунчера: {extracted}");
        if extracted == 0 {
            return Err("Исполняемый файл лаунчера не найден в архиве".to_string());
        }
    }

    // ── Этап 2: preloading_plugins (без пароля), если его нет ──
    if need_preloading {
        emit_install_progress(app, "dl", 84, "Скачивание preloading_plugins...");
        let zip =
            download_to_temp(app, PRELOADING_ZIP_URL, 84, 92, "Скачивание preloading_plugins...")
                .await?;
        emit_install_progress(app, "extract", 94, "Распаковка preloading_plugins...");
        let app_owned = app.clone();
        let folder_owned = folder.to_path_buf();
        let extracted = tauri::async_runtime::spawn_blocking(move || {
            extract_launcher_zip(
                &app_owned,
                zip.path(),
                &folder_owned,
                None,
                ZipExtractMode::PreloadingOnly,
                (94, 95),
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        log::info!("start_launcher_install: извлечено файлов preloading: {extracted}");
        if extracted == 0 || !has_preloading_plugins(folder) {
            return Err("Папка preloading_plugins не найдена после распаковки".to_string());
        }
    }

    // ── Этап 3: финализация — путь к лаунчеру в конфиг ──
    emit_install_progress(app, "install", 96, "Установка файлов...");
    match find_launcher_exe(folder) {
        Some((exe, _)) => {
            let exe_str = exe.to_string_lossy().to_string();
            log::info!("start_launcher_install: launcher_path = {exe_str}");
            util::update_config(state, |cfg| {
                cfg.launcher_path = exe_str.clone();
                Ok(())
            })?;
        }
        None => log::warn!("start_launcher_install: exe лаунчера не найден в {folder_path}"),
    }
    Ok(())
}

#[tauri::command]
pub async fn start_launcher_install(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    folder_path: String,
    version: Option<String>,
    install_type: Option<String>,
) -> Result<serde_json::Value, String> {
    let _job = match HeavyJobGuard::try_acquire(&state.heavy_job_busy) {
        Ok(g) => g,
        Err(e) => return util::fail_message(e),
    };
    let version = version.unwrap_or_else(|| "v8".to_string());
    if version != "v8" {
        return util::fail_message(format!("Поддерживается только версия v8 (получена: {version})"));
    }
    let install_type = install_type.unwrap_or_else(|| "choose_version".to_string());
    const VALID_TYPES: [&str; 4] = [
        "choose_version",
        "install_launcher_only",
        "install_preloading_only",
        "upgrade_to_v8",
    ];
    if !VALID_TYPES.contains(&install_type.as_str()) {
        return util::fail_message(format!("Установка не требуется (action: {install_type})"));
    }

    let folder = std::path::Path::new(&folder_path);
    if !folder.is_dir() {
        return util::fail_message("Папка игры не найдена");
    }
    // Папка обязана быть папкой игры: без gta_sa.exe ставить лаунчер некуда.
    // Раньше action "error" от install_action_for_folder не прерывал установку
    // (abort только на "none") — веб-вызов мог развернуть архив в любую папку.
    if !folder.join("gta_sa.exe").exists() {
        return util::fail_message("gta_sa.exe не найден — укажите папку с игрой");
    }
    // Дополнительная проверка: нужная версия уже стоит — не качаем
    // (чисто файловая проверка: установку вызывают явно, метод не важен)
    if let Ok(info) = install_action_for_folder(&folder_path) {
        if info["action"] == "none" {
            let msg = info["message"].as_str().unwrap_or("Лаунчер уже установлен");
            return util::fail_message(msg);
        }
    }

    log::info!("start_launcher_install: folder={folder_path} version={version} type={install_type}");
    match launcher_install_run(&app, &state, &folder_path, &install_type).await {
        Ok(()) => {
            emit_install_progress(&app, "done", 100, "Установка завершена");
            log::info!("start_launcher_install: УСТАНОВКА ЗАВЕРШЕНА УСПЕШНО ({folder_path})");
            util::ok_true()
        }
        Err(e) => {
            log::error!("start_launcher_install: {e}");
            emit_install_progress(&app, "error", 0, &e);
            util::fail_message(e)
        }
    }
}

// ==================== Moonloader ====================

/// Путь к `moonloader/` рядом с gta_sa.exe — 1-в-1 как `_get_moonloader_dir` в Python.
/// Ошибка — текст для фронта («Путь к игре не установлен» / «Папка moonloader не найдена»).
fn moonloader_dir(state: &AppState) -> Result<PathBuf, String> {
    let gp = util::game_path(state);
    if gp.is_empty() {
        return Err("Путь к игре не установлен".to_string());
    }
    let dir = std::path::Path::new(&gp)
        .parent()
        .map(|p| p.join("moonloader"))
        .ok_or_else(|| "Invalid game path".to_string())?;
    if !dir.is_dir() {
        return Err("Папка moonloader не найдена".to_string());
    }
    Ok(dir)
}

/// Имя файла без обходов путей: только basename, никаких `..`, `/`, `\`.
fn safe_script_name(name: &str) -> Result<&str, String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
    {
        return Err("Недопустимое имя файла".to_string());
    }
    Ok(name)
}

#[tauri::command(async)]
pub fn get_moonloader_scripts(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let dir = match moonloader_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => return util::fail_message(e.to_string()),
    };
    let mut scripts: Vec<serde_json::Value> = Vec::new();
    for entry in entries.flatten() {
        // Только файлы, без подпапок
        match entry.file_type() {
            Ok(t) if t.is_file() => {}
            _ => continue,
        }
        let name = entry.file_name().to_string_lossy().to_string();
        // Активный = не заканчивается на .disabled
        let (real_name, enabled) = match name.strip_suffix(".disabled") {
            Some(base) => (base.to_string(), false),
            None => (name, true),
        };
        // Только скриптовые расширения
        let ext = match std::path::Path::new(&real_name).extension() {
            Some(e) => e.to_string_lossy().to_lowercase(),
            None => continue,
        };
        if !matches!(ext.as_str(), "lua" | "cs" | "asi" | "luac") {
            continue;
        }
        scripts.push(serde_json::json!({
            "name": real_name,
            "ext": ext,
            "enabled": enabled,
            "full_path": entry.path().to_string_lossy(),
        }));
    }
    scripts.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
    });
    Ok(serde_json::json!({
        "success": true,
        "scripts": scripts,
        "dir": dir.to_string_lossy(),
    }))
}

#[tauri::command(async)]
pub fn toggle_moonloader_script(
    state: State<'_, AppState>,
    script_name: String,
    enable: bool,
) -> Result<serde_json::Value, String> {
    let dir = match moonloader_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let name = match safe_script_name(&script_name) {
        Ok(n) => n,
        Err(e) => return util::fail_message(e),
    };
    let enabled_path = dir.join(name);
    let disabled_path = dir.join(format!("{}.disabled", name));

    let result = if enable {
        // Включить: убрать .disabled
        if disabled_path.exists() {
            std::fs::rename(&disabled_path, &enabled_path)
        } else if !enabled_path.exists() {
            return util::fail_message(format!("Файл не найден: {}", name));
        } else {
            return util::ok_true();
        }
    } else {
        // Выключить: добавить .disabled
        if enabled_path.exists() {
            std::fs::rename(&enabled_path, &disabled_path)
        } else if !disabled_path.exists() {
            return util::fail_message(format!("Файл не найден: {}", name));
        } else {
            return util::ok_true();
        }
    };
    match result {
        Ok(_) => util::ok_true(),
        Err(e) => util::fail_message(e.to_string()),
    }
}

#[tauri::command(async)]
pub fn delete_moonloader_script(
    state: State<'_, AppState>,
    filename: String,
) -> Result<serde_json::Value, String> {
    let dir = match moonloader_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let name = match safe_script_name(&filename) {
        Ok(n) => n,
        Err(e) => return util::fail_message(e),
    };
    // Пробуем оба варианта: обычный и .disabled
    let candidates = [dir.join(name), dir.join(format!("{}.disabled", name))];
    let mut deleted: Vec<String> = Vec::new();
    for path in &candidates {
        if path.exists() {
            if let Err(e) = std::fs::remove_file(path) {
                return util::fail_message(e.to_string());
            }
            deleted.push(path.file_name().unwrap_or_default().to_string_lossy().to_string());
        }
    }
    if deleted.is_empty() {
        return util::fail_message(format!("Файл не найден: {}", name));
    }
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Удалён: {}", deleted.join(", ")),
    }))
}

#[tauri::command]
pub fn open_moonloader_folder(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let dir = match moonloader_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    open::that(&dir).map_err(|e| e.to_string())?;
    util::ok_true()
}

/// Парсер блоков `[секция]` с парами `key = value` — как `_parse_catalog_txt` в v1.
/// Комментарии (`#`), пустые строки и строки без `=` пропускаются.
fn parse_catalog_txt(text: &str) -> Vec<serde_json::Value> {
    let mut blocks: Vec<serde_json::Value> = Vec::new();
    let mut current: Option<serde_json::Map<String, serde_json::Value>> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(block) = current.take() {
                blocks.push(serde_json::Value::Object(block));
            }
            current = Some(serde_json::Map::new());
            continue;
        }
        if let Some(block) = current.as_mut() {
            if let Some(eq) = line.find('=') {
                let key = line[..eq].trim().to_string();
                let val = line[eq + 1..].trim().to_string();
                block.insert(key, serde_json::Value::String(val));
            }
        }
    }
    if let Some(block) = current {
        blocks.push(serde_json::Value::Object(block));
    }
    blocks
}

/// Безопасное имя файла — basename без путей/`..`. Запрещено только то, что
/// Windows не позволяет в имени (служебные `< > : " / \ | ? *`, управляющие
/// символы) плюс зарезервированные имена устройств. Остальное — легально:
/// реальные скрипты с маркета называются `#ArzMarket[3-57].lua`, и прежний
/// whitelist (`буквы/цифры/._-()`) их отвергал с «Недопустимые символы».
fn safe_script_filename(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Пустое имя файла".to_string());
    }
    let cleaned = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(format!("Недопустимое имя файла: {name}"));
    }
    if cleaned.chars().count() > 240 {
        return Err(format!("Слишком длинное имя файла: {cleaned}"));
    }
    let ok = !cleaned.chars().any(|c| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
    });
    if !ok {
        return Err(format!("Недопустимые символы в имени файла: {cleaned}"));
    }
    // CON/NUL/COM1... Windows не создаёт даже с расширением — не доводим
    // до невнятной ошибки fs::write.
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    ) {
        return Err(format!("Зарезервированное имя Windows: {cleaned}"));
    }
    Ok(cleaned.to_string())
}

#[tauri::command]
pub async fn fetch_moonloader_catalog() -> Result<serde_json::Value, String> {
    let urls = [
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/Lua/lua.txt",
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/refs/heads/main/Lua/lua.txt",
        "https://github.com/halfik24/ArzLaunchRepo/raw/main/Lua/lua.txt",
        // Fallback из v1 (старый репо, теперь под halfik24)
        "https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/moonloader.txt",
    ];
    let mut last_err = String::new();
    for url in urls {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CACHE_CONTROL,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::PRAGMA,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            url,
            headers,
            std::time::Duration::from_secs(20),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                log::error!("fetch_moonloader_catalog: {url}: {e}");
                last_err = e;
                continue;
            }
        };
        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if status != reqwest::StatusCode::OK {
            last_err = format!("HTTP {status}");
            continue;
        }
        let text = util::decode_text_bytes(&bytes);
        let data = parse_catalog_txt(&text);
        if data.is_empty() {
            last_err = "пустой каталог".to_string();
            continue;
        }
        log::info!("fetch_moonloader_catalog: {} скриптов с {url}", data.len());
        return Ok(serde_json::json!({"success": true, "data": data}));
    }
    Ok(serde_json::json!({
        "success": false,
        "message": if last_err.is_empty() {
            "Каталог недоступен".to_string()
        } else {
            format!("Не удалось загрузить каталог: {last_err}")
        }
    }))
}

#[tauri::command]
pub async fn install_moonloader_script(
    state: State<'_, AppState>,
    url: String,
    filename: String,
) -> Result<serde_json::Value, String> {
    // Папка moonloader рядом с gta_sa.exe (та же логика, что в v1)
    let ml_dir = match moonloader_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    // Безопасное имя файла (whitelist как в v1)
    let safe_name = match safe_script_filename(&filename) {
        Ok(n) => n,
        Err(e) => return util::fail_message(e),
    };
    // Только скрипты MoonLoader: каталог/D&D не должны уметь положить exe
    if let Err(e) = check_file_extension(&safe_name, &[".lua", ".luac"]) {
        return util::fail_message(e);
    }
    // Скачиваем скрипт
    let bytes = match fetch_catalog_url(&url, MAX_SCRIPT_BYTES).await {
        Ok(b) => b,
        Err(e) => return util::fail_message(format!("Ошибка загрузки: {e}")),
    };
    let dest = ml_dir.join(&safe_name);
    if let Err(e) = std::fs::write(&dest, &bytes) {
        return util::fail_message(format!("Не удалось записать файл: {e}"));
    }
    log::info!("Скрипт установлен: {}", dest.display());
    Ok(serde_json::json!({"success": true, "message": format!("Установлен: {safe_name}")}))
}

/// Whitelist расширений для D&D/каталожных установок: safe_script_filename
/// не ограничивает расширение, и вебвью иначе мог положить evil.exe в
/// moonloader (автозагрузка .asi) или dll в корень игры (аудит Б8).
/// `allowed` — с точкой, регистронезависимо.
fn check_file_extension(name: &str, allowed: &[&str]) -> Result<(), String> {
    let dot = match name.rfind('.') {
        Some(d) => d,
        None => return Err("Файл без расширения".to_string()),
    };
    let ext = name[dot..].to_ascii_lowercase();
    if allowed.iter().any(|a| a.eq_ignore_ascii_case(&ext)) {
        Ok(())
    } else {
        Err(format!(
            "Недопустимое расширение «{ext}»: ожидалось {}",
            allowed.join(", ")
        ))
    }
}

/// Принимает .lua файл (base64 из drag&drop) и кладёт его в папку moonloader.
#[tauri::command(async)]
pub fn install_lua_file(
    state: State<'_, AppState>,
    filename: String,
    content_b64: String,
) -> Result<serde_json::Value, String> {
    let dir = match moonloader_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(format!("{e}. Сначала укажи путь к игре.")),
    };
    let name = match safe_script_filename(&filename) {
        Ok(n) => n,
        Err(e) => return util::fail_message(e),
    };
    if let Err(e) = check_file_extension(&name, &[".lua", ".luac"]) {
        return util::fail_message(e);
    }
    use base64::Engine;
    let encoded = content_b64.trim();
    if encoded.len() as u64 > MAX_SCRIPT_BYTES.div_ceil(3) * 4 {
        return util::fail_message("Скрипт слишком большой");
    }
    let content = match base64::engine::general_purpose::STANDARD.decode(encoded) {
        Ok(b) if b.len() as u64 <= MAX_SCRIPT_BYTES => b,
        Ok(_) => return util::fail_message("Скрипт слишком большой"),
        Err(e) => return util::fail_message(format!("Некорректный base64: {e}")),
    };
    let dest = dir.join(name);
    if let Err(e) = std::fs::write(&dest, &content) {
        return util::fail_message(format!("Не удалось записать файл: {e}"));
    }
    log::info!("install_lua_file: установлен {} ({} байт)", dest.display(), content.len());
    Ok(serde_json::json!({"success": true, "message": format!("Скрипт '{filename}' установлен в moonloader")}))
}

// ==================== Libraries ====================

/// Каталог библиотек `libraries.txt`: ArzLaunchRepo, фолбэк — старый ArizonaLauncher (v1).
#[tauri::command]
pub async fn fetch_libraries_catalog() -> Result<serde_json::Value, String> {
    let urls = [
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/libraries.txt",
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/refs/heads/main/libraries.txt",
        "https://github.com/halfik24/ArzLaunchRepo/raw/main/libraries.txt",
        // Fallback из v1
        "https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/libraries.txt",
    ];
    let mut last_err = String::new();
    for url in urls {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CACHE_CONTROL,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            url,
            headers,
            std::time::Duration::from_secs(20),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                log::error!("fetch_libraries_catalog: {url}: {e}");
                last_err = e;
                continue;
            }
        };
        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if status != reqwest::StatusCode::OK {
            last_err = format!("HTTP {status}");
            continue;
        }
        let text = util::decode_text_bytes(&bytes);
        let data = parse_catalog_txt(&text);
        if data.is_empty() {
            last_err = "пустой каталог".to_string();
            continue;
        }
        log::info!("fetch_libraries_catalog: {} библиотек с {url}", data.len());
        return Ok(serde_json::json!({"success": true, "data": data}));
    }
    Ok(serde_json::json!({
        "success": false,
        "message": if last_err.is_empty() {
            "Каталог библиотек недоступен".to_string()
        } else {
            format!("Не удалось загрузить каталог библиотек: {last_err}")
        }
    }))
}

/// Выбор канонической папки библиотек внутри `moonloader/`: существующая
/// непустая `lib/` либо `libraries/`, иначе создаётся `lib/` (приоритет —
/// 1-в-1 как `_get_lib_dir` в v1). Чистая функция — тестируется напрямую.
fn moonloader_lib_dir_from(ml_dir: &std::path::Path) -> Result<PathBuf, String> {
    for cand in ["lib", "libraries"] {
        let p = ml_dir.join(cand);
        if p.is_dir() {
            let non_empty = std::fs::read_dir(&p)
                .map(|mut it| it.next().is_some())
                .unwrap_or(false);
            if non_empty {
                return Ok(p);
            }
        }
    }
    let canon = ml_dir.join("lib");
    std::fs::create_dir_all(&canon)
        .map_err(|e| format!("Не удалось создать {}: {e}", canon.display()))?;
    Ok(canon)
}

/// Каноническая папка библиотек из состояния приложения.
fn moonloader_lib_dir(state: &AppState) -> Result<PathBuf, String> {
    let ml = moonloader_dir(state)?;
    moonloader_lib_dir_from(&ml)
}

/// Расширения файлов-библиотек (прочие файлы при скане пропускаем).
fn is_lib_file(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("lua") | Some("luac") | Some("dll") | Some("so") | Some("cs") | Some("asi")
    )
}

/// Имя библиотеки из имени файла: `mimgui.lua` → `mimgui`, `x.luac` → `x`,
/// `GifPlayerLua.dll` → `GifPlayerLua` (иначе имя либы из dll не совпадёт с каталогом).
fn lib_file_stem(fname: &str) -> String {
    let lower = fname.to_ascii_lowercase();
    for ext in [".luac", ".lua", ".dll", ".asi", ".cs", ".so"] {
        if lower.ends_with(ext) && fname.len() > ext.len() {
            return fname[..fname.len() - ext.len()].to_string();
        }
    }
    fname.to_string()
}

/// Сканирует папку либ. Файлы в корне: `mimgui.lua` → «mimgui».
/// Подпапки: `samp/events.lua` → «samp.events», а `mimgui/mimgui.lua` и
/// `foo/init.lua` → «mimgui» / «foo» (чинит рассинхрон имён с каталогом).
fn scan_installed_libs(lib_dir: &std::path::Path) -> Vec<serde_json::Value> {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<String, (Vec<String>, u64)> = BTreeMap::new();
    let entries = match std::fs::read_dir(lib_dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_file() {
            if !is_lib_file(&path) {
                continue;
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let g = groups.entry(lib_file_stem(&fname)).or_default();
            g.0.push(fname);
            g.1 += size;
        } else if ft.is_dir() {
            let Ok(sub) = std::fs::read_dir(&path) else { continue };
            for f in sub.flatten() {
                let sfname = f.file_name().to_string_lossy().to_string();
                if sfname.starts_with('.') {
                    continue;
                }
                let spath = f.path();
                if !spath.is_file() || !is_lib_file(&spath) {
                    continue;
                }
                let stem = lib_file_stem(&sfname);
                let key = if stem.eq_ignore_ascii_case(&fname) || stem == "init" {
                    fname.clone()
                } else {
                    format!("{fname}.{stem}")
                };
                let size = std::fs::metadata(&spath).map(|m| m.len()).unwrap_or(0);
                let g = groups.entry(key).or_default();
                g.0.push(format!("{fname}/{sfname}"));
                g.1 += size;
            }
        }
    }
    groups
        .into_iter()
        .map(|(name, (files, size))| serde_json::json!({"name": name, "files": files, "size": size}))
        .collect()
}

#[tauri::command(async)]
pub fn list_installed_libraries(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let dir = match moonloader_lib_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    Ok(serde_json::json!({"success": true, "data": scan_installed_libs(&dir)}))
}

/// Безопасная распаковка zip-библиотеки: ВСЁ кладётся в `lib/` с сохранением
/// внутренних путей (префикс `moonloader/` отрезается — такие архивы
/// упакованы под извлечение в корень игры). Пути с `..`, абсолютные и с
/// диском пропускаются. Возвращает записанные относительные пути.
fn extract_lib_zip(bytes: &[u8], lib_dir: &std::path::Path) -> Result<Vec<String>, String> {
    const MAX_ENTRIES: usize = 2000;
    const MAX_TOTAL: u64 = 500 * 1024 * 1024;
    let cursor = std::io::Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(cursor).map_err(|e| format!("Некорректный архив: {e}"))?;
    if archive.len() > MAX_ENTRIES {
        return Err(format!("Слишком много файлов в архиве: {}", archive.len()));
    }
    let stage = tempfile::tempdir_in(lib_dir).map_err(|e| e.to_string())?;
    let mut written: Vec<String> = Vec::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if !entry.is_file() {
            continue;
        }
        let raw = entry.name().replace('\\', "/");
        // Защита от zip-slip: компонент ".." (подстрока ".." в имени вида
        // `ver..1.lua` — легитимна и раньше отбрасывалась)
        if raw.starts_with('/')
            || raw.split('/').any(|s| s == "..")
            || raw.chars().take(2).any(|c| c == ':')
        {
            log::warn!("extract_lib_zip: пропущен небезопасный путь: {raw}");
            continue;
        }
        total += entry.size();
        if total > MAX_TOTAL {
            return Err("Архив слишком большой".to_string());
        }
        // Архивы вида `moonloader/lib/x.lua` распаковываются как `lib/x.lua`,
        // а `moonloader/x.lua` — как просто `x.lua` (архив упакован под корень игры)
        let rel = raw
            .strip_prefix("moonloader/lib/")
            .or_else(|| raw.strip_prefix("moonloader/"))
            .unwrap_or(&raw);
        if rel.is_empty() || rel.ends_with('/') {
            continue;
        }
        if rel.starts_with('/') || rel.contains(':') { return Err("Недопустимый путь".into()); }
        let dest = stage.path().join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = std::fs::File::create(&dest)
            .map_err(|e| format!("Не удалось записать {rel}: {e}"))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| format!("Ошибка записи {rel}: {e}"))?;
        written.push(rel.to_string());
    }
    if written.is_empty() {
        return Err("В архиве нет файлов".to_string());
    }
    publish_archive(lib_dir, stage.path(), &written)?;
    Ok(written)
}

/// Уже ли установлен целевой файл одиночной либы (`path` относительно lib/).
fn lib_path_is_installed(lib_dir: &std::path::Path, rel: &str) -> bool {
    lib_dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
        .is_file()
}

#[tauri::command]
pub async fn install_library(
    state: State<'_, AppState>,
    name: String,
    url: String,
    path: Option<String>,
) -> Result<serde_json::Value, String> {
    let name = name.trim();
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        return util::fail_message("Недопустимое имя библиотеки");
    }
    let lib_dir = match moonloader_lib_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let rel_path = path.as_deref().map(str::trim).filter(|p| !p.is_empty());
    if let Some(p) = rel_path {
        if p.starts_with('/') || p.starts_with('\\') || p.contains("..") || p.contains(':') {
            return util::fail_message(format!("Недопустимый путь: {p}"));
        }
    }
    // Уже установлено? Сначала по целевому файлу (точно), затем по имени (как в v1).
    if let Some(p) = rel_path {
        if lib_path_is_installed(&lib_dir, p) {
            return Ok(serde_json::json!({
                "success": true, "skipped": true,
                "message": format!("{name} уже установлена")
            }));
        }
    } else if scan_installed_libs(&lib_dir)
        .iter()
        .any(|l| l["name"].as_str().map(|n| n.eq_ignore_ascii_case(name)).unwrap_or(false))
    {
        return Ok(serde_json::json!({
            "success": true, "skipped": true,
            "message": format!("{name} уже установлена")
        }));
    }
    // Скачивание
    let bytes = match fetch_catalog_url(&url, MAX_LIB_BYTES).await {
        Ok(b) => b,
        Err(e) => return util::fail_message(format!("Ошибка загрузки: {e}")),
    };
    if bytes.is_empty() {
        return util::fail_message("Пустой файл библиотеки");
    }
    let written: Vec<String> = if bytes.starts_with(b"PK") {
        match extract_lib_zip(&bytes, &lib_dir) {
            Ok(w) => w,
            Err(e) => return util::fail_message(e),
        }
    } else {
        // Одиночный файл: явный путь из каталога либо имя из url / имени библиотеки
        let fname = match rel_path {
            Some(p) => p.to_string(),
            None => {
                let from_url = url.rsplit(['/', '\\']).next().and_then(|b| {
                    let s = b.split(['?', '#']).next().unwrap_or("");
                    if s.is_empty() {
                        None
                    } else {
                        safe_script_filename(s).ok()
                    }
                });
                from_url.unwrap_or_else(|| format!("{name}.lua"))
            }
        };
        let dest_path = lib_dir.join(fname.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = dest_path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return util::fail_message(format!("Не удалось создать папку: {e}"));
            }
        }
        if let Err(e) = std::fs::write(&dest_path, &bytes) {
            return util::fail_message(format!("Не удалось записать файл: {e}"));
        }
        vec![fname]
    };
    log::info!("Библиотека {name} установлена: {}", written.join(", "));
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Установлено: {name} ({} файлов)", written.len()),
        "files": written,
    }))
}

#[tauri::command(async)]
pub fn uninstall_library(
    state: State<'_, AppState>,
    name: String,
) -> Result<serde_json::Value, String> {
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return util::fail_message("Недопустимое имя библиотеки");
    }
    let lib_dir = match moonloader_lib_dir(&state) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let mut deleted: Vec<String> = Vec::new();
    // 1) Файлы в корне lib: name / name.lua / name.luac
    for cand in [name.to_string(), format!("{name}.lua"), format!("{name}.luac")] {
        let p = lib_dir.join(&cand);
        if p.is_file() {
            if let Err(e) = std::fs::remove_file(&p) {
                return util::fail_message(e.to_string());
            }
            deleted.push(cand);
        }
    }
    // 2) Точечное имя: samp.events → lib/samp/events.lua(.luac), папка подметается
    if let Some((dir, rest)) = name.split_once('.') {
        if let Ok(dir_safe) = safe_script_name(dir) {
            let sub = lib_dir.join(dir_safe);
            if sub.is_dir() {
                for cand in [format!("{rest}.lua"), format!("{rest}.luac")] {
                    let p = sub.join(&cand);
                    if p.is_file() {
                        if let Err(e) = std::fs::remove_file(&p) {
                            return util::fail_message(e.to_string());
                        }
                        deleted.push(format!("{dir_safe}/{cand}"));
                    }
                }
                let _ = std::fs::remove_dir(&sub); // сработает только для пустой папки
            }
        }
    }
    // Удаляем только файлы, которые сканер относит к этой библиотеке.
    let folder = lib_dir.join(name);
    if folder.is_dir() {
        for file in ["init.lua", "init.luac", &format!("{name}.lua"), &format!("{name}.luac")] {
            let path = folder.join(file);
            if path.is_file() {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
                deleted.push(format!("{name}/{file}"));
            }
        }
        let _ = std::fs::remove_dir(&folder);
    }
    if deleted.is_empty() {
        return util::fail_message(format!("Библиотека не найдена: {name}"));
    }
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Удалено: {}", deleted.join(", ")),
        "deleted": deleted,
    }))
}

// ==================== Others ====================

/// Папка назначения из каталога others.txt (Python DEST_MAP):
/// root/asi — корень игры, cleo — CLEO, moonloader — moonloader, plugins — plugins.
/// Отсутствующие папки создаются (как в Python _resolve_dest).
fn resolve_dest(state: &AppState, destination: &str) -> Result<PathBuf, String> {
    resolve_dest_no_create(state, destination).map(|dir| {
        if !dir.is_dir() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("Не удалось создать папку {}: {e}", dir.display()))?;
        }
        Ok(dir)
    })?
}

/// resolve_dest без создания папок — для read-only проверок
/// (check_other_installed раньше плодил пустые CLEO/plugins в папке игры).
fn resolve_dest_no_create(state: &AppState, destination: &str) -> Result<PathBuf, String> {
    let game_dir = util::game_dir(state)
        .ok_or_else(|| "Путь к игре не установлен — укажи его в настройках".to_string())?;
    let dir = match destination.to_ascii_lowercase().as_str() {
        "root" | "asi" => game_dir.clone(),
        "cleo" => game_dir.join("CLEO"),
        "plugins" => game_dir.join("plugins"),
        // moonloader должна уже существовать (Python: _get_moonloader_dir → None)
        "moonloader" => moonloader_dir(state)?,
        other => return Err(format!("Неизвестное назначение: {other}")),
    };
    Ok(dir)
}

/// Каталог «Другое»: `others.txt` с GitHub (fallback-репозитории).
#[tauri::command]
pub async fn fetch_others_catalog() -> Result<serde_json::Value, String> {
    let urls = [
        "https://raw.githubusercontent.com/halfik24/ArzLaunchRepo/main/others.txt",
        "https://raw.githubusercontent.com/halfik24/ArizonaLauncher/main/others.txt",
    ];
    let mut last_err = "Неизвестная ошибка".to_string();
    for url in urls {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CACHE_CONTROL,
            reqwest::header::HeaderValue::from_static("no-cache"),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("Mozilla/5.0"),
        );
        let resp = match util::http_request(
            reqwest::Method::GET,
            url,
            headers,
            std::time::Duration::from_secs(10),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if status == 404 {
            last_err = format!("Файл others.txt не найден (404): {url}");
            continue;
        }
        if status != 200 {
            last_err = format!("HTTP {status}: {url}");
            continue;
        }
        let text = util::decode_text_bytes(&bytes);
        let data = parse_catalog_txt(&text);
        log::info!("fetch_others_catalog: {} записей с {url}", data.len());
        // Пустой парс = файл без блоков (или битый) — пробуем следующий источник.
        if !data.is_empty() {
            return Ok(serde_json::json!({"success": true, "data": data}));
        }
        last_err = format!("Каталог others.txt пуст: {url}");
    }
    util::fail_message(format!("Не удалось загрузить каталог others.txt: {last_err}"))
}

/// Скачивает файл из каталога «Другое» и кладёт его в папку назначения.
#[tauri::command]
pub async fn install_other_file(
    state: State<'_, AppState>,
    url: String,
    filename: String,
    destination: String,
) -> Result<serde_json::Value, String> {
    let dest_dir = match resolve_dest(&state, &destination) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let name = match safe_script_filename(&filename) {
        Ok(n) => n,
        Err(e) => return util::fail_message(e),
    };
    // «Другое» — нативные библиотеки (DxVK и пр.): только dll/asi/ini,
    // никаких exe (аудит Б8)
    if let Err(e) = check_file_extension(&name, &[".dll", ".asi", ".ini"]) {
        return util::fail_message(e);
    }
    let bytes = match fetch_catalog_url(&url, MAX_OTHER_BYTES).await {
        Ok(b) => b,
        Err(e) => return util::fail_message(format!("Ошибка загрузки: {e}")),
    };
    let out = dest_dir.join(name);
    if let Err(e) = std::fs::write(&out, &bytes) {
        return util::fail_message(format!("Не удалось записать файл: {e}"));
    }
    log::info!("install_other_file: {} ({} байт)", out.display(), bytes.len());
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Установлен в {}", dest_dir.to_string_lossy()),
        "path": out.to_string_lossy(),
    }))
}

/// Удаляет файл из папки назначения каталога «Другое».
#[tauri::command(async)]
pub fn remove_other_file(
    state: State<'_, AppState>,
    filename: String,
    destination: String,
) -> Result<serde_json::Value, String> {
    let dest_dir = match resolve_dest(&state, &destination) {
        Ok(d) => d,
        Err(e) => return util::fail_message(e),
    };
    let name = match safe_script_filename(&filename) {
        Ok(n) => n,
        Err(e) => return util::fail_message(e),
    };
    let path = dest_dir.join(name);
    if !path.exists() {
        return util::fail_message(format!("Файл не найден: {}", path.to_string_lossy()));
    }
    if let Err(e) = std::fs::remove_file(&path) {
        return util::fail_message(format!("Не удалось удалить файл: {e}"));
    }
    log::info!("remove_other_file: удалён {}", path.display());
    Ok(serde_json::json!({"success": true, "message": format!("Удалён: {filename}")}))
}

/// Установлен ли файл из каталога «Другое».
#[tauri::command(async)]
pub fn check_other_installed(
    state: State<'_, AppState>,
    filename: String,
    destination: String,
) -> Result<serde_json::Value, String> {
    // resolve_dest_no_create: проверка «установлен ли» не должна плодить
    // пустые CLEO/plugins в папке игры
    let installed = resolve_dest_no_create(&state, &destination)
        .ok()
        .and_then(|dir| safe_script_filename(&filename).ok().map(|n| dir.join(n)))
        .map(|p| p.exists())
        .unwrap_or(false);
    Ok(serde_json::json!({"installed": installed}))
}

// ==================== Misc ====================

/// Трей поддерживается, если иконка «main» создана при старте (main.rs setup).
#[tauri::command]
pub fn check_tray_support(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let available = app.tray_by_id("main").is_some();
    Ok(serde_json::json!({"success": true, "available": available}))
}

#[tauri::command]
pub fn open_telegram_share() -> Result<serde_json::Value, String> {
    open::that("https://t.me/halfik24").map_err(|e| e.to_string())?;
    util::ok_true()
}

// ==================== Wallpapers ====================

/// Расширения обоев — те же, что поддерживала легаси-версия на Python.
const WALLPAPER_EXTS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "bmp"];

/// Папки с обоями, в порядке приоритета:
/// 1. `wallpapers/` рядом с exe — пользовательская, создаётся автоматически;
/// 2. `../wallpapers/` (корень репо) — встроенные обои из ресурсов. Обои
///    лежат ВНЕ src/, чтобы не поставляться дважды: во frontendDist
///    (вшивание в бинарник) и в bundle.resources (17 МБ дублем).
fn wallpapers_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(exe) = std::env::current_exe().ok() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("wallpapers"));
        }
    }
    let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("wallpapers");
    if bundled.is_dir() {
        dirs.push(bundled);
    }
    dirs
}

fn wallpaper_mime(filename: &str) -> &'static str {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    }
}

/// Ищет файл обоев в известных папках (запрет path traversal: только имя файла).
fn find_wallpaper(filename: &str) -> Option<PathBuf> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return None;
    }
    wallpapers_dirs()
        .into_iter()
        .map(|dir| dir.join(filename))
        .find(|path| path.is_file())
}

/// bg_data — это base64-копия обоев, которые уже лежат файлом в wallpapers/.
/// В конфиге она весит ~2.8 МБ: раздувает config.json, заставляет
/// get_launcher_settings везти мегабайты по IPC (35–95 мс на старте) и
/// делает каждое сохранение настроек записью на 2.8 МБ. Пока файл на месте,
/// копия не нужна — её восстанавливает get_wallpaper_full.
pub(crate) fn bg_data_is_redundant(settings: &crate::config::LauncherSettings) -> bool {
    settings
        .bg_image
        .as_deref()
        .is_some_and(|img| find_wallpaper(img).is_some())
}

/// True, если лишний bg_data удалён из настроек.
pub(crate) fn strip_redundant_bg_data(settings: &mut crate::config::LauncherSettings) -> bool {
    if settings.extra.contains_key("bg_data") && bg_data_is_redundant(settings) {
        settings.extra.remove("bg_data");
        return true;
    }
    false
}

/// Кэш кодированных обоев: ключ (имя, размер, mtime). Замена файла с тем же
/// именем инвалидирует запись, а stat-проверка на порядки дешевле декода —
/// превью (ресайз + кодирование ~11 картинок) пересобирались при каждом
/// открытии настроек/онбординга.
fn wall_cache_key(path: &std::path::Path, filename: &str) -> (String, u64, i64) {
    match std::fs::metadata(path) {
        Ok(md) => (
            filename.to_string(),
            md.len(),
            crate::game_update::downloader::mtime_secs(&md),
        ),
        Err(_) => (filename.to_string(), 0, 0),
    }
}

static WALL_THUMB_CACHE: std::sync::Mutex<Option<std::collections::HashMap<(String, u64, i64), String>>> =
    std::sync::Mutex::new(None);

/// Полные обои тяжёлые (мегабайты) — держим последние 3 (LRU).
static WALL_FULL_CACHE: std::sync::Mutex<Vec<((String, u64, i64), String)>> =
    std::sync::Mutex::new(Vec::new());
const WALL_FULL_CACHE_MAX: usize = 3;

fn wallpaper_data_url(filename: &str) -> Result<serde_json::Value, String> {
    let path = match find_wallpaper(filename) {
        Some(p) => p,
        None => return Ok(serde_json::json!({"success": false, "message": "File not found"})),
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return Ok(serde_json::json!({"success": false, "message": e.to_string()})),
    };
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(serde_json::json!({
        "success": true,
        "data_url": format!("data:{};base64,{}", wallpaper_mime(filename), b64)
    }))
}

/// Список обоев. Если пользовательской папки нет — она создаётся автоматически.
/// async: обход двух директорий с read_dir/meta не должен ждать главный поток.
#[tauri::command(async)]
pub fn get_wallpapers() -> Result<serde_json::Value, String> {
    let dirs = wallpapers_dirs();
    // Пользовательская папка создаётся всегда — в неё можно просто положить картинки.
    if let Some(user_dir) = dirs.first() {
        if let Err(e) = std::fs::create_dir_all(user_dir) {
            return Ok(serde_json::json!({"success": false, "message": e.to_string(), "wallpapers": []}));
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for dir in dirs {
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let ext = match path.extension().and_then(|e| e.to_str()) {
                Some(e) => e.to_ascii_lowercase(),
                None => continue,
            };
            if !WALLPAPER_EXTS.contains(&ext.as_str()) {
                continue;
            }
            let filename = match path.file_name().and_then(|n| n.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            // одноимённый файл пользовательской папки перекрывает встроенный
            if !seen.insert(filename.clone()) {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&filename)
                .to_string();
            result.push(serde_json::json!({"name": name, "filename": filename}));
        }
    }
    Ok(serde_json::json!({"success": true, "wallpapers": result}))
}

/// Превью обоев: сжатие до 500px по большей стороне (Python PIL thumbnail).
/// При ошибке декодирования — отдаём оригинал (fallback, как в Python без PIL).
#[tauri::command]
pub async fn get_wallpaper_thumb(filename: String) -> Result<serde_json::Value, String> {
    if let Some(path) = find_wallpaper(&filename) {
        let key = wall_cache_key(&path, &filename);
        if let Some(hit) = WALL_THUMB_CACHE
            .lock()
            .ok()
            .and_then(|c| c.as_ref().and_then(|m| m.get(&key).cloned()))
        {
            return Ok(serde_json::json!({"success": true, "data_url": hit}));
        }
    }
    // Декод мегабайтных картинок + ресайз + кодирование + base64: на главном
    // потоке это висело до ~4 с и блокировало IPC (замер: perf-startup.js --blocktest).
    // spawn_blocking, а не просто async — чтобы не занимать воркеры токио,
    // пока сетевые команды на старте ждут своего ответа.
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(path) = find_wallpaper(&filename) {
            let key = wall_cache_key(&path, &filename);
            if let Some(url) = std::fs::read(&path).ok().and_then(|b| thumb_data_url(&b, 500)) {
                if let Ok(mut c) = WALL_THUMB_CACHE.lock() {
                    c.get_or_insert_with(Default::default).insert(key, url.clone());
                }
                return Ok(serde_json::json!({"success": true, "data_url": url}));
            }
        }
        wallpaper_data_url(&filename)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Сжимает картинку до maxpx по большей стороне → data URL
/// (PNG сохраняет альфу, остальное — JPEG q85).
fn thumb_data_url(bytes: &[u8], maxpx: u32) -> Option<String> {
    let img = image::load_from_memory(bytes).ok()?;
    let thumb = if img.width() > maxpx || img.height() > maxpx {
        img.thumbnail(maxpx, maxpx)
    } else {
        img
    };
    let mut out: Vec<u8> = Vec::new();
    let mime = if thumb.color().has_alpha() {
        use image::codecs::png::PngEncoder;
        thumb.write_with_encoder(PngEncoder::new(&mut out))
            .ok()?;
        "image/png"
    } else {
        use image::codecs::jpeg::JpegEncoder;
        JpegEncoder::new_with_quality(&mut out, 85)
            .encode_image(&thumb)
            .ok()?;
        "image/jpeg"
    };
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&out);
    Some(format!("data:{mime};base64,{b64}"))
}

#[tauri::command]
pub async fn get_wallpaper_full(filename: String) -> Result<serde_json::Value, String> {
    // LRU-кэш: повторное применение тех же обоев не перечитывает и не
    // перекодирует мегабайтный файл в base64
    if let Some(path) = find_wallpaper(&filename) {
        let key = wall_cache_key(&path, &filename);
        let hit = WALL_FULL_CACHE.lock().ok().and_then(|mut c| {
            let pos = c.iter().position(|(k, _)| *k == key)?;
            let entry = c.remove(pos);
            c.insert(0, entry.clone());
            Some(entry.1)
        });
        if let Some(url) = hit {
            return Ok(serde_json::json!({"success": true, "data_url": url}));
        }
    }
    // Чтение файла до 6 МБ и base64-кодирование — вне главного потока
    // (см. комментарий в get_wallpaper_thumb).
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(path) = find_wallpaper(&filename) {
            let key = wall_cache_key(&path, &filename);
            let res = wallpaper_data_url(&filename);
            if let Ok(v) = &res {
                let ok = v.get("success").and_then(|s| s.as_bool()).unwrap_or(false);
                if ok {
                    if let Some(url) = v.get("data_url").and_then(|u| u.as_str()) {
                        if let Ok(mut c) = WALL_FULL_CACHE.lock() {
                            c.insert(0, (key, url.to_string()));
                            c.truncate(WALL_FULL_CACHE_MAX);
                        }
                    }
                }
            }
            return res;
        }
        wallpaper_data_url(&filename)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Диалог выбора картинки для фона лаунчера → base64 data URL
/// (Python select_bg_image). async — чтобы blocking_pick_file не
/// исполнялся на main-потоке (см. export_patches).
#[tauri::command]
pub async fn select_bg_image(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    use tauri_plugin_dialog::DialogExt;

    let picked = app
        .dialog()
        .file()
        .set_title("Выбрать картинку для фона")
        .add_filter("Изображения", &["png", "jpg", "jpeg", "webp", "bmp"])
        .add_filter("Все файлы", &["*"])
        .blocking_pick_file();

    let Some(picked) = picked else {
        return util::fail_message("Отменено");
    };
    let path = match picked {
        tauri_plugin_dialog::FilePath::Path(p) => p,
        tauri_plugin_dialog::FilePath::Url(u) => u
            .to_file_path()
            .map_err(|_| "Некорректный путь".to_string())?,
    };

    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return util::fail_message(format!("Не удалось прочитать файл: {e}")),
    };
    let mime = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    };
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    log::info!("select_bg_image: {} ({} байт, {mime})", path.display(), bytes.len());
    Ok(serde_json::json!({
        "success": true,
        "data_url": format!("data:{mime};base64,{b64}"),
    }))
}

#[cfg(test)]
mod catalog_tests {
    use super::{parse_catalog_txt, safe_script_filename};

    #[test]
    fn parses_script_blocks_like_v1() {
        let text = "\
# комментарий пропускается

[script]
name        = Удаление надписи в ЦГ
author      = halfik
description = Убирает надпись.
url         = https://example.com/delCG.lua
file        = delCG.lua

[script]
name = Второй
file = two.lua
";
        let blocks = parse_catalog_txt(text);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["name"], "Удаление надписи в ЦГ");
        assert_eq!(blocks[0]["author"], "halfik");
        assert_eq!(blocks[0]["url"], "https://example.com/delCG.lua");
        assert_eq!(blocks[1]["name"], "Второй");
        // строки без `=` (продолжения описания) не ломают парсинг
        assert!(blocks[0].get("description").is_some());
    }

    #[test]
    fn parser_ignores_lines_before_first_block() {
        let blocks = parse_catalog_txt("stray = line\n[file]\nname = x\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["name"], "x");
        assert!(blocks[0].get("stray").is_none());
    }

    #[test]
    fn safe_filename_keeps_normal_names() {
        assert_eq!(
            safe_script_filename("Chat-Calculator v3.lua").unwrap(),
            "Chat-Calculator v3.lua"
        );
        assert_eq!(safe_script_filename(" delCG.lua ").unwrap(), "delCG.lua");
    }

    #[test]
    fn safe_filename_strips_paths_to_basename() {
        // Как в v1 (os.path.basename): путь отбрасывается, пишем в корень moonloader
        assert_eq!(safe_script_filename("../../evil.lua").unwrap(), "evil.lua");
        assert_eq!(safe_script_filename("..\\..\\evil.lua").unwrap(), "evil.lua");
        assert_eq!(safe_script_filename("C:\\Windows\\evil.lua").unwrap(), "evil.lua");
        assert!(safe_script_filename("..").is_err());
        assert!(safe_script_filename(".").is_err());
        assert!(safe_script_filename("").is_err());
        assert!(safe_script_filename("  ").is_err());
    }

    #[test]
    fn safe_filename_allows_market_script_names() {
        // Реальный кейс с маркета: прежний whitelist отвергал `#[]`
        assert_eq!(
            safe_script_filename("#ArzMarket[3-57].lua").unwrap(),
            "#ArzMarket[3-57].lua"
        );
        assert_eq!(safe_script_filename("#ArzMarket[3_57].lua").unwrap(), "#ArzMarket[3_57].lua");
        assert_eq!(safe_script_filename("a&b.lua").unwrap(), "a&b.lua");
        assert_eq!(safe_script_filename("скрипт@v2!.lua").unwrap(), "скрипт@v2!.lua");
    }

    #[test]
    fn safe_filename_rejects_windows_forbidden_chars() {
        // Служебные символы Windows и управляющие — по-прежнему запрещены
        assert!(safe_script_filename("a<b.lua").is_err());
        assert!(safe_script_filename("a>b.lua").is_err());
        assert!(safe_script_filename("a:b.lua").is_err());
        assert!(safe_script_filename("a|b.lua").is_err());
        assert!(safe_script_filename("a?b.lua").is_err());
        assert!(safe_script_filename("a*b.lua").is_err());
        assert!(safe_script_filename("a\"b.lua").is_err());
        assert!(safe_script_filename("lua\ninject.lua").is_err());
    }

    #[test]
    fn safe_filename_rejects_reserved_device_names() {
        for name in ["CON.lua", "nul", "COM1.lua", "lpt4.txt", "Aux"] {
            assert!(safe_script_filename(name).is_err(), "{name} не отклонён");
        }
    }

    #[test]
    fn safe_filename_rejects_too_long_names() {
        let long = format!("{}.lua", "a".repeat(241));
        assert!(safe_script_filename(&long).is_err());
        let ok = format!("{}.lua", "a".repeat(236));
        assert!(safe_script_filename(&ok).is_ok());
    }
}

#[cfg(test)]
mod library_tests {
    use super::*;
    use std::io::Write as _;

    fn lib_file_stem_pub(f: &str) -> String {
        lib_file_stem(f)
    }

    #[test]
    fn stem_strips_lib_extensions() {
        assert_eq!(lib_file_stem_pub("mimgui.lua"), "mimgui");
        assert_eq!(lib_file_stem_pub("requests.luac"), "requests");
        // dll/asi тоже отрезаются: имя либы должно совпадать с каталогом
        assert_eq!(lib_file_stem_pub("GifPlayerLua.dll"), "GifPlayerLua");
        assert_eq!(lib_file_stem_pub("mimgui.asi"), "mimgui");
        assert_eq!(lib_file_stem_pub("noext"), "noext");
        // короткие имена с точкой в конце не обрезаются в пустоту
        assert_eq!(lib_file_stem_pub(".lua"), ".lua");
    }

    #[test]
    fn lib_dir_creates_canon_when_none() {
        // Нет ни lib, ни libraries → создаётся lib
        let tmp = std::env::temp_dir().join(format!("arl_libtest_a_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let d = moonloader_lib_dir_from(&tmp).unwrap();
        assert!(d.ends_with("lib"));
        assert!(d.is_dir());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn lib_dir_prefers_existing_nonempty_libraries_over_empty_lib() {
        let tmp = std::env::temp_dir().join(format!("arl_libtest_b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("lib")).unwrap();
        std::fs::create_dir_all(tmp.join("libraries")).unwrap();
        std::fs::write(tmp.join("libraries/samp.lua"), "--x").unwrap();
        let d = moonloader_lib_dir_from(&tmp).unwrap();
        assert!(d.ends_with("libraries"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn lib_dir_prefers_nonempty_lib_over_libraries_when_both() {
        let tmp = std::env::temp_dir().join(format!("arl_libtest_c_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("lib")).unwrap();
        std::fs::create_dir_all(tmp.join("libraries")).unwrap();
        std::fs::write(tmp.join("lib/mimgui.lua"), "--x").unwrap();
        std::fs::write(tmp.join("libraries/old.lua"), "--y").unwrap();
        let d = moonloader_lib_dir_from(&tmp).unwrap();
        assert!(d.ends_with("lib"), "lib имеет приоритет: {:?}", d);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_names_flat_and_dotted() {
        let tmp = std::env::temp_dir().join(format!("arl_scan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("samp")).unwrap();
        std::fs::create_dir_all(tmp.join("mimgui")).unwrap();
        std::fs::write(tmp.join("requests.lua"), "--r").unwrap();
        std::fs::write(tmp.join("samp/events.lua"), "--e").unwrap();
        std::fs::write(tmp.join("mimgui/mimgui.lua"), "--m").unwrap();
        std::fs::write(tmp.join("junk.txt"), "skip").unwrap();
        let libs = scan_installed_libs(&tmp);
        let names: Vec<&str> = libs
            .iter()
            .filter_map(|v| v["name"].as_str())
            .collect();
        assert!(names.contains(&"requests"), "flat файл: {names:?}");
        assert!(names.contains(&"samp.events"), "подпапка: {names:?}");
        assert!(names.contains(&"mimgui"), "папка==имя файла: {names:?}");
        assert!(!names.contains(&"junk"), "не-lua файл пропускается: {names:?}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zip_extracts_everything_into_lib_stripping_moonloader_prefix() {
        let tmp = std::env::temp_dir().join(format!("arl_zip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let lib = tmp.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        // Собираем zip в памяти: раскладки mimgui, samp-lua и moon-imgui
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
            zw.start_file("mimgui/init.lua", opts).unwrap();
            zw.write_all(b"-- init").unwrap();
            zw.start_file("mimgui/cimguidx9.dll", opts).unwrap();
            zw.write_all(b"dll-bytes").unwrap();
            zw.start_file("samp/events.lua", opts).unwrap();
            zw.write_all(b"-- events").unwrap();
            zw.start_file("moonloader/lib/imgui.lua", opts).unwrap();
            zw.write_all(b"-- imgui").unwrap();
            zw.start_file("moonloader/lib/MoonImGui.dll", opts).unwrap();
            zw.write_all(b"dll2").unwrap();
            zw.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let written = extract_lib_zip(&bytes, &lib).unwrap();
        assert_eq!(written.len(), 5);
        // Всё живёт в lib/, раскладка архива сохраняется
        assert!(lib.join("mimgui/init.lua").is_file());
        assert!(lib.join("mimgui/cimguidx9.dll").is_file(), "dll остаётся в lib/mimgui/");
        assert!(lib.join("samp/events.lua").is_file());
        // Префикс moonloader/ отрезается (архив упакован под корень игры)
        assert!(lib.join("imgui.lua").is_file());
        assert!(lib.join("MoonImGui.dll").is_file());
        assert!(!lib.join("moonloader").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zip_rejects_path_traversal() {
        let tmp = std::env::temp_dir().join(format!("arl_ziptrav_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let lib = tmp.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
            zw.start_file("../evil.lua", opts).unwrap();
            zw.write_all(b"evil").unwrap();
            zw.start_file("good.lua", opts).unwrap();
            zw.write_all(b"ok").unwrap();
            zw.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let written = extract_lib_zip(&bytes, &lib).unwrap();
        assert_eq!(written, vec!["good.lua".to_string()], "evil.lua пропущен");
        assert!(!tmp.join("evil.lua").exists());
        assert!(!lib.join("../evil.lua").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn lib_path_is_installed_checks_file() {
        let tmp = std::env::temp_dir().join(format!("arl_chk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let lib = tmp.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("mimgui.lua"), "--x").unwrap();
        assert!(lib_path_is_installed(&lib, "mimgui.lua"));
        assert!(!lib_path_is_installed(&lib, "missing.lua"));
        // путь с подпапкой (canary-файл из каталога)
        std::fs::create_dir_all(lib.join("samp")).unwrap();
        std::fs::write(lib.join("samp/events.lua"), "--e").unwrap();
        assert!(lib_path_is_installed(&lib, "samp/events.lua"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_libraries_catalog() {
        let text = "\
# комментарий
[library]
name = mimgui
description = ImGui bindings.
url = https://example.com/mimgui.zip
version = 1.0.0
path = mimgui/init.lua

[library]
name = samp.events
url = https://example.com/samp/events.lua
path = samp/events.lua
";
        let blocks = parse_catalog_txt(text);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["name"], "mimgui");
        assert_eq!(blocks[0]["path"], "mimgui/init.lua");
        assert_eq!(blocks[1]["path"], "samp/events.lua");
    }
}

#[cfg(test)]
mod game_target_tests {
    use super::resolve_game_target;

    #[test]
    fn exe_path_reduces_to_parent_even_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("gta_sa.exe");
        // exe существует
        assert_eq!(
            resolve_game_target(&exe.to_string_lossy()).unwrap(),
            dir.path()
        );
        // exe переименовали/удалили — путь с расширением всё равно exe
        assert_eq!(
            resolve_game_target(&exe.to_string_lossy()).unwrap(),
            dir.path()
        );
    }

    #[test]
    fn folder_path_without_ext_stays_folder() {
        let dir = tempfile::tempdir().unwrap();
        let no_ext = dir.path().join("папка_без_расширения");
        assert_eq!(
            resolve_game_target(&no_ext.to_string_lossy()).unwrap(),
            no_ext
        );
    }

    #[test]
    fn empty_is_none() {
        assert!(resolve_game_target("").is_none());
    }
}

#[cfg(test)]
mod icon_cache_tests {
    use super::*;

    #[test]
    fn stem_accepts_plain_number() {
        assert_eq!(icon_cache_stem("3").as_deref(), Some("server_3"));
        assert_eq!(icon_cache_stem("srv-01_a").as_deref(), Some("server_srv-01_a"));
    }

    #[test]
    fn stem_rejects_traversal_and_separators() {
        assert!(icon_cache_stem("../evil").is_none());
        assert!(icon_cache_stem("..\\evil").is_none());
        assert!(icon_cache_stem("a/b").is_none());
        assert!(icon_cache_stem("a\\b").is_none());
        assert!(icon_cache_stem("C:evil").is_none());
        assert!(icon_cache_stem("").is_none());
        assert!(icon_cache_stem(&"x".repeat(65)).is_none());
    }
}

#[cfg(test)]
mod image_url_tests {
    use super::*;

    #[test]
    fn allows_public_http() {
        assert!(check_image_url("https://example.com/icon.png").is_ok());
        assert!(check_image_url("http://cdn.example.org:8080/i.webp").is_ok());
    }

    #[test]
    fn rejects_non_http_schemes() {
        assert!(check_image_url("file:///C:/Windows/system32/cmd.exe").is_err());
        assert!(check_image_url("ftp://example.com/x.png").is_err());
        assert!(check_image_url("gopher://example.com/").is_err());
        assert!(check_image_url("not a url").is_err());
    }

    #[test]
    fn rejects_loopback_and_private_hosts() {
        assert!(check_image_url("http://127.0.0.1/x.png").is_err());
        assert!(check_image_url("http://localhost/x.png").is_err());
        assert!(check_image_url("http://foo.localhost/x.png").is_err());
        assert!(check_image_url("http://10.0.0.5/x.png").is_err());
        assert!(check_image_url("http://172.16.0.1/x.png").is_err());
        assert!(check_image_url("http://192.168.1.1/x.png").is_err());
        assert!(check_image_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(check_image_url("http://[::1]/x.png").is_err());
        assert!(check_image_url("http://[fd00::1]/x.png").is_err());
        assert!(check_image_url("http://[fe80::1]/x.png").is_err());
        assert!(check_image_url("http://[::ffff:192.168.0.1]/x.png").is_err());
    }
}

#[cfg(test)]
mod patches_version_tests {
    use super::is_safe_patches_version;

    #[test]
    fn accepts_real_release_versions() {
        assert!(is_safe_patches_version("v2"));
        assert!(is_safe_patches_version("v1"));
        assert!(is_safe_patches_version("v2_1"));
    }

    #[test]
    fn rejects_url_escape_attempts() {
        assert!(!is_safe_patches_version(""));
        assert!(!is_safe_patches_version("2"));
        assert!(!is_safe_patches_version("../../owner/repo/main/arizonapatches_v9"));
        assert!(!is_safe_patches_version("v2/../../owner/repo/main/file"));
        assert!(!is_safe_patches_version("v2\\evil"));
        assert!(!is_safe_patches_version("https://evil.example/x"));
        assert!(!is_safe_patches_version("v2:main"));
        assert!(!is_safe_patches_version("v..2"));
        assert!(!is_safe_patches_version(&"v".repeat(17)));
    }
}

#[cfg(test)]
mod auto_cdn_news_tests {
    use super::*;

    #[test]
    fn pick_cdn_index_prefers_main_and_falls_back() {
        assert_eq!(pick_cdn_index(true, true), "0");
        assert_eq!(pick_cdn_index(true, false), "0");
        // main мёртв, reserve жив — берём reserve
        assert_eq!(pick_cdn_index(false, true), "1");
        // оба мертвы — фоллбэк на main (как в оригинале)
        assert_eq!(pick_cdn_index(false, false), "0");
    }

    #[test]
    fn parse_arizona_projects_extracts_news() {
        let body = serde_json::json!([
            {"gameId": "rodina", "news": [{"title": "r", "imageUrl": "i", "url": "u"}]},
            {"gameId": "arizona", "news": [
                {"title": "T1", "imageUrl": "img1", "url": "https://arizona-rp.com/posts/6"},
                {"title": "Без ссылки", "imageUrl": "", "url": ""}
            ]}
        ]);
        let news = parse_arizona_projects(&body).expect("должен найти arizona");
        assert_eq!(news.len(), 1, "без url записи отбрасываются");
        assert_eq!(news[0]["title"], "T1");
        assert_eq!(news[0]["image_url"], "img1");
        assert_eq!(news[0]["url"], "https://arizona-rp.com/posts/6");
        let body2 = serde_json::json!([{"gameId": "rodina"}]);
        assert!(parse_arizona_projects(&body2).is_none());
    }
}
