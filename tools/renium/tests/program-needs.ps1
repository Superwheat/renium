# What a compiled Renium needs of the computer it starts on. For Windows: no C
# runtime that only Visual C++ installs, and nothing that build.rs has loaded
# when it is used. For Linux: glibc 2.28 (Debian 10, Ubuntu 20.04).
param([Parameter(Mandatory)][string]$Program)

$ErrorActionPreference = "Stop"
$bytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Program))
$text = [Text.Encoding]::GetEncoding(28591).GetString($bytes)

if ($text.StartsWith([char]0x7f + "ELF")) {
  $newest = [regex]::Matches($text, "GLIBC_2\.(\d+)") | ForEach-Object { [int]$_.Groups[1].Value } | Sort-Object | Select-Object -Last 1
  if (-not $newest) { throw "No glibc version found in $Program." }
  if ($newest -gt 28) { throw "$Program needs glibc 2.$newest, newer than 2.28." }
  "glibc 2.$newest"
  return
}
if (-not $text.StartsWith("MZ")) { return }

function Read-Number([int]$At) { [BitConverter]::ToUInt32($bytes, $At) }
$header = Read-Number 0x3c
$sections = [BitConverter]::ToUInt16($bytes, $header + 6)
$table = $header + 24 + [BitConverter]::ToUInt16($bytes, $header + 20)
function Find-Offset([uint32]$Address) {
  for ($i = 0; $i -lt $sections; $i++) {
    $section = $table + 40 * $i
    $start = Read-Number ($section + 12)
    if ($Address -ge $start -and $Address -lt $start + (Read-Number ($section + 16))) {
      return [int]($Address - $start + (Read-Number ($section + 20)))
    }
  }
  throw "Address $Address is in no section of $Program."
}
$imports = @()
$entry = Find-Offset (Read-Number ($header + 24 + 112 + 8))
while (($name = Read-Number ($entry + 12)) -ne 0) {
  $from = Find-Offset $name
  $imports += $text.Substring($from, $text.IndexOf([char]0, $from) - $from).ToLowerInvariant()
  $entry += 20
}
if ($imports.Count -eq 0) { throw "No libraries found in $Program." }
$build = [IO.File]::ReadAllText((Join-Path $PSScriptRoot "../build.rs"))
$later = [regex]::Match($build, "(?s)fn load_system_libraries_when_used.*?for library in \[(.*?)\]").Groups[1].Value
$later = [regex]::Matches($later, '"(\w+)"') | ForEach-Object { $_.Groups[1].Value + ".dll" }
if ($later.Count -lt 5) { throw "build.rs names no libraries that are loaded when they are used." }
foreach ($library in $imports) {
  if ($library -match "^(vcruntime|msvcp|ucrtbase|api-ms-win-crt)") { throw "$Program needs $library, which only Visual C++ installs." }
  if ($later -contains $library) { throw "$Program loads $library at its start." }
}
"libraries at the start: $($imports -join ', ')"
