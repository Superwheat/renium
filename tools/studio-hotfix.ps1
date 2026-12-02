<#
.SYNOPSIS
Manage an isolated git worktree for fast Roblox Studio native-compatibility
hotfixes, local installs, verification, and Studio-labeled patch releases.

.EXAMPLE
  # Create/sync the dedicated hotfix worktree on remote branch `studio-patches`
  powershell -File tools/studio-hotfix.ps1 -Action prepare

  # Verify formatting, clippy, native tests, and live Studio canary
  powershell -File tools/studio-hotfix.ps1 -Action verify

  # Build and immediately install the hotfix locally (%LOCALAPPDATA%\Renium\bin + plugin)
  powershell -File tools/studio-hotfix.ps1 -Action install-local

  # Publish a standalone per-Studio native patch to `origin/studio-patches` + signed tag (NO Renium version bump)
  powershell -File tools/studio-hotfix.ps1 -Action publish-patch `
    -StudioVersion 0.749.0.7491426 `
    -Summary "Studio 0.749.0.7491426 verified native helper DLLs and locator rules" `
    -Push

  # Cut a full Studio-labeled Renium release (bumps versions + studio-compatibility.json + signed vX.Y.Z tag)
  powershell -File tools/studio-hotfix.ps1 -Action release `
    -StudioVersion 0.749.0.7491426 `
    -AlsoSupports 0.748.0.7481526 `
    -Summary "Discover DataModel task submitter structurally for Studio 0.749+" `
    -Push
#>
[CmdletBinding()]
param(
    [ValidateSet('prepare', 'verify', 'install-local', 'publish-patch', 'release', 'status')]
    [string]$Action = 'status',
    [string]$WorktreePath,
    [string]$PatchBranch = 'studio-patches',
    [string]$BaseRef,
    [string]$Studio,
    [string]$StudioVersion,
    [string[]]$AlsoSupports = @(),
    [string]$SubmitTaskRva,
    [string[]]$SubmitTaskAnchors = @(),
    [string]$SubmitTaskSignature,
    [string]$SerializerSignature,
    [string]$Summary,
    [switch]$SkipCanary,
    [switch]$Push
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = (git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
$rawCommonGitDir = (git -C $repoRoot rev-parse --git-common-dir).Trim()
$commonGitDir = if ([IO.Path]::IsPathRooted($rawCommonGitDir)) {
    [IO.Path]::GetFullPath($rawCommonGitDir)
} else {
    [IO.Path]::GetFullPath((Join-Path $repoRoot $rawCommonGitDir))
}
$mainRepoRoot = Split-Path $commonGitDir -Parent
if (-not $WorktreePath) {
    $WorktreePath = Join-Path (Split-Path $mainRepoRoot -Parent) 'renium-wt-hotfix'
}

function Invoke-Git([string]$Root, [string[]]$GitArgs) {
    & git -C $Root @GitArgs
    if ($LASTEXITCODE -ne 0) {
        throw "git $($GitArgs -join ' ') failed with exit code $LASTEXITCODE"
    }
}

function Get-CurrentReniumVersion([string]$Root) {
    $manifest = Get-Content -LiteralPath (Join-Path $Root 'tools/renium/Cargo.toml') -Raw
    $match = [regex]::Match($manifest, '(?m)^version\s*=\s*"(?<v>\d+\.\d+\.\d+)"\s*$')
    if (-not $match.Success) { throw 'Could not read Renium version from tools/renium/Cargo.toml' }
    return $match.Groups['v'].Value
}

function Get-NextPatchVersion([string]$Version) {
    $parts = $Version.Split('.')
    if ($parts.Length -ne 3) { throw "Expected semver X.Y.Z, got $Version" }
    return "$($parts[0]).$($parts[1]).$([int]$parts[2] + 1)"
}

function Get-StudioShortLabel([string]$FullVersion) {
    $normalized = ($FullVersion -replace ',\s*', '.').Trim()
    $parts = $normalized.Split('.')
    if ($parts.Length -ge 2) {
        return "$($parts[0]).$($parts[1])"
    }
    return $normalized
}

function Get-LatestInstalledStudio() {
    $versionsRoot = Join-Path $env:LOCALAPPDATA 'Roblox\Versions'
    if (-not (Test-Path -LiteralPath $versionsRoot -PathType Container)) { return $null }
    return Get-ChildItem -LiteralPath $versionsRoot -Directory -ErrorAction SilentlyContinue |
        ForEach-Object {
            $exe = Join-Path $_.FullName 'RobloxStudioBeta.exe'
            if (Test-Path -LiteralPath $exe -PathType Leaf) {
                [PSCustomObject]@{
                    Path = $exe
                    Version = ((Get-Item -LiteralPath $exe).VersionInfo.FileVersion -replace ',\s*', '.').Trim()
                    Time = $_.LastWriteTime
                }
            }
        } |
        Sort-Object Time -Descending |
        Select-Object -First 1
}

function Get-LiveStudioVersion() {
    try {
        $info = Invoke-RestMethod -Uri 'https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64/channel/LIVE' -TimeoutSec 20
        return [string]$info.version
    } catch {
        return $null
    }
}

function Update-VersionFiles([string]$Root, [string]$OldVersion, [string]$NewVersion, [string]$FullStudioVersion, [string[]]$ExtraStudioVersions, [string]$Note) {
    $utf8NoBom = [Text.UTF8Encoding]::new($false)
    $nowUnix = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $today = (Get-Date).ToString('yyyy-MM-dd')
    $shortStudio = Get-StudioShortLabel $FullStudioVersion
    $allStudio = @($FullStudioVersion) + @($ExtraStudioVersions | Where-Object { $_ -and $_ -ne $FullStudioVersion })

    $replaceExact = {
        param([string]$RelPath, [string]$Pattern, [string]$Replacement)
        $full = Join-Path $Root $RelPath
        $raw = [IO.File]::ReadAllText($full, $utf8NoBom)
        $updated = [regex]::Replace($raw, $Pattern, $Replacement)
        if ($updated -eq $raw) { throw "Version replacement did not match in $RelPath" }
        [IO.File]::WriteAllText($full, $updated, $utf8NoBom)
    }

    & $replaceExact 'tools/renium/Cargo.toml' "(?m)^version = `"$([regex]::Escape($OldVersion))`"" "version = `"$NewVersion`""
    & $replaceExact 'tools/renium/Cargo.lock' "(?ms)(name = `"renium`"\r?\nversion = `")$([regex]::Escape($OldVersion))(`")" "`${1}$NewVersion`${2}"
    & $replaceExact 'tools/renium/renium-agents.md' "<!-- renium-version: $([regex]::Escape($OldVersion)) -->" "<!-- renium-version: $NewVersion -->"
    & $replaceExact 'tools/plugin_ws_bridge/BridgePluginRuntime.module.luau' "local BRIDGE_VERSION = `"$([regex]::Escape($OldVersion))`"" "local BRIDGE_VERSION = `"$NewVersion`""
    & $replaceExact 'tools/plugin_ws_bridge/BridgePluginRuntime.module.luau' "local BRIDGE_BUILD_UNIX = \d+" "local BRIDGE_BUILD_UNIX = $nowUnix"
    & $replaceExact 'tools/renium-vscode-extension/package.json' "`"version`": `"$([regex]::Escape($OldVersion))`"" "`"version`": `"$NewVersion`""
    & $replaceExact 'tools/renium-vscode-extension/package-lock.json' "`"version`": `"$([regex]::Escape($OldVersion))`"" "`"version`": `"$NewVersion`""
    & $replaceExact 'tools/renium-relay/package.json' "`"version`": `"$([regex]::Escape($OldVersion))`"" "`"version`": `"$NewVersion`""
    & $replaceExact 'tools/renium-reports/package.json' "`"version`": `"$([regex]::Escape($OldVersion))`"" "`"version`": `"$NewVersion`""

    # Update tools/renium/studio-compatibility.json
    $compatPath = Join-Path $Root 'tools/renium/studio-compatibility.json'
    $compat = if (Test-Path -LiteralPath $compatPath -PathType Leaf) {
        Get-Content -LiteralPath $compatPath -Raw | ConvertFrom-Json
    } else {
        [PSCustomObject]@{ schemaVersion = 1; releases = @() }
    }
    $entry = [ordered]@{
        reniumVersion = $NewVersion
        tag = "v$NewVersion"
        date = $today
        studioVersions = @($allStudio)
        kind = 'studio-hotfix'
        notes = $Note
    }
    $existing = @($compat.releases | Where-Object { $_.reniumVersion -ne $NewVersion })
    $newCompat = [ordered]@{
        schemaVersion = 1
        releases = @($entry) + $existing
    }
    [IO.File]::WriteAllText($compatPath, (($newCompat | ConvertTo-Json -Depth 6) + "`n"), $utf8NoBom)

    # Prepend Studio-labeled release notes to changelog.md
    $changelogPath = Join-Path $Root 'tools/renium-vscode-extension/changelog.md'
    $changelog = [IO.File]::ReadAllText($changelogPath, $utf8NoBom)
    $studioList = ($allStudio | ForEach-Object { "``$_``" }) -join ', '
    $section = @(
        "## $NewVersion - $today (Studio $shortStudio hotfix)",
        '',
        '### Studio Compatibility Hotfix',
        '',
        "- **Roblox Studio $shortStudio (``$FullStudioVersion``):** $Note",
        "- **Verified Studio builds:** $studioList",
        ''
    ) -join "`r`n"
    $updatedChangelog = [regex]::Replace($changelog, "(?m)^# Changelog\r?\n\r?\n", "# Changelog`r`n`r`n$section`r`n", 1)
    if ($updatedChangelog -eq $changelog) { throw 'Could not locate "# Changelog" header in changelog.md' }
    [IO.File]::WriteAllText($changelogPath, $updatedChangelog, $utf8NoBom)
}

