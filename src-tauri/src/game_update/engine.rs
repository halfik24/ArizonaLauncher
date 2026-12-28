//! Движок: манифест -> план -> применение (качание/даты/папки/удаление).
//! Асинхронный (reqwest + tokio), события шлёт в колбэк, отмена — флагом.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};

use super::downloader;
use super::manifest;
use super::state;
use super::verify::{self, Action, Plan};

fn commit_download(staged: &Path, dest: &Path) -> anyhow::Result<()> {
    fs::rename(staged, dest)
        .with_context(|| format!("Замена файла {}", dest.display()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Check,
    Apply,
    Repair,
}

impl Mode {
    pub fn title(self) -> &'static str {
        match self {
            Mode::Check => "Проверка (только чтение)",
            Mode::Apply => "Установка / обновление",
            Mode::Repair => "Починка",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub mode: Mode,
    pub cdn_main: String,
    pub cdn_reserve: String,
    pub target: PathBuf,
    pub excluded: Vec<String>,
    /// true -> variant "future" (новая графика)
    pub future: bool,
    /// Папка Documents для кэша хэшей (game_update_state.json)
    pub documents: PathBuf,
    /// Лимит скорости качки, байт/с. 0 — без лимита.
    pub speed_limit: u64,
}

#[derive(Debug, Clone)]
pub enum Event {
    Log(String),
    Progress {
        files_done: usize,
        files_total: usize,
        bytes_done: u64,
        bytes_total: u64,
        current: String,
        speed: u64,
    },
    Finished {
        ok: bool,
        text: String,
    },
}

/// CDN по умолчанию — таблица MAP_GAME_TO_CDN_URLS оригинала, игра `arizona`.
pub const DEFAULT_CDN_MAIN: &str = "https://pc.az-ins.com/release";
pub const DEFAULT_CDN_RESERVE: &str = "https://arz-pc.react-group.tech/release";

/// Запас сверх суммы размеров: мета-операции + temp-файлы.
const FREE_SPACE_MARGIN: u64 = 268_435_456; // 256 MB

pub fn gb(b: u64) -> f64 {
    b as f64 / 1_073_741_824.0
}

/// Соединяет корень установки с rel-путём из манифеста. Защита от path
/// traversal (как в extract_patches_zip): отклоняем абсолютные пути, UNC-начала
/// (`\\`), префиксы дисков (`C:`) и любые компоненты `..` после нормализации
/// сепараторов; итог обязан остаться внутри корня (`starts_with` сравнивает
/// компоненты, а не подстроки).
pub(crate) fn confined_join(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let norm = rel.replace('\\', "/");
    if norm.starts_with('/') {
        bail!("недопустимый путь в манифесте: {rel}");
    }
    for seg in norm.split('/') {
        if seg == ".." || seg.contains(':') {
            bail!("недопустимый путь в манифесте: {rel}");
        }
    }
    let path = root.join(&norm);
    if !path.starts_with(root) {
        bail!("путь выходит за пределы папки игры: {rel}");
    }
    let mut current = root.to_path_buf();
    for component in Path::new(&norm).components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    bail!("Ссылка в пути: {}", current.display());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}

/// Манифест + план. Общая часть для `check` и выполнения.
pub async fn build_plan(
    job: &Job,
    http: &reqwest::Client,
    on_event: &(dyn Fn(Event) + Send + Sync),
    cancel: &AtomicBool,
) -> anyhow::Result<(manifest::Flat, Plan)> {
    let log = |m: String| on_event(Event::Log(m));

    let root =
        downloader::fetch_manifest(http, &job.cdn_main, &job.cdn_reserve, &log, cancel).await?;
    let flat = manifest::flatten_filtered(&root, job.future, &job.excluded);
    for entry in &flat.entries {
        confined_join(&job.target, &entry.rel)?;
    }
    log(format!(
        "В манифесте: {} файлов ({:.3} GB), variant={}, пропущено variant-узлов: {}, res-записей: {} (учтутся только при починке)",
        flat.files,
        gb(flat.bytes),
        if job.future { "future" } else { "default" },
        flat.skipped_variant,
        flat.res_entries
    ));

    let repair = job.mode == Mode::Repair;
    let cache = state::load_cache(&job.documents);
    log(format!(
        "Кэш хэшей: {} записей",
        cache.len()
    ));
    // Отмена ДО скана: раньше флаг проверялся только после плана, и отмена
    // «догоняла» скан лишь когда md5-фаза кончалась целиком
    if cancel.load(Ordering::Relaxed) {
        bail!("отменено пользователем");
    }
    // verify::plan внутри держит thread::scope с md5-воркерами и БЛОКИРУЕТ
    // вызвавший поток на минуты. build_plan зовётся из async-задач
    // (check_update_api, run) — без block_in_place замораживался воркер
    // tokio-рантайма (аудит Б5); block_in_place требует multi-thread
    // рантайма — у Tauri он такой.
    let plan = tokio::task::block_in_place(|| {
        verify::plan(&flat, &job.target, repair, &cache, Some(&|bytes_done, bytes_total, current| {
            // Прогресс стадии проверки: без скорости, чтобы фронту было ясно
            on_event(Event::Progress {
                files_done: 0,
                files_total: 0,
                bytes_done,
                bytes_total,
                current: format!("проверка: {current}"),
                speed: 0,
            });
        }), Some(cancel), Some(&log))
    });
    log(format!(
        "Проверено: в порядке {}, md5 пересчитано {}",
        plan.ok, plan.hashed
    ));
    log(format!(
        "Нужно: скачать {} файлов ({:.3} GB), создать папок {}, поправить дат {}, удалить {}",
        plan.download_count,
        gb(plan.download_bytes),
        plan.mkdir_count,
        plan.date_fix,
        plan.delete_count
    ));
    // Скан уважает cancel — но план тогда частичный, использовать его нельзя
    if cancel.load(Ordering::Relaxed) {
        bail!("отменено пользователем");
    }
    Ok((flat, plan))
}

/// Ждать, пока пауза снята (true = вышли из-за отмены). Внутри асинхронной
/// задачи — спим через tokio, чтобы не блокировать рантайм.
async fn wait_while_paused(pause: &AtomicBool, cancel: &AtomicBool) -> bool {
    while pause.load(Ordering::Relaxed) {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    cancel.load(Ordering::Relaxed)
}

struct Speed {
    at: Instant,
    base: u64,
}

impl Speed {
    fn new() -> Self {
        Speed { at: Instant::now(), base: 0 }
    }
    /// Скорость не чаще раза в 250 мс; None — рано, события не шлём.
    fn tick(&mut self, total: u64) -> Option<u64> {
        let el = self.at.elapsed();
        if el >= Duration::from_millis(250) {
            let delta = total.saturating_sub(self.base);
            let speed = (delta as f64 / el.as_secs_f64()) as u64;
            self.at = Instant::now();
            self.base = total;
            Some(speed)
        } else {
            None
        }
    }
}

/// Полное выполнение Apply/Repair. Возвращает итоговую строку.
/// `pause` — флаг паузы: true = качка ждёт (см. downloader::wait_while_paused).
pub async fn run(
    job: &Job,
    on_event: &(dyn Fn(Event) + Send + Sync),
    cancel: &AtomicBool,
    pause: &AtomicBool,
) -> anyhow::Result<String> {
    let log = |m: String| on_event(Event::Log(m));

    log(format!("Режим: {}", job.mode.title()));
    log(format!("Папка игры: {}", job.target.display()));

    // Права на запись — до долгих операций
    verify::access_test(&job.target).map_err(|e| {
        anyhow::anyhow!("{e:#} (запусти лаунчер от имени администратора или выбери другую папку)")
    })?;

    let http = downloader::client();
    let (_flat, plan) = build_plan(job, &http, on_event, cancel).await?;

    // Свободное место
    if plan.download_bytes > 0 {
        let free = downloader::free_space(&job.target).unwrap_or(u64::MAX);
        let need = plan.download_bytes + FREE_SPACE_MARGIN;
        if free < need {
            bail!(
                "Недостаточно места на диске: нужно {:.3} GB, свободно {:.3} GB",
                gb(need),
                gb(free)
            );
        }
    }

    let files_total = plan.download_count;
    let bytes_total = plan.download_bytes;
    let mut files_done = 0usize;
    let mut bytes_done = 0u64;
    let mut speed = Speed::new();
    let mut cache = state::load_cache(&job.documents);
    let mut mkdirs = 0usize;
    let mut datefixes = 0usize;
    let mut deletes = 0usize;

    // При отмене не бейм сразу: выходим через общий выход после цикла,
    // где сохраняется кэш хэшей (см. ниже)
    let mut cancelled = false;
    'act: for item in &plan.items {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break 'act;
        }
        // Пауза между файлами: стоим на месте до снятия.
        if wait_while_paused(pause, cancel).await {
            cancelled = true;
            break 'act;
        }
        let rel = &item.entry.rel;
        // Конфинем rel к директории обновления (защита от path traversal)
        let path = confined_join(&job.target, rel)?;

        match item.action {
            Action::Mkdir => {
                fs::create_dir_all(&path)
                    .with_context(|| format!("создание папки {}", path.display()))?;
                mkdirs += 1;
            }
            Action::Delete => {
                log(format!("удаляю {rel} ({})", item.reason));
                fs::remove_file(&path)
                    .with_context(|| format!("удаление файла {}", path.display()))?;
                deletes += 1;
            }
            Action::DateFix => {
                downloader::set_mtime(&path, item.entry.date).ok();
                datefixes += 1;
            }
            Action::Download => {
                let base = bytes_done;
                on_event(Event::Progress {
                    files_done,
                    files_total,
                    bytes_done: base,
                    bytes_total,
                    current: rel.clone(),
                    speed: 0,
                });

                // Сначала основной CDN, потом резервный; после успешной качки —
                // MD5-сверка. Битая качка (md5 мимо) НЕ убивает прогон: пробуем
                // другой CDN, и только потом ошибка.
                let mut via: Option<&'static str> = None;
                let staged_path = path.with_file_name(format!(
                    "{}.verified-download",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("download")
                ));
                if fs::symlink_metadata(&staged_path).is_ok() {
                    fs::remove_file(&staged_path)?;
                }
                let mut cdn_results = Vec::new();
                for (label, cdn) in [
                    ("основном", &job.cdn_main),
                    ("резервном", &job.cdn_reserve),
                ] {
                    let url = downloader::file_url(cdn, &item.entry.source_rel);
                    let res = downloader::download_to(&http, &url, &staged_path, job.speed_limit, cancel, pause, |file_bytes| {
                        let total = base + file_bytes;
                        if let Some(s) = speed.tick(total) {
                            on_event(Event::Progress {
                                files_done,
                                files_total,
                                bytes_done: total,
                                bytes_total,
                                current: rel.clone(),
                                speed: s,
                            });
                        }
                    })
                    .await;
                    match res {
                        Err(e) => {
                            if cancel.load(Ordering::Relaxed) {
                                cancelled = true;
                                break 'act;
                            }
                            let result = format!("{label} CDN: {e:#}");
                            cdn_results.push(result.clone());
                            log(format!("не взялось с {label} CDN ({rel}): {e:#}"));
                        }
                        Ok(downloaded_bytes) => {
                            if downloaded_bytes != item.entry.size {
                                let result = format!("{label} CDN: размер {downloaded_bytes} из {} байт", item.entry.size);
                                log(format!("{rel}: {result}"));
                                cdn_results.push(result);
                                fs::remove_file(&staged_path).ok();
                                continue;
                            }
                            if item.entry.hash.is_empty() {
                                commit_download(&staged_path, &path)?;
                                via = Some(label);
                                break;
                            }
                            let h = match downloader::md5_file(staged_path.clone()).await {
                                Ok(h) => h,
                                Err(e) => {
                                    // Секундный лок файла антивирусом не должен
                                    // ронять часовую установку: считаем хэш
                                    // несовпавшим и пробуем другой CDN
                                    log(format!("md5 не прочитался после качки с {label} CDN: {rel}: {e:#}"));
                                    cdn_results.push(format!("{label} CDN: MD5 не прочитан ({e:#})"));
                                    fs::remove_file(&staged_path).ok();
                                    continue;
                                }
                            };
                            // Отмена сразу после md5 скачанного файла:
                            // хэш считается целиком, без этой проверки флаг
                            // замечался бы только на следующем файле.
                            // Staged-файл удаляем — иначе осиротевший
                            // .verified-download (до ГБ) остаётся в папке
                            // игры навсегда (аудит Б6)
                            if cancel.load(Ordering::Relaxed) {
                                fs::remove_file(&staged_path).ok();
                                cancelled = true;
                                break 'act;
                            }
                            if h == item.entry.hash {
                                commit_download(&staged_path, &path)?;
                                via = Some(label);
                                break;
                            }
                            let result = format!("{label} CDN: размер {downloaded_bytes} из {} байт, MD5 {h} (ожидался {})", item.entry.size, item.entry.hash);
                            cdn_results.push(result.clone());
                            log(format!(
                                "файл после качки не прошёл проверку ({rel}): {result} — пробую другой CDN"
                            ));
                            fs::remove_file(&staged_path).ok();
                        }
                    }
                }
                let Some(via) = via else {
                    bail!("не удалось скачать {rel}: {}", if cdn_results.is_empty() { "оба CDN не смогли отдать файл".to_string() } else { cdn_results.join("; ") });
                };
                let _ = via;

                downloader::set_mtime(&path, item.entry.date).ok();
                cache.insert(rel.clone(), item.entry.hash.clone());

                files_done += 1;
                bytes_done += item.entry.size;
                if files_done <= 40 || files_done == files_total {
                    log(format!(
                        "[{files_done}/{files_total}] {rel} — {:.3} GB",
                        gb(item.entry.size)
                    ));
                } else if files_done == files_total || files_done == 41 {
                    log(format!("... (дальше не логирую каждое), {files_done}/{files_total}"));
                }
                on_event(Event::Progress {
                    files_done,
                    files_total,
                    bytes_done,
                    bytes_total,
                    current: rel.clone(),
                    speed: 0,
                });
            }
        }
    }

    // Общий выход: кэш сохраняем и при отмене — в него попадают только
    // проверенные md5 (вставка после сверки с манифестом, частичных записей
    // не бывает), без этого следующий запуск заново пересчитал бы те же хэши
    let save_res = state::save_cache(&job.documents, &cache);
    if cancelled {
        if let Err(e) = save_res {
            log(format!("кэш хэшей не сохранился: {e:#}"));
        }
        bail!("отменено пользователем");
    }
    save_res.with_context(|| "сохранение кэша хэшей")?;
    let summary = format!(
        "Готово: скачано {files_done} файлов ({:.3} GB), создано папок {mkdirs}, поправлено дат {datefixes}, удалено {deletes}",
        gb(bytes_done)
    );
    log(summary.clone());
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn confined_join_accepts_normal_rel() {
        let root = Path::new("C:/game");
        let p = confined_join(root, "models/trees.img").unwrap();
        assert!(p.starts_with(root));
        assert!(p.ends_with(Path::new("models").join("trees.img")));
    }

    #[test]
    fn confined_join_rejects_traversal() {
        let root = Path::new("C:/game");
        assert!(confined_join(root, "../evil.txt").is_err());
        assert!(confined_join(root, "a/../../b.txt").is_err());
        assert!(confined_join(root, "models\\..\\..\\b.txt").is_err());
        assert!(confined_join(root, "..\\evil.txt").is_err());
    }

    #[test]
    fn confined_join_rejects_absolute_and_prefixes() {
        let root = Path::new("C:/game");
        assert!(confined_join(root, "/etc/passwd").is_err());
        assert!(confined_join(root, "C:/Windows/system32").is_err());
        assert!(confined_join(root, "\\\\server\\share\\x").is_err());
    }

    #[test]
    fn confined_join_rejects_colon_in_segment() {
        let root = Path::new("C:/game");
        assert!(confined_join(root, "a:b/c").is_err());
        assert!(confined_join(root, "dir/ads:stream").is_err());
    }
}
