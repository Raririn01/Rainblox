param(
    [switch]$NoLaunch,
    [string]$Version = "latest"
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = "Raririn01/Rainblox"
$InstallDir = Join-Path $env:LOCALAPPDATA "Rainblox"
$ExePath = Join-Path $InstallDir "rainblox.exe"

Write-Host "=== Rainblox Installer ===" -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

# Resolve download URL from GitHub Releases
$DownloadUrl = $null
$ReleaseTag = $Version
$Headers = @{ "User-Agent" = "Rainblox-Installer" }

try {
    $ApiUrl = if ($Version -eq "latest") {
        "https://api.github.com/repos/$Repo/releases/latest"
    } else {
        "https://api.github.com/repos/$Repo/releases/tags/$Version"
    }
    $Release = Invoke-RestMethod -Uri $ApiUrl -Headers $Headers -TimeoutSec 20
    $ReleaseTag = $Release.tag_name
    $ExeAsset = $Release.assets | Where-Object { $_.name -eq "rainblox.exe" } | Select-Object -First 1
    if ($ExeAsset) {
        $DownloadUrl = $ExeAsset.browser_download_url
    }
} catch {
    Write-Host "GitHub API lookup skipped ($($_.Exception.Message)); using direct release URL..." -ForegroundColor Yellow
}

if (-not $DownloadUrl) {
    $DownloadUrl = if ($Version -eq "latest") {
        "https://github.com/$Repo/releases/latest/download/rainblox.exe"
    } else {
        "https://github.com/$Repo/releases/download/$Version/rainblox.exe"
    }
}

# Safely stop only an existing Rainblox process running from $InstallDir (never touch Roblox)
Get-Process -Name "rainblox" -ErrorAction SilentlyContinue | ForEach-Object {
    try {
        if ($_.Path -and $_.Path.StartsWith($InstallDir, [System.StringComparison]::OrdinalIgnoreCase)) {
            Write-Host "Closing running Rainblox instance (PID $($_.Id)) before updating..." -ForegroundColor Yellow
            Stop-Process -Id $_.Id -Force -ErrorAction Stop
            Start-Sleep -Milliseconds 500
        }
    } catch {
        throw "Rainblox in $InstallDir is currently running (possibly as Admin). Please close it and run the installer again."
    }
}

$TempExe = Join-Path $InstallDir "rainblox.exe.download"
Write-Host "Downloading Rainblox ($ReleaseTag) from $DownloadUrl ..." -ForegroundColor Gray
Invoke-WebRequest -Uri $DownloadUrl -OutFile $TempExe -Headers $Headers -UseBasicParsing -TimeoutSec 120
if (-not (Test-Path $TempExe) -or ((Get-Item $TempExe).Length -lt 100000)) {
    throw "Downloaded file looks invalid or incomplete."
}
Move-Item -Force -Path $TempExe -Destination $ExePath

# Create Desktop & Start Menu shortcuts (preserves existing config.json & accounts.json)
$WshShell = New-Object -ComObject WScript.Shell
$DesktopDir = [Environment]::GetFolderPath("Desktop")
$ProgramsDir = [Environment]::GetFolderPath("Programs")

foreach ($ShortcutPath in @(
    (Join-Path $DesktopDir "Rainblox.lnk"),
    (Join-Path $ProgramsDir "Rainblox.lnk")
)) {
    if ([string]::IsNullOrWhiteSpace((Split-Path -Parent $ShortcutPath))) { continue }
    $ParentDir = Split-Path -Parent $ShortcutPath
    if (-not (Test-Path $ParentDir)) { New-Item -ItemType Directory -Force -Path $ParentDir | Out-Null }
    $SC = $WshShell.CreateShortcut($ShortcutPath)
    $SC.TargetPath = $ExePath
    $SC.WorkingDirectory = $InstallDir
    $SC.IconLocation = "$ExePath,0"
    $SC.Description = "Rainblox — Roblox Multi-Account & Auto-Rejoin"
    $SC.Save()
}

Write-Host ""
Write-Host "Installed Rainblox ($ReleaseTag) to: $ExePath" -ForegroundColor Green
Write-Host "Shortcuts created on Desktop and Start Menu." -ForegroundColor Green

if (-not $NoLaunch) {
    Write-Host "Launching Rainblox..." -ForegroundColor Cyan
    Start-Process -FilePath $ExePath -WorkingDirectory $InstallDir
}
