# RSPDF

<p align="center"><img src="assets/branding/icon.png" alt="RSPDF icon" width="96" height="96"></p>

RSPDF is a free, local, open-source PDF reader and editor for Windows x64. It includes tabs, navigation, zoom, themes, optional local history, printing, OCR and keyboard access. The Windows installer includes PDFium, which runs in an auxiliary AppContainer and enables search and editing when the document permits it. A source-only build can use Windows.Data.Pdf for basic reading.

## Download and install

When published, the Windows x64 installer will be available from [Releases](https://github.com/zerfert/RSPDF/releases). The installer uses Inno Setup, installs for the current user without administrator rights and offers Spanish and English. It includes the official icon, the verified PDFium DLL and the required license notices. A desktop shortcut is optional. Updates replace program files and keep user preferences and history. Uninstalling removes program files and its own file associations, and keeps user data. No portable package is distributed.

The installer registers the `RSPDF.PDF` ProgID, PDF capabilities and "Open with RSPDF". It never changes `UserChoice` or forces file associations. Choose "Set as default PDF reader" in the installer or use File → Set as default PDF reader to detect the effective association and open Windows Settings for confirmation.

## Links

- Source code: https://github.com/zerfert/RSPDF
- Report an issue: https://github.com/zerfert/RSPDF/issues
- Downloads: https://github.com/zerfert/RSPDF/releases
- Support the project: https://github.com/sponsors/zerfert

The update channel stays disabled until a production manifest verification key is pinned. The workflow prepares an unsigned manifest. The maintainer signs it offline before publication.

## Build

Use Windows x64 with stable Rust and Windows PowerShell 5.1 for Windows.Data.Pdf. Basic Cargo commands do not require Python or an external DLL.

```powershell
cargo build --release --locked
.\target\release\rspdf.exe
```

Use `--en` for the English interface and `--no-history` to skip local persistence.

The interface uses native Win32/GDI. Windows.Data.Pdf renders in an auxiliary Windows PowerShell process. RSPDF requires no account and sends no telemetry. Review the limits before opening untrusted documents. Own code is distributed under MIT. See [SECURITY.md](SECURITY.md), [CHANGELOG.md](CHANGELOG.md), [docs/DEPENDENCIES.md](docs/DEPENDENCIES.md), [docs/engines/LICENSES.md](docs/engines/LICENSES.md) and [LICENSE](LICENSE).

## Release workflow

The Windows x64 workflow can build and validate an installer manually. Version tags that match Cargo.toml can create a draft release with the installer and SHA256SUMS.txt. Publishing a draft is a separate maintainer action. Before enabling release automation, restrict version-tag creation and updates to trusted maintainers and tag only reviewed commits on main.

## Icon and experimental editing

The official icon is `assets/branding/icon.png`. `assets/branding/rspdf.ico` is embedded in `rspdf.exe` by `build.rs` for the window, taskbar, Alt+Tab, Explorer and Start. `resources/rspdf.rc` documents the resource IDs for installer tooling.

With the PDFium backend in the auxiliary process, experimental editing supports text, JPEG/PNG RGB/RGBA images and annotations. Rectangle, Ellipse, Line, Arrow and Freehand store explicit `/AP` appearances. FreeText and selection or editing of existing objects remain pending.
