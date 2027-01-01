# Generate an unsigned Windows x64 package from the reserved Store identity.
param([string]$SdkRoot, [string]$StoreVersion)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (!$SdkRoot) {
    $SdkRoot = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -Name KitsRoot10).KitsRoot10
}
$makeAppx = Join-Path $SdkRoot 'bin/10.0.26100.0/x64/MakeAppx.exe'
$makePri = Join-Path $SdkRoot 'bin/10.0.26100.0/x64/MakePri.exe'
foreach ($tool in $makeAppx, $makePri) {
    if (!(Test-Path -LiteralPath $tool -PathType Leaf)) { throw "Required Windows SDK tool missing: $tool" }
    $signature = Get-AuthenticodeSignature -LiteralPath $tool
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(?:^|, )O=Microsoft Corporation(?:,|$)') {
        throw "Windows SDK tool must have a valid Microsoft signature: $tool"
    }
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
if ($PSBoundParameters.ContainsKey('StoreVersion')) {
    $packageVersion = $StoreVersion
}
if ($packageVersion -cnotmatch '^[1-9][0-9]{0,4}\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.0$' -or
    ($packageVersion.Split('.') | Where-Object { [int]$_ -gt 65535 })) {
    throw 'Store MSIX requires four components in range, a nonzero major and a zero fourth component.'
}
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
    $sizes = [ordered]@{
        'Square44x44Logo.png' = 44
        'Square44x44Logo.scale-150.png' = 66
        'Square150x150Logo.png' = 150
        'Square150x150Logo.scale-150.png' = 225
        'StoreLogo.png' = 50
    }
    foreach ($size in 16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 96, 256) {
        foreach ($form in '', '_altform-unplated', '_altform-lightunplated') {
            $sizes["Square44x44Logo.targetsize-$size$form.png"] = $size
        }
    }
    foreach ($name in $sizes.Keys) {
        $size = $sizes[$name]
        $bitmap = [Drawing.Bitmap]::new($size, $size, [Drawing.Imaging.PixelFormat]::Format32bppArgb)
        try {
            $graphics = [Drawing.Graphics]::FromImage($bitmap)
            try {
                $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                $graphics.CompositingMode = [Drawing.Drawing2D.CompositingMode]::SourceCopy
                $graphics.Clear([Drawing.Color]::Transparent)
                $scale = $size / [double][Math]::Max($icon.Width, $icon.Height)
                $width = [int]($icon.Width * $scale)
                $height = [int]($icon.Height * $scale)
                $graphics.DrawImage($icon, [int](($size - $width) / 2), [int](($size - $height) / 2), $width, $height)
            } finally { $graphics.Dispose() }
            $bitmap.Save((Join-Path $assets $name), [Drawing.Imaging.ImageFormat]::Png)
        } finally { $bitmap.Dispose() }
    }
} finally { $icon.Dispose() }
$config = Join-Path $work 'priconfig.xml'
& $makePri createconfig /cf $config /dq en /pv 10.0
if ($LASTEXITCODE -ne 0) { throw 'MakePri configuration failed.' }
[xml]$priConfig = Get-Content -LiteralPath $config -Raw
# This is a single MSIX, so index every scale in the main package.
$null = $priConfig.resources.RemoveChild($priConfig.resources.packaging)
$priConfig.Save($config)
& $makePri new /pr $stage /cf $config /mn (Join-Path $stage 'AppxManifest.xml') /of (Join-Path $stage 'resources.pri')
if ($LASTEXITCODE -ne 0) { throw 'MakePri resource indexing failed.' }
$package = Join-Path $work "RSPDF-$version-Windows-x64.msix"
& $makeAppx pack /d $stage /p $package /o
if ($LASTEXITCODE -ne 0) { throw 'MakeAppx packaging failed.' }
Get-FileHash -LiteralPath $package -Algorithm SHA256
