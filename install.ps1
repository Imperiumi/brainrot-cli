# brainrot installer for Windows (PowerShell 5.1+).
#
# Installs the runtime dependencies (yt-dlp, ffmpeg, mpv, node) through winget,
# the Rust toolchain through rustup if missing, builds from source, and installs
# brainrot + brainrothq (the high-quality profile) plus texts.toml into
# %LOCALAPPDATA%\Programs\brainrot.
#
# Usage:
#   irm https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.ps1 | iex
#   .\install.ps1                      # build from the current checkout
#
# Environment overrides:
#   BRAINROT_INSTALL_DIR  install location (default: %LOCALAPPDATA%\Programs\brainrot)
#   BRAINROT_REPO_URL     git URL to clone when not run from a checkout
#   BRAINROT_SKIP_DEPS    set to 1 to skip dependency installation

$ErrorActionPreference = 'Stop'

$RepoUrl = if ($env:BRAINROT_REPO_URL) { $env:BRAINROT_REPO_URL } else { 'https://github.com/Imperiumi/brainrot-cli.git' }
$InstallDir = if ($env:BRAINROT_INSTALL_DIR) { $env:BRAINROT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\brainrot' }
$ConfigDir = Join-Path $env:APPDATA 'brainrot'
$SkipDeps = $env:BRAINROT_SKIP_DEPS -eq '1'

function Say([string]$Message) { Write-Host "==> $Message" }
function Warn([string]$Message) { Write-Warning $Message }
function Have([string]$Name) { [bool](Get-Command $Name -ErrorAction SilentlyContinue) }

function Install-WingetPackage([string]$Id, [string]$Friendly) {
    if (-not (Have 'winget')) {
        Warn "winget not available - install $Friendly manually"
        return $false
    }
    Say "installing $Friendly via winget ($Id)"
    try {
        winget install --id $Id --exact --silent --accept-package-agreements --accept-source-agreements | Out-Null
        return $true
    } catch {
        Warn "winget failed for $Friendly ($Id): $($_.Exception.Message)"
        return $false
    }
}

function Install-Deps {
    if (-not (Have 'ffmpeg')) { Install-WingetPackage 'Gyan.FFmpeg' 'ffmpeg' | Out-Null }
    else { Say 'ffmpeg already installed' }

    if (-not (Have 'yt-dlp')) { Install-WingetPackage 'yt-dlp.yt-dlp' 'yt-dlp' | Out-Null }
    else { Say 'yt-dlp already installed' }

    if (-not (Have 'node')) { Install-WingetPackage 'OpenJS.NodeJS.LTS' 'node' | Out-Null }
    else { Say 'node already installed' }

    if (-not (Have 'mpv')) {
        # winget has no single canonical mpv id; try the common ones in order.
        $installed = $false
        foreach ($id in @('mpv-player.mpv-CI.MSVC', 'mpv-player.mpv')) {
            if (Install-WingetPackage $id 'mpv') { $installed = $true; break }
        }
        if (-not $installed) { Warn 'could not install mpv - audio falls back to ffplay if available' }
    } else { Say 'mpv already installed' }
}

function Install-Rust {
    if (Have 'cargo') { return }
    Say 'installing Rust toolchain (rustup, minimal profile)'
    $rustup = Join-Path $env:TEMP 'rustup-init.exe'
    Invoke-WebRequest -Uri 'https://win.rustup.rs' -OutFile $rustup -UseBasicParsing
    & $rustup -y --profile minimal --default-toolchain stable
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    if (Test-Path $cargoBin) { $env:Path = "$cargoBin;$env:Path" }
}

function Get-Source {
    if ((Test-Path (Join-Path (Get-Location) 'Cargo.toml')) -and
        (Test-Path (Join-Path (Get-Location) 'src')) -and
        (Test-Path (Join-Path (Get-Location) 'texts.toml'))) {
        return (Get-Location).Path
    }
    $tmp = Join-Path $env:TEMP ("brainrot-src-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    $zip = Join-Path $tmp 'src.zip'
    $archiveUrl = 'https://github.com/Imperiumi/brainrot-cli/archive/refs/heads/main.zip'
    Say "downloading $archiveUrl"
    Invoke-WebRequest -Uri $archiveUrl -OutFile $zip -UseBasicParsing
    Expand-Archive -Path $zip -DestinationPath $tmp -Force
    $src = Get-ChildItem -Path $tmp -Directory | Where-Object { Test-Path (Join-Path $_.FullName 'Cargo.toml') } | Select-Object -First 1
    if (-not $src) { throw 'downloaded archive did not contain Cargo.toml' }
    return $src.FullName
}

if (-not $SkipDeps) { Install-Deps }
Install-Rust

$srcDir = Get-Source
Say 'building release binary'
Push-Location $srcDir
try {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed (exit $LASTEXITCODE). On Windows the MSVC toolchain also needs Visual Studio Build Tools: winget install Microsoft.VisualStudio.2022.BuildTools"
    }
} finally {
    Pop-Location
}

$exe = Join-Path $srcDir 'target\release\brainrot.exe'
$texts = Join-Path $srcDir 'texts.toml'
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null
Say "installing to $InstallDir"
Copy-Item -Path $exe -Destination (Join-Path $InstallDir 'brainrot.exe') -Force
Copy-Item -Path $exe -Destination (Join-Path $InstallDir 'brainrothq.exe') -Force
Copy-Item -Path $texts -Destination (Join-Path $InstallDir 'texts.toml') -Force
$configTexts = Join-Path $ConfigDir 'texts.toml'
if (Test-Path $configTexts) {
    Say "keeping existing $configTexts"
} else {
    Copy-Item -Path $texts -Destination $configTexts -Force
}

# Add the install directory to the user PATH if it is not already there.
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (-not $userPath) { $userPath = '' }
$entries = $userPath.Split(';') | Where-Object { $_ -ne '' }
if ($entries -notcontains $InstallDir) {
    $newPath = if ($userPath.TrimEnd(';')) { "$userPath;$InstallDir" } else { $InstallDir }
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    Say "added $InstallDir to your user PATH (open a new terminal to pick it up)"
}
if (($env:Path -split ';') -notcontains $InstallDir) {
    $env:Path = "$InstallDir;$env:Path"
}

& (Join-Path $InstallDir 'brainrot.exe') --version
& (Join-Path $InstallDir 'brainrothq.exe') --version
Say "installed. run 'brainrot --check' or just 'brainrot' (try 'brainrot --demo' offline)."
Say "high-quality profile: run 'brainrothq' (1080p source, 24 fps, lanczos scaling)."
Say 'note: tools installed by winget are picked up by new terminals.'
