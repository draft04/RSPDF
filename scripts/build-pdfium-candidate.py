"""Compile an isolated PDFium candidate and retain corresponding-source evidence."""

import base64
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import urllib.request

PDFIUM = "9469fd74d12d2ed03cbbf600962d95cb032bf7b9"
DEPOT = "5155865cca5e79641f6f1c731279a428e2aa1b63"
RECIPE = "eef255536b8752cbf8f71ea48e038a9e6d9e36f7"
BUILD = "25b83e4e27227b1121cf83fd1cd89a7c81a59afd"
UPSTREAM = "https://pdfium.googlesource.com/pdfium.git"
BASELINE = "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8206/pdfium-win-x64.tgz"
BASELINE_HASH = "6b24b1d1247e2471ef90042546ec8500bffc3d6948b03c367bc148e87dd45489"
SECURITY_PATCHES = {
    "7621defffc178b9f8f54a11d0cdd8c2392a7b355": "0949aece4c78711811164477b9ace7831d2fffdbdf1981ba2bd20a4640983493",
    "f49e2ed65c859c50a4c1959b7c57c5b6dec1ab40": "c593fe0dc969546ae32c267859e5525118b7c87fe7e9417df3ed66f426b6da52",
}
ARTIFACT_LIMIT = 340_000_000


def run(*args, cwd=None, output=None):
    args = [str(arg) for arg in args]
    print("+", subprocess.list2cmdline(args), flush=True)
    if output is None:
        subprocess.run(args, cwd=cwd, check=True)
    else:
        with output.open("wb") as stream:
            subprocess.run(args, cwd=cwd, stdout=stream, check=True)


def git(path, *args):
    return subprocess.check_output(["git", "-C", str(path), *args], text=True).strip()


def checkout(url, revision, path):
    run("git", "init", path)
    run("git", "remote", "add", "origin", url, cwd=path)
    run("git", "fetch", "--depth=1", "origin", revision, cwd=path)
    run("git", "-c", "core.autocrlf=false", "checkout", "--detach", "FETCH_HEAD", cwd=path)
    if git(path, "rev-parse", "HEAD") != revision:
        raise SystemExit("Checkout revision mismatch")


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def safe_path(root, relative):
    path = (root / relative).resolve()
    if path == root or not path.is_relative_to(root):
        raise SystemExit(f"Source path escapes checkout: {relative}")
    return path


def resolve_sources(work, evidence, depot):
    client = depot / "gclient.bat"
    run(client, "config", "--unmanaged", UPSTREAM, "--custom-var", "checkout_configuration=minimal", cwd=work)
    config = work / ".gclient"
    with config.open("a", encoding="utf-8") as stream:
        stream.write("\ntarget_os = ['win']\n")
    shutil.copyfile(config, evidence / "gclient-config.txt")
    run(client, "sync", "--no-history", "--shallow", "--revision", f"pdfium@{PDFIUM}", cwd=work)
    declared = evidence / "git-declared.json"
    actual = evidence / "dependencies-resolved.json"
    run(client, "revinfo", "--ignore-dep-type", "cipd", "--ignore-dep-type", "gcs",
        "--output-json", declared, cwd=work)
    run(client, "revinfo", "--actual", "--output-json", actual, cwd=work)
    resolved = read_json(actual)
    repositories = {}
    for name, entry in read_json(declared).items():
        if not entry["url"]:
            continue
        revision = PDFIUM if name == "pdfium" else entry["rev"]
        path = safe_path(work, name)
        if (not revision or not re.fullmatch(r"[a-f0-9]{40}", revision)
                or git(path, "rev-parse", "HEAD") != revision or resolved[name]["rev"] != revision):
            raise SystemExit(f"Missing or mismatched Git pin for {name}")
        repositories[name] = {"url": entry["url"], "rev": revision}
    if repositories.get("pdfium", {}).get("rev") != PDFIUM or repositories.get("pdfium/build", {}).get("rev") != BUILD:
        raise SystemExit("Incorrect PDFium or Chromium build checkout")
    if git(depot, "rev-parse", "HEAD") != DEPOT or not (work / ".cipd").is_dir():
        raise SystemExit("Missing CIPD installation or changed depot_tools")
    cipd = depot / "cipd.bat"
    run(cipd, "installed", "-root", work, "-json-output", evidence / "cipd-source.json", cwd=work)
    if (depot / ".cipd_bin/.cipd").is_dir():
        run(cipd, "installed", "-root", depot / ".cipd_bin",
            "-json-output", evidence / "cipd-bootstrap.json", cwd=work)
    return repositories, resolved


