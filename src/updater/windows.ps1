$ErrorActionPreference = 'Stop'
$installer = $env:POSTMAN_UPDATE_INSTALLER
try {
    $parent = Get-Process -Id ([int]$env:POSTMAN_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($parent) { $parent.WaitForExit() }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash -ne $env:POSTMAN_UPDATE_SHA256) {
        throw 'The installer failed SHA-256 verification.'
    }
    # Silent NSIS can kill any process with this name, even from another install.
    if ([System.Diagnostics.Process]::GetProcessesByName('postman-gpui').Length -gt 0) {
        throw 'Another Postman GPUI instance is running. Save your work, close all instances, then reopen the app and try the update again.'
    }
    # /R launches the installed binary from $INSTDIR. Wait only for NSIS,
    # since Start-Process -Wait would also wait for the restarted application.
    $process = Start-Process -FilePath $installer -ArgumentList '/S', '/R' -PassThru
    $process.WaitForExit()
    if ($process.ExitCode -ne 0) { throw ('Installer exited with code {0}.' -f $process.ExitCode) }
} catch {
    Add-Type -AssemblyName System.Windows.Forms
    [System.Windows.Forms.MessageBox]::Show($_.Exception.Message, 'Postman GPUI update failed')
} finally {
    Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Split-Path -Parent $installer) -ErrorAction SilentlyContinue
}
