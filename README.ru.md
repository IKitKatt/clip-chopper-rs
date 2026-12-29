# ClipChopper RS

[English](README.md) · **Русский**

ClipChopper RS обрезает видео в Windows. Отметьте начало и конец фрагмента клавишами **I** и **O**, затем нажмите **Ctrl+S**.

Если формат файла и границы фрагмента позволяют, программа сохраняет видео без перекодирования. При кадрировании или изменении параметров видео она кодирует его заново.

Это порт [Clip Chopper](https://github.com/StableForge/clip-chopper) на Rust. Оригинал на C# и WinUI 3 написали Valery Kirichenko и Vasily Vasilyev.

## Установка

[Установщик и портативная версия](https://github.com/IKitKatt/clip-chopper-rs/releases):

- **Setup.exe** — установка для текущего пользователя, права администратора не нужны.
- **Portable.zip** — распакуйте весь архив в папку с правом записи и запустите `clip-chopper-rs.exe`.

В обоих вариантах есть FFmpeg и FFprobe. Чтобы проверить загрузку, сравните результат `Get-FileHash <путь-к-файлу>` с записью в `SHA256SUMS.txt`.

## Редактирование

- Перетащите файл в окно или выберите его на боковой панели. Для точной обрезки перемещайтесь по одному кадру.
- На панели проигрывателя можно сменить звуковую дорожку и настроить громкость. Для кадрирования выделите мышью нужную область на видео.
- **Save** применяет сохранённые настройки, **Save as…** позволяет выбрать путь, а **Advanced Save…** открывает параметры видео, звука и выходного файла.
- Во время экспорта внизу окна видны ход операции, время и кнопка отмены.

## Горячие клавиши

| Клавиша | Действие |
|---|---|
| Space / K | Воспроизведение / пауза |
| J / ←, L / → | Переход к предыдущей или следующей отметке с шагом 5 секунд |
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

$env:CLIP_CHOPPER_WORKDIR = (New-Item -ItemType Directory -Path "$env:TEMP\clip-chopper-$(New-Guid)").FullName
cargo test --locked -- --test-threads=1
cargo build --release --locked
.\target\release\clip-chopper-rs.exe
```

`Get-FFmpeg.ps1` загружает FFmpeg 9.1 Essentials от GyanD, проверяет SHA-256 и извлекает файлы в `dist/`. Готовые шейдеры GPUI находятся в `shaders-fxc/`.

## Упаковка

Установите Inno Setup 6 и после сборки выполните команду, указав версию из `Cargo.toml`:

```powershell
.\scripts\Package.ps1 -Version 0.1.1
```

Результат:

- `release/ClipChopper-RS-0.1.1-Setup.exe`
- `release/ClipChopper-RS-0.1.1-Portable.zip`
- `release/SHA256SUMS.txt`

## Как внести изменения

Создавайте ветки от `dev` и направляйте все PR в `dev`, в том числе обновления зависимостей. В `main` объединяем изменения из `dev` только при выпуске новой версии.

[Правила для участников](CONTRIBUTING.md)

## Использованные проекты

- [Clip Chopper](https://github.com/StableForge/clip-chopper) — исходный интерфейс и логика редактирования ([лицензия оригинала](LICENSE)).
- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) — интерфейс и отрисовка.
- [FFmpeg и FFprobe](https://ffmpeg.org/) — метаданные, декодирование и экспорт.
- [rodio](https://github.com/RustAudio/rodio) — воспроизведение звука.

[Другие зависимости, лицензии и исходники FFmpeg](THIRD_PARTY_NOTICES.md)
