param(
  [Parameter(Mandatory = $true)][string]$Name,
  [Parameter(Mandatory = $true)][string]$Version,
  [Parameter(Mandatory = $true)][string]$MsiVersion,
  [Parameter(Mandatory = $true)]
  [ValidateSet('x64', 'arm64')]
  [string]$WixArch,
  [Parameter(Mandatory = $true)][string]$StageDir,
  [Parameter(Mandatory = $true)][string]$OutDir,
  [string]$SignHelper = ''
)

$ErrorActionPreference = 'Stop'

$stageAbs = (Resolve-Path -LiteralPath $StageDir).Path
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$outAbs = (Resolve-Path -LiteralPath $OutDir).Path

$stagedBinaries = @(
  (Join-Path $stageAbs 'superaligned.exe'),
  (Join-Path $stageAbs 'aclp-hook.exe'),
  (Join-Path $stageAbs 'superaligned-worker.exe')
)
foreach ($bin in $stagedBinaries) {
  if (-not (Test-Path -LiteralPath $bin)) {
    throw "Expected staged Windows binary missing: $bin"
  }
}

$iconAbs = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'icon.ico')).Path
$headerBmpAbs = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'installer-header.bmp')).Path
$sidebarBmpAbs = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'installer-sidebar.bmp')).Path
$nsiScript = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'superaligned.nsi')).Path
$wxsScript = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'superaligned.wxs')).Path

$outZip = Join-Path $outAbs "superaligned-$Name.zip"
$outExe = Join-Path $outAbs "superaligned-$Name-setup.exe"
$outMsi = Join-Path $outAbs "superaligned-$Name.msi"

Compress-Archive -Path $stagedBinaries -DestinationPath $outZip -Force

$nsisArgs = @(
  "/DVERSION=$Version",
  "/DMSI_VERSION=$MsiVersion",
  "/DSTAGE_DIR=$stageAbs",
  "/DICON_PATH=$iconAbs",
  "/DHEADER_BMP=$headerBmpAbs",
  "/DSIDEBAR_BMP=$sidebarBmpAbs",
  "/DOUTPUT_FILE=$outExe"
)
if (-not [string]::IsNullOrWhiteSpace($SignHelper)) {
  if (-not (Test-Path -LiteralPath $SignHelper)) {
    throw "Windows signing helper missing: $SignHelper"
  }
  $nsisArgs += "/DSIGN_UNINSTALLER_HELPER=$SignHelper"
}
$nsisArgs += $nsiScript
& makensis @nsisArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& wix build -arch $WixArch -pdbtype none -d "Version=$MsiVersion" -d "StageDir=$stageAbs" -d "IconPath=$iconAbs" -o $outMsi $wxsScript
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Remove-Item -Path (Join-Path $outAbs '*.wixpdb') -Force -ErrorAction SilentlyContinue

foreach ($artifact in @($outZip, $outExe, $outMsi)) {
  if (-not (Test-Path -LiteralPath $artifact)) {
    throw "Expected Windows artifact missing: $artifact"
  }
}

$vi = (Get-Item -LiteralPath $outExe).VersionInfo
if ($vi.CompanyName -ne 'Superaligned S.r.l.') {
  throw "Unexpected CompanyName on ${outExe}: got '$($vi.CompanyName)', expected 'Superaligned S.r.l.'"
}
if ($vi.ProductName -ne 'Superaligned CLI') {
  throw "Unexpected ProductName on ${outExe}: got '$($vi.ProductName)', expected 'Superaligned CLI'"
}
Write-Host "VersionInfo ok: $outExe (CompanyName=$($vi.CompanyName), ProductName=$($vi.ProductName), FileVersion=$($vi.FileVersion))"
