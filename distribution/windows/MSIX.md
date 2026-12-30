# Windows x64 MSIX

Build from the public checkout with the pinned Rust toolchain, the verified PDFium distribution listed in [SOURCE.md](../../SOURCE.md), and Windows SDK 10.0.26100.0. Run `cargo build --release --locked` before packaging. Run this script in Windows PowerShell:

```powershell
./scripts/build-msix.ps1
```

The manifest contains the reserved Partner Center identity. If the SDK is unpacked locally, provide its root via `-SdkRoot`. The script writes an unsigned package and reports its SHA-256. The Store version maps Cargo `major.minor.patch` to `(major+1).minor.patch.0` because Microsoft requires a nonzero major and reserves the final component. RSPDF 0.1.0 therefore remains 0.1.0 in the executable and has package version 1.1.0.0.

The desktop UI requires `runFullTrust`; its rendering child must still pass the existing capability-free AppContainer check. Windows manages PDF association and package updates. The GitHub Actions workflow creates an unsigned artifact on manual invocation. The Inno Setup workflow remains separate.

For installation QA use a package signed with an existing authorized certificate matching the reserved Publisher on a test system that already trusts the certificate. Check the package identity, x64 payload, logos, ES/EN, PDF association and legal notices. Run Windows App Certification Kit and test Explorer activation using a synthetic PDF: open, edit, save a copy, reopen, print via a local test queue and run OCR. Verify history and preferences on restart, the Store-managed updates message, the auxiliary AppContainer token with zero capabilities, IPC handles, DLL identity and absence of writes into the install directory.
