# Licenses and provenance

RSPDF own code is distributed under GNU GPL version 3 only in [LICENSE](../../LICENSE). The installer includes the MIT notices of linked Rust crates under licenses/rust, and the Unicode notice where applicable. Windows.Data.Pdf, Windows.Media.Ocr, GDI, .NET Framework and Windows PowerShell are operating system components invoked at runtime; no Windows binaries are copied into the repository or installer.

## PDFium

The Windows installer distributes the verified PDFium DLL and its complete notices under `licenses/pdfium-notices`, plus `LICENSE`, `DEPENDENCIES.md` and this notice. PDFium's main license permits redistribution under BSD conditions; redistributing binaries requires reproducing the notice, conditions and warranty disclaimer in the documentation or other distribution materials. Attributions inside PDFium's third_party directory and external dependencies depend on the revision and build options. For a concrete artifact, inventory the included components, keep their complete notices and verify additional conditions before distributing.

[PDFium license](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/LICENSE) · [Third-party sources](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/third_party/) · [PDFium build documentation](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/README.md)
