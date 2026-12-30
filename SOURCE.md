# Corresponding source and licensing

Copyright (c) 2026 RSPDF contributors. RSPDF's own code is licensed under the GNU General Public License, version 3 only. This software is provided without warranty as stated in the [license](LICENSE). Copies previously distributed under MIT retain the permissions granted with those copies.

For each binary release, make the exact tagged source and build and installation scripts available free of charge alongside the installer. The draft workflow attaches a source ZIP for that commit. Retain the lockfile, notices, and the exact source revisions, patches, and build configuration for covered bundled components. The RSPDF ZIP alone is not evidence that the corresponding source for all bundled components is complete.

PDFium and Rust dependencies retain their independent licenses and notices. Before publishing an installer, verify the corresponding-source inventory for the bundled PDFium build and linked dependencies and supply source or equivalent access for the versions actually distributed. See [dependency notices](docs/engines/LICENSES.md), installed alongside this document as `LICENSES.md`.

## Future MSIX distribution

MSIX is a packaging format. Before a Store submission, review the applicable Microsoft agreement and policies against GPLv3 sections 6 and 10, including source access, downstream rights, and installation information where applicable. Check the actual Store terms and any restrictions applied to that package. No Store distribution has been approved. Keep the desktop updater disabled for packaged installs.

References: [GPLv3](https://www.gnu.org/licenses/gpl-3.0.html), [Microsoft Store policies](https://learn.microsoft.com/windows/apps/publish/store-policies), [Microsoft App Developer Agreement](https://learn.microsoft.com/en-us/legal/windows/agreements/app-developer-agreement).
