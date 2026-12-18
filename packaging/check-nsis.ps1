<#
.SYNOPSIS
  Install the built Parwaz NSIS installer silently, check the layout, remove it.

.DESCRIPTION
  Adapted from the Freefall base clients/windows/packaging/check-msi.ps1 for
  Tauri NSIS currentUser (per-user, %LOCALAPPDATA%\Parwaz, no admin). For a
  throwaway Windows machine (the package CI job). It checks:
  - silent install (/S) completes with exit code 0;
  - Apps & features (HKCU uninstall entry) lists Parwaz with the version;
  - the GUI exe and the brain tree are installed:
    <install>\Parwaz.exe and <install>\brain\python\python.exe with
    Lib\site-packages (the packaging/README.md resource contract);
  - the installed brain imports (freefall + the pywin32 parts mcp uses);
  - a Start menu shortcut exists and points at the GUI exe;
  - silent uninstall removes the install folder, shortcut and registry
    entry, and leaves no python.exe from the install path running.
  User data under %APPDATA%\Parwaz is expected to remain (standard Windows
  behaviour) and is not checked here.

  UNTESTED: written on Linux, where PowerShell cannot run. Tauri NSIS
  details assumed and to confirm on first CI run: default per-user install
  dir %LOCALAPPDATA%\Parwaz, GUI exe name Parwaz.exe, uninstaller named
  uninstall.exe in the install dir, HKCU uninstall registry entry. The
  exe-name check falls back to any non-uninstaller .exe in the install dir
  and reports what it found, so a rename fails loudly in the log, not silently.

.EXAMPLE
  pwsh packaging/check-nsis.ps1 -Installer target/release/bundle/nsis/Parwaz_0.1.1_x64-setup.exe
