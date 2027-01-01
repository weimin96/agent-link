# Only these exact local files are ever passed to Windows trust. Never run ZIP content.
$ErrorActionPreference = 'Stop'
$utf8 = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
try {
    $dir = [string](ConvertFrom-Json -InputObject ([Console]::In.ReadToEnd()))
    if (![IO.Path]::IsPathRooted($dir)) { exit 1 }
    $leaf = 'FA4505609BCEE99FF1BBED0D12CDC1E560E5027181CBD90B9F004A5F9556690D'
    foreach ($name in @('cua-driver.exe', 'cua-driver-uia.exe')) {
        $file = [IO.Path]::Combine($dir, $name)
        if (([IO.File]::GetAttributes($file) -band [IO.FileAttributes]::ReparsePoint) -ne 0) { exit 1 }
        $signature = Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath $file -ErrorAction Stop
        if ($signature.Status.ToString() -cne 'Valid' -or $null -eq $signature.SignerCertificate -or $null -eq $signature.TimeStamperCertificate) { exit 1 }
        $hash = [Security.Cryptography.SHA256]::Create()
        try {
            $actual = [BitConverter]::ToString($hash.ComputeHash($signature.SignerCertificate.RawData)).Replace('-', '')
        } finally { $hash.Dispose() }
        if ($actual -cne $leaf) { exit 1 }
    }
    [Console]::Out.Write('trusted-cua-pair')
    exit 0
} catch { exit 1 }
