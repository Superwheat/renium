# Installs, updates and uninstalls a package of this commit with its own
# installer, in folders of its own. The installer also changes the PATH of the
# user, which is put back at the end.
param([Parameter(Mandatory)][string]$Cli, [Parameter(Mandatory)][string]$Plugin)
$ErrorActionPreference = "Stop"

$repository = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$root = Join-Path ([IO.Path]::GetTempPath()) "renium-install-$PID"
$package = Join-Path $root "package"
$userFolder = Join-Path $root "user"
$local = Join-Path $userFolder "AppData\Local"
$temporary = Join-Path $root "temp"
$programs = Join-Path $root "programs"
$installed = Join-Path $local "Renium\bin"
$stable = Join-Path $userFolder ".renium\bin"
$calls = Join-Path $root "editor-calls.txt"
$folders = @($package, $local, $temporary, $programs)
New-Item -ItemType Directory -Path $folders | Out-Null
# Where the installed launcher looks for the program.
$env:LOCALAPPDATA = $local

$environment = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Environment")
$asTyped = [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames
$savedPath = $environment.GetValue("Path", $null, $asTyped)
$savedKind = if ($null -ne $savedPath) { $environment.GetValueKind("Path") }
function Read-UserPath { [string]$environment.GetValue("Path", "", $asTyped) }

function Assert([bool]$Holds, [string]$What) { if (-not $Holds) { throw $What } }

function Invoke-Installer([string[]]$Arguments, [string]$Answer) {
    # From a file, as a console with UTF-8 puts a mark before what is written to the program.
    [IO.File]::WriteAllText("$root\answer.txt", "$Answer`r`n")
    $start = [Diagnostics.ProcessStartInfo]::new("cmd.exe")
    $start.Arguments = "/d /s /c `"powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$package\install.ps1`" $Arguments < `"$root\answer.txt`"`""
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $own = @{
        LOCALAPPDATA = $local; USERPROFILE = $userFolder; HOME = $userFolder
        APPDATA = (Join-Path $userFolder "AppData\Roaming"); TEMP = $temporary; TMP = $temporary
        ProgramFiles = $programs; "ProgramFiles(x86)" = $programs
        PATH = "$env:SystemRoot\System32;$env:SystemRoot;$env:SystemRoot\System32\WindowsPowerShell\v1.0"
    }
    foreach ($name in $own.Keys) { $start.EnvironmentVariables[$name] = $own[$name] }
    foreach ($name in @("RENIUM_EXTENSION_ROOT", "RENIUM_EDITOR_CLI", "PSModulePath")) {
        $start.EnvironmentVariables.Remove($name)
    }
    $process = [Diagnostics.Process]::Start($start)
    $output = $process.StandardOutput.ReadToEndAsync()
    $errors = $process.StandardError.ReadToEndAsync()
    $ended = $process.WaitForExit(120000)
    if (-not $ended) { taskkill.exe /t /f /pid $process.Id | Out-Null }
    $text = $output.Result + $errors.Result
    Assert $ended "The installer did not end: $($text.Substring(0, [Math]::Min(2000, $text.Length)))"
    [pscustomobject]@{ Code = $process.ExitCode; Text = $text }
}

function Assert-Installed($Run) {
    Assert ($Run.Code -eq 0) "The installer ended with $($Run.Code): $($Run.Text)"
    Assert ($Run.Text -match "Renium $version was installed in") $Run.Text
    foreach ($program in @("$installed\renium.exe", "$installed\rbx.exe", "$stable\rbx.exe", "$stable\rbx.cmd")) {
        $said = & $program --version
        Assert ("$said" -match [regex]::Escape($version)) "$program says $said"
    }
    Assert (-not (Test-Path "$stable\renium.exe")) "A second renium.exe is left beside the launcher"
    Assert (Test-Path "$local\Roblox\Plugins\Renium.rbxm") "Studio has no plugin"
    Assert (Test-Path "$installed\renium-guides\best-practices") "The guides are not installed"
    Assert ((Read-UserPath) -ceq "$installed;$before") "PATH is $(Read-UserPath)"
    Assert ($environment.GetValueKind("Path") -eq "ExpandString") "PATH no longer expands what it names"
}

function New-Editor([string]$Path, [string[]]$Lines) {
    New-Item -ItemType Directory -Path (Split-Path $Path) -Force | Out-Null
    [IO.File]::WriteAllText($Path, ((@("@echo off") + $Lines) -join "`r`n") + "`r`n")
}

$started = @()
$open = $null
try {
    $version = ((& $Cli --version) -split " ")[-1]
    Copy-Item $Cli "$package\renium.exe"
    Copy-Item $Plugin "$package\Renium.rbxm"
    Copy-Item "$repository\tools\renium\package\*" $package
    Copy-Item "$repository\tools\renium\renium-agents.md" $package
    Copy-Item "$repository\tools\renium\renium-guides" $package -Recurse
    Set-Content "$package\renium-$version-win32-x64.vsix" "an extension"
    $before = "%SystemRoot%\Renium Test;C:\Another Folder"
    $environment.SetValue("Path", $before, "ExpandString")

    $code = "$local\Programs\Microsoft VS Code\bin\code.cmd"
    $takes = @(
        "if `"%~1`"==`"--version`" (", "echo 1.99.0", "echo x64", "exit /b 0", ")",
        "echo %~3 %~nx4>>`"$calls`"",
        "if `"%~3`"==`"--install-extension`" mkdir `"%~2\local.renium-$version`" 2>nul",
        "if `"%~3`"==`"--uninstall-extension`" exit /b 1",
        "exit /b 0")

    # Without an editor, and with one that does not start or takes no extension.
    $run = Invoke-Installer
    Assert-Installed $run
    Assert ($run.Text -match "No editor was found, so the editor extension is left out") $run.Text
    New-Editor "$local\Programs\cursor\resources\app\bin\cursor.cmd" @("exit /b 1")
    New-Editor $code ($takes[0..4] + "exit /b 1")
    $run = Invoke-Installer
    Assert-Installed $run
    Assert ($run.Text -match "The extension is left out of Cursor") $run.Text
    Assert ($run.Text -match "could not be installed in Visual Studio Code") $run.Text

    # The one who installs chooses: nothing at all, no editor, or one of them.
    New-Editor $code $takes
    $run = Invoke-Installer "-Interactive" "0"
    Assert ($run.Code -eq 3 -and $run.Text -match "Installation cancelled") "0: $($run.Code) $($run.Text)"
    $run = Invoke-Installer "-Interactive" "nothing it offers"
    Assert ($run.Code -eq 3 -and $run.Text -match "Enter a number from 0 to 3") "No answer: $($run.Code) $($run.Text)"
    $run = Invoke-Installer "-Interactive" "3"
    Assert-Installed $run
    Assert ($run.Text -match "3\. Nowhere: only rbx and the Studio plugin") $run.Text
    Assert (-not (Test-Path $calls)) "An editor nobody chose got the extension"
    Assert-Installed (Invoke-Installer "-Interactive" "2")
    Assert ((Get-Content $calls) -eq "--install-extension renium-$version-win32-x64.vsix") "code got $(Get-Content $calls)"

    # An older copy runs, a terminal stands in the folder and a guide is open.
    Add-Content "$installed\renium-agents.md" "of an older version"
    $mcp = [Diagnostics.ProcessStartInfo]::new("$installed\renium.exe", "mcp")
    $mcp.UseShellExecute = $false
    $mcp.CreateNoWindow = $true
    $mcp.RedirectStandardInput = $true
    $mcp.RedirectStandardOutput = $true
    $started += [Diagnostics.Process]::Start($mcp)
    $terminal = [Diagnostics.ProcessStartInfo]::new("cmd.exe", "/k")
    $terminal.WorkingDirectory = "$installed\renium-guides"
    $terminal.UseShellExecute = $false
    $terminal.CreateNoWindow = $true
    $terminal.RedirectStandardInput = $true
    $started += [Diagnostics.Process]::Start($terminal)
    $open = [IO.File]::Open("$installed\renium-agents.md", "Open", "Read", "ReadWrite, Delete")
    Assert-Installed (Invoke-Installer)
    Assert (-not (Select-String "of an older version" "$installed\renium-agents.md")) "The old guide stayed"
    $open.Dispose()
    $started | ForEach-Object { $_.Kill(); $_.WaitForExit() }
    $started = @()
    Assert-Installed (Invoke-Installer)
    $left = @(Get-ChildItem "$local\Renium" -Force | Where-Object { $_.Name -like ".renium-*" -or $_.Name -like "install-*" })
    Assert ($left.Count -eq 0) "Left behind: $left"

    # Editors that fail or have no extension stand in the way of nothing.
    $run = Invoke-Installer "-Uninstall"
    Assert ($run.Code -eq 0 -and $run.Text -match "Renium was uninstalled") "$($run.Code) $($run.Text)"
    foreach ($path in @($installed, $stable, "$local\Roblox\Plugins\Renium.rbxm", "$userFolder\.vscode\extensions\local.renium-$version")) {
        Assert (-not (Test-Path $path)) "$path is still there"
    }
    Assert ((Read-UserPath) -ceq $before) "PATH is $(Read-UserPath)"
    Write-Output "The Windows installer installs, updates and uninstalls Renium $version"
}
finally {
    if ($null -ne $open) { $open.Dispose() }
    $started | ForEach-Object { $_.Kill() }
    if ($null -eq $savedPath) { $environment.DeleteValue("Path", $false) }
    else { $environment.SetValue("Path", $savedPath, $savedKind) }
    Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
}
