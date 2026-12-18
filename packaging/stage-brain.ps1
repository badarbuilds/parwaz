<#
.SYNOPSIS
  Stage the Parwaz brain tree for the Tauri NSIS bundle (Windows x64).

.DESCRIPTION
  Adapted from the Freefall base clients/windows/packaging/build-msi.ps1
  steps 2-3 (the cargo build and WiX steps are replaced by the Tauri build).
  It produces:

    <OutDir>\python\python.exe            (python.org embeddable, PSF-signed)
    <OutDir>\python\Lib\site-packages\    (brain + dependencies)

  Default OutDir is app\src-tauri\resources\brain, which tauri.conf.json
  maps as bundle resource "resources/brain" -> "brain", so the installed
  layout is <install>\brain\python\python.exe (see packaging/README.md).

  1. Downloads the pinned python.org embeddable Python (same version and
     SHA-256 as base), verifies the hash, and verifies every .exe/.dll/.pyd
     is Authenticode-signed by its exact expected signer (PSF, or Microsoft
     for the VC++ runtime DLLs) — Smart App Control blocked unsigned CPython
     extensions in base (public #810), so this check is load-bearing.
     A cached zip in packaging\out is reused only if its hash still matches.
  2. Rewrites python*._pth to add Lib\site-packages + import site.
  3. Installs dependencies + the brain (app\brain) into site-packages with a
     host Python of the same minor version (embeddable has no pip):
     - if a hash lock exists (brain\brain-lock-windows.txt or
       packaging\brain-lock-windows.txt, or -LockFile), installs it exactly
       as base does: --require-hashes --no-deps, wheels only, PyPI only, no
       pip config, then the brain offline (--no-build-isolation --no-index)
       from a throwaway build venv holding the same locked set.
     - The hash lock is vendored at packaging\brain-lock-windows.txt
       (copied from base scripts\brain-lock-windows.txt; every pin verified
       against brain\pyproject.toml on 2026-12-18). If the lock is ever
       missing, this falls back to an UNHASHED install from
       brain\pyproject.toml (with dependencies) and prints a loud warning.
       Do not ship a public build from the fallback.
  4. Prunes setuptools / most of pywin32 (same list as base), strips
     direct_url.json and console-script launchers, byte-compiles with
     neutral paths, verifies imports, fails if staged files name this
     checkout, and prints what still ships unsigned.

  It stages files only. It does not sign, upload or publish anything.

  UNTESTED: written on Linux, where PowerShell cannot run. Syntax was
  checked by eye against base build-msi.ps1. First real run is CI.

.EXAMPLE
  pwsh packaging/stage-brain.ps1 -HostPython python
#>
param(
  # Same pin as base build-msi.ps1. Bump both together: the SHA-256 is the
  # one python.org lists for python-<version>-embed-amd64.zip.
  [ValidatePattern('^3\.\d+\.\d+$')] [string] $PythonVersion = "3.13.17",
  [ValidatePattern('^[0-9a-fA-F]{64}$')] [string] $PythonSha256 = "9e35319bffedab8b36ad44d8f377cb4f1733bcec257a0b6d04d94f01486ddb38",
  # A full Python of the same major.minor that runs pip (CI: actions/setup-python 3.13).
  [string] $HostPython = "python",
  # Where the brain tree goes: <OutDir>\python\python.exe. Default is the
  # Tauri resources contract (packaging/README.md).
  [string] $OutDir = "",
  # Brain source tree (pyproject.toml lives here). Default: app\brain.
  [string] $BrainDir = "",
  # Hash lock for dependencies. Default: first existing of
  # brain\brain-lock-windows.txt, packaging\brain-lock-windows.txt.
  [string] $LockFile = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Here = $PSScriptRoot
$App = (Resolve-Path -LiteralPath (Join-Path $Here "..")).Path
if (-not $OutDir) { $OutDir = Join-Path $App "src-tauri\resources\brain" }
if (-not $BrainDir) { $BrainDir = Join-Path $App "brain" }
$BrainDir = (Resolve-Path -LiteralPath $BrainDir).Path
if (-not (Test-Path -LiteralPath (Join-Path $BrainDir "pyproject.toml"))) {
  throw "no pyproject.toml in brain dir $BrainDir"
}
if (-not $LockFile) {
  foreach ($Candidate in @((Join-Path $BrainDir "brain-lock-windows.txt"),
                           (Join-Path $Here "brain-lock-windows.txt"))) {
    if (Test-Path -LiteralPath $Candidate) { $LockFile = $Candidate; break }
  }
}
$Out = Join-Path $Here "out"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
if (Test-Path -LiteralPath $OutDir) { Remove-Item -LiteralPath $OutDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Write-Host "1/3 python.org embeddable Python $PythonVersion, checked and signed"
$PythonUrl = "https://www.python.org/ftp/python/$PythonVersion/python-$PythonVersion-embed-amd64.zip"
$Archive = Join-Path $Out "python-embed.zip"
$Cached = $false
if (Test-Path -LiteralPath $Archive) {
  $Cached = (Get-FileHash -Algorithm SHA256 -LiteralPath $Archive).Hash -eq $PythonSha256.ToUpperInvariant()
}
if (-not $Cached) {
  Invoke-WebRequest -Uri $PythonUrl -OutFile $Archive -UseBasicParsing
}
$Actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $Archive).Hash
if ($Actual -ne $PythonSha256.ToUpperInvariant()) { throw "Python archive SHA-256 is $Actual, expected $PythonSha256" }
$PyDir = Join-Path $OutDir "python"
# One spelling for a folder, whatever its slashes or a trailing separator.
function Get-FullDir([string] $Path) {
  [IO.Path]::GetFullPath($Path).Replace('/', '\').TrimEnd('\')
}
$PyDirFull = Get-FullDir $PyDir
Expand-Archive -LiteralPath $Archive -DestinationPath $PyDir
$Python = Join-Path $PyDir "python.exe"
if (-not (Test-Path -LiteralPath $Python)) { throw "the archive has no python.exe (use the embed-amd64 zip)" }
# Every executable python.org ships must carry a valid signature from an
# exact, expected signer (thumbprint + common name, never substring), as in
# base. A version bump can change the signers: the error names every file.
$PsfName = "Python Software Foundation"
$PsfThumbprints = @(
  "BC3C0F36FC89EE2CAB2F6A91C724C8C0DB625032",  # python.exe, core DLLs, .pyd files
  "D168B1A7474EF0190D23B7CABEB4482986ED73F6",  # libcrypto-3.dll, libssl-3.dll
  "36168EE17C1A240517388540C903BB6717DD2563"   # libffi-8.dll
)
$MsSigners = @{
  "2650247AC56048BC7928663C02733D25898A1D6E" = "Microsoft Windows Software Compatibility Publisher"  # embedded
  "AD714D3C4B2B794A95441375C954130E9109EF4C" = "Microsoft Windows"  # Windows system catalog
}
$MsFiles = @("vcruntime140.dll", "vcruntime140_1.dll")
$PeFilter = { $_.Extension -in @(".exe", ".dll", ".pyd") }
$SimpleName = [System.Security.Cryptography.X509Certificates.X509NameType]::SimpleName
$PyBinaries = @(Get-ChildItem -LiteralPath $PyDir -Recurse -File | Where-Object $PeFilter)
if ($PyBinaries.Count -lt 10) { throw "too few binaries in the embeddable Python ($($PyBinaries.Count))" }
$Unexpected = @()
foreach ($f in $PyBinaries) {
  $sig = Get-AuthenticodeSignature -LiteralPath $f.FullName
  $cert = $sig.SignerCertificate
  $cn = if ($cert) { $cert.GetNameInfo($SimpleName, $false) } else { "" }
  $thumb = if ($cert) { $cert.Thumbprint.ToUpperInvariant() } else { "" }
  if ($MsFiles -ccontains $f.Name -and (Get-FullDir $f.DirectoryName) -eq $PyDirFull) {
    $ok = $sig.Status -eq "Valid" -and $MsSigners.ContainsKey($thumb) -and $cn -ceq $MsSigners[$thumb]
  } else {
    $ok = $sig.Status -eq "Valid" -and $cn -ceq $PsfName -and $PsfThumbprints -ccontains $thumb
  }
  if (-not $ok) {
    $Unexpected += "$($f.Name): status $($sig.Status), signer '$cn', thumbprint $thumb"
  }
}
if ($Unexpected.Count -gt 0) {
  foreach ($line in $Unexpected) { Write-Host "unexpected signature: $line" }
  throw "$($Unexpected.Count) file(s) in the embeddable Python have an unexpected signature: $($Unexpected -join '; ')"
}
# The ._pth file is the whole sys.path of an embeddable Python. Add
# site-packages for the brain and its dependencies, and import site so
# their .pth files are read.
$Pth = @(Get-ChildItem -LiteralPath $PyDir -Filter "python*._pth")
if ($Pth.Count -ne 1) { throw "expected one python*._pth file, found $($Pth.Count)" }
$StdlibZip = $Pth[0].BaseName + ".zip"
Set-Content -LiteralPath $Pth[0].FullName -Encoding ascii -Value @($StdlibZip, ".", "Lib\site-packages", "import site")
$SitePackages = Join-Path $PyDir "Lib\site-packages"
New-Item -ItemType Directory -Force -Path $SitePackages | Out-Null

Write-Host "2/3 brain and its dependencies"
$Want = ($PythonVersion -split '\.')[0..1] -join '.'
$HostMinor = (& $HostPython -c "import sys; print('%d.%d' % sys.version_info[:2])").Trim()
if ($LASTEXITCODE -ne 0) { throw "cannot run the host Python '$HostPython'" }
if ($HostMinor -ne $Want) { throw "the host Python is $HostMinor; it must be $Want, like the embeddable Python" }
Get-ChildItem env: | Where-Object { $_.Name -like "PIP_*" } | ForEach-Object { Remove-Item -LiteralPath "env:$($_.Name)" }
$env:PIP_CONFIG_FILE = "nul"  # os.devnull on Windows: pip reads no config file
$env:PIP_NO_INPUT = "1"
$Common = @("-I", "-m", "pip", "install", "--disable-pip-version-check", "--no-cache-dir", "--no-compile",
  "--no-warn-script-location", "--no-deps")
if ($LockFile) {
  Write-Host "hash-locked install from $LockFile"
  # TODO(phase0): base also runs scripts\dmg_brain.py check-lock /
  # check-report to prove the lock matches pyproject pins and pip installed
  # exact pins only. Vendor that checker with the lock and call it here.
  $BuildVenv = Join-Path $Out "build-venv"
  if (Test-Path -LiteralPath $BuildVenv) { Remove-Item -LiteralPath $BuildVenv -Recurse -Force }
  & $HostPython -I -m venv $BuildVenv
  if ($LASTEXITCODE -ne 0) { throw "cannot create the build venv" }
  try {
    $Pip = Join-Path $BuildVenv "Scripts\python.exe"
    $Locked = @("--require-hashes", "--only-binary", ":all:", "--index-url", "https://pypi.org/simple", "-r", $LockFile)
    & $Pip @Common @Locked
    if ($LASTEXITCODE -ne 0) { throw "pip could not install the locked wheels into the build venv" }
    & $Pip -I -m pip check
    if ($LASTEXITCODE -ne 0) { throw "the locked wheels do not satisfy each other's requirements" }
    & $Pip @Common @Locked --target $SitePackages
    if ($LASTEXITCODE -ne 0) { throw "pip could not install the locked wheels" }
    # Brain built offline with the locked setuptools, as in base.
    & $Pip @Common --target $SitePackages --no-build-isolation --no-index $BrainDir
    if ($LASTEXITCODE -ne 0) { throw "pip install of the brain failed" }
  } finally {
    Remove-Item -LiteralPath $BuildVenv -Recurse -Force -ErrorAction SilentlyContinue
  }
} else {
  Write-Warning "no brain-lock-windows.txt found; installing UNHASHED from brain\pyproject.toml. Restore the hash lock before any public build."
  # The fallback must NOT inherit --no-deps from $Common: that flag is only
  # correct in lock mode (deps arrive from the lock). With it, pip installed
  # the brain alone and the staged tree had zero dependencies (run #1).
  $Fallback = @($Common | Where-Object { $_ -ne "--no-deps" })
  & $HostPython @Fallback --target $SitePackages $BrainDir
  if ($LASTEXITCODE -ne 0) { throw "pip install of the brain failed" }
}

Write-Host "3/3 prune, byte-compile, verify"
# Strip this machine's paths: direct_url.json records the checkout;
# console-script launchers embed the build-time python.exe path.
Get-ChildItem -LiteralPath $SitePackages -Recurse -Filter "direct_url.json" | Remove-Item -Force
# Leave out what the brain never runs (base prune list): setuptools (unsigned
# launchers + a .pth that runs at every start) and most of pywin32 (the brain
# uses only what mcp imports: pywintypes, win32api, win32con, win32job).
# Unlike base this does not hard-fail if a pattern is absent: the Phase 0
# brain dependency set may not include pywin32 yet. It reports instead.
$Pruned = @()
foreach ($Pattern in @("setuptools", "setuptools-*.dist-info", "_distutils_hack", "distutils-precedence.pth",
    "adodbapi", "isapi", "pythonwin", "win32com", "win32comext", "pythoncom.py",
    "win32\Demos", "win32\test", "win32\scripts", "win32\include", "win32\libs")) {
  foreach ($Item in @(Get-Item -Path (Join-Path $SitePackages $Pattern) -ErrorAction SilentlyContinue)) {
    Remove-Item -LiteralPath $Item.FullName -Recurse -Force
    $Pruned += $Item.Name
  }
}
$Win32Dir = Join-Path $SitePackages "win32"
if (Test-Path -LiteralPath (Join-Path $Win32Dir "win32api.pyd")) {
  $Win32Keep = @("win32api.pyd", "win32job.pyd", "_win32sysloader.pyd")
  foreach ($Item in @(Get-ChildItem -LiteralPath $Win32Dir -File | Where-Object $PeFilter | Where-Object { $Win32Keep -notcontains $_.Name }) +
      @(Get-ChildItem -LiteralPath (Join-Path $SitePackages "pywin32_system32") -File -Filter "pythoncom*.dll" -ErrorAction SilentlyContinue)) {
    Remove-Item -LiteralPath $Item.FullName -Force
    $Pruned += $Item.Name
  }
} else {
  throw "pywin32 win32\win32api.pyd not present; the brain dependencies did not install"
}
Write-Host "left out ($($Pruned.Count)): $($Pruned -join ', ')"
foreach ($Scripts in @((Join-Path $SitePackages "bin"), (Join-Path $SitePackages "Scripts"), (Join-Path $PyDir "Scripts"))) {
  if (Test-Path -LiteralPath $Scripts) { Remove-Item -LiteralPath $Scripts -Recurse -Force }
}
Get-ChildItem -LiteralPath $PyDir -Recurse -Directory -Filter "__pycache__" | Remove-Item -Recurse -Force
# Byte-code compiled once here with the stage folder stripped (-s) and a
# neutral prefix (-p), unchecked-hash so it stays valid wherever it lands.
& $Python -I -B -m compileall -f -q -j 0 --invalidation-mode unchecked-hash -s $PyDir -p "brain\python" (Join-Path $PyDir "Lib")
if ($LASTEXITCODE -ne 0) { throw "compileall failed" }
# Import the real surface, not just freefall/__init__.py (a docstring and a
# version string): a dependency-less stage must fail here, not at runtime.
& $Python -I -B -c "import freefall.cli, httpx, mcp, msgpack, pydantic, websockets, PIL, mss, sys; print('brain imports ok', sys.version)"
if ($LASTEXITCODE -ne 0) { throw "the bundled brain does not import" }
# What mcp needs of the pruned pywin32 (hard failure, as in base).
& $Python -I -B -c "import pywintypes, win32api, win32con, win32job, mcp.os.win32.utilities; print('pywin32 ok')"
if ($LASTEXITCODE -ne 0) { throw "the pruned pywin32/mcp import check failed" }
# Nothing staged may name this checkout or the stage folder.
$Needles = @($App, $OutDir) | ForEach-Object { $_; $_.Replace('\', '/') } | Select-Object -Unique
$Hits = @(Get-ChildItem -LiteralPath $OutDir -Recurse -File | Select-String -SimpleMatch -Pattern $Needles -List)
if ($Hits) {
  $Hits | ForEach-Object { Write-Host "build path in: $($_.Path)" }
  throw "build-machine paths left in the staged brain (see above)"
}
# What still ships unsigned: compiled parts of some dependency wheels.
# Smart App Control judges these by reputation, not signature.
$Unsigned = @(Get-ChildItem -LiteralPath $OutDir -Recurse -File | Where-Object $PeFilter |
  Where-Object { (Get-AuthenticodeSignature -LiteralPath $_.FullName).Status -ne "Valid" })
Write-Host "not signed ($($Unsigned.Count)):"
$Unsigned | ForEach-Object { Write-Host "  $($_.FullName.Substring($OutDir.Length + 1))" }
Write-Host "staged brain at $OutDir"
# The GitHub Actions pwsh wrapper exits with $LASTEXITCODE; cmdlets above do
# not reset it, so a soft native failure earlier would fail a good stage
# (run #1). Every hard check has thrown by now: report success explicitly.
$global:LASTEXITCODE = 0
