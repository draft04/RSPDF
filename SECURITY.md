# Security

The Windows.Data.Pdf path is read-only. RSPDF does not run JavaScript, open attachments or links, or execute content automatically. The document path is passed through an environment variable without interpolation into code. Direct UNC paths and files larger than 256 MiB are rejected. The auxiliary process has a 20 s timeout. The reader checks maximum dimensions of 1400 × 4000 and the BMP length before reserving pixels.

With `pdfium.dll` present, the auxiliary process starts in an AppContainer with no capabilities, a 512 MiB Job Object and explicit pipe inheritance. LUA is available only with `--backend lua`; that token permits residual user and loopback access. RSPDF does not downgrade isolation automatically when AppContainer fails.

Before editing, RSPDF requires a verified temporary save and atomic replacement with recovery. Redaction requires removing and verifying content. A handwritten appearance does not prove a cryptographic signature.

## IPC v15 and AppContainer

- Passwords travel through the pipe and RSPDF clears its buffers. The server does not keep the password. Losing the instance requires reauthentication.
- The parent creates one profile per session and a private runtime with a protected DACL at creation. The AppContainer SID has RX access only to the runtime. Normal shutdown deletes files and the profile after the auxiliary process exits; an abrupt interruption can leave residues.
- The parent authorizes and duplicates non-inheritable file handles with `FILE_GENERIC_READ` to the exact process for opening, importing, combining and reopening snapshots or validation temporaries. The child receives those handles through the exclusive pipe. Importing requires the active document sequence. No destination or write handle is given to the child; complete results return within the 64 MiB IPC limit.
- The parent creates exclusive snapshots and validates their reopening before accepting changes. A timeout terminates the instance. Uncertain mutations are not repeated. The next open can recover the last confirmed snapshot. An abrupt parent crash can leave orphan snapshots.
- AppContainer does not require global policy changes, antivirus exclusions or loopback exceptions.
- Text search, selection, copy and export remain blocked when the PDF forbids copying, while rendering stays available.

## Publishing outputs

Save, compress, combine, split, batch marks and image or text export publish from the exclusive temporary handle without replacing another file. PDF save verifies temporary identity and validates content before publishing. Cleanup uses the owned handle. Opening requires local paths without reparse points in ancestors, which stay open without delete sharing during the operation. If the destination exists, choose another name. A failed save keeps pending edits.

Publishing requires local NTFS. The file system is queried through the already fixed destination directory handle. FAT, exFAT and ReFS are outside this policy. A query error blocks publishing. This check does not prove durability against power loss.

## Installer and default reader

The per-user installer registers only per-user registry keys for its own ProgID, capabilities and "Open with RSPDF" entries. It never writes `UserChoice` or forces associations. Uninstalling removes only its own keys and keeps other application associations. The installer includes the verified PDFium DLL and its notices. The experimental qpdf package is not distributed.

## Reporting

Report issues through https://github.com/zerfert/RSPDF/issues. Do not publish documents, paths, history or device data in a public report.
