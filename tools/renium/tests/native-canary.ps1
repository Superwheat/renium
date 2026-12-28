param(
    [string]$Renium = (Join-Path $PSScriptRoot '../target/debug/renium.exe'),
    [string]$ScratchRoot = (Join-Path $PSScriptRoot '../../../.native-canary'),
    [string]$Studio,
    [string]$Place = (Join-Path $PSScriptRoot 'fixtures/native-canary.rbxlx'),
    [string]$Channel = 'LIVE',
    # Probes the files alone, which needs no signed-in Studio.
    [switch]$FilesOnly
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest
Add-Type -AssemblyName System.IO.Compression.FileSystem

# Deployment packages are data, not installers. Never invoke a bootstrapper,
# register this installation, change Studio settings, or replace Renium.
$destinations = @{
    'RobloxStudio.zip' = ''; 'Libraries.zip' = ''; 'LibrariesQt5.zip' = ''
    'WebView2.zip' = ''; 'WebView2RuntimeInstaller.zip' = 'WebView2RuntimeInstaller'
    'redist.zip' = ''; 'shaders.zip' = 'shaders'; 'ssl.zip' = 'ssl'
    'ApplicationConfig.zip' = 'ApplicationConfig'; 'Plugins.zip' = 'Plugins'
    'BuiltInPlugins.zip' = 'BuiltInPlugins'; 'BuiltInStandalonePlugins.zip' = 'BuiltInStandalonePlugins'
    'StudioFonts.zip' = 'StudioFonts'; 'Qml.zip' = 'Qml'; 'RibbonConfig.zip' = 'RibbonConfig'
    'content-avatar.zip' = 'content/avatar'; 'content-configs.zip' = 'content/configs'
    'content-fonts.zip' = 'content/fonts'; 'content-models.zip' = 'content/models'
    'content-qt_translations.zip' = 'content/qt_translations'; 'content-sky.zip' = 'content/sky'
    'content-sounds.zip' = 'content/sounds'; 'content-textures2.zip' = 'content/textures'
    'content-textures3.zip' = 'PlatformContent/pc/textures'
    'content-studio_svg_textures.zip' = 'content/studio_svg_textures'
    'content-terrain.zip' = 'PlatformContent/pc/terrain'
    'content-platform-fonts.zip' = 'PlatformContent/pc/fonts'
    'content-platform-dictionaries.zip' = 'PlatformContent/pc/shared_compression_dictionaries'
    'content-api-docs.zip' = 'content/api_docs'
    'extracontent-scripts.zip' = 'ExtraContent/scripts'
    'extracontent-luapackages.zip' = 'ExtraContent/LuaPackages'
    'extracontent-translations.zip' = 'ExtraContent/translations'
    'extracontent-models.zip' = 'ExtraContent/models'; 'extracontent-textures.zip' = 'ExtraContent/textures'
    'extracontent-places.zip' = 'ExtraContent/places'
    'studiocontent-models.zip' = 'StudioContent/models'; 'studiocontent-textures.zip' = 'StudioContent/textures'
}

function Expand-DeploymentPackage([string]$Archive, [string]$Destination) {
    $root = [IO.Path]::GetFullPath($Destination).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
    [IO.Directory]::CreateDirectory($root) | Out-Null
    $zip = [IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        foreach ($entry in $zip.Entries) {
            $target = [IO.Path]::GetFullPath((Join-Path $root $entry.FullName))
            if (-not $target.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) {
                throw "Deployment archive path escapes its directory: $($entry.FullName)"
            }
            if ($entry.FullName.EndsWith('/') -or $entry.FullName.EndsWith('\')) {
                [IO.Directory]::CreateDirectory($target) | Out-Null
            } else {
                [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target)) | Out-Null
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
            }
        }
    } finally { $zip.Dispose() }
}

function Invoke-WithRetry([string]$Label, [scriptblock]$Operation, [int]$MaxAttempts = 5) {
    $delaySeconds = 2
    for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
        try {
            return (& $Operation)
        } catch {
            if ($attempt -ge $MaxAttempts) { throw }
            Write-Warning "$Label failed (attempt $attempt/$MaxAttempts): $($_.Exception.Message); retrying in ${delaySeconds}s"
            Start-Sleep -Seconds $delaySeconds
            $delaySeconds = [Math]::Min($delaySeconds * 2, 30)
        }
    }
}