def configure(source, recipe, evidence):
    patches = [
        (source, "shared_library.patch"), (source, "public_headers.patch"),
        (source / "build", "clang_rt.patch"), (source / "build", "win/build.patch"),
    ]
    for path, name in patches:
        patch = recipe / "patches" / name
        run("git", "apply", "--check", patch, cwd=path)
        run("git", "apply", patch, cwd=path)
        shutil.copyfile(patch, evidence / patch.name)
    for revision, expected in SECURITY_PATCHES.items():
        url = f"https://pdfium.googlesource.com/pdfium/+/{revision}%5E%21/?format=TEXT"
        with urllib.request.urlopen(url, timeout=30) as response:
            data = base64.b64decode(response.read(100_000))
        if hashlib.sha256(data).hexdigest() != expected:
            raise SystemExit(f"Security patch checksum mismatch: {revision}")
        patch = evidence / f"{revision}.patch"
        patch.write_bytes(data)
        run("git", "apply", "--check", patch, cwd=source)
        run("git", "apply", patch, cwd=source)
    build_file = source / "BUILD.gn"
    build_config = build_file.read_text(encoding="utf-8")
    target = 'shared_library("pdfium") {\n'
    if build_config.count(target) != 1:
        raise SystemExit("PDFium link target changed")
    build_file.write_text(
        build_config.replace(target, target + '  ldflags = [ "/lldmap:pdfium.link.map", "/verbose" ]\n', 1),
        encoding="utf-8", newline="\n")
    shutil.copyfile(build_file, evidence / "pdfium.BUILD.gn")
    crt_file = source / "build/config/win/BUILD.gn"
    crt_config = crt_file.read_text(encoding="utf-8")
    static_desktop = '      # Desktop Windows: static CRT.\n      configs = [ ":static_crt" ]'
    if crt_config.count(static_desktop) != 1:
        raise SystemExit("Pinned desktop CRT selection changed")
    crt_file.write_text(crt_config.replace(
        static_desktop, '      # RSPDF candidate: dynamic desktop CRT.\n'
        '      configs = [ ":dynamic_crt" ]', 1), encoding="utf-8", newline="\n")
    shutil.copyfile(crt_file, evidence / "win-crt.BUILD.gn")
    resource = (recipe / "patches/win/resources.rc").read_text(encoding="utf-8")
    resource = resource.replace("$VERSION_CSV", "161,0,8206,0").replace("$VERSION", "161.0.8206.0")
    resource = resource.replace("$YEAR", "2026").replace(
        "compiled by github.com/bblanchon", "RSPDF candidate build")
    (source / "resources.rc").write_text(resource, encoding="ascii", newline="\n")
    shutil.copyfile(source / "resources.rc", evidence / "resources.rc")
    with urllib.request.urlopen(BASELINE, timeout=30) as response:
        baseline = response.read(5_000_000)
    if hashlib.sha256(baseline).hexdigest() != BASELINE_HASH:
        raise SystemExit("Unexpected header and GN baseline")
    with tarfile.open(fileobj=io.BytesIO(baseline), mode="r:gz") as archive:
        args = archive.extractfile("args.gn").read()
        headers = [entry.name for entry in archive if entry.isfile()
                   and entry.name.startswith("include/") and entry.name.endswith(".h")]
        if len(headers) != 24:
            raise SystemExit("Expected exactly 24 baseline headers")
        for name in headers:
            left = archive.extractfile(name).read()
            right = (source / "public" / name[len("include/"):]).read_bytes()
            if left.replace(b"\r\n", b"\n") != right.replace(b"\r\n", b"\n"):
                raise SystemExit(f"Header mismatch: {name}")
    out = source / "out/release"
    out.mkdir(parents=True)
    (out / "args.gn").write_bytes(args)
    (evidence / "args.gn").write_bytes(args)
    return out, headers


def retain_source_material(work, repositories, evidence):
    archives = evidence / "git-sources"
    archives.mkdir()
    inventory = {}
    archive_bytes = 0
    for directory in repositories:
        checkout_path = safe_path(work, directory)
        if shutil.disk_usage(work).free < 5 * 1024**3:
            raise SystemExit("Insufficient disk for source materials")
        name = hashlib.sha256(directory.encode()).hexdigest()[:16] + ".zip"
        archive = archives / name
        run("git", "archive", "--format=zip", f"--output={archive}",
            repositories[directory]["rev"], cwd=checkout_path)
        archive_bytes += archive.stat().st_size
        if archive_bytes > ARTIFACT_LIMIT:
            raise SystemExit("Source archives exceed the candidate artifact budget")
        inventory[directory] = {"archive": name, "sha256": sha(archive)}
        for name in git(checkout_path, "ls-files", "-z").split("\0"):
            if not name or not re.match(r"(?i)^(license|licence|copying|notice|copyright|readme\.chromium|deps$)",
                                         Path(name).name):
                continue
            relative = Path(directory) / name
            original = safe_path(work, relative)
            if original.is_file():
                destination = evidence / "source-material" / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(original, destination)
    write_json(archives / "inventory.json", inventory)


