# Stage the exact runtime payload and third-party notices for both installers.
param([Parameter(Mandatory)][string]$Stage)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$licenses = Join-Path $Stage 'licenses'
if (Test-Path -LiteralPath $Stage) { throw 'Runtime staging must start in a fresh directory.' }
$pdfiumSource = Join-Path $root '.tools/pdfium/bin/pdfium.dll'
$pdfiumHash = '6CF559F7CFC9B780802A2416494B3B3043F67BE8E09B08037A3B35E6A7002F8B'
if (!(Test-Path -LiteralPath $pdfiumSource -PathType Leaf)) {
    throw 'Verified PDFium x64 DLL not found. See the public licensing notes.'
}
if ((Get-FileHash -LiteralPath $pdfiumSource -Algorithm SHA256).Hash -ne $pdfiumHash) {
    throw 'Unexpected PDFium digest.'
}
if ($env:RSPDF_REQUIRE_DISTRIBUTION_AUTHORIZATION -eq '1') {
    $manifest = Get-Content -LiteralPath (Join-Path $root 'LICENSE-EXCEPTION-MANIFEST.json') -Raw | ConvertFrom-Json
    $authorized = @($manifest.authorized_binaries | Where-Object {
        $_.sha256 -ieq $pdfiumHash -and $_.provenance -and $_.components -and $_.redistribution_authorization
    })
    if ($manifest.schema -ne 1 -or $authorized.Count -ne 1) {
        throw 'Distribution NO-GO. The exact PDFium DLL lacks an authorization entry.'
    }
}
$exe = Join-Path $root 'target/release/rspdf.exe'
if (!(Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw 'Build the release binary first: cargo build --release --locked'
}
New-Item -ItemType Directory -Force $licenses | Out-Null
Copy-Item -LiteralPath $exe -Destination $stage
Copy-Item -LiteralPath $pdfiumSource -Destination $stage
foreach ($file in 'LICENSE', 'LICENSE-EXCEPTION', 'LICENSE-RSPDF', 'LICENSE-EXCEPTION-MANIFEST.json') {
    Copy-Item -LiteralPath (Join-Path $root $file) -Destination $licenses
}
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

