<#
.SYNOPSIS
  Builds the minimal static FFmpeg used for AirPlay audio decoding (AAC/AAC-ELD).

.DESCRIPTION
  Output: src-tauri/third_party/ffmpeg (include/, lib/*.lib). Needs once per machine:
    * Visual Studio 2022 (Build Tools) with "Desktop development with C++" (already required by Rust)
    * MSYS2 (winget install MSYS2.MSYS2)
  The build is skipped when the expected FFmpeg version is already present.
#>
param(
  [string]$Prefix = (Join-Path $PSScriptRoot "..\src-tauri\third_party\ffmpeg"),
  [string]$Msys = $(if ($env:MSYS2_ROOT) { $env:MSYS2_ROOT } else { "C:\msys64" }),
  [switch]$Force
)
$ErrorActionPreference = "Stop"

$expected = (Select-String -Path (Join-Path $PSScriptRoot "build-ffmpeg.sh") -Pattern '^FFMPEG_VERSION="(.+)"').Matches[0].Groups[1].Value
$Prefix = [System.IO.Path]::GetFullPath($Prefix)
$versionFile = Join-Path $Prefix ".version"
if (-not $Force -and (Test-Path $versionFile) -and ((Get-Content $versionFile -Raw).Trim() -eq $expected)) {
  Write-Host "FFmpeg $expected already built in $Prefix (use -Force to rebuild)."
  exit 0
}

# --- MSVC environment -------------------------------------------------------------------
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "Visual Studio installer not found. Install the Visual Studio 2022 Build Tools with C++ support." }
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw "Visual Studio C++ build tools (x64) not found." }
$vcvars = Join-Path $vs "VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul && set" | ForEach-Object {
  if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}

# --- MSYS2 ------------------------------------------------------------------------------
$bash = Join-Path $Msys "usr\bin\bash.exe"
if (-not (Test-Path $bash)) { throw "MSYS2 not found at $Msys. Install it with: winget install MSYS2.MSYS2" }
$env:MSYS2_PATH_TYPE = "inherit"   # keep the MSVC tools on PATH inside bash
$env:CHERE_INVOKING = "1"          # stay in the current directory
$env:MSYSTEM = "MSYS"

& $bash -lc "pacman -S --needed --noconfirm make diffutils"
if ($LASTEXITCODE -ne 0) { throw "pacman failed" }

$script = (& $bash -lc "cygpath -u '$((Join-Path $PSScriptRoot 'build-ffmpeg.sh'))'").Trim()
$prefixUnix = (& $bash -lc "cygpath -u '$Prefix'").Trim()
& $bash -lc "bash '$script' '$prefixUnix'"
if ($LASTEXITCODE -ne 0) { throw "FFmpeg build failed" }
