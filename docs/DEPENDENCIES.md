# Dependencies

Cargo.lock contains only rspdf 0.1.0 under MIT. RSPDF uses the Rust standard library and Windows x64 APIs from user32, kernel32, gdi32, shell32 and comdlg32. Windows PowerShell 5.1, .NET Framework and Windows.Data.Pdf must be available in the system. RSPDF does not redistribute them. Their maintenance depends on Windows Update.

The Windows installer ships the verified PDFium runtime DLL and its complete notices. A source-only Cargo build obtains the DLL separately. See [licenses and provenance](engines/LICENSES.md).
