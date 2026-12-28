# ClipChopper RS

[English](README.md) · **Русский** · [Скачать для Windows x64](https://github.com/IKitKatt/clip-chopper-rs/releases)

Видеоредактор для быстрой обрезки роликов. Откройте видео, отметьте начало и конец фрагмента клавишами **I** и **O**, затем нажмите **Ctrl+S**. Если формат и границы фрагмента позволяют, приложение копирует потоки без потери качества. Кадрирование и изменение параметров видео требуют перекодирования.

Это предварительная версия порта [Clip Chopper](https://github.com/StableForge/clip-chopper) на Rust. Оригинал на C# и WinUI 3 создали Valery Kirichenko и Vasily Vasilyev.

## Установка

На [странице релизов](https://github.com/IKitKatt/clip-chopper-rs/releases) выберите один из вариантов:

- **Setup.exe** — установка для текущего пользователя без прав администратора.
- **Portable.zip** — распакуйте весь архив в папку с правом записи и запустите `clip-chopper-rs.exe`.

Оба варианта включают FFmpeg и FFprobe. Отдельно устанавливать их не нужно. Чтобы проверить загрузку, сравните результат `Get-FileHash <путь-к-файлу>` с записью в `SHA256SUMS.txt`.

## Работа с видео

- Перетащите файл в окно или выберите ролик в боковой панели. Для точной обрезки используйте покадровый просмотр и метки на шкале времени.
- Выберите звуковую дорожку, настройте громкость и при необходимости выделите область кадра мышью.
- **Save** применяет сохранённые настройки, **Save as…** позволяет выбрать путь, а **Advanced Save…** открывает параметры видео, звука и выходного файла.
- Во время экспорта внизу окна видны ход операции, время и кнопка отмены.

## Горячие клавиши

| Клавиша | Действие |
|---|---|
| Space / K | Воспроизведение / пауза |
| J / ←, L / → | Назад / вперёд 5 с (к сетке 5 с) |
| Ctrl+← / Ctrl+→, `,` / `.` | Предыдущий / следующий кадр |
| `[` / I, `]` / O | Отметить начало / конец |
| Ctrl+S | Быстрое сохранение |
| Ctrl+Alt+S | Сохранить кадр как PNG |
| Shift (удерживать) | Временно включить точную перемотку |

## Сборка из исходников

Нужны Windows x64, Rust stable (MSVC), Visual Studio Build Tools с компонентами C++ и Windows SDK, Git for Windows и PowerShell 7. Выполните в корне проекта в PowerShell:

```powershell
$env:PATH = "C:\Program Files\Git\usr\bin;$env:PATH"
.\scripts\Get-FFmpeg.ps1
$env:GPUI_SHADERS_DIR = "$PWD\shaders-fxc"
$env:CLIP_CHOPPER_FFMPEG = "$PWD\dist\ffmpeg.exe"
$env:CLIP_CHOPPER_FFPROBE = "$PWD\dist\ffprobe.exe"

cargo test --locked -- --test-threads=1
cargo build --release --locked
.\target\release\clip-chopper-rs.exe
```

Скрипт загружает FFmpeg 9.1 Essentials от GyanD в кеш и проверяет SHA-256 перед извлечением файлов в `dist/`. Готовые шейдеры GPUI находятся в `shaders-fxc/`.

## Упаковка и выпуск

Установите Inno Setup 6 и после сборки выполните команду с версией из `Cargo.toml`:

```powershell
.\scripts\Package.ps1 -Version 0.1.0
```

Результат:

- `release/ClipChopper-RS-0.1.0-Setup.exe`
- `release/ClipChopper-RS-0.1.0-Portable.zip`
- `release/SHA256SUMS.txt`

GitHub Actions собирает проект и запускает тесты при отправке изменений и в запросах на слияние. CodeQL проверяет код, Dependabot следит за обновлениями зависимостей. Тег `vX.Y.Z`, совпадающий с версией пакета, запускает сборку **черновика** релиза. После проверки файлов опубликуйте его вручную.

## Использованные проекты

- [Clip Chopper](https://github.com/StableForge/clip-chopper) — исходный интерфейс и логика редактирования ([лицензия оригинала](LICENSE)).
- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) — интерфейс и отрисовка.
- [FFmpeg и FFprobe](https://ffmpeg.org/) — чтение метаданных, декодирование и экспорт видео.
- [rodio](https://github.com/RustAudio/rodio) — воспроизведение звука.

[Другие зависимости, лицензии и исходники FFmpeg](THIRD_PARTY_NOTICES.md)
