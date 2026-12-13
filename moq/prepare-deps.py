#!/usr/bin/env python3
"""Verify published crate archives and apply the pinned native Datagram patches."""
import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parent
PACKAGES = [
    ("moq-net", "0.22.0", "1262337bb76da810b55b11acffaa31389eae5aed08a8d455db7fd8f4de58cda3"),
    ("moq-tokio", "0.22.0", "27f8a840b026e33ba512d131a0bf061208c2188753163c6888bb4c1e688c5a90"),
    ("kuic", "0.1.1", "1bb8d311e767102e5beac69352a1cc53720cd2a8cb3adaf8c1f005e803f0df96"),
]


def main():
    output = ROOT / ".deps"
    output.mkdir(exist_ok=True)
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    for name, version, checksum in PACKAGES:
        patch = ROOT / "patches" / f"{name}.patch"
        patches = [patch]
        if name == "moq-net":
            patches.append(ROOT / "patches/relay-ingress.patch")
        if name == "kuic":
            patches.append(ROOT / "patches/lazy-source-readiness.patch")
        signature = hashlib.sha256(b"".join(p.read_bytes() for p in patches) + checksum.encode()).hexdigest()
        dest = output / name
        stamp = dest / ".prepared"
        if stamp.exists() and stamp.read_text() == signature:
            continue
        filename = f"{name}-{version}.crate"
        cached = next((cargo / "registry/cache").glob(f"*/{filename}"), None)
        if cached:
            archive = cached.read_bytes()
        else:
            url = f"https://static.crates.io/crates/{name}/{filename}"
            with urllib.request.urlopen(url, timeout=60) as response:
                archive = response.read()
        if hashlib.sha256(archive).hexdigest() != checksum:
            raise RuntimeError(f"{filename}: archive checksum mismatch")
        with tempfile.TemporaryDirectory(prefix=f"{name}-", dir=output) as temporary:
            with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as bundle:
                # Published archives contain only regular files/directories under
                # one package root. Validate explicitly for Python 3.9 compatibility.
                for entry in bundle.getmembers():
                    parts = Path(entry.name).parts
                    if (not parts or parts[0] != f"{name}-{version}" or ".." in parts
                            or not (entry.isfile() or entry.isdir())):
                        raise RuntimeError(f"{filename}: unexpected archive entry")
                bundle.extractall(temporary)
            prepared = Path(temporary) / f"{name}-{version}"
            for patch in patches:
                subprocess.run(["patch", "-p1", "--batch", "-i", str(patch)], cwd=prepared, check=True)
            (prepared / ".prepared").write_text(signature)
            if dest.exists():
                shutil.rmtree(dest)
            prepared.rename(dest)
        print(f"Prepared {name} {version}")


if __name__ == "__main__":
    main()
