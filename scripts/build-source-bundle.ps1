# Run from the public source checkout, after staging verified PDFium.
param([Parameter(Mandatory)][string]$Output)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if ((Test-Path (Join-Path $root 'AGENTS.md')) -or !(Test-Path (Join-Path $root 'SOURCE.md'))) {
    throw 'Create the source bundle only from the public checkout.'
}
$archive = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
if (Test-Path -LiteralPath $archive) { throw 'Choose a fresh source archive path.' }
$work = Join-Path ([IO.Path]::GetDirectoryName($archive)) ('source-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
Push-Location $root
try {
    $head = git rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Cannot identify the source commit.' }
    $dirty = git status --porcelain --untracked-files=no
    if ($LASTEXITCODE -ne 0 -or $dirty) { throw 'The tracked public source must match HEAD.' }
    $tempArchive = Join-Path $work 'source.zip'
    git archive --format=zip --prefix=RSPDF/ -o $tempArchive $head
    if ($LASTEXITCODE -ne 0) { throw 'Cannot archive the source commit.' }
    $vendor = Join-Path $work 'vendor'
    $config = cargo vendor --locked --offline --versioned-dirs $vendor
    if ($LASTEXITCODE -ne 0) { throw 'Cannot vendor the locked Cargo sources.' }
    # Use a relative directory in the packaged Cargo configuration.
    $config = $config -replace '^directory = .*$', 'directory = "vendor"'
    Set-Content -LiteralPath (Join-Path $work 'config.toml') -Value $config -Encoding ascii
    $pdfium = Join-Path $root '.tools/pdfium'
    if ((Get-FileHash -LiteralPath (Join-Path $pdfium 'bin/pdfium.dll')).Hash -ine '6CF559F7CFC9B780802A2416494B3B3043F67BE8E09B08037A3B35E6A7002F8B') {
        throw 'Unexpected PDFium DLL.'
    }
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::Open($tempArchive, [IO.Compression.ZipArchiveMode]::Update)
    try {
        foreach ($file in Get-ChildItem -LiteralPath $vendor -File -Recurse -Force) {
            $relative = $file.FullName.Substring($vendor.Length + 1).Replace('\','/')
            $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $file.FullName, "RSPDF/vendor/$relative")
        }
        $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, (Join-Path $work 'config.toml'), 'RSPDF/.cargo/config.toml')
        foreach ($name in 'args.gn', 'VERSION') {
            $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, (Join-Path $pdfium $name), "RSPDF/pdfium-build/$name")
        }
    } finally { $zip.Dispose() }
    [IO.File]::Move($tempArchive, $archive)
} finally { Pop-Location }
