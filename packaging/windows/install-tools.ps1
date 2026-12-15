param(
  [Parameter(Mandatory = $true)]
  [ValidateSet('x64', 'arm64')]
  [string]$WixArch,

  [switch]$WithSigning
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Invoke-DownloadWithRetry {
  param(
    [Parameter(Mandatory = $true)][string]$Url,
    [Parameter(Mandatory = $true)][string]$OutFile,
    [string]$UserAgent = ''
  )
  $parentDir = Split-Path -Parent $OutFile
  if (-not [string]::IsNullOrWhiteSpace($parentDir)) {
    New-Item -ItemType Directory -Path $parentDir -Force | Out-Null
  }
  for ($attempt = 1; $attempt -le 3; $attempt++) {
    try {
      if ([string]::IsNullOrWhiteSpace($UserAgent)) {
        Invoke-WebRequest -Uri $Url -OutFile $OutFile
      } else {
        Invoke-WebRequest -Uri $Url -UserAgent $UserAgent -OutFile $OutFile
      }
      return
    } catch {
      if ($attempt -ge 3) {
        throw
      }
      Start-Sleep -Seconds (5 * $attempt)
    }
  }
}

function Invoke-VerifiedDownload {
  param(
    [Parameter(Mandatory = $true)][string]$Url,
    [Parameter(Mandatory = $true)][string]$ExpectedSha256,
    [Parameter(Mandatory = $true)][string]$OutFile,
    [Parameter(Mandatory = $true)][string]$Label,
    [string]$UserAgent = ''
  )
  Invoke-DownloadWithRetry -Url $Url -OutFile $OutFile -UserAgent $UserAgent
  $actualSha256 = (Get-FileHash -LiteralPath $OutFile -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actualSha256 -ne $ExpectedSha256.ToLowerInvariant()) {
    Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
    throw "$Label SHA-256 mismatch: expected $ExpectedSha256, got $actualSha256"
  }
}

function Expand-VerifiedZip {
  param(
    [Parameter(Mandatory = $true)][string]$Url,
    [Parameter(Mandatory = $true)][string]$ExpectedSha256,
    [Parameter(Mandatory = $true)][string]$ArchivePath,
    [Parameter(Mandatory = $true)][string]$DestinationDir,
    [Parameter(Mandatory = $true)][string]$Label,
    [string]$UserAgent = ''
  )
  Invoke-VerifiedDownload -Url $Url -ExpectedSha256 $ExpectedSha256 -OutFile $ArchivePath -Label $Label -UserAgent $UserAgent
  if (Test-Path -LiteralPath $DestinationDir) {
    Remove-Item -LiteralPath $DestinationDir -Recurse -Force
  }
  [System.IO.Compression.ZipFile]::ExtractToDirectory($ArchivePath, $DestinationDir)
  Remove-Item -LiteralPath $ArchivePath -Force -ErrorAction SilentlyContinue
}

$toolsDir = Join-Path $env:RUNNER_TEMP 'windows-tools'
$nsisVersion = '3.11'
$nsisSha256 = 'c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1'
$nsisUrl = "https://downloads.sourceforge.net/project/nsis/NSIS%203/$nsisVersion/nsis-$nsisVersion.zip"
$nsisZip = Join-Path $toolsDir "nsis-$nsisVersion.zip"
$nsisExtractDir = Join-Path $toolsDir 'nsis'
Expand-VerifiedZip -Url $nsisUrl -ExpectedSha256 $nsisSha256 -ArchivePath $nsisZip -DestinationDir $nsisExtractDir -Label "NSIS $nsisVersion" -UserAgent 'curl/8.0'
$nsisBinDir = Join-Path $nsisExtractDir "nsis-$nsisVersion"
if (-not (Test-Path -LiteralPath (Join-Path $nsisBinDir 'makensis.exe'))) {
  throw "makensis.exe not found under $nsisBinDir"
}
Add-Content -Path $env:GITHUB_PATH -Value $nsisBinDir

$wixVersion = '5.0.2'
$wixSha256 = 'f30ef0c74e2a986126539c5780be93ac24e8136eaf723b1937b26272703ae173'
$wixUrl = "https://api.nuget.org/v3-flatcontainer/wix/$wixVersion/wix.$wixVersion.nupkg"
$wixFeedDir = Join-Path $toolsDir 'wix-feed'
$wixToolDir = Join-Path $toolsDir 'wix'
$wixNugetConfig = Join-Path $toolsDir 'wix-nuget.config'
if (Test-Path -LiteralPath $wixFeedDir) {
  Remove-Item -LiteralPath $wixFeedDir -Recurse -Force
}
if (Test-Path -LiteralPath $wixToolDir) {
  Remove-Item -LiteralPath $wixToolDir -Recurse -Force
}
New-Item -ItemType Directory -Path $wixFeedDir -Force | Out-Null
$wixNupkgPath = Join-Path $wixFeedDir "wix.$wixVersion.nupkg"
$wixInstallExitCode = 0
try {
  Invoke-VerifiedDownload -Url $wixUrl -ExpectedSha256 $wixSha256 -OutFile $wixNupkgPath -Label "WiX $wixVersion"
  $wixFeedDirAbs = (Resolve-Path -LiteralPath $wixFeedDir).Path
  $escapedWixFeedDir = [System.Security.SecurityElement]::Escape($wixFeedDirAbs)
  $wixNugetConfigXml = @(
    '<?xml version="1.0" encoding="utf-8"?>',
    '<configuration>',
    '  <packageSources>',
    '    <clear />',
    "    <add key=`"wix-local`" value=`"$escapedWixFeedDir`" />",
    '  </packageSources>',
    '  <disabledPackageSources>',
    '    <clear />',
    '  </disabledPackageSources>',
    '  <fallbackPackageFolders>',
    '    <clear />',
    '  </fallbackPackageFolders>',
    '</configuration>'
  ) -join "`n"
  Set-Content -LiteralPath $wixNugetConfig -Value $wixNugetConfigXml -Encoding utf8NoBOM
  & dotnet tool install --tool-path $wixToolDir --configfile $wixNugetConfig --no-cache wix --version $wixVersion
  $wixInstallExitCode = $LASTEXITCODE
} finally {
  Remove-Item -LiteralPath $wixFeedDir -Recurse -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $wixNugetConfig -Force -ErrorAction SilentlyContinue
}
if ($wixInstallExitCode -ne 0) {
  exit $wixInstallExitCode
}
if (-not (Test-Path -LiteralPath (Join-Path $wixToolDir 'wix.exe'))) {
  throw "wix.exe not found under $wixToolDir"
}
Add-Content -Path $env:GITHUB_PATH -Value $wixToolDir

if (-not $WithSigning) {
  exit 0
}

$signingDir = Join-Path $env:RUNNER_TEMP 'azure-signing'
$clientDir = Join-Path $signingDir 'client'
New-Item -ItemType Directory -Path $signingDir -Force | Out-Null

$nupkgVersion = '1.0.95'
$nupkgSha256 = '3bfcf1e0a3cb42af1692f0a8ed45c15de070c2de86f28a59b2795d904d8a920f'
$nupkgUrl = "https://api.nuget.org/v3-flatcontainer/microsoft.trusted.signing.client/$nupkgVersion/microsoft.trusted.signing.client.$nupkgVersion.nupkg"
$nupkgPath = Join-Path $signingDir "microsoft.trusted.signing.client.$nupkgVersion.nupkg"
Expand-VerifiedZip -Url $nupkgUrl -ExpectedSha256 $nupkgSha256 -ArchivePath $nupkgPath -DestinationDir $clientDir -Label "Microsoft.Trusted.Signing.Client $nupkgVersion"

$desiredArch = if ($WixArch -eq 'arm64') { 'arm64' } else { 'x64' }
$dlibArch = $desiredArch
$dlibPath = Join-Path $clientDir "bin\$dlibArch\Azure.CodeSigning.Dlib.dll"
if (-not (Test-Path -LiteralPath $dlibPath)) {
  if ($desiredArch -eq 'arm64') {
    $dlibArch = 'x64'
    $dlibPath = Join-Path $clientDir 'bin\x64\Azure.CodeSigning.Dlib.dll'
  }
}
if (-not (Test-Path -LiteralPath $dlibPath)) {
  throw "Azure.CodeSigning.Dlib.dll not found in extracted package for arch $dlibArch"
}

$x64DotnetRoot = ''
if ($dlibArch -eq 'x64') {
  $existingX64Root = if ($WixArch -eq 'arm64') {
    Join-Path $env:ProgramFiles 'dotnet\x64'
  } else {
    Join-Path $env:ProgramFiles 'dotnet'
  }
  $hasNet8X64 = @(
    Get-ChildItem -Path (Join-Path $existingX64Root 'shared\Microsoft.NETCore.App') -Directory -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -like '8.*' }
  ).Count -gt 0
  if ($hasNet8X64) {
    if ($WixArch -eq 'arm64') {
      $x64DotnetRoot = $existingX64Root
    }
  } else {
    $x64DotnetRoot = Join-Path $signingDir 'dotnet-x64'
    $dotnetVersion = '8.0.34'
    $dotnetSha256 = '7c605e2a187cb315d90b6b595358260443df863040d6c95597f8d8a2f2061786'
    $dotnetUrl = "https://builds.dotnet.microsoft.com/dotnet/Runtime/$dotnetVersion/dotnet-runtime-$dotnetVersion-win-x64.zip"
    $dotnetZip = Join-Path $signingDir "dotnet-runtime-$dotnetVersion-win-x64.zip"
    Expand-VerifiedZip -Url $dotnetUrl -ExpectedSha256 $dotnetSha256 -ArchivePath $dotnetZip -DestinationDir $x64DotnetRoot -Label ".NET $dotnetVersion x64 runtime"
    $installedNet8X64 = @(
      Get-ChildItem -Path (Join-Path $x64DotnetRoot 'shared\Microsoft.NETCore.App') -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -like '8.*' }
    ).Count -gt 0
    if (-not $installedNet8X64) {
      throw "Failed to install x64 .NET 8 runtime into $x64DotnetRoot"
    }
  }
}

$kitsBin = 'C:\Program Files (x86)\Windows Kits\10\bin'
$signtool = Get-ChildItem -Path $kitsBin -Directory -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
  Sort-Object { [version]$_.Name } -Descending |
  ForEach-Object { Join-Path $_.FullName "$dlibArch\signtool.exe" } |
  Where-Object { Test-Path -LiteralPath $_ } |
  Select-Object -First 1
if (-not $signtool) {
  $fallbackSigntool = Join-Path $kitsBin "$dlibArch\signtool.exe"
  if (Test-Path -LiteralPath $fallbackSigntool) { $signtool = $fallbackSigntool }
}
if (-not $signtool) {
  throw "signtool.exe ($dlibArch) not found under $kitsBin"
}

Add-Content -Path $env:GITHUB_OUTPUT -Value "dlib_path=$dlibPath"
Add-Content -Path $env:GITHUB_OUTPUT -Value "signtool=$signtool"
Add-Content -Path $env:GITHUB_OUTPUT -Value "x64_dotnet_root=$x64DotnetRoot"
