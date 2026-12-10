# Build Beacon for Windows x64 and package it. Writes into dist\:
#
#   beacon-<v>-windows-x64.msi   the installer: for the current user, no
#                                administrator rights, Start menu and PATH
#   beacon-<v>-windows-x64.zip   the same program in a folder, to run from
#                                anywhere (Beacon updates it in place)
#   SHA256SUMS-windows.txt       the SHA-256 of each, which the updater checks
#
# -SkipBuild packages target\release\beacon.exe as it is; -NoMsi makes the
# zip only. The installer needs WiX Toolset v5:
#   dotnet tool install --global wix --version 5.0.2
param([switch]$SkipBuild, [switch]$NoMsi)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw "no version in Cargo.toml" }
if (-not $SkipBuild) {
    cargo build --release --locked -p beacon-app
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}
$exe = "target\release\beacon.exe"
if (-not (Test-Path $exe)) { throw "no $exe" }

$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
$work = Join-Path ([IO.Path]::GetTempPath()) ("beacon-package-" + [Guid]::NewGuid())
$name = "beacon-$version-windows-x64"
$stage = Join-Path $work $name
New-Item -ItemType Directory -Force $stage | Out-Null
try {
    Copy-Item $exe $stage
    Copy-Item LICENSE (Join-Path $stage "LICENSE.txt")
    Copy-Item THIRD-PARTY-NOTICES.md, README.md, config.example.toml $stage
    $files = @()

    $zip = Join-Path $dist "$name.zip"
    Remove-Item $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path $stage -DestinationPath $zip
    $files += "$name.zip"

    if (-not $NoMsi) {
        # Only the installed copy carries the mark.
        [IO.File]::WriteAllText((Join-Path $stage "installed-by-msi"), "msi")
        $msi = Join-Path $dist "$name.msi"
        wix build installer\windows\beacon.wxs -arch x64 -o $msi `
            -d "Version=$version" -d "StageDir=$stage" -d "IconFile=$root\assets\icon\beacon.ico"
        if ($LASTEXITCODE -ne 0) { throw "wix build failed" }
        Remove-Item (Join-Path $dist "$name.wixpdb") -ErrorAction SilentlyContinue
        $files += "$name.msi"
    }

    $lines = foreach ($f in $files) {
        "{0}  {1}" -f (Get-FileHash (Join-Path $dist $f) -Algorithm SHA256).Hash.ToLower(), $f
    }
    Set-Content -Encoding ascii (Join-Path $dist "SHA256SUMS-windows.txt") ($lines -join "`n")
    $lines
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
