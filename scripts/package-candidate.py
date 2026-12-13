"""Build verified local archives from a native release build (Python 3.11+)."""
import gzip
import hashlib
import os
from pathlib import Path
import platform
import tarfile
import tempfile
import tomllib

os.chdir(Path(__file__).resolve().parents[1])
version = tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]
system = {"Darwin": "macos", "Linux": "linux"}[platform.system()]
host = f"{system}-{platform.machine()}"
out = Path("release") / f"local-{version}"
out.mkdir(parents=True, exist_ok=True)
source = {n: Path(n) for n in """
Cargo.toml Cargo.lock build.rs rust-toolchain.toml README.md README.zh_CN.md CHANGELOG.md
rustfmt.toml .env.example .dockerignore .gitignore .github/workflows/ci.yml
docker-compose.yml docker-compose.sqlite.yml deploy/Dockerfile
web/package.json web/package-lock.json web/index.html web/tsconfig.json web/vite.config.ts
""".split()}
for name in (
    "api.md", "architecture.md", "database.md", "operations.md",
    "payment-lifecycle.md", "security.md", "sqlite-benchmark.md",
    "release/README.md", "release/validation-template.md",
):
    path = Path("docs") / name
    source[str(path)] = path
if Path("LICENSE").is_file():
    source["LICENSE"] = Path("LICENSE")
for folder, extensions in {
    "src": ".rs .sql .html .css .js .ttf .txt",
    "web/src": ".tsx .ts .css",
    "web/tests": ".mjs",
    "migrations": ".sql",

    "scripts": ".py .sh",
    "tests": ".rs",
}.items():
    for path in Path(folder).rglob("*"):
        if path.suffix in extensions.split() or path.name == "LICENSE-qrcodegen":
            source[str(path)] = path

programs = ("crabpay-api", "crabpay-worker")
binary = {name: Path("target/release") / name for name in programs}
assets = list(Path("web/dist/assets").glob("*"))
api = binary["crabpay-api"].read_bytes()
if not assets or any(p.read_bytes() not in api for p in [Path("web/dist/index.html"), *assets]):
    raise SystemExit("Rebuild the dashboard and both release binaries before packaging")
for name in ("README.md", "README.zh_CN.md", "CHANGELOG.md", ".env.example", "src/api/fonts/OFL.txt",
             "src/api/checkout/vendor/LICENSE-qrcodegen", "LICENSE"):
    if name in source:
        binary[name] = source[name]
binary.update({n: p for n, p in source.items() if n.startswith("docs/")})
for name in ("react", "react-dom", "scheduler"):
    binary[f"notices/{name}/LICENSE"] = Path("web/node_modules") / name / "LICENSE"


def archive(directory, kind, files):
    prefix = f"crabpay-{version}-local-{kind}"
    package = directory / (prefix + ".tar.gz")
    with package.open("wb") as stream, gzip.GzipFile(filename="", fileobj=stream, mode="wb", mtime=0) as gz, \
            tarfile.open(fileobj=gz, mode="w") as tar:
        for name, path in sorted(files.items()):
            if not path.is_file() or path.resolve() != Path.cwd() / path:
                raise ValueError(f"Invalid file or symlink: {path}")
            info = tarfile.TarInfo(f"{prefix}/{name}")
            info.mode = 0o755 if name in programs else 0o644
            info.size = path.stat().st_size
            with path.open("rb") as data:
                tar.addfile(info, data)
    with tarfile.open(package, "r:gz") as tar:
        if len(tar.getmembers()) != len(files):
            raise ValueError("Archive entry count mismatch")
        for item in tar:
            original = files[item.name.split("/", 1)[1]]
            if not item.isfile() or tar.extractfile(item).read() != original.read_bytes():
                raise ValueError(item.name)
    print(package.name, len(files), "files verified")
    return hashlib.sha256(package.read_bytes()).hexdigest() + "  " + package.name


with tempfile.TemporaryDirectory(dir=out) as tmp:
    directory = Path(tmp)
    sums = [archive(directory, "source", source), archive(directory, host, binary)]
    (directory / "SHA256SUMS").write_text("\n".join(sums) + "\n")
    for path in directory.iterdir():
        path.replace(out / path.name)
