# Run in a child scope so "irm .../install.ps1 | iex" preserves the caller's preferences.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64') {
        throw 'The prebuilt postman-g installer requires x86_64 Windows.'
    }

    # Standalone sessions may disable module discovery. Use this host's built-in
    # web, assembly and output cmdlets without inheriting another engine's modules.
    if (-not (Get-Command Write-Warning -CommandType Cmdlet -ListImported -ErrorAction SilentlyContinue)) {
        Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Utility" -Scope Local -NoClobber
    }

    $repo = '847850277/postman-gpui'
    $asset = 'postman-g-windows-x86_64.zip'
    $version = $env:POSTMAN_VERSION
    if (-not $version) {
        $release = Invoke-RestMethod -UseBasicParsing -Uri "https://api.github.com/repos/$repo/releases/latest"
        $version = $release.tag_name
    }
    if ($version -isnot [string] -or $version -cnotmatch '\Av[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?\z') {
        throw 'Invalid release tag. Expected vX.Y.Z or vX.Y.Z-prerelease.'
    }
    $base = "https://github.com/$repo/releases/download/$version"

    $installDir = $env:POSTMAN_INSTALL_DIR
    if (-not $installDir) {
        $installDir = [IO.Path]::Combine($env:LOCALAPPDATA, 'postman-g', 'bin')
    }
    # Resolve relative paths against PowerShell's current location without expanding wildcards.
    $installDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($installDir)
    $target = [IO.Path]::Combine($installDir, 'postman-g.exe')
    $work = [IO.Path]::Combine([IO.Path]::GetTempPath(), "postman-g-" + [guid]::NewGuid())
    $archive = [IO.Path]::Combine($work, $asset)
    $manifest = [IO.Path]::Combine($work, 'SHA256SUMS')

    [void][IO.Directory]::CreateDirectory($work)
    try {
        Write-Host "Downloading $asset from release $version..."
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $archive
        Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile $manifest

        $expected = $null
        # Close the manifest before validation so an early throw cannot lock it on Windows.
        foreach ($line in [IO.File]::ReadAllLines($manifest)) {
            if ([string]::IsNullOrWhiteSpace($line)) { continue }
            if ($line -cnotmatch '\A([0-9a-fA-F]{64})[ \t]+\*?(?:\./)?(\S+)\z') {
                throw 'Malformed SHA256SUMS entry.'
            }
            if ($Matches[2] -ceq $asset) {
                if ($expected) { throw "Duplicate SHA256SUMS entry for $asset." }
                $expected = $Matches[1]
            }
        }
        if (-not $expected) { throw "Missing SHA256SUMS entry for $asset." }

        # Hash the literal file with .NET and release its handle before extraction or cleanup.
        $sha256 = [System.Security.Cryptography.SHA256]::Create()
        try {
            $stream = [System.IO.File]::OpenRead($archive)
            try {
                $actual = [System.BitConverter]::ToString($sha256.ComputeHash($stream)).Replace('-', '')
            } finally {
                $stream.Dispose()
            }
        } finally {
            $sha256.Dispose()
        }
        if ($actual -ine $expected) { throw "SHA256 mismatch for $asset. Refusing to install." }
        Write-Host "Verified SHA256 for $asset."

        # Stage on the destination volume so a failed replace preserves the old CLI.
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $staged = $null
        try {
            $zip = [IO.Compression.ZipFile]::OpenRead($archive)
            try {
                # Accept only a root executable. Exclude links and other special Unix file types.
                $entry = $zip.Entries[0]
                $fileType = ($entry.ExternalAttributes -shr 16) -band 0xf000
                if ($zip.Entries.Count -ne 1 -or $entry.FullName -cne 'postman-g.exe' -or
                    $entry.Length -eq 0 -or $fileType -notin 0, 0x8000) {
                    throw 'Expected one regular postman-g.exe at the root of the ZIP.'
                }
                [void][IO.Directory]::CreateDirectory($installDir)
                $staged = [IO.Path]::Combine($installDir, '.postman-g.' + [guid]::NewGuid() + '.tmp')
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $staged)
            } finally {
                $zip.Dispose()
            }

            if ([IO.File]::Exists($target)) {
                if ([IO.File]::GetAttributes($target) -band [IO.FileAttributes]::ReparsePoint) {
                    throw "Refusing to replace a link at $target."
                }
                # A plain $null becomes an empty backup path in PowerShell.
                [IO.File]::Replace($staged, $target, [System.Management.Automation.Language.NullString]::Value)
            } else {
                [IO.File]::Move($staged, $target)
            }
            $staged = $null
        } finally {
            if ($staged) {
                try {
                    [IO.File]::Delete($staged)
                } catch {
                    Write-Warning "Could not remove staging file '$staged'. $($_.Exception.Message)" -WarningAction Continue
                }
            }
        }
    } finally {
        try {
            [IO.Directory]::Delete($work, $true)
        } catch {
            Write-Warning "Could not remove temporary directory '$work'. $($_.Exception.Message)" -WarningAction Continue
        }
    }

    Write-Host "Successfully installed postman-g $version to $target"
    if (($env:PATH -split [IO.Path]::PathSeparator) -notcontains $installDir) {
        Write-Host "Add '$installDir' to your user PATH in Environment Variables, then reopen PowerShell."
    }
}
