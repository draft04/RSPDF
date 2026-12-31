<p align="center">
  <img src="assets/branding/banner.jpeg" width="100%" alt="RSPDF | Spatial PDF Studio">
</p>

<h1 align="center">RSPDF</h1>
<p align="center"><strong>Spatial PDF Studio</strong><br>Next-gen PDF workspace</p>

<p align="center">
  <a href="README.md">English</a> · <a href="README.es.md">Español</a>
</p>

<p align="center">
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-111424">
  <img alt="Written in Rust" src="https://img.shields.io/badge/Rust-native-FF4A22">
  <a href="LICENSE"><img alt="GPL v3 only" src="https://img.shields.io/badge/License-GPL--3.0--only-4C3699?labelColor=F5F4F1"></a>
  <img alt="PDFium runs in AppContainer" src="https://img.shields.io/badge/PDFium-AppContainer-FF8330">
</p>

RSPDF is a native Windows workspace for reading, annotating and editing PDFs locally. It brings document navigation, page organization and print preview into a single desktop application.

## What you can do

| Workspace | Features |
| --- | --- |
| Read | Tabs, recent documents, thumbnail navigation, page zoom, and text search and selection where permitted. |
| Edit and annotate | Notes, markup, visual signatures, text and image objects, watermarks, and undo/redo for supported edits. |
| Organize and output | Reorder, merge or split pages, export images, run local OCR, and print with preview and paper settings. |

The interface supports English and Spanish, light and dark themes, and Windows DPI scaling.

## Download

Check [official GitHub Releases](https://github.com/zerfert/RSPDF/releases) for the Windows x64 installer. The supported target is Windows 10 version 1809 or later on x64. Local OCR requires the relevant Windows language pack. The installer runs per user and lets Windows handle confirmation of the default PDF association.

## Privacy and security

Documents are processed locally. RSPDF requires no account and sends no telemetry. The installer includes PDFium, which the reader verifies before running it in a capability-free AppContainer. Document operations respect PDF permissions, and supported saves validate the output before publishing it. The built-in update channel is disabled until a production verification key is configured. Read the [security policy](SECURITY.md).

## Build on Windows x64

Use the pinned Rust toolchain and the published dependency lockfile.

```powershell
rustup toolchain install 1.101.0-x86_64-pc-windows-gnu --profile minimal
$toolchain = '1.101.0-x86_64-pc-windows-gnu'
$sysroot = rustc "+$toolchain" --print sysroot
$env:Path = "$(Join-Path $sysroot 'lib/rustlib/x86_64-pc-windows-gnu/bin/self-contained');$env:Path"
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:CARGO_ENCODED_RUSTFLAGS = @('--remap-path-prefix', "$($PWD.Path)=/rspdf",
    '--remap-path-prefix', "$cargoHome=/cargo") -join [char]31
cargo +1.101.0-x86_64-pc-windows-gnu build --release --locked
.\target\release\rspdf.exe
```

The source build starts in basic reading mode when PDFium is unavailable. For the compatible runtime and notices, see [dependencies](docs/DEPENDENCIES.md) and [third-party licensing](docs/engines/LICENSES.md).

## Project

RSPDF-owned code is licensed under [GPL v3 only](LICENSE) with a [Section 7 linking permission](LICENSE-EXCEPTION). The [authorization manifest](LICENSE-EXCEPTION-MANIFEST.json) is empty. Binary distribution remains on hold. [Source code](https://github.com/zerfert/RSPDF) · [Report an issue](https://github.com/zerfert/RSPDF/issues) · [GitHub Sponsors](https://github.com/sponsors/zerfert)

See [corresponding source and licensing](SOURCE.md).

[Privacy policy](PRIVACY.md)
