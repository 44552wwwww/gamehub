param(
  [string]$LocalExe = '',
  [string]$LocalZip = ''
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$outDir = Join-Path $repo 'src-tauri\openlist'
$target = Join-Path $outDir 'openlist.exe'
$expectedExe = '23578aabc8e04770fc75b705e7ad50f7391b03f6ec7f68957fa89b7b03b3761d'
$expectedZip = 'e5317fb186a541558421ffebd4b0b9579d0292f9e884025f0b85994bbf6c7c81'
$zipUrl = 'https://github.com/OpenListTeam/OpenList/releases/download/v4.2.10/openlist-windows-amd64.zip'

function Assert-Sha256([string]$Path, [string]$Expected) {
  $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -ne $Expected) { throw "SHA-256 mismatch for $Path (got $actual)" }
}

New-Item -ItemType Directory -Path $outDir -Force | Out-Null
if (Test-Path -LiteralPath $target) {
  $current = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($current -eq $expectedExe) { Write-Output "OpenList v4.2.10 already prepared: $target"; exit 0 }
}

if ($LocalExe) {
  Assert-Sha256 $LocalExe $expectedExe
  Copy-Item -LiteralPath $LocalExe -Destination $target -Force
  Write-Output "Copied verified OpenList from local source: $target"
  exit 0
}

$temp = Join-Path ([IO.Path]::GetTempPath()) ("gamehub-openlist-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp | Out-Null
try {
  $zip = Join-Path $temp 'openlist-windows-amd64.zip'
  if ($LocalZip) {
    Copy-Item -LiteralPath $LocalZip -Destination $zip -Force
  } else {
    Write-Output "Downloading official OpenList v4.2.10 zip..."
    Invoke-WebRequest -Uri $zipUrl -OutFile $zip -UseBasicParsing -TimeoutSec 180
  }
  Assert-Sha256 $zip $expectedZip
  $expanded = Join-Path $temp 'expanded'
  Expand-Archive -LiteralPath $zip -DestinationPath $expanded -Force
  $exe = Get-ChildItem -LiteralPath $expanded -Recurse -File -Filter 'openlist.exe' | Select-Object -First 1
  if (-not $exe) { throw 'openlist.exe not found in official release archive' }
  Assert-Sha256 $exe.FullName $expectedExe
  Copy-Item -LiteralPath $exe.FullName -Destination $target -Force
  Write-Output "Prepared verified OpenList v4.2.10: $target"
} finally {
  Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
