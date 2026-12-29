# Run after cargo build --locked --release on an x86_64 Windows host.
param([string]$Iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe")
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$version = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"$').Matches[0].Groups[1].Value
if ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { throw "invalid version $version" }
$tag = "denoise-tray-v$version"
$name = "$tag-windows-x86_64"
$out = Join-Path "target" "package-windows"
$exe = Join-Path "target\release" "denoise-tray.exe"
if (-not (Test-Path $exe)) { throw "missing $exe" }

if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force -Path $out | Out-Null
$work = Join-Path $env:TEMP ("denoise-tray-package-" + [guid]::NewGuid().ToString("n"))
$stage = Join-Path $work $name
New-Item -ItemType Directory -Force -Path (Join-Path $stage "licenses") | Out-Null
try {
    Copy-Item $exe (Join-Path $stage "denoise-tray.exe")
    Copy-Item README.md, LICENSE, Install.cmd, setup-windows.ps1 $stage
    Copy-Item ..\NOTICE, ..\COPYING $stage
    Copy-Item ..\web\public\licenses\FastEnhancer-MIT.txt, ..\web\public\licenses\models.txt (Join-Path $stage "licenses")

    $zip = Join-Path $out "$name.zip"
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Compress-Archive -Path $stage -DestinationPath $zip

    $check = Join-Path $work "check"
    Expand-Archive -Path $zip -DestinationPath $check
    $unpacked = Join-Path $check $name
    $inputWav = Join-Path $work "input.wav"
    $sampleRate = 48000
    $frames = 4800
    $dataSize = $frames * 2
    $header = New-Object byte[] 44
    [System.Text.Encoding]::ASCII.GetBytes("RIFF").CopyTo($header, 0)
    [BitConverter]::GetBytes([int](36 + $dataSize)).CopyTo($header, 4)
    [System.Text.Encoding]::ASCII.GetBytes("WAVEfmt ").CopyTo($header, 8)
    [BitConverter]::GetBytes([int]16).CopyTo($header, 16)
    [BitConverter]::GetBytes([int16]1).CopyTo($header, 20)
    [BitConverter]::GetBytes([int16]1).CopyTo($header, 22)
    [BitConverter]::GetBytes([int]$sampleRate).CopyTo($header, 24)
    [BitConverter]::GetBytes([int]($sampleRate * 2)).CopyTo($header, 28)
    [BitConverter]::GetBytes([int16]2).CopyTo($header, 32)
    [BitConverter]::GetBytes([int16]16).CopyTo($header, 34)
    [System.Text.Encoding]::ASCII.GetBytes("data").CopyTo($header, 36)
    [BitConverter]::GetBytes([int]$dataSize).CopyTo($header, 40)
    [IO.File]::WriteAllBytes($inputWav, $header + (New-Object byte[] $dataSize))

    foreach ($model in @("rnnoise", "tiny", "base", "small", "i10")) {
        $outputWav = Join-Path $work "$model.wav"
        $process = Start-Process -FilePath (Join-Path $unpacked "denoise-tray.exe") `
            -ArgumentList @("--offline", $inputWav, $outputWav, $model) `
            -Wait -PassThru -NoNewWindow
        if ($process.ExitCode -ne 0) { throw "offline $model failed with $($process.ExitCode)" }
        if (-not (Test-Path $outputWav)) { throw "offline $model wrote no output" }
    }

    $probe = Start-Process -FilePath (Join-Path $unpacked "denoise-tray.exe") -ArgumentList "--check-cable" -Wait -PassThru
    if ($probe.ExitCode -notin @(0, 2)) { throw "WASAPI probe failed with $($probe.ExitCode)" }

    $setup = Start-Process -FilePath "powershell.exe" `
        -ArgumentList @(
            "-NoProfile", "-ExecutionPolicy", "Bypass",
            "-File", (Join-Path $unpacked "setup-windows.ps1"),
            "-NoLaunch", "-SkipDriverPrompt", "-SkipShortcut",
            "-InstallDir", (Join-Path $work "install-check")
        ) -Wait -PassThru -NoNewWindow
    if ($setup.ExitCode -ne 0) { throw "setup-windows.ps1 failed with $($setup.ExitCode)" }
    if (-not (Test-Path (Join-Path $work "install-check\denoise-tray.exe"))) {
        throw "setup did not install denoise-tray.exe"
    }

    $driverZip = Join-Path $work "VBCABLE_Driver_Pack46.zip"
    $driverDir = Join-Path $work "driver"
    $url = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip"
    Invoke-WebRequest -UseBasicParsing $url -OutFile $driverZip -TimeoutSec 90
    if ((Get-FileHash $driverZip).Hash -ne "bc44e8974191a5a2427d6c979e2dab08dbb09925f3f435dfa2f0ba3e45b6eb90") {
        throw "Unexpected VB-CABLE package hash"
    }
    Expand-Archive -Path $driverZip -DestinationPath $driverDir
    & $Iscc /Qp "/DVersion=$version" "/DStage=$stage" "/DCableDir=$driverDir" windows.iss
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup compilation failed" }
    $installer = Join-Path $out "$name-Setup.exe"
    if (-not (Test-Path $installer)) { throw "Missing $installer" }

    $sums = Join-Path $out "$tag-SHA256SUMS.txt"
    Get-FileHash -Algorithm SHA256 -Path $zip, $installer | ForEach-Object {
        "$($_.Hash.ToLowerInvariant())  $(Split-Path -Leaf $_.Path)"
    } | Set-Content -Encoding ascii $sums
    Write-Host "Wrote $zip"
} finally {
    if (Test-Path $work) { Remove-Item -Recurse -Force $work }
}
