# Parses packaging/install.ps1 without running it. Exits 1 when the parser reports an error.
$ErrorActionPreference = 'Stop'
$path = Join-Path $PSScriptRoot 'install.ps1'
$tokens = $null
$errors = $null
[System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errors) | Out-Null
if ($errors.Count -gt 0) {
    foreach ($parseError in $errors) {
        [Console]::Error.WriteLine("install.ps1:$($parseError.Extent.StartLineNumber): $($parseError.Message)")
    }
    exit 1
}
Write-Output 'install.ps1: no syntax errors'
