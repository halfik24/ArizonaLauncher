# Arizona RP Launcher v2

🌐 **Сайт:** [halfik24.github.io/ArizonaLauncher](https://halfik24.github.io/ArizonaLauncher/)

[![CI](https://github.com/halfik24/ArizonaLauncher/actions/workflows/build.yml/badge.svg)](https://github.com/halfik24/ArizonaLauncher/actions/workflows/build.yml)
[![Rust](https://img.shields.io/badge/Rust-stable-orange.svg)](https://www.rust-lang.org/)
[![Tauri](https://img.shields.io/badge/Tauri_2-green.svg)](https://tauri.app)
[![Platform](https://img.shields.io/badge/platform-Windows_10/11-blue.svg)](#требования)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Version](https://img.shields.io/badge/version-2.0.0-blue.svg)](https://github.com/halfik24/ArizonaLauncher/releases)

> Лаунчер для Arizona RP на Rust + Tauri 2. Полная переработка v1 на Python/pywebview: нативный бэкенд, быстрый запуск, установщик без прав администратора.

## Скриншоты

<table>
  <tr>
    <td width="50%" align="center">
      <img src="site/assets/readme-main.png" alt="Главный экран лаунчера: никнейм, выбор сервера и кнопка запуска"><br>
      <sub><b>Главный экран</b> — никнейм, сервер, запуск</sub>
    </td>
    <td width="50%" align="center">
      <img src="site/assets/readme-settings.png" alt="Настройки: слева список разделов, справа параметры ArizonaPatches"><br>
      <sub><b>Настройки</b> — разделы слева, параметры справа</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="site/assets/readme-mods.png" alt="Окно модов: список Lua-скриптов с тумблерами включения"><br>
      <sub><b>Моды</b> — Lua-скрипты с тумблерами</sub>
    </td>
    <td width="50%" align="center">
      <img src="site/assets/readme-profiles.png" alt="Профили: выпадающий список с переключением и удалением профилей"><br>
      <sub><b>Профили</b> — переключение и удаление</sub>
    </td>
  </tr>
</table>

## Установка

1. Откройте [Releases](https://github.com/halfik24/ArizonaLauncher/releases) и скачайте установщик для Windows x64.
2. Запустите `Arizona RP Launcher_<версия>_x64-setup.exe`. Установка выполняется для текущего пользователя и не требует прав администратора.
3. При первом запуске укажите путь к игре и настройте лаунчер.

**Требования** — Windows 10 или 11 x64 и Microsoft Edge WebView2 Runtime. Если WebView2 отсутствует, для его установки может потребоваться подключение к интернету.

Установщик не подписан цифровой подписью. Windows SmartScreen может показать предупреждение при запуске.

## Возможности

- Выбор сервера, отображение онлайна, сохранение никнейма и параметры запуска игры.
- Профили, установка и проверка файлов игры, восстановление повреждённых файлов и ограничение скорости загрузки.
- Настройки ArizonaPatches, импорт и экспорт конфигураций, резервные копии и конфиги сообщества.
- Раздел модов с установленными Lua-скриптами, каталогом скриптов и библиотек, дополнительными модами и каталогом Arizona. MoonLoader доступен в разделе «Из Аризоны».
- Обои и настройка интерфейса, включая положение элементов, статус-строку, заголовок и шрифт. Можно выбрать установленный шрифт или загрузить собственный файл TTF, OTF, WOFF или WOFF2.
- Настраиваемые зимние эффекты, анимации и звуки интерфейса.
- Новости лаунчера и Arizona RP, обратная связь и журнал работы.

Некоторые функции требуют соединения с интернетом. Каталоги и доступность файлов зависят от источников, указанных в лаунчере. Основной источник каталогов — [ArzLaunchRepo](https://github.com/halfik24/ArzLaunchRepo).

Вкладка ArizonaPatches временно скрыта. В настройках доступна вкладка ModernCore для редактирования ModernCore.ini. ModernCore поддерживает разделение рендера и симуляции, а также другие оптимизации производительности. Эффект зависит от оборудования и нагрузки.

<details>
<summary><b>Поддержать разработку</b></summary>

Хотя лаунчер распространяется бесплатно и с открытым исходным кодом (Open Source), разработка требует времени и ресурсов. Любая финансовая поддержка помогает мне откладывать деньги на оборудование и дальнейшее развитие проекта.

**Реквизиты для донатов:**

1. **Bitcoin (BTC):** `bc1pfk8stmu8ttutwvcegg8hkdaaqfs3t83wrlc4fnv7a934mac59m6qnrx5v3`
2. **Ethereum (ETH):** `0x9a7f1a6f1E2F18c6493aB1B51A742aB161507Ba3`
3. **Solana (SOL):** `HAkjcc35TKD4txDjtQ75jZBPk4eNtecGtAW45a78SCeN`

</details>

<details>
<summary><b>Релизы</b></summary>

CI собирает установщик на каждый push в `main` и на каждый тег:

| Вид тега | Пример | Что происходит |
| --- | --- | --- |
| Стабильный | `v2.0.0` | Сборка по тегу, версия берётся из тега, публикуется [Release](https://github.com/halfik24/ArizonaLauncher/releases) с установщиком |
| Ночной | `nightly-20261020` | Сборка с базовой версией проекта (хранение артефакта — стандартные для GitHub 90 дней) |

Установщики не имеют цифровой подписи: Windows SmartScreen может показывать предупреждение при первом запуске — это ожидаемо для сборок без сертификата.

</details>

<details>
<summary><b>Сборка из исходников</b></summary>

Нужны [Rust](https://rustup.rs) (стабильный), Node.js 20+ и [Microsoft C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/).

```bash
npm ci               # зависимости из package-lock.json
npm run dev          # dev-сборка с горячим обновлением
npm run build        # релиз + установщик (src-tauri/target/release/bundle/nsis/)
```

`npm run dev` запускает отдельное окно с пометкой DEV и встроенный сервер Tauri.
Сохранение файлов в `src/` перезагружает интерфейс; состояние открытого окна
при этом сбрасывается. Изменения Rust приводят к пересборке и перезапуску.
Оставьте команду работающей на время разработки: запущенный отдельно `debug` EXE
не предоставляет сервер для автоматического обновления. Остановить режим можно
через Ctrl+C в терминале. DEV и установленный лаунчер используют общие
пользовательские настройки и папку игры.

`npm run build` использует базовую версию проекта. При сборке по релизному тегу версия задаётся тегом. Установщик сохраняется в `src-tauri/target/release/bundle/nsis/`.

Тесты бэкенда можно запустить из корня проекта.

```powershell
cargo test --manifest-path src-tauri/Cargo.toml
```

Для просмотра интерфейса в браузере запустите в одном терминале `npm run dev`, а в другом — `python tools/preview-server.py`. Затем откройте [локальный предпросмотр](http://127.0.0.1:8765/index.html). Он подключается к запущенному debug-билду и предоставляет выбранные данные для просмотра. Изменение настроек и файлов игры через этот предпросмотр недоступно.

</details>

<details>
<summary><b>Диагностика</b></summary>

Лог: `Документы\ArizonaLauncher\launcher.log` (кнопка «Открыть лог» в лаунчере).

Дополнительные заметки о проекте — в [IDEA.md](IDEA.md).

</details>

## Лицензия

**GPL-3.0** — см. [LICENSE](LICENSE).

Что это значит на практике:
- **можно всё**: использовать, изменять, распространять, брать деньги за копию —
  ограничений на коммерцию и приватное использование нет;
- **нельзя закрывать исходники**: если ты распространяешь лаунчер (или свой форк),
  обязан вместе с бинарником предоставить исходники под той же лицензией GPL-3.0;
- модифицированные версии обязаны распространяться под GPL-3.0 — «открытый форк
  навсегда остаётся открытым»;
- программное обеспечение распространяется без гарантий (GPL, раздел 15).
