# Build the RSPDF Windows x64 installer with Inno Setup.
# Run after `cargo build --release --locked`.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$pdfiumSource = Join-Path $root '.tools/pdfium/bin/pdfium.dll'
$pdfiumHash = '6CF559F7CFC9B780802A2416494B3B3043F67BE8E09B08037A3B35E6A7002F8B'
if (!(Test-Path -LiteralPath $pdfiumSource -PathType Leaf)) {
    throw 'Verified PDFium x64 DLL not found. See the public licensing notes.'
}
if ((Get-FileHash -LiteralPath $pdfiumSource -Algorithm SHA256).Hash -ne $pdfiumHash) {
    throw 'Unexpected PDFium digest.'
}
$exe = Join-Path $root 'target/release/rspdf.exe'
if (!(Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw 'Build the release binary first: cargo build --release --locked'
}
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
$licenses = Join-Path $stage 'licenses'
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
New-Item -ItemType Directory -Force $licenses | Out-Null
Copy-Item -LiteralPath $exe -Destination $stage
Copy-Item -LiteralPath $pdfiumSource -Destination $stage
Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $licenses 'LICENSE')
$docsRoot = Join-Path $root 'public'
if (!(Test-Path -LiteralPath $docsRoot -PathType Container)) {
    $docsRoot = $root
}
Copy-Item -LiteralPath (Join-Path $docsRoot 'SOURCE.md') -Destination (Join-Path $licenses 'SOURCE.md')
Copy-Item -LiteralPath (Join-Path $docsRoot 'docs/DEPENDENCIES.md') -Destination (Join-Path $licenses 'DEPENDENCIES.md')
Copy-Item -LiteralPath (Join-Path $docsRoot 'docs/engines/LICENSES.md') -Destination (Join-Path $licenses 'LICENSES.md')
# Retain the complete MIT and applicable Unicode notices of linked crates.
$metadataJson = cargo metadata --format-version 1 --locked --offline --filter-platform x86_64-pc-windows-gnu
if ($LASTEXITCODE -ne 0) { throw 'Could not resolve Rust license inventory.' }
$metadata = ($metadataJson -join [Environment]::NewLine) | ConvertFrom-Json
$packages = @{}
$nodes = @{}
foreach ($package in $metadata.packages) { $packages[$package.id] = $package }
foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }
$queue = New-Object 'System.Collections.Generic.Queue[string]'
$queue.Enqueue($metadata.resolve.root)
$seen = New-Object 'System.Collections.Generic.HashSet[string]'
while ($queue.Count) {
    $id = $queue.Dequeue()
    if (!$seen.Add($id)) { continue }
    $package = $packages[$id]
    if ($package.targets | Where-Object { $_.kind -contains 'proc-macro' }) { continue }
    foreach ($dependency in $nodes[$id].deps) {
        if ($dependency.dep_kinds | Where-Object { $null -eq $_.kind }) { $queue.Enqueue($dependency.pkg) }
    }
    if ($id -ceq $metadata.resolve.root) { continue }
    if ($package.license -cnotin 'MIT','MIT OR Apache-2.0','Unlicense OR MIT','(MIT OR Apache-2.0) AND Unicode-3.0') {
        throw "Unreviewed license for $($package.name)."
    }
    $licensePath = Join-Path $licenses "rust/$($package.name)-$($package.version)"
    New-Item -ItemType Directory -Force -Path $licensePath | Out-Null
    $packagePath = Split-Path $package.manifest_path
    Copy-Item -LiteralPath (Join-Path $packagePath 'LICENSE-MIT') -Destination $licensePath
    if ($package.license -like '*Unicode-3.0*') {
        Copy-Item -LiteralPath (Join-Path $packagePath 'LICENSE-UNICODE') -Destination $licensePath
    }
}
$notices = Join-Path $licenses 'pdfium-notices'
New-Item -ItemType Directory -Force $notices | Out-Null
foreach ($name in 'LICENSE', 'licenses', 'VERSION', 'args.gn') {
    Copy-Item -LiteralPath (Join-Path $root ".tools/pdfium/$name") -Destination $notices -Recurse -Force
}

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
