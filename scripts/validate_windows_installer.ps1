# Run on a disposable Windows runner. Exercise the same installer in PR and release jobs.
$ErrorActionPreference = 'Stop'
$installers = @(Get-ChildItem "$PSScriptRoot/../dist" -File -Filter '*x64-setup.exe')
if ($installers.Count -ne 1) { throw 'Expected one x64 NSIS installer in dist' }
$installer = $installers[0].FullName
if ($env:WINDOWS_CERTIFICATE_THUMBPRINT) {
    $signature = Get-AuthenticodeSignature -LiteralPath $installer
    if ($signature.Status -ne 'Valid') {
        throw "Installer signature is not valid: $($signature.Status)"
    }
}

$dir = Join-Path $env:LOCALAPPDATA 'Postman GPUI'
$custom = Join-Path $env:TEMP "Postman GPUI relocation $PID"
$product = 'Software\847850277\Postman GPUI'
$owner = "HKCU:\$product\UserPath"
$registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Postman GPUI'
$savedLocation = [Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\$product", '', $null)
if (-not [string]::IsNullOrEmpty($savedLocation)) {
    throw "Use a clean Windows account. Found saved install location $savedLocation"
}
foreach ($location in $dir, $custom, $owner, $registration) {
    if (Test-Path -LiteralPath $location) { throw "Use a clean Windows account. Found $location" }
}

# RegistryKey.GetValue can mask a missing terminating NUL. Inspect the actual bytes as well.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class InstallerRegistry {
    [DllImport("advapi32.dll", ExactSpelling = true, CharSet = CharSet.Unicode)]
    public static extern int RegQueryValueExW(SafeRegistryHandle key, string name,
        IntPtr reserved, IntPtr type, [Out] byte[] data, ref uint size);
}
'@

$environmentKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
$expand = [Microsoft.Win32.RegistryValueKind]::ExpandString
$stringKind = [Microsoft.Win32.RegistryValueKind]::String
$machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$processPath = $env:Path

function Get-UserPath {
    $environmentKey.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
}

function Assert-UserPath($Expected, $Kind) {
    if ([Environment]::GetEnvironmentVariable('Path', 'Machine') -cne $machinePath) {
        throw 'Installer changed machine PATH'
    }
    $actual = Get-UserPath
    if ($null -eq $Expected) {
        if ($null -ne $actual) { throw 'User Path value should be absent' }
        return
    }
    if ($null -eq $actual -or $actual -cne $Expected -or $environmentKey.GetValueKind('Path') -ne $Kind) {
        throw "Unexpected user PATH or registry type. Expected $Kind and $($Expected.Length) characters"
    }
    if ($Kind -eq [Microsoft.Win32.RegistryValueKind]::DWord) { return }
    $bytes = [byte[]]::new(65536)
    [uint32]$size = $bytes.Length
    $status = [InstallerRegistry]::RegQueryValueExW(
        $environmentKey.Handle, 'Path', [IntPtr]::Zero, [IntPtr]::Zero, $bytes, [ref]$size
    )
    if ($status -ne 0 -or $size -ne 2 * ($Expected.Length + 1) -or
        -not [string]::Equals([Text.Encoding]::Unicode.GetString($bytes, 0, $size),
                             ($Expected + [char]0), [StringComparison]::Ordinal)) {
        throw "Invalid UTF-16 user PATH or NUL terminator (status $status, $size bytes)"
    }
}

function Invoke-Setup([string]$File, [string]$Options, [switch]$ExpectFailure) {
    $process = Start-Process -FilePath $File -ArgumentList $Options -Wait -PassThru
    if (($process.ExitCode -ne 0) -ne $ExpectFailure.IsPresent) {
        throw "Unexpected exit code $($process.ExitCode) from $File $Options"
    }
}