#>
param(
  [Parameter(Mandatory = $true)] [string] $Installer,
  # Expected Apps & features version. Empty (default) derives it from the
  # installer filename (Parwaz_<version>_x64-setup.exe), so a version bump
  # never needs a matching edit here.
  [string] $Version = "",
  [string] $InstallDir = (Join-Path $env:LOCALAPPDATA "Parwaz"),
  [string] $ExeName = "Parwaz.exe"
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Installer = (Resolve-Path -LiteralPath $Installer).Path
if (-not $Version) {
  $InstallerName = [IO.Path]::GetFileName($Installer)
  if ($InstallerName -match '_(\d+\.\d+\.\d+)_') {
    $Version = $Matches[1]
  } else {
    throw "cannot derive expected version from installer filename '$InstallerName'; pass -Version explicitly"
  }
}
Write-Host "expected version: $Version"
$UninstallKeys = @(
  "HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*"
)
$ShortcutDirs = @(
  (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"),
  (Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs")
)

function Get-AppsEntry {
  @(Get-ItemProperty -Path $UninstallKeys -ErrorAction SilentlyContinue |
    Where-Object { $_.PSObject.Properties["DisplayName"] -and $_.DisplayName -like "Parwaz*" })
}

function Get-Shortcut {
  # Recursive: Tauri NSIS puts Parwaz.lnk directly in Programs by default,
  # but a startMenuFolder layout would nest it one level down.
  foreach ($Dir in $ShortcutDirs) {
    $Found = @(Get-ChildItem -LiteralPath $Dir -Recurse -Filter "Parwaz*.lnk" -File -ErrorAction SilentlyContinue)
    if ($Found.Count -gt 0) { return $Found[0].FullName }
  }
  return $null
}

function Invoke-Silent([string] $File, [string[]] $Arguments, [string] $What) {
  $p = Start-Process -FilePath $File -ArgumentList $Arguments -Wait -PassThru
  $p.WaitForExit(); $p.Refresh()
  $Code = $p.ExitCode
  Write-Host "$What exit code: $Code"
  if ($null -eq $Code) { throw "$What exit code unavailable" }
  if ($Code -ne 0) { throw "$What exited with $Code" }
}

if (Get-AppsEntry) { throw "Parwaz is already installed on this machine; this check needs a clean one" }
if (Test-Path -LiteralPath $InstallDir) { throw "$InstallDir already exists; this check needs a clean machine" }

$Installed = $false
try {
  Write-Host "install (silent, per-user)"
  $Installed = $true  # before invoking, so finally cleans a partial install
  Invoke-Silent $Installer @("/S") "installer"

  $Entry = @(Get-AppsEntry)
  foreach ($E in $Entry) {
    $V = if ($E.PSObject.Properties["DisplayVersion"]) { $E.DisplayVersion } else { "<none>" }
    Write-Host "Apps entry found: key=$($E.PSChildName) name=$($E.DisplayName) version=$V"
  }
  if ($Entry.Count -ne 1) { throw "Apps and features: expected one Parwaz entry, found $($Entry.Count)" }
  $Entry = $Entry[0]
  $EntryVersion = if ($Entry.PSObject.Properties["DisplayVersion"]) { $Entry.DisplayVersion } else { "<none>" }
  if ($EntryVersion -ne $Version) { throw "Apps and features: version $EntryVersion, expected $Version" }
  Write-Host "Apps and features: $($Entry.DisplayName) $EntryVersion"

  $Exe = Join-Path $InstallDir $ExeName
  if (-not (Test-Path -LiteralPath $Exe)) {
    $Found = @(Get-ChildItem -LiteralPath $InstallDir -Filter "*.exe" -File -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -ne "uninstall.exe" })
    throw "missing after install: $ExeName (found: $($Found.Name -join ', ')); update -ExeName if the product exe was renamed"
  }
  foreach ($f in @("brain\python\python.exe", "brain\python\Lib\site-packages")) {
    if (-not (Test-Path -LiteralPath (Join-Path $InstallDir $f))) { throw "missing after install: $f" }
  }
  Write-Host "installed layout: $ExeName + brain\python\python.exe"

  $Python = Join-Path $InstallDir "brain\python\python.exe"
  & $Python -I -B -c "import freefall.cli, pywintypes, win32api, win32con, win32job, mcp.os.win32.utilities; print('installed brain imports')"
  if ($LASTEXITCODE -ne 0) { throw "the installed brain does not import" }

  $Shortcut = Get-Shortcut
  if (-not $Shortcut) { throw "no Start menu entry Parwaz.lnk under $($ShortcutDirs -join ' or ')" }
  $Link = (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut)
  $Target = [IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($Link.TargetPath))
  [Runtime.InteropServices.Marshal]::ReleaseComObject($Link) | Out-Null
  if ($Target -ne [IO.Path]::GetFullPath($Exe)) { throw "the Start menu entry points at '$Target', expected '$Exe'" }
  Write-Host "Start menu: $Shortcut -> $Target"

  Write-Host "uninstall (silent)"
  $Uninstaller = Join-Path $InstallDir "uninstall.exe"
  if (-not (Test-Path -LiteralPath $Uninstaller)) { throw "no uninstall.exe in $InstallDir" }
  Invoke-Silent $Uninstaller @("/S") "uninstaller"

  # NSIS uninstallers copy themselves to %TEMP% and the original exits at
  # once, so -Wait only waited for the stub. Poll ALL completion conditions
  # (dir, registry, shortcut) together; deleting the embedded-Python tree
  # can take a while under AV scanning.
  $Deadline = (Get-Date).AddSeconds(90)
  while ((Get-Date) -lt $Deadline) {
    if (-not (Test-Path -LiteralPath $InstallDir) -and -not (Get-AppsEntry) -and -not (Get-Shortcut)) { break }
    Start-Sleep -Seconds 2
  }
  $Installed = $false
  if (Get-AppsEntry) { throw "Apps and features still lists Parwaz after uninstall" }
  if (Get-Shortcut) { throw "the Start menu entry is still there after uninstall" }
  if (Test-Path -LiteralPath $InstallDir) { throw "$InstallDir is still there after uninstall" }
  $Left = @(Get-Process -Name "python" -ErrorAction SilentlyContinue | Where-Object {
    $ProcPath = try { $_.Path } catch { $null }
    $ProcPath -and $ProcPath.StartsWith($InstallDir.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
  })
  if ($Left.Count -gt 0) { throw "a brain python.exe from $InstallDir is still running after uninstall" }
  Write-Host "install check: PASS"
} catch {
  # ::error:: annotations are visible on the run page without sign-in, so a
  # failure here is self-identifying even when job logs are not reachable.
  Write-Host "::error::check-nsis failed: $($_.Exception.Message)"
  Write-Host $_.ScriptStackTrace
  throw
} finally {
  # Best-effort cleanup so a failed check does not poison the runner.
  if ($Installed) {
    $Uninstaller = Join-Path $InstallDir "uninstall.exe"
    if (Test-Path -LiteralPath $Uninstaller) {
      Write-Host "cleanup: running uninstaller after failure"
      Start-Process -FilePath $Uninstaller -ArgumentList "/S" -Wait -ErrorAction SilentlyContinue | Out-Null
    }
  }
}

# Success path only (a throw above never reaches here): the Actions pwsh
# wrapper exits with $LASTEXITCODE, so report success explicitly.
$global:LASTEXITCODE = 0
