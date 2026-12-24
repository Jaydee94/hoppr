$ErrorActionPreference = 'Stop'

$Repo       = 'Jaydee94/hoppr'
$InstallDir = Join-Path $env:LOCALAPPDATA 'hoppr\bin'
$BinaryName = 'hoppr.exe'
$BinaryPath = Join-Path $InstallDir $BinaryName

function Get-LatestTag {
    $release = Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest"
    $tag = $release.tag_name

    if (-not $tag) {
        throw 'Failed to fetch latest release tag from GitHub API'
    }

    if ($tag -notmatch '^v\d+\.\d+\.\d+') {
        throw "Unexpected tag format: $tag"
    }

    return $tag
}

function Get-InstalledVersion {
    if (Test-Path $BinaryPath) {
        try {
            $output = & $BinaryPath --version 2>$null
            if ($output -match '(\d+\.\d+\.\d+)') { return $Matches[1] }
        } catch {}
    }
    return $null
}

Write-Host 'Fetching latest hoppr release...'

$LatestTag        = Get-LatestTag
$LatestVersion    = $LatestTag.TrimStart('v')
$InstalledVersion = Get-InstalledVersion

if ($InstalledVersion -eq $LatestVersion) {
    Write-Host "Already up to date (v$LatestVersion)"
    # Not `exit`: under `irm | iex` that would close the user's session.
    return
}

$AssetName   = 'hoppr-windows-x86_64.zip'
$ReleaseUrl  = "https://github.com/$Repo/releases/download/$LatestTag"
$TempDir     = Join-Path $env:TEMP "hoppr-install-$(Get-Random)"
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    Write-Host "Downloading $AssetName..."
    $ZipPath = Join-Path $TempDir $AssetName
    Invoke-WebRequest -Uri "$ReleaseUrl/$AssetName" -OutFile $ZipPath
    $ChecksumPath = Join-Path $TempDir 'checksums.txt'
    Invoke-WebRequest -Uri "$ReleaseUrl/checksums.txt" -OutFile $ChecksumPath

    $Expected = Get-Content $ChecksumPath |
                Where-Object { ($_ -split '\s+')[1] -eq $AssetName } |
                ForEach-Object { ($_ -split '\s+')[0] }
    $Actual = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash
    if (-not $Expected -or $Actual -ne $Expected) {
        throw "Checksum mismatch for $AssetName, not installing it"
    }

    Write-Host 'Extracting...'
    Expand-Archive -Path $ZipPath -DestinationPath $TempDir -Force

    $ExtractedBinary = Get-ChildItem -Path $TempDir -Filter $BinaryName -Recurse |
                       Select-Object -First 1
    if (-not $ExtractedBinary) {
        throw "Binary not found in archive — unexpected archive layout"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Copy-Item -Path $ExtractedBinary.FullName -Destination $BinaryPath -Force

    $UserPath = [Environment]::GetEnvironmentVariable('PATH', 'User')
    $PathEntries = ($UserPath -split ';') | Where-Object { $_ -ne '' }
    if ($PathEntries -notcontains $InstallDir) {
        try {
            $NewPath = if ([string]::IsNullOrEmpty($UserPath)) { $InstallDir } else { "$UserPath;$InstallDir" }
            [Environment]::SetEnvironmentVariable('PATH', $NewPath, 'User')
            Write-Host ''
            Write-Host "Added $InstallDir to your user PATH."
            Write-Host 'Open a new terminal for PATH changes to take effect.'
        } catch {
            Write-Host ''
            Write-Host "Warning: Could not add $InstallDir to PATH automatically: $_"
            Write-Host "Add it manually: [System.Environment]::SetEnvironmentVariable('PATH', `"`$env:PATH;$InstallDir`", 'User')"
        }
    }

    Write-Host ''
    Write-Host "hoppr v$LatestVersion installed — run 'hoppr --help' to get started"
} finally {
    Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
}
