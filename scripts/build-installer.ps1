# Build the RSPDF Windows x64 installer with Inno Setup.
# Run after `cargo build --release --locked`.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target/release/rspdf.exe'
$version = (Select-String -LiteralPath (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
if ($version -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$') {
    throw 'Unsupported release version in Cargo.toml.'
}
$numericVersion = ($version -split '-', 2)[0]
$binary = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
if ($binary.ProductVersion -cne $version -or $binary.FileVersion -cne "$numericVersion.0") {
    throw 'Cargo.toml and the executable VERSIONINFO differ. Rebuild the release.'
}

$output = Join-Path $root 'target/installer'
$stage = Join-Path $output 'stage'
if (Test-Path -LiteralPath $stage) {
    $resolvedRoot = (Resolve-Path -LiteralPath $root).Path
    $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
    if ($resolvedStage -ne (Join-Path $resolvedRoot 'target\installer\stage')) {
        throw 'Unexpected installer staging directory.'
    }
    foreach ($folder in @((Join-Path $root 'target'), $output, $stage)) {
        if ((Get-Item -LiteralPath $folder -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Installer staging path contains a reparse point.'
        }
    }
    Remove-Item -LiteralPath $resolvedStage -Recurse -Force
}
& (Join-Path $PSScriptRoot 'stage-distribution.ps1') -Stage $stage

Add-Type -AssemblyName System.Drawing
$bitmap = New-Object System.Drawing.Bitmap 100, 58
$graphics = [System.Drawing.Graphics]::FromImage($bitmap)
try {
    $graphics.Clear([System.Drawing.Color]::White)
    $icon = [System.Drawing.Image]::FromFile((Join-Path $root 'assets/branding/icon.png'))
    try {
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.DrawImage($icon, 26, 5, 48, 48)
    } finally {
        $icon.Dispose()
    }
    $bitmap.Save((Join-Path $output 'wizard-small.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
} finally {
    $graphics.Dispose()
    $bitmap.Dispose()
}

$iscc = Join-Path $root '.tools/inno-setup/ISCC.exe'
if (!(Test-Path -LiteralPath $iscc -PathType Leaf)) {
    $command = Get-Command iscc.exe -CommandType Application -ErrorAction SilentlyContinue
    if (-not $command) { throw 'Inno Setup 7 compiler (ISCC.exe) was not found.' }
    $iscc = $command.Source
}
& $iscc "/DAppVersion=$version" "/DAppNumericVersion=$numericVersion" "/DStageDir=$stage" "/DWizardSmallImage=$(Join-Path $output 'wizard-small.bmp')" (Join-Path $root 'distribution/windows/rspdf.iss')
if ($LASTEXITCODE -ne 0) {
    throw "Inno Setup failed with exit code $LASTEXITCODE."
}
$installer = Join-Path $output "RSPDF-$version-Windows-x64-Setup.exe"
if (!(Test-Path -LiteralPath $installer -PathType Leaf)) {
    throw 'The installer was not produced.'
}
$metadata = [Diagnostics.FileVersionInfo]::GetVersionInfo($installer)
$fixedVersion = "$($metadata.FileMajorPart).$($metadata.FileMinorPart).$($metadata.FileBuildPart).$($metadata.FilePrivatePart)"
$fixedProduct = "$($metadata.ProductMajorPart).$($metadata.ProductMinorPart).$($metadata.ProductBuildPart).$($metadata.ProductPrivatePart)"
if ($metadata.ProductVersion.Trim() -cne $version -or $fixedVersion -cne "$numericVersion.0" -or
    $fixedProduct -cne "$numericVersion.0") {
    throw 'Installer VERSIONINFO differs from the Cargo release version.'
}
$digest = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS.txt') -Encoding ascii -Value "$digest  $(Split-Path -Leaf $installer)"
$manifest = [ordered]@{
    schema = 1
    version = $version
    platform = 'windows'
    architecture = 'x64'
    installer = Split-Path -Leaf $installer
    size = (Get-Item -LiteralPath $installer).Length
    sha256 = $digest
    url = "https://github.com/zerfert/RSPDF/releases/download/v$version/$(Split-Path -Leaf $installer)"
    notes = ''
}
$manifestJson = $manifest | ConvertTo-Json -Compress
[IO.File]::WriteAllText((Join-Path $output 'update-manifest.json'), $manifestJson, [Text.UTF8Encoding]::new($false))
Get-Item -LiteralPath $installer | Select-Object FullName, Length
Get-FileHash -LiteralPath $installer -Algorithm SHA256
