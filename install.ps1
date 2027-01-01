$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Invoke-Download {
  param(
    [Parameter(Mandatory = $true)][string]$Uri,
    [Parameter(Mandatory = $true)][string]$OutFile
  )
  for ($attempt = 1; $attempt -le 3; $attempt++) {
    try {
      Invoke-WebRequest -UseBasicParsing -TimeoutSec 120 -Uri $Uri -OutFile $OutFile
      return
    } catch {
      if ($attempt -eq 3) { throw }
      Start-Sleep -Seconds $attempt
    }
  }
}

try {
  [System.Net.ServicePointManager]::SecurityProtocol = [System.Net.ServicePointManager]::SecurityProtocol -bor 3072
} catch {
}

$repoUrl = 'https://github.com/superaligned-to/superaligned'
$version = if ($env:SUPERALIGNED_VERSION) { $env:SUPERALIGNED_VERSION } else { 'latest' }
$installDir = if ($env:SUPERALIGNED_INSTALL_DIR) { $env:SUPERALIGNED_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'superaligned\bin' }
$releaseBaseUrl = if ($env:SUPERALIGNED_RELEASE_BASE_URL) { $env:SUPERALIGNED_RELEASE_BASE_URL } else { '' }
$noPrompt = if ($env:SUPERALIGNED_NO_PROMPT) { $env:SUPERALIGNED_NO_PROMPT } else { '' }

if ($releaseBaseUrl) {
  $baseUrl = $releaseBaseUrl.TrimEnd('/')
} elseif ($version -eq 'latest') {
  $baseUrl = "$repoUrl/releases/latest/download"
} else {
  $baseUrl = "$repoUrl/releases/download/$version"
}

