$ErrorActionPreference = 'Stop'
$installer = $env:POSTMAN_UPDATE_INSTALLER
try {
    $parent = Get-Process -Id ([int]$env:POSTMAN_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($parent) { $parent.WaitForExit() }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash -ne $env:POSTMAN_UPDATE_SHA256) {
        throw 'The installer failed SHA-256 verification.'
    }
    $process = Start-Process -FilePath $installer -ArgumentList '/S' -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw ('Installer exited with code {0}.' -f $process.ExitCode) }
    $application = Join-Path $env:LOCALAPPDATA 'Postman GPUI\postman-gpui.exe'
    Start-Process -FilePath $application
} catch {
    Add-Type -AssemblyName System.Windows.Forms
    [System.Windows.Forms.MessageBox]::Show($_.Exception.Message, 'Postman GPUI update failed')
} finally {
    Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Split-Path -Parent $installer) -ErrorAction SilentlyContinue
}
