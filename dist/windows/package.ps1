# package.ps1 - crea il pacchetto precompilato per Windows x86_64 (doc 12.18, W3):
# target\dist\open-surround-<versione>-windows-x86_64.zip, con il suo .sha256.
#
#   dist\windows\package.ps1 [-Version <versione>]     default: la versione del workspace
#
# Su Windows l'elaborazione Dolby la fa Dolby Access: il pacchetto contiene la finestra (os-ui),
# il processo di fondo delle copie su altri dispositivi (os-mirror-serve) e lo strumento di prova
# os-mirror. Nessun DLL di Dolby.

param([string]$Version = "")

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..\..")

if ($Version -eq "") {
    $inWs = $false
    foreach ($line in Get-Content Cargo.toml) {
        if ($line -match '^\[workspace\.package\]') { $inWs = $true; continue }
        if ($inWs -and $line -match '^\[') { break }
        if ($inWs -and $line -match '^version = "(.*)"') { $Version = $Matches[1]; break }
    }
    if ($Version -eq "") { throw "versione del workspace non trovata in Cargo.toml" }
}
$name = "open-surround-$Version-windows-x86_64"
$dist = "target\dist"
$out = Join-Path $dist $name
if (-not $env:OS_GIT_COMMIT) {
    $commit = git rev-parse HEAD 2>$null
    $env:OS_GIT_COMMIT = if ($LASTEXITCODE -eq 0 -and $commit) { $commit } else { "sconosciuto" }
}

cargo build --release --locked -p os-ui -p os-mirror
if ($LASTEXITCODE -ne 0) { throw "cargo build non riuscito" }

if (Test-Path $out) { Remove-Item -Recurse -Force $out }
foreach ($f in "$out.zip", "$out.zip.sha256") { if (Test-Path $f) { Remove-Item -Force $f } }
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($exe in "os-ui.exe", "os-mirror-serve.exe", "os-mirror.exe") {
    Copy-Item "target\release\$exe" $out
}
Copy-Item dist\windows\LEGGIMI.txt, LICENSE-MIT, LICENSE-APACHE $out
# Versione e commit, come nel pacchetto per Linux. JSON con LF e senza BOM.
$json = "{`"version`": `"$Version`", `"commit`": `"$($env:OS_GIT_COMMIT)`"}`n"
[IO.File]::WriteAllText((Join-Path (Resolve-Path $out) "versione.json"), $json)

Compress-Archive -Path $out -DestinationPath "$out.zip"
$hash = (Get-FileHash -Algorithm SHA256 "$out.zip").Hash.ToLower()
# Stesso formato di sha256sum: "<hash>  <nome>".
[IO.File]::WriteAllText((Join-Path (Resolve-Path $dist) "$name.zip.sha256"), "$hash  $name.zip`n")
Write-Output "$out.zip"
