$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:GITHUB_REPOSITORY -ne 'zerfert/RSPDF' -or $env:GITHUB_EVENT_NAME -ne 'workflow_dispatch') {
    throw 'Run only on the dedicated hosted workflow.'
}
$sdk = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Windows Kits/10'
if (!(Test-Path "$sdk/Lib/10.0.28000.0/um/x64/kernel32.lib")) {
    $installer = Join-Path $env:RUNNER_TEMP 'winsdk28000.exe'
    Invoke-WebRequest 'https://go.microsoft.com/fwlink/?linkid=2370315' -OutFile $installer
    if ((Get-FileHash $installer).Hash -cne 'E9F1BDE566381355E594E2F90DAF4F714EB5C7EF2C45C501CE236AFE2ABEA300') {
        throw 'SDK installer digest changed.'
    }
    $signature = Get-AuthenticodeSignature $installer
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(?:^|, )O=Microsoft Corporation(?:,|$)') {
        throw 'Untrusted SDK installer.'
    }
    $process = Start-Process $installer -ArgumentList '/features OptionId.DesktopCPPx64 /ceip off /quiet /norestart' -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "SDK installer failed: $($process.ExitCode)" }
}
foreach ($item in @('Lib/10.0.28000.0/um/x64/kernel32.lib','Include/10.0.28000.0/um/dcomp.h','bin/10.0.28000.0/x64/rc.exe')) {
    if (!(Test-Path "$sdk/$item" -PathType Leaf)) { throw "SDK component absent: $item" }
}
$drive = Get-PSDrive ([IO.Path]::GetPathRoot($env:RUNNER_TEMP).Substring(0,1))
if ($drive.Free -lt 30GB) { throw 'Insufficient space after SDK setup.' }
$vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
$json = & $vswhere -version '[17.0,18.0)' -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -format json
if ($LASTEXITCODE -or !$json) { throw 'Visual Studio 2022 x64 tools required.' }
$vs = ($json | ConvertFrom-Json)[0]
if (!$vs.installationPath) { throw 'Visual Studio 2022 x64 tools required.' }
"GYP_MSVS_OVERRIDE_PATH=$($vs.installationPath)" >> $env:GITHUB_ENV
'GYP_MSVS_VERSION=2022' >> $env:GITHUB_ENV
"RSPDF_VS_BUILD=$($vs.installationVersion)" >> $env:GITHUB_ENV
"WINDOWSSDKDIR=$sdk" >> $env:GITHUB_ENV
