#Requires -Version 7.0
# Downloads the pinned GyanD/codexffmpeg 9.1 essentials build, verifies its
# SHA256 (including a cached copy), and extracts only ffmpeg.exe, ffprobe.exe
# and the upstream GPL license into dist/. Run from the repository root:
#   pwsh scripts/Get-FFmpeg.ps1
# No arguments.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ffmpegVersion = '9.1'
$archiveName = 'ffmpeg-9.1-essentials_build.zip'
$downloadUrl = "https://github.com/GyanD/codexffmpeg/releases/download/$ffmpegVersion/$archiveName"
$expectedSha256 = 'b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd'

$repoRoot = Split-Path -Parent $PSScriptRoot
$cacheDir = Join-Path $repoRoot '.cache\ffmpeg'
$cachePath = Join-Path $cacheDir $archiveName
$distDir = Join-Path $repoRoot 'dist'

if (-not $IsWindows) {
    throw 'Get-FFmpeg.ps1 requires Windows (pwsh, x64).'
}
if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -or -not [Environment]::Is64BitOperatingSystem) {
    throw 'Get-FFmpeg.ps1 requires a Windows x64 host.'
}

New-Item -ItemType Directory -Force -Path $cacheDir | Out-Null

if (-not (Test-Path -LiteralPath $cachePath -PathType Leaf)) {
    Write-Host "Downloading $downloadUrl"
    Invoke-WebRequest -Uri $downloadUrl -OutFile $cachePath
}

# Verify the archive even when it was already cached; never trust it blindly.
$actualSha256 = (Get-FileHash -LiteralPath $cachePath -Algorithm SHA256).Hash
if ($actualSha256 -ne $expectedSha256) {
    throw "SHA256 mismatch for $cachePath (expected $expectedSha256, got $actualSha256)."
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::Open($cachePath, [System.IO.Compression.ZipArchiveMode]::Read)
try {
    $entries = @{}
    foreach ($entry in $archive.Entries) {
        $entries[$entry.FullName] = $entry
    }

    $required = @(
        @{ Zip = 'ffmpeg-9.1-essentials_build/bin/ffmpeg.exe'; Dest = 'ffmpeg.exe' }
        @{ Zip = 'ffmpeg-9.1-essentials_build/bin/ffprobe.exe'; Dest = 'ffprobe.exe' }
        @{ Zip = 'ffmpeg-9.1-essentials_build/LICENSE'; Dest = 'ffmpeg-LICENSE.txt' }
    )
    foreach ($item in $required) {
        if (-not $entries.ContainsKey($item.Zip)) {
            throw "Archive $archiveName is missing '$($item.Zip)'."
        }
    }

    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    foreach ($item in $required) {
        $destPath = Join-Path $distDir $item.Dest
        $stream = $entries[$item.Zip].Open()
        try {
            $file = [System.IO.File]::Create($destPath)
            try {
                $stream.CopyTo($file)
            } finally {
                $file.Dispose()
            }
        } finally {
            $stream.Dispose()
        }
        if ((Get-Item -LiteralPath $destPath).Length -le 0) {
            throw "Extracted '$destPath' is empty."
        }
    }
} finally {
    $archive.Dispose()
}

Write-Host "Extracted ffmpeg.exe, ffprobe.exe and ffmpeg-LICENSE.txt into $distDir"
Write-Host "Build: $downloadUrl"
Write-Host 'FFmpeg source: https://github.com/FFmpeg/FFmpeg/commit/74e4393595'
