# Windows x64 MSIX

Build from the public checkout with the pinned Rust toolchain, the verified PDFium distribution listed in [SOURCE.md](../../SOURCE.md), and Windows SDK 10.0.26100.0. Run `cargo build --release --locked` before packaging. Run this script in Windows PowerShell:

```powershell
./scripts/build-msix.ps1
```

The manifest contains the reserved Partner Center identity. If the SDK is unpacked locally, provide its root via `-SdkRoot`. The script writes an unsigned package and reports its SHA-256. The Store version maps Cargo `major.minor.patch` to `(major+1).minor.patch.0` because Microsoft requires a nonzero major and reserves the final component. RSPDF 0.1.0 therefore remains 0.1.0 in the executable and has package version 1.1.0.0.

The desktop UI requires `runFullTrust`; its rendering child must still pass the existing capability-free AppContainer check. Windows manages PDF association and package updates. The GitHub Actions workflow creates an unsigned artifact on manual invocation. The Inno Setup workflow remains separate.

For installation QA use a package signed with an existing authorized certificate matching the reserved Publisher on a test system that already trusts the certificate. Check the package identity, x64 payload, logos, ES/EN, PDF association and legal notices. Run Windows App Certification Kit and test Explorer activation using a synthetic PDF: open, edit, save a copy, reopen, print via a local test queue and run OCR. Verify history and preferences on restart, the Store-managed updates message, the auxiliary AppContainer token with zero capabilities, IPC handles, DLL identity and absence of writes into the install directory.


## Release candidate checks

| Artifact | Version for this build |
|---|---|
| Cargo.toml, executable ProductVersion, installer and update manifest | `0.1.0` |
| EXE fixed version metadata | `0.1.0.0` |
| GitHub release tag (when authorized) | `v0.1.0` |
| MSIX identity | `1.1.0.0` |

Microsoft's [MSIX requirements](https://learn.microsoft.com/windows/apps/publish/publish-your-app/msix/app-package-requirements#version-numbering-for-windows-10-and-11-packages) require a nonzero first component and reserve the fourth for the Store. Keep the same mapping for all subsequent packages under this identity (e.g. Cargo `0.2.0` maps to `1.2.0.0`, `1.0.0` maps to `2.0.0.0`). The Store package version is internal; product text and the standalone SemVer updater use the Cargo version. Until authorized, keep the production updater disabled. The Store edition uses package identity to show Store-managed updates.

For installed QA, first record the unsigned digest and sign a separate copy on a disposable Windows test device using an authorized matching certificate already trusted by that device. Use the SDK's [SignTool](https://learn.microsoft.com/windows/msix/package/sign-app-package-using-signtool) with an existing current-user signing certificate selected by thumbprint.

```powershell
& $SignTool sign /sha1 $AuthorizedThumbprint /fd SHA256 $TestMsix
if ($LASTEXITCODE) { throw 'Signing failed' }
& $SignTool verify /pa /v $TestMsix
if ($LASTEXITCODE) { throw 'Verification failed' }
Add-AppxPackage -Path $TestMsix
# Run the installed QA above and WACK. Check the exact identity before cleanup.
Get-AppxPackage -Name 'Zerfert.RSPDF' | Select-Object PackageFullName, Publisher, Version
# On the disposable device, use only the exact PackageFullName just installed:
Remove-AppxPackage -Package $TestPackageFullName
```

Store submission and external distribution have different trust paths. Microsoft signs Store packages; independently distributed packages need a signature trusted on the destination. Neither SignTool verification nor MakeAppx checks replace installed QA or WACK. [Microsoft signing guidance](https://learn.microsoft.com/windows/msix/package/signing-package-overview)

The [App Developer Agreement](https://learn.microsoft.com/en-us/legal/windows/agreements/app-developer-agreement#page=12) permits custom terms, with Standard Application License Terms as the default. Set GPLv3 terms and the matching source location in the Store listing, in both languages. Verify the terms accepted in Partner Center and every applicable installation and redistribution restriction against GPLv3. The agreement recognizes FOSS and leaves its license compliance with the publisher. This does not constitute Store approval.

RSPDF opens GitHub Sponsors in the browser and ships no Sponsor-gated app functionality. [Store policy §10.8](https://learn.microsoft.com/windows/apps/publish/store-policies#108-financial-transactions) regulates payment and donations, with additional requirements where digital benefits are provided. It does not expressly approve this external call to action. Confirm its treatment with Microsoft before submission, or omit the in-app link from the Store edition after approval of that change. The [privacy policy](../../PRIVACY.md) describes the external links and local data handling.

### Store version 1.1.10.0

Pass `-StoreVersion 1.1.10.0` to `scripts/build-msix.ps1` when packaging this Store version from matching build inputs. The script rejects a nonzero fourth component. Choose a higher Store version for subsequent uploads under the same identity.

### runFullTrust certification justification

RSPDF is a native Win32 PDF reader and editor. Its desktop entry point uses `win32App` and `mediumIL` with standard user privileges for its GDI interface, PDF file association, Windows printing, and access to documents selected by the user. The desktop process requires `runFullTrust` for this Win32 process model. It launches a separate AppContainer worker without capabilities for PDFium parsing and rendering. The desktop process grants read-only handles for authorized inputs and controls output publication. [Microsoft desktop packaging guidance](https://learn.microsoft.com/windows/msix/desktop/desktop-to-uwp-manual-conversion)
