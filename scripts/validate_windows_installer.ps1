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
$owner = 'HKCU:\Software\847850277\Postman GPUI\UserPath'
$registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Postman GPUI'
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

    Write-Host 'In-use CLI blocks upgrade and uninstall without losing ownership'
    # _?= runs the uninstaller in place so we observe the worker's exit code,
    # instead of the temporary-copy launcher's. Successful removals use plain /S.
    $lock = [IO.File]::Open("$dir\postman-g.exe", 'Open', 'Read', 'Read')
    try {
        Invoke-Setup $installer '/S' -ExpectFailure
        Assert-Installation $dir $installed $originalKind
        Invoke-Setup "$dir\uninstall.exe" "/S _?=$dir" -ExpectFailure
        Assert-Installation $dir $installed $originalKind
    } finally {
        $lock.Dispose()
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
    $dword = [Microsoft.Win32.RegistryValueKind]::DWord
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
