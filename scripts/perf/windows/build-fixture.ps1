param([Parameter(Mandatory=$true)][string]$Output)
$ErrorActionPreference = 'Stop'
$src = Join-Path $PSScriptRoot 'test-fixture.cs'
Remove-Item -LiteralPath $Output -ErrorAction SilentlyContinue
Add-Type -Path $src -OutputAssembly $Output -OutputType WindowsApplication -ReferencedAssemblies @('System.Windows.Forms', 'System.Drawing')
if (-not (Test-Path -LiteralPath $Output -PathType Leaf)) {
    throw 'fixture assembly was not produced'
}
