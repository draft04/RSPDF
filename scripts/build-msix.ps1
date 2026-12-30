# Generate an unsigned Windows x64 package from the reserved Store identity.
param([string]$SdkRoot)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (!$SdkRoot) {
    $SdkRoot = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -Name KitsRoot10).KitsRoot10
}
$makeAppx = Join-Path $SdkRoot 'bin/10.0.26100.0/x64/MakeAppx.exe'
if (!(Test-Path -LiteralPath $makeAppx -PathType Leaf)) { throw 'Windows SDK 10.0.26100.0 x64 MakeAppx is required.' }
$signature = Get-AuthenticodeSignature -LiteralPath $makeAppx
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(?:^|, )O=Microsoft Corporation(?:,|$)') {
    throw 'MakeAppx must have a valid Microsoft signature.'
}
$version = (Select-String -LiteralPath (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
if ($version -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') { throw 'MSIX requires a stable Cargo version.' }
$cargoVersion = [version]$version
if ($cargoVersion.Major -ge 65535 -or $cargoVersion.Minor -gt 65535 -or $cargoVersion.Build -gt 65535) {
    throw 'Version outside MSIX limits.'
}
# Store requires a nonzero major and reserves the fourth component.
$packageVersion = "$($cargoVersion.Major + 1).$($cargoVersion.Minor).$($cargoVersion.Build).0"
$exe = Join-Path $root 'target/release/rspdf.exe'
$binary = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
if ($binary.ProductVersion -cne $version -or $binary.FileVersion -cne "$version.0") { throw 'Rebuild the release binary for the current Cargo version.' }
$output = Join-Path $root 'target/msix'
New-Item -ItemType Directory -Force -Path $output | Out-Null
$work = Join-Path $output ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
$stage = Join-Path $work 'stage'
& (Join-Path $PSScriptRoot 'stage-distribution.ps1') -Stage $stage
[xml]$manifest = Get-Content -LiteralPath (Join-Path $root 'distribution/windows/AppxManifest.xml') -Raw
$manifest.Package.Identity.SetAttribute('Version', "$packageVersion")
$manifest.Save((Join-Path $stage 'AppxManifest.xml'))
$assets = Join-Path $stage 'Assets'
New-Item -ItemType Directory -Path $assets | Out-Null
Add-Type -AssemblyName System.Drawing
$icon = [Drawing.Image]::FromFile((Join-Path $root 'assets/branding/icon.png'))
try {
    foreach ($size in 44, 50, 150) {
        $name = if ($size -eq 50) { 'StoreLogo.png' } else { "Square${size}x${size}Logo.png" }
        $bitmap = [Drawing.Bitmap]::new($size, $size)
        try {
            $graphics = [Drawing.Graphics]::FromImage($bitmap)
            try {
                $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                $scale = $size / [double][Math]::Max($icon.Width, $icon.Height)
                $width = [int]($icon.Width * $scale)
                $height = [int]($icon.Height * $scale)
                $graphics.DrawImage($icon, [int](($size - $width) / 2), [int](($size - $height) / 2), $width, $height)
            } finally { $graphics.Dispose() }
            $bitmap.Save((Join-Path $assets $name), [Drawing.Imaging.ImageFormat]::Png)
        } finally { $bitmap.Dispose() }
    }
} finally { $icon.Dispose() }
$package = Join-Path $work "RSPDF-$version-Windows-x64.msix"
& $makeAppx pack /d $stage /p $package /o
if ($LASTEXITCODE -ne 0) { throw 'MakeAppx packaging failed.' }
Get-FileHash -LiteralPath $package -Algorithm SHA256
