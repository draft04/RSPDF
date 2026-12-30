# Dependencies

Cargo.lock pins the Rust dependencies for the updater, including Serde for JSON and semver for version comparisons. The installer includes the applicable notices for linked dependencies. RSPDF uses the Rust standard library and Windows x64 APIs from user32, kernel32, gdi32, shell32, comdlg32, WinHTTP and CNG. Windows PowerShell 5.1, .NET Framework and Windows.Data.Pdf must be available in the system. RSPDF does not redistribute them. Their maintenance depends on Windows Update.

The Windows installer stages the digest-verified PDFium runtime DLL and the provider’s supplied notices. A source-only Cargo build obtains the DLL separately. See [licenses and provenance](engines/LICENSES.md).

The DLL is specifically loaded by RSPDF and is in scope for the corresponding-source inventory, including its statically incorporated code. The operating-system libraries and unmodified general build tools are different from those linked inputs. A checkout-only or test dependency is not in scope solely because it appears in DEPS. See [the release gate](../SOURCE.md#release-candidate-source-gate).
