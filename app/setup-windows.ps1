# Install denoise-tray for the current user and guide the one-time VB-Cable setup.
# The audio driver is donationware from VB-Audio and is not redistributed here.
[CmdletBinding()]
param(
    [switch]$NoLaunch,
    [switch]$SkipDriverPrompt,
    [switch]$SkipShortcut,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "denoise-tray")
)

$ErrorActionPreference = "Stop"
$CablePage = "https://vb-audio.com/Cable/"
$SourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path

function Get-AudioEndpoints {
    $endpoints = @()
    foreach ($flow in @("Render", "Capture")) {
        $root = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\$flow"
        if (-not (Test-Path $root)) { continue }
        Get-ChildItem $root | ForEach-Object {
            $propsPath = Join-Path $_.PSPath "Properties"
            $props = Get-ItemProperty $propsPath -ErrorAction SilentlyContinue
            $state = (Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue).DeviceState
            $endpoints += [pscustomobject]@{
                Flow = $flow
                State = $state
                Name = [string]$props."{a45c254e-df1c-4efd-8020-67d146a850e0},2"
                Interface = [string]$props."{b3f8fa53-0004-438e-9003-51a46e139bfc},6"
            }
        }
    }
    $endpoints
}

function Test-VirtualCable {
    $endpoints = Get-AudioEndpoints
    $active = $endpoints | Where-Object { $_.State -eq 1 }
    $text = ($active | ForEach-Object { "$($_.Name) $($_.Interface)" }) -join "`n"
    $vb = $text -match "VB-Audio|CABLE Input|CABLE Output"
    $steam = $text -match "Steam Streaming Microphone"
    [pscustomobject]@{
        Ready = [bool]($vb -or $steam)
        VbCable = [bool]$vb
        Steam = [bool]$steam
        Endpoints = $active
    }
}

function Write-Step([string]$Message) {
    Write-Host $Message
}

$exeSource = Join-Path $SourceDir "denoise-tray.exe"
if (-not (Test-Path $exeSource)) {
    $built = Join-Path $SourceDir "target\release\denoise-tray.exe"
    if (Test-Path $built) { $exeSource = $built }
}
if (-not (Test-Path $exeSource)) {
    throw "denoise-tray.exe was not found next to this script or in target\release."
}

Write-Step "Installing Denoised Microphone to $InstallDir"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -Force $exeSource (Join-Path $InstallDir "denoise-tray.exe")
foreach ($name in @("README.md", "LICENSE", "setup-windows.ps1", "Install.cmd")) {
    $from = Join-Path $SourceDir $name
    if (Test-Path $from) { Copy-Item -Force $from (Join-Path $InstallDir $name) }
}
foreach ($name in @("NOTICE", "COPYING")) {
    $from = Join-Path $SourceDir $name
    if (-not (Test-Path $from)) { $from = Join-Path $SourceDir "..\$name" }
    if (Test-Path $from) { Copy-Item -Force $from (Join-Path $InstallDir $name) }
}
$licenses = Join-Path $SourceDir "licenses"
if (Test-Path $licenses) {
    Copy-Item -Recurse -Force $licenses (Join-Path $InstallDir "licenses")
}

if (-not $SkipShortcut) {
    $startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    New-Item -ItemType Directory -Force -Path $startMenu | Out-Null
    $shortcutPath = Join-Path $startMenu "Denoised Microphone.lnk"
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut($shortcutPath)
    $shortcut.TargetPath = Join-Path $InstallDir "denoise-tray.exe"
    $shortcut.WorkingDirectory = $InstallDir
    $shortcut.WindowStyle = 1
    $shortcut.Description = "Denoised Microphone"
    $shortcut.Save()
    Write-Step "Start Menu shortcut: $shortcutPath"
}

$cable = Test-VirtualCable
if ($cable.Ready) {
    if ($cable.VbCable) {
        Write-Step "VB-Cable is installed. In your call app select CABLE Output as the microphone."
    } else {
        Write-Step "Steam Streaming Microphone is installed and can be used as the virtual cable."
    }
} elseif (-not $SkipDriverPrompt) {
    Write-Step ""
    Write-Step "Windows needs one virtual audio cable so calls can use the denoised microphone."
    Write-Step "VB-Cable is free donationware. Install it once, then reboot if Setup asks."
    Write-Step "Download page: $CablePage"
    Write-Step "1. Download VBCABLE_Driver_Pack, extract it, and run VBCABLE_Setup_x64.exe as administrator."
    Write-Step "2. Reboot if Windows asks."
    Write-Step "3. Keep your real speakers and microphone as the Windows defaults."
    Write-Step "4. Return here and press Enter."
    Start-Process $CablePage
    [void](Read-Host "Press Enter after VB-Cable is installed")
    $cable = Test-VirtualCable
    if ($cable.Ready) {
        Write-Step "Virtual cable detected."
    } else {
        Write-Step "The cable is not visible yet. Reboot if Setup requested it, then start Denoised Microphone and press Refresh devices."
    }
}

if (-not $NoLaunch) {
    Write-Step "Starting Denoised Microphone"
    Start-Process -FilePath (Join-Path $InstallDir "denoise-tray.exe") -WorkingDirectory $InstallDir
}