function Assert-Installation($Directory, $Expected, $Kind, [int]$Added = 1) {
    foreach ($name in 'postman-gpui.exe', 'postman-g.exe', 'uninstall.exe') {
        if (-not (Test-Path -LiteralPath (Join-Path $Directory $name) -PathType Leaf)) {
            throw "Missing installed file $Directory\$name"
        }
    }
    if (Get-ChildItem -LiteralPath $Directory -Force -Directory -Filter '.postman-gpui-backup-*') {
        throw "Unexpected installer backup left in $Directory"
    }
    Assert-UserPath $Expected $Kind
    $entries = @((Get-UserPath) -split ';' | Where-Object {
        $entry = $_
        if ($entry.Length -ge 2 -and $entry.StartsWith('"') -and $entry.EndsWith('"')) {
            $entry = $entry.Substring(1, $entry.Length - 2)
        }
        $entry.TrimEnd('\') -ieq $Directory.TrimEnd('\')
    })
    if ($entries.Count -ne 1) { throw "Expected exactly one PATH entry for $Directory" }
    $state = Get-ItemProperty -LiteralPath $owner
    $location = Get-ItemPropertyValue -LiteralPath $registration -Name InstallLocation
    if ($state.PathEntry -ne $Directory -or $state.PathAdded -ne $Added -or $location.Trim('"') -ne $Directory) {
        throw "Wrong PATH ownership or registered install location for $Directory"
    }
}

function Get-PayloadHashes {
    foreach ($file in 'postman-gpui.exe', 'postman-g.exe', 'uninstall.exe') {
        (Get-FileHash -LiteralPath "$dir\$file" -Algorithm SHA256).Hash
    }
}

function Assert-RestoredInstallation($Before, $PriorOrigin) {
    Assert-Installation $dir $installed $originalKind
    if ($Before -ne ((Get-PayloadHashes) -join ',') -or
        (Get-ItemPropertyValue -LiteralPath $owner -Name PathOrigin) -ne $PriorOrigin) {
        throw 'Rollback changed the original payload or PATH ownership'
    }
}

function Add-FixtureCode([string]$Source, [string]$After, [string]$Code) {
    if (-not $Source.Contains($After) -or $Source.IndexOf($After) -ne $Source.LastIndexOf($After)) {
        throw "Expected exactly one fixture insertion point for $After"
    }
    $Source.Replace($After, $After + [Environment]::NewLine + $Code)
}

function Test-InstallerRollback {
    # All fault injection is confined to one throwaway, unsigned package.
    # Its distinct payload bytes let us detect a failed restore by hash.
    $work = [IO.Directory]::CreateTempSubdirectory('postman-nsis-rollback-').FullName
    try {
        New-Item -ItemType Directory -Path "$work\dist" | Out-Null
        foreach ($name in 'postman-gpui.exe', 'postman-g.exe') {
            Copy-Item -LiteralPath "$dir\uninstall.exe" -Destination "$work\$name"
        }
        $json = python "$PSScriptRoot/release.py" config --platform windows --binaries-dir $work --out-dir "$work\dist"
        if ($LASTEXITCODE -ne 0) { throw 'Could not configure the rollback fixture' }
        $config = $json | ConvertFrom-Json
        if ($config.windows.certificateThumbprint) {
            $config.windows.PSObject.Properties.Remove('certificateThumbprint')
        }
        $source = Get-Content -LiteralPath $config.nsis.template -Raw
        # Save the fixture's uninstaller before rollback replaces it. Force
        # the real CommitTransaction call to fail in both worker processes.
        $source = Add-FixtureCode $source 'StrCmp $PathTransaction 0 path_committed' @'
  !if "${PREFIX}" == ""
    StrCpy $8 "$INSTDIR\uninstall.exe"
    StrCpy $9 "$EXEDIR\rollback-uninstall.exe"
    System::Call 'kernel32::CopyFileW(w r8, w r9, i 1) i.r0'
    FileOpen $9 "$EXEDIR\commit-attempted" w
    FileClose $9
  !else
    ${If} ${FileExists} "$BackupDir\postman-g.exe"
    ${AndIf} ${FileExists} "$BackupDir\postman-gpui.exe"
      FileOpen $9 "$EXEDIR\uninstall-commit-attempted" w
      FileClose $9
    ${EndIf}
  !endif
  System::Call 'ktmw32::RollbackTransaction(p $PathTransaction)'
'@
        # Abort between extraction of the GUI and CLI, bypassing install_failed.
        $source = Add-FixtureCode $source 'IfFileExists "$INSTDIR\${MAINBINARYNAME}.exe" 0 install_failed' @'
  ${If} ${FileExists} "$EXEDIR\interrupt-extraction"
    SetErrorLevel 1
    Abort "Interrupted extraction"
  ${EndIf}
'@
        $source = Add-FixtureCode $source 'StrCmp $Extracting 1 0 done' @'
  FileOpen $9 "$EXEDIR\failure-callback" w
  FileClose $9
'@
        # Hold a staged executable until the worker exits, or keep a
        # directory nonempty after all staged executables are deleted.
        $source = Add-FixtureCode $source 'Function ${PREFIX}DiscardPayload' @'
  ${If} ${FileExists} "$EXEDIR\lock-staged"
    StrCpy $8 "$BackupDir\postman-g.exe"
    System::Call 'kernel32::CreateFileW(w r8, i 0x80000000, i 0, p 0, i 3, i 128, p 0) p.r9'
  ${ElseIf} ${FileExists} "$EXEDIR\block-rmdir"
    FileOpen $9 "$BackupDir\keep.txt" w
    FileClose $9
  ${EndIf}
'@
        # Simulate selecting "uninstall before installing" in a silent run.
        # Only the child executable is substituted. ExecWait still receives
        # the actual previous directory and the child's cancellation code.
        $source = Add-FixtureCode $source 'Section Install' @'
  ${If} ${FileExists} "$EXEDIR\cancel-upgrade"
    StrCpy $PreviousKind "nsis"
    ReadRegStr $PreviousDirectory HKCU "${MANUPRODUCTKEY}" ""
  ${EndIf}
'@
        $previous = '"$PreviousDirectory\uninstall.exe" /P _?=$PreviousDirectory'
        if (-not $source.Contains($previous)) { throw 'Could not locate the previous uninstaller command' }
        $source = $source.Replace($previous, '"$EXEDIR\rollback-uninstall.exe" /S _?=$PreviousDirectory')
        $source = Add-FixtureCode $source 'Function un.onInit' @'
  ${If} ${FileExists} "$EXEDIR\cancel-upgrade"
    FileOpen $9 "$EXEDIR\cancelled" w
    FileClose $9
    SetErrorLevel 1
    Quit
  ${EndIf}
'@
        $config.nsis.template = "$work\rollback.nsi"
        $source | Set-Content -LiteralPath $config.nsis.template -Encoding utf8
        $config | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath "$work\packager.json" -Encoding utf8
        cargo packager --config "$work\packager.json" --formats nsis
        if ($LASTEXITCODE -ne 0) { throw 'Could not build the rollback fixture' }
        $fixture = @(Get-ChildItem "$work\dist" -File -Filter '*x64-setup.exe')
        if ($fixture.Count -ne 1) { throw 'Expected one rollback test installer' }

        # Force the upgrade to stage a PATH write even on the same version.
        $priorOrigin = Get-ItemPropertyValue -LiteralPath $owner -Name PathOrigin
        $edited = if ($priorOrigin -eq 1) { 'C:\BeforeRollback' } else { 'C:\BeforeRollback;' }
        $environmentKey.SetValue('Path', $edited, $stringKind)
        $before = (Get-PayloadHashes) -join ','
        $setup = $fixture[0].FullName
        Invoke-Setup $setup '/S' -ExpectFailure
        if (-not (Test-Path -LiteralPath "$work\dist\commit-attempted")) {
            throw 'Upgrade failed before reaching the registry commit'
        }
        Assert-UserPath $edited $stringKind
        Remove-Item -LiteralPath "$work\dist\commit-attempted"
        $environmentKey.SetValue('Path', $installed, $originalKind)
        Assert-RestoredInstallation $before $priorOrigin

        Write-Host 'Late uninstall commit failure restores both staged executables'
        Invoke-Setup "$work\dist\rollback-uninstall.exe" "/S _?=$dir" -ExpectFailure
        if (-not (Test-Path -LiteralPath "$work\dist\uninstall-commit-attempted")) {
            throw 'Uninstall did not reach commit with both executables staged'
        }
        Assert-RestoredInstallation $before $priorOrigin

        Write-Host 'Interrupted extraction restores the previous version through .onInstFailed'
        $environmentKey.SetValue('Path', $edited, $stringKind)
        New-Item -ItemType File -Path "$work\dist\interrupt-extraction" | Out-Null
        Invoke-Setup $setup '/S' -ExpectFailure
        if (-not (Test-Path -LiteralPath "$work\dist\failure-callback") -or
            (Test-Path -LiteralPath "$work\dist\commit-attempted")) {
            throw 'Interrupted extraction did not take the expected failure callback'
        }
        Remove-Item -LiteralPath "$work\dist\interrupt-extraction"
        Assert-UserPath $edited $stringKind
        $environmentKey.SetValue('Path', $installed, $originalKind)
        Assert-RestoredInstallation $before $priorOrigin

        # A stale copy skips the active installation's PATH transaction,
        # letting the same fixture reach the post-commit cleanup code.
        foreach ($fault in 'lock-staged', 'block-rmdir') {
            Write-Host "Uninstall reports backup cleanup failure ($fault)"
            $stale = "$work\$fault"
            New-Item -ItemType Directory -Path $stale | Out-Null
            foreach ($name in 'postman-g.exe', 'postman-gpui.exe', 'uninstall.exe') {
                Copy-Item -LiteralPath "$dir\uninstall.exe" -Destination "$stale\$name"
            }
            New-Item -ItemType File -Path "$work\dist\$fault" | Out-Null
            Invoke-Setup "$work\dist\rollback-uninstall.exe" "/S _?=$stale" -ExpectFailure
            Remove-Item -LiteralPath "$work\dist\$fault"
            $backup = @(Get-ChildItem -LiteralPath $stale -Directory -Force -Filter '.postman-gpui-backup-*')
            $remaining = if ($fault -eq 'lock-staged') { 'postman-g.exe' } else { 'keep.txt' }
            if ($backup.Count -ne 1 -or
                -not (Test-Path -LiteralPath "$($backup[0].FullName)\$remaining") -or
                -not (Test-Path -LiteralPath "$stale\uninstall.exe")) {
                throw "Cleanup failure was not reported at the expected stage ($fault)"
            }
            Assert-RestoredInstallation $before $priorOrigin
        }

        Write-Host 'Cancelled previous removal aborts both in-place and relocated upgrades'
        New-Item -ItemType File -Path "$work\dist\cancel-upgrade" | Out-Null
        foreach ($options in '/S', "/S /D=$custom") {
            Invoke-Setup $setup $options -ExpectFailure
            if (-not (Test-Path -LiteralPath "$work\dist\cancelled") -or
                (Test-Path -LiteralPath "$work\dist\commit-attempted") -or
                (Test-Path -LiteralPath $custom)) {
                throw "Cancelled upgrade continued or did not run the previous uninstaller ($options)"
            }
            Remove-Item -LiteralPath "$work\dist\cancelled"
            Assert-RestoredInstallation $before $priorOrigin
        }
    } finally {
        $environmentKey.SetValue('Path', $installed, $originalKind)
        Remove-Item -LiteralPath $work -Recurse -Force
    }
    Assert-Installation $dir $installed $originalKind
}

function Uninstall-Application($Directory) {
    Invoke-Setup (Join-Path $Directory 'uninstall.exe') '/S'
    for ($attempt = 0; $attempt -lt 20 -and (Test-Path -LiteralPath $Directory); $attempt++) {
        Start-Sleep -Milliseconds 500
    }
    if (Test-Path -LiteralPath $Directory) { throw "Silent uninstall left $Directory behind" }
}

function Assert-Uninstalled($Expected, $Kind) {
    Assert-UserPath $Expected $Kind
    if ((Test-Path -LiteralPath $owner) -or (Test-Path -LiteralPath $registration)) {
        throw 'Uninstall left PATH ownership or app registration behind'
    }
}

$originalPath = Get-UserPath
$originalKind = if ($null -ne $originalPath) { $environmentKey.GetValueKind('Path') } else { $expand }
try {
    Write-Host 'Directory collisions block installation without moving existing content'
    foreach ($exe in 'postman-g.exe', 'postman-gpui.exe') {
        $collision = Join-Path $custom $exe
        New-Item -ItemType Directory -Path $collision -Force | Out-Null
        try {
            Set-Content -LiteralPath "$collision\keep.txt" -Value 'untouched'
            Invoke-Setup $installer "/S /D=$custom" -ExpectFailure
            Assert-Uninstalled $originalPath $originalKind
            if (@(Get-ChildItem -LiteralPath $custom -Force).Count -ne 1 -or
                (Get-Content -LiteralPath "$collision\keep.txt") -cne 'untouched') {
                throw "Installer changed the directory named $exe or staged other files"
            }
        } finally {
            Remove-Item -LiteralPath $custom -Force -Recurse
        }
    }

    Write-Host 'Fresh install, reinstall and CLI discovery'
    $installed = if (-not $originalPath -or $originalPath.EndsWith(';')) {
        "$originalPath$dir"
    } else {
        "$originalPath;$dir"
    }
    foreach ($pass in 1..2) {
        Invoke-Setup $installer '/S'
        Assert-Installation $dir $installed $originalKind
    }

    $env:Path = $machinePath + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    if ((Get-Command postman-g -ErrorAction Stop).Source -ne "$dir\postman-g.exe") {
        throw 'postman-g did not resolve to the bundled CLI'
    }
    postman-g --help
    if ($LASTEXITCODE -ne 0) { throw 'postman-g --help failed' }
    postman-g mcp --help
    if ($LASTEXITCODE -ne 0) { throw 'postman-g mcp --help failed' }
    $assets = Start-Process "$dir\postman-gpui.exe" -ArgumentList '--verify-runtime-assets' -Wait -PassThru
    if ($assets.ExitCode -ne 0) { throw "Runtime asset check failed with exit code $($assets.ExitCode)" }
    if (@(Get-ChildItem "$dir\licenses" -File).Count -ne 3) {
        throw 'Installed application did not contain all font license files'
    }
    $env:Path = $processPath

    Write-Host 'Reject an unsupported PATH before replacing an existing install'
    $dword = [Microsoft.Win32.RegistryValueKind]::DWord
    $hashes = Get-PayloadHashes
    try {
        $environmentKey.SetValue('Path', 42, $dword)
        Invoke-Setup $installer '/S' -ExpectFailure
        Assert-UserPath 42 $dword
        if (($hashes -join ',') -ne ((Get-PayloadHashes) -join ',')) {
            throw 'Failed preflight changed the installed payload'
        }
    } finally {
        $environmentKey.SetValue('Path', $installed, $originalKind)
    }
    Assert-Installation $dir $installed $originalKind

    Write-Host 'A failed registry commit restores the previous installation'
    Test-InstallerRollback

    Write-Host 'An in-use CLI or GUI blocks upgrade and uninstall without losing ownership'
    # _?= runs the uninstaller in place so we observe the worker's exit code,
    # instead of the temporary-copy launcher's. Successful removals use plain /S.
    $hashes = Get-PayloadHashes
    foreach ($exe in 'postman-g.exe', 'postman-gpui.exe') {
        $lock = [IO.File]::Open("$dir\$exe", 'Open', 'Read', 'Read')
        try {
            Invoke-Setup $installer '/S' -ExpectFailure
            Assert-Installation $dir $installed $originalKind
            Invoke-Setup "$dir\uninstall.exe" "/S _?=$dir" -ExpectFailure
            Assert-Installation $dir $installed $originalKind
        } finally {
            $lock.Dispose()
        }
        if (($hashes -join ',') -ne ((Get-PayloadHashes) -join ',')) {
            throw "A lock on $exe changed the installed payload"
        }
    }

    Write-Host 'Failure to delete ownership rolls back the pending PATH removal'
    # RegDeleteKeyTransactedW cannot delete a key with a child.
    $blocker = Join-Path $owner 'RollbackTest'
    New-Item -Path $blocker | Out-Null
    try {
        Invoke-Setup "$dir\uninstall.exe" "/S _?=$dir" -ExpectFailure
        Assert-Installation $dir $installed $originalKind
    } finally {
        Remove-Item -LiteralPath $blocker
    }
    Uninstall-Application $dir
    Assert-Uninstalled $originalPath $originalKind

    Write-Host 'Reject unsupported registry types and insufficient PATH capacity before extraction'
    $environmentKey.SetValue('Path', 42, $dword)
    Invoke-Setup $installer '/S' -ExpectFailure
    Assert-Uninstalled 42 $dword
    if (Test-Path -LiteralPath $dir) { throw 'Invalid PATH type allowed file extraction' }
    $fullPath = 'X' * 32760
    $environmentKey.SetValue('Path', $fullPath, $stringKind)
    Invoke-Setup $installer '/S' -ExpectFailure
    Assert-Uninstalled $fullPath $stringKind
    if (Test-Path -LiteralPath $dir) { throw 'Insufficient PATH space allowed file extraction' }

    Write-Host 'Long expandable PATH, trailing separators and later user edits'
    $longPath = ('%USERPROFILE%\工具\postman-path-test;' * 250) + "$dir-backup;;"
    $environmentKey.SetValue('Path', $longPath, $expand)
    foreach ($pass in 1..2) {
        Invoke-Setup $installer '/S'
        Assert-Installation $dir ($longPath + $dir) $expand
    }
    $environmentKey.SetValue('Path', (Get-UserPath) + ';;C:\PostInstall', $expand)
    Uninstall-Application $dir
    Assert-Uninstalled ($longPath + ';C:\PostInstall') $expand

    Write-Host 'Preserve a quoted, mixed-case REG_SZ entry on reinstall and uninstall'
    $quoted = 'C:\Before;"' + $dir.ToUpperInvariant() + '\";C:\After'
    $environmentKey.SetValue('Path', $quoted, $stringKind)
    foreach ($pass in 1..2) {
        Invoke-Setup $installer '/S'
        Assert-Installation $dir $quoted $stringKind 0
    }
    Uninstall-Application $dir
    Assert-Uninstalled $quoted $stringKind

    Write-Host 'Reject invalid relocation, then move to a path with spaces and a trailing slash'
    $beforeMove = 'C:\Before;;'
    $environmentKey.SetValue('Path', $beforeMove, $stringKind)
    Invoke-Setup $installer '/S'
    Assert-Installation $dir ($beforeMove + $dir) $stringKind
    Invoke-Setup $installer "/S /D=$custom;invalid" -ExpectFailure
    if (Test-Path -LiteralPath "$custom;invalid") { throw 'Invalid destination was created' }
    Assert-Installation $dir ($beforeMove + $dir) $stringKind
    # NSIS requires /D= last, without quotes even for paths containing spaces.
    Invoke-Setup $installer "/S /D=$custom\"
    Assert-Installation $custom ($beforeMove + $custom) $stringKind
    Uninstall-Application $dir
    Assert-Installation $custom ($beforeMove + $custom) $stringKind
    # A legacy uninstaller may have removed the shared Add/Remove Programs key.
    Remove-Item -LiteralPath $registration
    Uninstall-Application $custom
    Assert-Uninstalled $beforeMove $stringKind

    Write-Host 'Distinguish missing and empty user Path values'
    $environmentKey.DeleteValue('Path', $false)
    Invoke-Setup $installer '/S'
    Assert-Installation $dir $dir $expand
    Uninstall-Application $dir
    Assert-Uninstalled $null $null

    $environmentKey.SetValue('Path', '', $stringKind)
    Invoke-Setup $installer '/S'
    Assert-Installation $dir $dir $stringKind
    Uninstall-Application $dir
    Assert-Uninstalled '' $stringKind

    foreach ($missing in 'PathEntry', 'UserPath') {
        Write-Host "Missing $missing leaves PATH alone but removes metadata, registration and shortcuts"
        $environmentKey.SetValue('Path', '', $stringKind)
        Invoke-Setup $installer '/S'
        Assert-Installation $dir $dir $stringKind
        $desktop = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Postman GPUI.lnk'
        $startMenu = @(Get-ChildItem ([Environment]::GetFolderPath('Programs')) -Recurse -File -Filter 'Postman GPUI.lnk')
        if (-not (Test-Path -LiteralPath $desktop) -or $startMenu.Count -eq 0) {
            throw 'Expected desktop and Start menu shortcuts before uninstall'
        }
        if ($missing -eq 'PathEntry') {
            Remove-ItemProperty -LiteralPath $owner -Name PathEntry
        } else {
            Remove-Item -LiteralPath $owner
        }
        Uninstall-Application $dir
        Assert-Uninstalled $dir $stringKind
        foreach ($shortcut in (@($desktop) + @($startMenu.FullName))) {
            if (Test-Path -LiteralPath $shortcut) { throw "Uninstall left $shortcut behind" }
        }
    }
} finally {
    $env:Path = $processPath
    try {
        foreach ($location in $dir, $custom) {
            if (Test-Path -LiteralPath "$location\uninstall.exe") {
                Uninstall-Application $location
            }
        }
    } finally {
        if ($null -eq $originalPath) {
            $environmentKey.DeleteValue('Path', $false)
        } else {
            $environmentKey.SetValue('Path', $originalPath, $originalKind)
        }
        $environmentKey.Dispose()
    }
}
