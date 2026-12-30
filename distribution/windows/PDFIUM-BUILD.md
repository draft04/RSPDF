# PDFium Windows x64 replacement build

This recipe is for a new candidate DLL. Its inputs do not establish the source of the existing DLL. Run only with approval for the downloads and compilation. Use a disposable Windows x64 workspace with Git, Git Bash (with GNU `patch` and `envsubst`), a Microsoft compiler installation compatible with the pinned Chromium build and Windows SDK 10.0.28000.0. The existing SDK 10.0.26100.0 packaging tools do not satisfy this compiler setup. Record the exact Visual Studio/MSVC build, SDK packages, and paths used before configuration. Use the official SDK and locally authorized tools.

| Input | Candidate pin |
|---|---|
| PDFium and root DEPS | [9469fd74d12d2ed03cbbf600962d95cb032bf7b9](https://pdfium.googlesource.com/pdfium/+/9469fd74d12d2ed03cbbf600962d95cb032bf7b9/DEPS) |
| Chromium build | `25b83e4e27227b1121cf83fd1cd89a7c81a59afd` from candidate DEPS |
| Clang source | `1692d7278beb9a529be6e860f5f029cc37d0ca83` from candidate DEPS. Record the actual rolled tool package and binary digests. |
| GN | `git_revision:98f6dd2be85d0eba8f31ee3ad1def5402383cff3` from candidate DEPS. Record the resolved CIPD instance. |
| depot_tools | [5155865cca5e79641f6f1c731279a428e2aa1b63](https://chromium.googlesource.com/chromium/tools/depot_tools/+/5155865cca5e79641f6f1c731279a428e2aa1b63), selected for the new build |
| Patch recipe | [eef255536b8752cbf8f71ea48e038a9e6d9e36f7](https://github.com/bblanchon/pdfium-binaries/tree/eef255536b8752cbf8f71ea48e038a9e6d9e36f7) |
| Configuration | Verified archive's `args.gn`, Windows x64 shared DLL, standalone, release, V8 and XFA off |

Use separate sibling directories for the recipe and the gclient workspace. From Git Bash in the latter, after installing the pinned depot_tools checkout on PATH:

```bash
set -euo pipefail
export DEPOT_TOOLS_UPDATE=0 DEPOT_TOOLS_WIN_TOOLCHAIN=0
test "$(git -C "$DEPOT_TOOLS_DIR" rev-parse HEAD)" = 5155865cca5e79641f6f1c731279a428e2aa1b63
test "$(git -C "$RECIPE" rev-parse HEAD)" = eef255536b8752cbf8f71ea48e038a9e6d9e36f7

pdfium_rev=9469fd74d12d2ed03cbbf600962d95cb032bf7b9
gclient config --unmanaged https://pdfium.googlesource.com/pdfium.git \
  --custom-var 'checkout_configuration=minimal'
printf "\ntarget_os = [ 'win' ]\n" >> .gclient
gclient sync --revision "pdfium@$pdfium_rev"
test "$(git -C pdfium rev-parse HEAD)" = "$pdfium_rev"
test "$(git -C pdfium/build rev-parse HEAD)" = 25b83e4e27227b1121cf83fd1cd89a7c81a59afd
gclient revinfo -a > revisions.txt
```

Capture the hook logs and the actual CIPD package instance IDs and tool digests for the resolved checkout, including transitive DEPS. Make the resolved input list immutable before accepting an artifact. Stop if an input cannot be identified or reproduced. The initial sync is input discovery, not yet evidence of a reproducible build. Do not publish a dependency cache or unrelated checkout material.

In the pinned recipe directory, run `steps/03-patch.sh` with `PDFium_SOURCE_DIR` set to the absolute candidate source path, `PDFium_TARGET_OS=win`, `PDFium_TARGET_CPU=x64`, `PDFium_ENABLE_V8=false`, `PDFium_BUILD_TYPE=shared`, and `PDFium_VERSION=161.0.8206.0`. Capture the resulting `resources.rc` with the source bundle because the generator uses the current year. Reuse that exact resource on verification builds. Retain the patch files and both the PDFium and Chromium build working-tree diffs. Copy the archive's `args.gn` into `pdfium/out/release/args.gn`, then run `gn gen out/release` and `ninja -C out/release -j 4 pdfium` from the PDFium checkout.

Keep the resolved Ninja graph and commands, link inputs or map, export list, hashes, version metadata, licenses and NOTICE files for the actual linked components. Review the exclusions of the recipe's license collection against the link inputs. Retain source for compiled runtime code, including statically embedded third-party components, with the corresponding build scripts. A second clean run should use the resolved input lock and compare artifacts. Investigate differences before adopting either DLL. Do not reuse the old binary hash or update production download pins until FFI, AppContainer, rendering, navigation, editing, annotations, performance, memory and original-file integrity pass.

## Resource estimate

The provider's Windows x64 job took 14m13s including an 8m38s build. Reserve roughly 30–40 GiB free disk, 12–16 GiB RAM and 20–45 minutes for setup, clean sync and build on a comparable machine. These are planning estimates, not measurements for this candidate. Check disk after tool setup and limit Ninja jobs on a 12 GiB host. Public standard [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners) are free and specify 4 CPUs, 16 GB RAM and 14 GB storage for Windows x64. The specification alone does not establish enough working disk. Use a read-only capacity probe first if authorized, with no publication credentials. No larger paid runner is required for the locally provisioned option.

## Manual GitHub workflow

The next build layers two SHA-256-verified official security backports over the pinned PDFium revision. Keep the base revision and patches together in the source bundle. Ninja retains the actual response file with `-d keeprsp`; the PDFium link target also emits an LLD map and verbose archive-member loads. The artifact must contain all three and the DLL import table. Use these together with the Git source archives, GN/Ninja graphs and upstream notices to decide which runtime source and redistribution terms apply.

After the maintainer authorizes placing `pdfium-candidate.yml` on the public default branch, use authenticated GitHub CLI commands from any workstation:

```powershell
gh workflow run pdfium-candidate.yml -R zerfert/RSPDF -r main -f mode=probe
gh run list -R zerfert/RSPDF -w pdfium-candidate.yml -L 5
gh run watch <run-id> -R zerfert/RSPDF --exit-status
```

The probe runs before checkout. It reports available RAM, logical CPUs and free space on the actual temporary drive, requiring 12 GiB, four CPUs and 30 GiB. The build checks disk again after SDK setup and after checkout. The job uses standard hosted Windows Server 2022 and a 75-minute timeout, below GitHub's [six-hour hosted job limit](https://docs.github.com/en/actions/reference/limits). If the probe fails, stop. An already provisioned and separately authorized Windows build machine with sufficient space is the zero-cost alternative. This workflow does not use the developer workstation as a runner.

Check the account's [artifact storage allowance and spending settings](https://docs.github.com/en/billing/concepts/product-billing/github-actions) before enabling the build. It requires confirmation of a zero spending limit and at least 350 MB of unused included storage. It retains at most 340 MB of raw evidence for one day. No caches or larger runners are used.

```powershell
gh workflow run pdfium-candidate.yml -R zerfert/RSPDF -r main -f mode=build -f free_storage_confirmed=true
gh run watch <run-id> -R zerfert/RSPDF --exit-status
gh run download <run-id> -R zerfert/RSPDF -n pdfium-windows-x64-candidate
# Verification run: repeat the build command with -f expected_lock=<SHA-256-of-inputs.json>.
```

The build checks the Microsoft signature and the pinned SHA-256 of the SDK bootstrapper if SDK installation is needed. It records effective Git refs, CIPD installations, GCS declarations, SDK/compiler and executable hashes, exact GN args, patches, the generated resource, Ninja input records, committed source archives, original notices and artifact SHA-256 sums. The workflow fixes the resource year at 2026 and labels the candidate as a RSPDF build. The build compares 24 headers and 122 FFI export names; this is structural evidence before installed and rendering QA. The saved checkout and tool manifests are for review. Optional lock verification compares actual inputs before compilation; it does not force a remote CIPD tag to keep resolving to the same instance. Compare binary hashes from two independent successful builds before making any reproducibility claim.