function Get-StringSha256([string]$Text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
        return ([BitConverter]::ToString($sha.ComputeHash($bytes)) -replace '-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
}

function Get-Verdicts([string]$Path) {
    return (Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json).operations
}

function Get-BrokenOperations([string]$Path) {
    return Get-Verdicts $Path | Where-Object { $_.verdict -in 'degraded', 'unprobed' } |
        ForEach-Object { $_.operation }
}

function Write-Verdicts([string]$Title, [string]$Path) {
    $rows = Get-Verdicts $Path | ForEach-Object {
        "| $($_.operation) | $($_.verdict) | $($_.reason -replace '[\r\n|]', ' ') |"
    }
    $summary = @($Title, '', '| Operation | Verdict | Reason |', '| --- | --- | --- |') + $rows + @('', "Evidence: $Path", '')
    $summary | Add-Content -LiteralPath (Join-Path $runRoot 'summary.md') -Encoding utf8
    if ($env:GITHUB_STEP_SUMMARY) { $summary | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY }
    $summary | Write-Output
}

$Renium = (Resolve-Path -LiteralPath $Renium).Path
$Place = (Resolve-Path -LiteralPath $Place).Path
$runName = 'renium-native-canary-' + [guid]::NewGuid().ToString('N')
$runRoot = [IO.Path]::GetFullPath((Join-Path $ScratchRoot $runName))
[IO.Directory]::CreateDirectory($runRoot) | Out-Null
$reportPath = Join-Path $runRoot 'probes.json'
$scratchPlace = $null
$callerStudio = if ($Studio) { [IO.Path]::GetFullPath($Studio) } else { $null }
$activeCacheKey = $null
$stagingDir = $null
$cacheRoot = [IO.Path]::GetFullPath((Join-Path $ScratchRoot 'cache'))
$previousDaemon = $env:RENIUM_DAEMON_NAME
$env:RENIUM_DAEMON_NAME = 'astra'
try {
    if (-not $Studio) {
        if ($Channel -notmatch '^[A-Za-z0-9_-]+$') { throw 'Invalid deployment channel' }
        $versionUrl = "https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64/channel/$Channel"
        $version = Invoke-WithRetry "Fetch Studio version ($Channel)" {
            Invoke-RestMethod -Uri $versionUrl -TimeoutSec 120
        }
        $version | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runRoot 'deployment.json') -Encoding utf8
        $upload = $version.clientVersionUpload
        if ($upload -notmatch '^version-[a-fA-F0-9]+$') { throw 'Unexpected deployment version identifier' }
        $cdn = 'https://setup.rbxcdn.com'
        if ($Channel -ne 'LIVE') { $cdn += "/channel/$Channel" }
        $manifest = Invoke-WithRetry "Fetch rbxPkgManifest ($upload)" {
            (Invoke-WebRequest -UseBasicParsing -Uri "$cdn/$upload-rbxPkgManifest.txt" -TimeoutSec 120).Content
        }
        $manifest | Set-Content -LiteralPath (Join-Path $runRoot 'rbxPkgManifest.txt') -Encoding utf8
        $manifestSha256 = Get-StringSha256 $manifest
        $activeCacheKey = "$Channel-$upload"
        if ($FilesOnly) { $activeCacheKey += '-files' }
        $cachedInstall = Join-Path $cacheRoot $activeCacheKey
        $cachedStudio = Join-Path $cachedInstall 'RobloxStudioBeta.exe'
        $markerPath = Join-Path $cachedInstall '.complete.json'
        $cacheHit = $false
        if ((Test-Path -LiteralPath $cachedStudio -PathType Leaf) -and (Test-Path -LiteralPath $markerPath -PathType Leaf)) {
            try {
                $marker = Get-Content -LiteralPath $markerPath -Raw | ConvertFrom-Json
                if ($marker.upload -eq $upload -and $marker.manifestSha256 -eq $manifestSha256) {
                    $cacheHit = $true
                }
            } catch {}
        }
        if ($cacheHit) {
            Write-Output "Reusing verified Studio deployment cache: $activeCacheKey"
            $Studio = $cachedStudio
        } else {
            $lines = @($manifest -split '\r?\n' | Where-Object { $_ -ne '' })
            if ($lines[0] -ne 'v0' -or ($lines.Count - 1) % 4 -ne 0) { throw 'Unknown deployment manifest format' }
            [IO.Directory]::CreateDirectory($cacheRoot) | Out-Null
            $stagingDir = Join-Path $cacheRoot "$activeCacheKey.staging-$([guid]::NewGuid().ToString('N'))"
            [IO.Directory]::CreateDirectory($stagingDir) | Out-Null
            for ($i = 1; $i -lt $lines.Count; $i += 4) {
                $name = $lines[$i]
                $expectedMd5 = $lines[$i + 1]
                $expectedLength = [long]$lines[$i + 2]
                if (-not $destinations.ContainsKey($name)) { throw "Unknown package destination: $name; update the canary map" }
                if ($FilesOnly -and $name -notin 'RobloxStudio.zip', 'Libraries.zip', 'LibrariesQt5.zip') { continue }
                $archive = Join-Path $runRoot $name
                Write-Output "Deploying $name"
                Invoke-WithRetry "Download $name" {
                    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force -ErrorAction SilentlyContinue }
                    Invoke-WebRequest -UseBasicParsing -Uri "$cdn/$upload-$name" -OutFile $archive -TimeoutSec 300
                    $actualLength = (Get-Item -LiteralPath $archive).Length
                    $actualMd5 = (Get-FileHash -LiteralPath $archive -Algorithm MD5).Hash
                    if ($actualLength -ne $expectedLength -or $actualMd5 -ne $expectedMd5) {
                        throw "Deployment checksum or length mismatch: $name (length $actualLength vs $expectedLength, md5 $actualMd5 vs $expectedMd5)"
                    }
                }
                Expand-DeploymentPackage $archive (Join-Path $stagingDir $destinations[$name])
                Remove-Item -LiteralPath $archive -Force
            }
            '<Settings><ContentFolder>content</ContentFolder><BaseUrl>https://www.roblox.com</BaseUrl></Settings>' |
                Set-Content -LiteralPath (Join-Path $stagingDir 'AppSettings.xml') -Encoding utf8
            @{ upload = $upload; version = $version.version; manifestSha256 = $manifestSha256 } |
                ConvertTo-Json | Set-Content -LiteralPath (Join-Path $stagingDir '.complete.json') -Encoding utf8
            if (Test-Path -LiteralPath $cachedInstall) {
                Remove-Item -LiteralPath $cachedInstall -Recurse -Force -ErrorAction SilentlyContinue
            }
            Move-Item -LiteralPath $stagingDir -Destination $cachedInstall
            $stagingDir = $null
            $Studio = $cachedStudio
        }
    }
    $Studio = (Resolve-Path -LiteralPath $Studio).Path
    $version = (Get-Item -LiteralPath $Studio).VersionInfo.FileVersion
    # The files come first: a build that does not start still gets its verdicts.
    $filesPath = Join-Path $runRoot 'files/probes.json'
    [IO.Directory]::CreateDirectory((Split-Path $filesPath)) | Out-Null
    & $Renium native-probe --studio $Studio | Set-Content -LiteralPath $filesPath -Encoding utf8
    Write-Verdicts "Studio $version, its files" $filesPath
    $broken = @(Get-BrokenOperations $filesPath)
    if ($FilesOnly) {
        if ($broken.Count -gt 0) { throw "Native canary failed ($($broken -join ', ')); see the table and $runRoot" }
        return
    }
    $scratchPlace = Join-Path $runRoot ($runName + [IO.Path]::GetExtension($Place))
    Copy-Item -LiteralPath $Place -Destination $scratchPlace
    # Renium's launcher preserves foreground ownership; no Start-Process focus race.
    & $Renium --daemon astra native-probe --launch $Studio --file $scratchPlace |
        Set-Content -LiteralPath $reportPath -Encoding utf8
    $code = $LASTEXITCODE
    Write-Verdicts "Studio $version, running" $reportPath
    $broken = @($broken + @(Get-BrokenOperations $reportPath) | Select-Object -Unique)
    if ($code -ne 0 -or $broken.Count -gt 0) {
        $what = if ($broken.Count -gt 0) { $broken -join ', ' } else { "exit code $code" }
        throw "Native canary failed ($what); see the per-operation tables and $runRoot"
    }
} finally {
    # Only the exact process launched with this run's unique place may be stopped.
    $owned = @(Get-Process RobloxStudioBeta -ErrorAction SilentlyContinue | Where-Object {
        $_.MainWindowTitle.Contains($runName) -and $_.Path -eq $Studio
    })
    foreach ($process in $owned) { Stop-Process -Id $process.Id -Force; $process.WaitForExit(15000) | Out-Null }
    $env:RENIUM_DAEMON_NAME = $previousDaemon
    if ($stagingDir -and (Test-Path -LiteralPath $stagingDir)) {
        Remove-Item -LiteralPath $stagingDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($activeCacheKey -and (Test-Path -LiteralPath $cacheRoot -PathType Container)) {
        Get-ChildItem -LiteralPath $cacheRoot -Directory -ErrorAction SilentlyContinue | ForEach-Object {
            $keep = $_.Name -eq $activeCacheKey
            $inUse = $callerStudio -and $callerStudio.StartsWith($_.FullName + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)
            if (-not $keep -and -not $inUse) {
                Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
    Get-ChildItem -LiteralPath $runRoot -File -Filter '*.zip' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
    Get-ChildItem -LiteralPath $ScratchRoot -Directory -Filter 'renium-native-canary-*' -ErrorAction SilentlyContinue | ForEach-Object {
        $deployment = Join-Path $_.FullName 'studio'
        $inUse = $callerStudio -and $callerStudio.StartsWith($deployment + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)
        if (-not $inUse -and (Test-Path -LiteralPath $deployment)) {
            Remove-Item -LiteralPath $deployment -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    if ($scratchPlace) { Remove-Item -LiteralPath $scratchPlace -Force -ErrorAction SilentlyContinue }
    Write-Output "Canary artifacts: $runRoot"
}
