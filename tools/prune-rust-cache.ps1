param(
    [string]$TargetDir = "tools/renium/target",
    [int]$SoftLimitGB = 14,
    [int]$HardLimitGB = 24,
    [int]$MaxAgeDays = 7
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $TargetDir -PathType Container)) {
    exit 0
}

# Cargo does not see when the flags for C++ change, and would keep a Luau compiled
# with the old ones.
$flags = @(Select-String -Path ".cargo/config.toml" -Pattern "^CXXFLAGS").Line -join ""
$record = Join-Path $TargetDir ".luau-flags"
$recorded = if (Test-Path -LiteralPath $record) { (Get-Content -LiteralPath $record -Raw).Trim() } else { "" }
if ($recorded -ne $flags) {
    Get-ChildItem -Path "$TargetDir/*/*/mlua-sys-*", "$TargetDir/*/*/*/mlua-sys-*" -Directory -Force |
        Remove-Item -Recurse -Force
    Set-Content -LiteralPath $record -Value $flags
    "Luau is compiled anew: $flags"
}

function Get-DirectoryBytes([string]$Path) {
    $sum = (Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) { return [int64]0 }
    return [int64]$sum
}

$softBytes = [int64]$SoftLimitGB * 1GB
$hardBytes = [int64]$HardLimitGB * 1GB
$before = Get-DirectoryBytes $TargetDir
if ($before -le $softBytes) {
    exit 0
}

$incCutoff = (Get-Date).AddDays(-3)
Get-ChildItem -LiteralPath $TargetDir -Recurse -Directory -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -eq "incremental" } |
    ForEach-Object {
        Get-ChildItem -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTime -lt $incCutoff } |
            Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
    }

$artifactCutoff = (Get-Date).AddDays(-$MaxAgeDays)
Get-ChildItem -LiteralPath $TargetDir -Recurse -Directory -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -in @("deps", "build", "examples") } |
    ForEach-Object {
        Get-ChildItem -LiteralPath $_.FullName -File -Force -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTime -lt $artifactCutoff } |
            Remove-Item -Force -ErrorAction SilentlyContinue
    }

$after = Get-DirectoryBytes $TargetDir
if ($after -lt $before) {
    "Pruned stale build artifacts in ${TargetDir}: $([math]::Round($before / 1GB, 1)) GB -> $([math]::Round($after / 1GB, 1)) GB"
}

if ($after -gt $hardBytes) {
    Remove-Item -LiteralPath $TargetDir -Recurse -Force
    "Removed a $([math]::Round($after / 1GB, 1)) GB build cache exceeding ${HardLimitGB} GB; this run rebuilds from scratch"
}