def main():
    if (os.name != "nt" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("GITHUB_REPOSITORY") != "zerfert/RSPDF"
            or os.environ.get("GITHUB_EVENT_NAME") != "workflow_dispatch"):
        raise SystemExit("Use the dedicated Windows GitHub workflow")
    sdk = Path(os.environ["WINDOWSSDKDIR"])
    sdk_bin = sdk / "bin/10.0.28000.0/x64"
    for tool in ("rc.exe", "mt.exe"):
        resolved = shutil.which(tool)
        expected_tool = sdk_bin / tool
        if not resolved or not expected_tool.is_file() or Path(resolved).resolve() != expected_tool.resolve():
            raise SystemExit(f"{tool} must resolve to the pinned x64 SDK: {expected_tool}")
        print(f"{tool}: {resolved}", flush=True)
    run("git", "--version")
    expected = os.environ.get("RSPDF_PDFIUM_EXPECTED_LOCK", "")
    if expected and not re.fullmatch(r"[a-fA-F0-9]{64}", expected):
        raise SystemExit("Invalid expected input hash")
    project = Path(__file__).resolve().parent.parent
    root = Path(os.environ["RUNNER_TEMP"]).resolve() / "rspdf-pdfium"
    root.mkdir()
    evidence = root / "evidence"
    evidence.mkdir()
    work = root / "sources"
    work.mkdir()
    depot, recipe = root / "depot_tools", root / "provider"
    os.environ.update(DEPOT_TOOLS_UPDATE="0", DEPOT_TOOLS_WIN_TOOLCHAIN="0", DEPOT_TOOLS_METRICS="0",
                      GIT_CONFIG_COUNT="2", GIT_CONFIG_KEY_0="core.autocrlf", GIT_CONFIG_VALUE_0="false",
                      GIT_CONFIG_KEY_1="core.longpaths", GIT_CONFIG_VALUE_1="true",
                      GIT_TERMINAL_PROMPT="0", PATH=str(depot) + os.pathsep + os.environ["PATH"])
    checkout("https://chromium.googlesource.com/chromium/tools/depot_tools.git", DEPOT, depot)
    checkout("https://github.com/bblanchon/pdfium-binaries.git", RECIPE, recipe)
    repositories, resolved = resolve_sources(work, evidence, depot)
    if shutil.disk_usage(work).free < 10 * 1024**3:
        raise SystemExit("Insufficient free disk after checkout")
    source = work / "pdfium"
    out, headers = configure(source, recipe, evidence)
    gn = source / "buildtools/win/gn.exe"
    ninja = source / "third_party/ninja/ninja.exe"
    run(gn, "--version", cwd=source, output=evidence / "gn-version.txt")
    run(ninja, "--version", cwd=source, output=evidence / "ninja-version.txt")
    clang = source / "third_party/llvm-build/Release+Asserts/bin/clang-cl.exe"
    run(clang, "--version", output=evidence / "clang-version.txt")
    vs = Path(os.environ["GYP_MSVS_OVERRIDE_PATH"])
    msvc = (vs / "VC/Auxiliary/Build/Microsoft.VCToolsVersion.default.txt").read_text().strip()
    dumpbin = vs / "VC/Tools/MSVC" / msvc / "bin/Hostx64/x64/dumpbin.exe"
    lock = {
        "git": repositories,
        "resolved_dependencies": resolved,
        "depot_tools": DEPOT,
        "patch_recipe": RECIPE,
        "security_patches": SECURITY_PATCHES,
        "pdfium_build_gn": sha(source / "BUILD.gn"),
        "win_crt_build_gn": sha(source / "build/config/win/BUILD.gn"),
        "baseline_archive": BASELINE_HASH,
        "gn_args": sha(out / "args.gn"),
        "resource": sha(source / "resources.rc"),
        "vs_build": os.environ["RSPDF_VS_BUILD"],
        "msvc": msvc,
        "sdk": "10.0.28000.0",
        "tool_hashes": {name: sha(path) for name, path in {
            "gn": gn, "ninja": ninja, "clang-cl": clang, "lld-link": clang.with_name("lld-link.exe"),
            "rc": sdk / "bin/10.0.28000.0/x64/rc.exe",
            "kernel32-import-library": sdk / "Lib/10.0.28000.0/um/x64/kernel32.lib",
            "dumpbin": dumpbin,
        }.items()},
        "cipd": {path.name: read_json(path) for path in sorted(evidence.glob("cipd-*.json"))},
        "tool_versions": {path.name: path.read_text(encoding="utf-8", errors="replace").strip()
                          for path in sorted(evidence.glob("*-version.txt"))},
    }
    lock_file = evidence / "inputs.json"
    write_json(lock_file, lock)
    lock_hash = sha(lock_file)
    print("Candidate input SHA-256:", lock_hash, flush=True)
    if expected and lock_hash != expected.lower():
        raise SystemExit("Resolved inputs differ from the expected lock")
    run(gn, "gen", "out/release", "--fail-on-unused-args", cwd=source)
    run(gn, "desc", "out/release", "//:pdfium", "deps", "--all", "--format=json",
        cwd=source, output=evidence / "gn-dependencies.json")
    commands_file = evidence / "ninja-commands.txt"
    run(ninja, "-C", "out/release", "-t", "commands", "pdfium",
        cwd=source, output=commands_file)
    commands = commands_file.read_text(encoding="utf-8", errors="replace")
    if (not re.search(r'(?i)(?<!\S)"?/MD"?(?!\S)', commands)
            or re.search(r'(?i)(?<!\S)"?/MTd?"?(?!\S)', commands)):
        raise SystemExit("Expected release /MD and no /MT in the PDFium build graph")
    build_log = evidence / "ninja-build.txt"
    run(ninja, "-C", "out/release", "-d", "keeprsp", "-j", "4", "pdfium",
        cwd=source, output=build_log)
    run(ninja, "-C", "out/release", "-t", "query", "pdfium.dll",
        cwd=source, output=evidence / "ninja-link-inputs.txt")
    candidate = out / "pdfium.dll"
    if not candidate.is_file():
        raise SystemExit("PDFium build did not produce its shared library")
    for name in ("pdfium.dll.rsp", "pdfium.link.map"):
        path = out / name
        if not path.is_file() or not path.stat().st_size:
            raise SystemExit(f"Missing linker evidence: {name}")
        shutil.copyfile(path, evidence / name)
    loaded = [line for line in build_log.read_text(encoding="utf-8", errors="replace").splitlines()
              if "Loaded " in line and " for " in line]
    if not loaded:
        raise SystemExit("Missing archive-member load diagnostics")
    (evidence / "link-archive-members.txt").write_text("\n".join(loaded) + "\n", encoding="utf-8")
    run(dumpbin, "/dependents", candidate, output=evidence / "dll-imports.txt")
    exports = evidence / "exports.txt"
    run(dumpbin, "/exports", candidate, output=exports)
    run(dumpbin, "/headers", candidate, output=evidence / "pe-headers.txt")
    if not re.search(r"(?im)^\s*8664 machine \(x64\)", (evidence / "pe-headers.txt").read_text(errors="replace")):
        raise SystemExit("PDFium candidate is not x64")
    rust = (project / "src/native_pdfium.rs").read_text(encoding="utf-8")
    required = set(re.findall(r"symbol!\(\s*[^,]+,\s*((?:FPDF|FORM_)\w+)\s*,", rust))
    required.update(re.findall(r'c"((?:FPDF|FORM_)\w+)"', rust))
    visible = set(re.findall(r"\b(?:FPDF|FORM_)\w+\b", exports.read_text(encoding="utf-8", errors="replace")))
    if not required or required - visible:
        raise SystemExit(f"Missing FFI exports: {sorted(required - visible)}")
    write_json(evidence / "ffi-check.json", {"required_exports": sorted(required), "headers": sorted(headers)})
    retain_source_material(work, repositories, evidence)
    shutil.copyfile(recipe / "LICENSE", evidence / "distributor-LICENSE")
    shutil.copyfile(out / "build.ninja", evidence / "build.ninja")
    shutil.copyfile(candidate, evidence / "pdfium.dll")
    write_json(evidence / "run.json", {
        "image": os.environ.get("ImageVersion"),
        "commit": git(project, "rev-parse", "HEAD"),
        "run_id": os.environ["GITHUB_RUN_ID"],
        "attempt": os.environ["GITHUB_RUN_ATTEMPT"],
        "verified_against_prior_lock": bool(expected),
    })
    (evidence / "SHA256SUMS.txt").write_text("".join(
        f"{sha(path)}  {path.relative_to(evidence).as_posix()}\n"
        for path in sorted(evidence.rglob("*")) if path.is_file()
    ), encoding="utf-8")
    if sum(path.stat().st_size for path in evidence.rglob("*") if path.is_file()) > ARTIFACT_LIMIT:
        raise SystemExit("Candidate evidence exceeds the artifact budget")


if __name__ == "__main__":
    main()