switch ($Action) {
    'status' {
        $installed = Get-LatestInstalledStudio
        $live = Get-LiveStudioVersion
        $wtExists = Test-Path -LiteralPath $WorktreePath -PathType Container
        Write-Host "Main repo     : $mainRepoRoot"
        Write-Host "Hotfix tree   : $WorktreePath (exists=$wtExists)"
        Write-Host "Current ver   : $(Get-CurrentReniumVersion $repoRoot)"
        Write-Host "Local Studio  : $(if ($installed) { "$($installed.Version) ($($installed.Path))" } else { 'none found' })"
        Write-Host "LIVE Studio   : $(if ($live) { $live } else { 'unavailable' })"
        $compatPath = Join-Path $repoRoot 'tools/renium/studio-compatibility.json'
        if (Test-Path -LiteralPath $compatPath -PathType Leaf) {
            Write-Host ''
            Write-Host 'Tracked Studio compatibility:'
            $compat = Get-Content -LiteralPath $compatPath -Raw | ConvertFrom-Json
            foreach ($rel in $compat.releases) {
                Write-Host "  $($rel.tag) ($($rel.kind)) -> Studio $($rel.studioVersions -join ', ')"
            }
        }
    }

    'prepare' {
        Invoke-Git $mainRepoRoot @('fetch', 'origin', 'main', '--tags')
        $hasRemotePatchBranch = $false
        & git -C $mainRepoRoot ls-remote --exit-code --heads origin $PatchBranch *> $null
        if ($LASTEXITCODE -eq 0) {
            Invoke-Git $mainRepoRoot @('fetch', 'origin', $PatchBranch)
            $hasRemotePatchBranch = $true
        }
        $effectiveBase = if ($BaseRef) {
            $BaseRef
        } elseif ($hasRemotePatchBranch) {
            "origin/$PatchBranch"
        } else {
            'origin/main'
        }
        $branch = $PatchBranch
        if (-not (Test-Path -LiteralPath $WorktreePath -PathType Container)) {
            $branchExists = ((git -C $mainRepoRoot branch --list $branch) -join "`n").Trim()
            if ($branchExists) {
                Invoke-Git $mainRepoRoot @('worktree', 'add', $WorktreePath, $branch)
            } else {
                Invoke-Git $mainRepoRoot @('worktree', 'add', '-b', $branch, $WorktreePath, $effectiveBase)
            }
        } else {
            $dirty = ((git -C $WorktreePath status --short) -join "`n").Trim()
            if ($dirty) {
                throw "Hotfix worktree $WorktreePath has uncommitted changes; commit or clean it first"
            }
            Invoke-Git $WorktreePath @('checkout', '-B', $branch, $effectiveBase)
        }
        if ($hasRemotePatchBranch) {
            & git -C $WorktreePath branch --set-upstream-to="origin/$PatchBranch" $branch *> $null
        }
        Write-Host "Hotfix worktree ready at $WorktreePath on branch $branch (base $effectiveBase)"
        if (-not $SkipCanary) {
            & $PSCommandPath -Action verify -WorktreePath $WorktreePath -Studio $Studio
        }
    }

    'verify' {
        $targetRoot = if (Test-Path -LiteralPath $WorktreePath -PathType Container) { $WorktreePath } else { $repoRoot }
        $manifest = Join-Path $targetRoot 'tools/renium/Cargo.toml'
        Write-Host "Verifying hotfix tree: $targetRoot"
        & cargo fmt --manifest-path $manifest -- --check
        if ($LASTEXITCODE -ne 0) { throw 'cargo fmt --check failed' }
        & cargo clippy --locked --manifest-path $manifest --all-targets -- -D warnings -D clippy::cognitive_complexity -D clippy::too_many_arguments
        if ($LASTEXITCODE -ne 0) { throw 'cargo clippy failed' }
        & cargo test --locked --manifest-path $manifest studio::native::serializer::windows::tests
        if ($LASTEXITCODE -ne 0) { throw 'native serializer tests failed' }
        & cargo build --locked --manifest-path $manifest
        if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
        if (-not $SkipCanary) {
            $canaryArgs = @{
                Renium = Join-Path $targetRoot 'tools/renium/target/debug/renium.exe'
                ScratchRoot = Join-Path $env:TEMP 'renium-hotfix-canary'
            }
            if ($Studio) {
                $canaryArgs['Studio'] = $Studio
            } elseif ($installed = Get-LatestInstalledStudio) {
                $canaryArgs['Studio'] = $installed.Path
            }
            try {
                & (Join-Path $targetRoot 'tools/renium/tests/native-canary.ps1') @canaryArgs
                if ($LASTEXITCODE -ne 0) { throw 'native-canary.ps1 failed' }
            } finally {
                Remove-Item -LiteralPath $canaryArgs['ScratchRoot'] -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
        Write-Host 'Hotfix verification passed.'
    }

    'install-local' {
        $targetRoot = if (Test-Path -LiteralPath $WorktreePath -PathType Container) { $WorktreePath } else { $repoRoot }
        $manifest = Join-Path $targetRoot 'tools/renium/Cargo.toml'
        Write-Host "Building release hotfix from $targetRoot..."
        & cargo build --locked --release --manifest-path $manifest
        if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
        $srcExe = Join-Path $targetRoot 'tools/renium/target/release/renium.exe'
        $binDir = Join-Path $env:LOCALAPPDATA 'Renium\bin'
        $userBinDir = Join-Path $env:USERPROFILE '.renium\bin'
        New-Item -ItemType Directory -Path $binDir -Force | Out-Null
        foreach ($dst in @(
            (Join-Path $binDir 'renium.exe'),
            (Join-Path $binDir 'rbx.exe'),
            (Join-Path $userBinDir 'renium.exe'),
            (Join-Path $userBinDir 'rbx.exe')
        )) {
            if (Test-Path -LiteralPath (Split-Path $dst -Parent)) {
                $old = "$dst.old"
                Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
                if (Test-Path -LiteralPath $dst) {
                    try { Move-Item -LiteralPath $dst -Destination $old -Force } catch {}
                }
                Copy-Item -LiteralPath $srcExe -Destination $dst -Force
                Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
            }
        }
        Copy-Item -LiteralPath (Join-Path $targetRoot 'tools/renium/renium-agents.md') -Destination (Join-Path $binDir 'renium-agents.md') -Force
        Copy-Item -LiteralPath (Join-Path $targetRoot 'tools/renium/renium-guides') -Destination $binDir -Recurse -Force
        $tmpPlugin = Join-Path $env:TEMP "renium-hotfix-$PID.rbxm"
        try {
            & rojo build (Join-Path $targetRoot 'tools/plugin_ws_bridge/Renium.project.json') --output $tmpPlugin
            if ($LASTEXITCODE -ne 0) { throw 'rojo build failed' }
            $rbx = Join-Path $binDir 'rbx.exe'
            & $rbx setup --repair --file $tmpPlugin
            if ($LASTEXITCODE -ne 0) { throw 'rbx setup --repair failed' }
            & $rbx --version
        } finally {
            Remove-Item -LiteralPath $tmpPlugin -Force -ErrorAction SilentlyContinue
        }
    }

    'publish-patch' {
        $targetRoot = if (Test-Path -LiteralPath $WorktreePath -PathType Container) { $WorktreePath } else { $repoRoot }
        if (-not $StudioVersion) {
            $installed = Get-LatestInstalledStudio
            if ($installed) { $StudioVersion = $installed.Version }
        }
        if (-not $StudioVersion) {
            throw 'Provide -StudioVersion (for example 0.749.0.7491426)'
        }
        $StudioVersion = ($StudioVersion -replace ',\s*', '.').Trim()
        if ($StudioVersion -notmatch '^[0-9]+(\.[0-9]+){1,3}$') {
            throw "Invalid -StudioVersion: $StudioVersion"
        }
        if (-not $Summary) {
            throw 'Provide -Summary describing this Studio patch'
        }
        $utf8NoBom = [Text.UTF8Encoding]::new($false)
        $specDir = Join-Path $targetRoot 'tools/renium/studio-patches'
        New-Item -ItemType Directory -Path $specDir -Force | Out-Null
        $specPath = Join-Path $specDir "$StudioVersion.json"
        $prevRev = 0
        $existingLocators = $null
        if (Test-Path -LiteralPath $specPath -PathType Leaf) {
            $prevSpec = Get-Content -LiteralPath $specPath -Raw | ConvertFrom-Json
            $prevRev = [int]$prevSpec.patchRevision
            $existingLocators = $prevSpec.windowsX64.locators
        }
        $rev = $prevRev + 1
        $locators = [ordered]@{}
        if ($SubmitTaskRva) {
            $locators['submitTaskRva'] = $SubmitTaskRva
        } elseif ($existingLocators -and $existingLocators.PSObject.Properties['submitTaskRva'] -and $existingLocators.submitTaskRva) {
            $locators['submitTaskRva'] = $existingLocators.submitTaskRva
        }
        if ($SubmitTaskAnchors.Count -gt 0) {
            $locators['submitTaskAnchors'] = @($SubmitTaskAnchors)
        } elseif ($existingLocators -and $existingLocators.PSObject.Properties['submitTaskAnchors'] -and $existingLocators.submitTaskAnchors) {
            $locators['submitTaskAnchors'] = @($existingLocators.submitTaskAnchors)
        }
        if ($SubmitTaskSignature) {
            $locators['submitTaskSignature'] = $SubmitTaskSignature
        } elseif ($existingLocators -and $existingLocators.PSObject.Properties['submitTaskSignature'] -and $existingLocators.submitTaskSignature) {
            $locators['submitTaskSignature'] = $existingLocators.submitTaskSignature
        }
        if ($SerializerSignature) {
            $locators['serializerSignature'] = $SerializerSignature
        } elseif ($existingLocators -and $existingLocators.PSObject.Properties['serializerSignature'] -and $existingLocators.serializerSignature) {
            $locators['serializerSignature'] = $existingLocators.serializerSignature
        }
        $spec = [ordered]@{
            studioVersion = $StudioVersion
            patchRevision = $rev
            publishedAt = (Get-Date).ToString('yyyy-MM-dd')
            notes = $Summary
            windowsX64 = [ordered]@{
                locators = $locators
            }
        }
        [IO.File]::WriteAllText($specPath, (($spec | ConvertTo-Json -Depth 6) + "`n"), $utf8NoBom)
        Invoke-Git $targetRoot @('add', "tools/renium/studio-patches/$StudioVersion.json")
        $dirty = ((git -C $targetRoot status --short) -join "`n").Trim()
        if ($dirty) {
            $commitMsg = "Studio patch $StudioVersion (rev $rev)`n`n$Summary`n"
            $commitMsg | & git -C $targetRoot commit -F -
            if ($LASTEXITCODE -ne 0) { throw 'git commit failed' }
        }
        $tag = if ($rev -eq 1) { "studio-patch-$StudioVersion" } else { "studio-patch-$StudioVersion-r$rev" }
        $tagMsg = "Studio patch $StudioVersion (rev $rev)`n`n$Summary`n"
        $tagMsg | & git -C $targetRoot tag -s $tag -F -
        if ($LASTEXITCODE -ne 0) { throw "git tag -s $tag failed" }
        Invoke-Git $targetRoot @('-c', 'gpg.ssh.allowedSignersFile=.github/allowed_signers', 'verify-tag', $tag)
        Write-Host "Created signed Studio patch tag $tag (no Renium version bump)."
        if ($Push) {
            Invoke-Git $targetRoot @('push', 'origin', "HEAD:refs/heads/$PatchBranch")
            Invoke-Git $targetRoot @('push', 'origin', $tag)
            Write-Host "Pushed origin/$PatchBranch and $tag (triggers Studio native patch release workflow only; main untouched)."
        } else {
            Write-Host "Push when ready: git -C `"$targetRoot`" push origin HEAD:refs/heads/$PatchBranch; git -C `"$targetRoot`" push origin $tag"
        }
    }

    'release' {
        $targetRoot = if (Test-Path -LiteralPath $WorktreePath -PathType Container) { $WorktreePath } else { $repoRoot }
        $dirty = ((git -C $targetRoot status --short) -join "`n").Trim()
        if ($dirty) {
            throw "Working tree $targetRoot has uncommitted changes; commit the hotfix first before running -Action release"
        }
        if (-not $StudioVersion) {
            $installed = Get-LatestInstalledStudio
            if ($installed) { $StudioVersion = $installed.Version }
        }
        if (-not $StudioVersion) {
            throw 'Provide -StudioVersion (for example 0.749.0.7491426)'
        }
        $StudioVersion = ($StudioVersion -replace ',\s*', '.').Trim()
        if (-not $Summary) {
            throw 'Provide -Summary describing the Studio compatibility hotfix'
        }
        $oldVersion = Get-CurrentReniumVersion $targetRoot
        $newVersion = Get-NextPatchVersion $oldVersion
        $shortStudio = Get-StudioShortLabel $StudioVersion
        $tag = "v$newVersion"

        Update-VersionFiles -Root $targetRoot -OldVersion $oldVersion -NewVersion $newVersion `
            -FullStudioVersion $StudioVersion -ExtraStudioVersions $AlsoSupports -Note $Summary

        Invoke-Git $targetRoot @(
            'add',
            'tools/renium/Cargo.toml',
            'tools/renium/Cargo.lock',
            'tools/renium/renium-agents.md',
            'tools/renium/studio-compatibility.json',
            'tools/plugin_ws_bridge/BridgePluginRuntime.module.luau',
            'tools/renium-vscode-extension/package.json',
            'tools/renium-vscode-extension/package-lock.json',
            'tools/renium-vscode-extension/changelog.md',
            'tools/renium-relay/package.json',
            'tools/renium-reports/package.json'
        )
        $commitMsg = "Release $newVersion (Studio $shortStudio hotfix)`n`nStudio compatibility hotfix for Roblox Studio $StudioVersion.`n"
        $commitMsg | & git -C $targetRoot commit -F -
        if ($LASTEXITCODE -ne 0) { throw 'git commit failed' }

        $tagMsg = "Release $newVersion (Studio $shortStudio hotfix)`n`nHotfix: studio-$shortStudio`nStudio-Version: $StudioVersion`n"
        $tagMsg | & git -C $targetRoot tag -s $tag -F -
        if ($LASTEXITCODE -ne 0) { throw "git tag -s $tag failed" }
        Invoke-Git $targetRoot @('-c', 'gpg.ssh.allowedSignersFile=.github/allowed_signers', 'verify-tag', $tag)

        Write-Host "Created signed hotfix release $tag for Studio $StudioVersion in $targetRoot."
        if ($Push) {
            Invoke-Git $targetRoot @('push', 'origin', 'HEAD:main')
            Invoke-Git $targetRoot @('push', 'origin', $tag)
            Write-Host "Pushed main and $tag to origin."
        } else {
            Write-Host "Re-run with -Push (or run: git -C `"$targetRoot`" push origin HEAD:main && git -C `"$targetRoot`" push origin $tag) to publish."
        }
    }
}