function Install-Binary {
  param(
    [Parameter(Mandatory = $true)][string]$SourcePath,
    [Parameter(Mandatory = $true)][string]$Name
  )
  $dest = Join-Path $installDir $Name
  $staged = "$dest.new"
  $backup = "$dest.old"
  if (Test-Path -LiteralPath $staged) {
    Remove-Item -LiteralPath $staged -Force -ErrorAction SilentlyContinue
  }
  Copy-Item -LiteralPath $SourcePath -Destination $staged -Force
  $movedExisting = $false
  if (Test-Path -LiteralPath $dest) {
    if (Test-Path -LiteralPath $backup) {
      Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $backup) {
      $backup = "$dest.old.$PID"
    }
    Move-Item -LiteralPath $dest -Destination $backup -Force
    $movedExisting = $true
  }
  try {
    Move-Item -LiteralPath $staged -Destination $dest -Force
  } catch {
    if ($movedExisting -and (Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $dest)) {
      Move-Item -LiteralPath $backup -Destination $dest -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $staged -Force -ErrorAction SilentlyContinue
    throw
  }
  if ($movedExisting) {
    Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
  }
}

$arch = try {
  [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
} catch {
  if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
}
switch -Regex ($arch) {
  '^Arm64$|^ARM64$' { $target = 'windows-aarch64' }
  default { $target = 'windows-x86_64' }
}

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ('superaligned-install-' + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
$workerInstalled = $false

try {
  $checksumsPath = Join-Path $tmp 'checksums.txt'
  Invoke-Download -Uri "$baseUrl/checksums.txt" -OutFile $checksumsPath

  $sums = @{}
  foreach ($line in Get-Content -Path $checksumsPath) {
    $trimmed = $line.Trim()
    if (-not $trimmed) { continue }
    $parts = $trimmed -split '\s+', 2
    if ($parts.Count -lt 2) { continue }
    $sums[$parts[1].TrimStart('*')] = $parts[0].ToLowerInvariant()
  }

  $zipArchive = "superaligned-$target.zip"
  $tarArchive = "superaligned-$target.tar.gz"
  if ($sums.ContainsKey($zipArchive)) {
    $archive = $zipArchive
    $isZip = $true
  } elseif ($sums.ContainsKey($tarArchive)) {
    $archive = $tarArchive
    $isZip = $false
  } elseif ($target -eq 'windows-aarch64' -and $sums.ContainsKey('superaligned-windows-x86_64.tar.gz')) {
    $archive = 'superaligned-windows-x86_64.tar.gz'
    $isZip = $false
  } else {
    throw "checksums.txt has no entry for $zipArchive or $tarArchive; refusing to install."
  }

  $expected = $sums[$archive]
  $archivePath = Join-Path $tmp $archive
  Invoke-Download -Uri "$baseUrl/$archive" -OutFile $archivePath

  $actual = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -ne $expected) {
    throw "checksum mismatch for ${archive}: expected $expected, got $actual; refusing to install."
  }

  if ($isZip) {
    Expand-Archive -LiteralPath $archivePath -DestinationPath $tmp -Force
  } else {
    $systemTar = if ($env:SystemRoot) { Join-Path $env:SystemRoot 'System32\tar.exe' } else { '' }
    if ($systemTar -and (Test-Path -LiteralPath $systemTar)) {
      & $systemTar -xzf $archivePath -C $tmp
    } else {
      $tarCmd = Get-Command tar -ErrorAction SilentlyContinue
      if (-not $tarCmd) {
        throw 'tar was not found on PATH.'
      }
      & $tarCmd.Source -xzf $archivePath -C $tmp
    }
    if ($LASTEXITCODE -ne 0) {
      throw "tar failed with exit code $LASTEXITCODE"
    }
  }

  New-Item -ItemType Directory -Force -Path $installDir | Out-Null
  Install-Binary -SourcePath (Join-Path $tmp 'superaligned.exe') -Name 'superaligned.exe'
  $workerSrc = Join-Path $tmp 'superaligned-worker.exe'
  if (Test-Path -LiteralPath $workerSrc) {
    Install-Binary -SourcePath $workerSrc -Name 'superaligned-worker.exe'
    $workerInstalled = $true
  }
  $hookSrc = Join-Path $tmp 'aclp-hook.exe'
  if (Test-Path -LiteralPath $hookSrc) {
    Install-Binary -SourcePath $hookSrc -Name 'aclp-hook.exe'
  }
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$normalizedInstallDir = [System.IO.Path]::GetFullPath($installDir).TrimEnd('\')
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$userEntries = @()
if ($userPath) {
  $userEntries = $userPath -split ';' | Where-Object { $_ -and $_.Trim() -ne '' }
}
$inUserPath = $false
foreach ($entry in $userEntries) {
  try {
    if ([System.IO.Path]::GetFullPath($entry.Trim()).TrimEnd('\').Equals($normalizedInstallDir, [System.StringComparison]::OrdinalIgnoreCase)) {
      $inUserPath = $true
      break
    }
  } catch {
    if ($entry.Trim().TrimEnd('\').Equals($normalizedInstallDir, [System.StringComparison]::OrdinalIgnoreCase)) {
      $inUserPath = $true
      break
    }
  }
}
if (-not $inUserPath) {
  $newUserPath = if ($userPath) { "$($userPath.TrimEnd(';'));$installDir" } else { $installDir }
  [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
}

$sessionEntries = @()
if ($env:Path) {
  $sessionEntries = $env:Path -split ';' | Where-Object { $_ -and $_.Trim() -ne '' }
}
$inSessionPath = $false
foreach ($entry in $sessionEntries) {
  if ($entry.Trim().TrimEnd('\').Equals($normalizedInstallDir, [System.StringComparison]::OrdinalIgnoreCase)) {
    $inSessionPath = $true
    break
  }
}
if (-not $inSessionPath) {
  $env:Path = if ($env:Path) { "$($env:Path.TrimEnd(';'));$installDir" } else { $installDir }
}

if ($workerInstalled) {
  Write-Output "installed $(Join-Path $installDir 'superaligned.exe') and $(Join-Path $installDir 'superaligned-worker.exe')"
} else {
  Write-Output "installed $(Join-Path $installDir 'superaligned.exe')"
}

if ($noPrompt -eq '1' -or $noPrompt.Equals('true', [System.StringComparison]::OrdinalIgnoreCase)) {
  Write-Output "skipping init (SUPERALIGNED_NO_PROMPT=$noPrompt)"
  Write-Output "  Superaligned Cloud (free during early access): $(Join-Path $installDir 'superaligned.exe') init --cloud"
  Write-Output "  Local on this computer:                        $(Join-Path $installDir 'superaligned.exe') init"
  return
}

$homeDir = if ($env:USERPROFILE) { $env:USERPROFILE } else { $HOME }
$hasExisting = (Test-Path -LiteralPath (Join-Path $homeDir '.superaligned\cloud.json')) -or
  (Test-Path -LiteralPath (Join-Path $homeDir '.superaligned\config.toml')) -or
  (Test-Path -LiteralPath 'config.toml')

if ($hasExisting) {
  try {
    & (Join-Path $installDir 'superaligned.exe') service restart *> $null
  } catch {
  }
  Write-Output 'updated existing Superaligned installation; existing configuration preserved.'
  Write-Output "run 'superaligned status' to verify (or 'superaligned init --cloud' to switch to Personal Cloud)."
  return
}

$isInteractive = (-not $env:CI) -and (-not [Console]::IsInputRedirected) -and (-not [Console]::IsOutputRedirected)
if ($isInteractive) {
  & (Join-Path $installDir 'superaligned.exe') init
} else {
  & (Join-Path $installDir 'superaligned.exe') init --yes --connect
}
if ($LASTEXITCODE -ne 0) {
  throw "superaligned init failed with exit code $LASTEXITCODE"
}
