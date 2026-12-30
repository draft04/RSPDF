# Changelog

## 0.1.0 — 2026-12-29

- First public preparation of the Windows x64 PDF reader and experimental editor.
- Native Win32/GDI interface with tabs, themes, zoom, local history, keyboard access and English/Spanish interface.
- Windows.Data.Pdf default backend with an auxiliary PowerShell process; optional PDFium backend with AppContainer isolation and IPC v15.
- Text search, selection, copy, forms, annotations and experimental editing with the PDFium backend.
- Native Windows printing with real preview, page ranges, copies, orientation, scaling, grayscale and cancellation.
- OCR through the Windows.Media.Ocr engine when available.
- RSPDF own code is now GPL-3.0-only. Earlier MIT grants remain valid.
- Help menu with About RSPDF, source code, issues, license notices, update status and optional project support.
- Windows x64 Inno Setup installer: per-user installation without administrator rights, Spanish and English, optional desktop shortcut, clean uninstall, upgrade preserving preferences and history, embedded PDFium with notices and real version metadata.
- Default PDF reader integration: per-user `RSPDF.PDF` ProgID, application capabilities and "Open with RSPDF", without changing `UserChoice`; File → Set as default PDF reader detects the effective handler and opens Windows Settings.
