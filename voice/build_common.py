"""Build-only utilities for the private voice runtime archives."""

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from urllib.request import urlopen
import zipfile


def run(*args, **kwargs):
    return subprocess.run([str(arg) for arg in args], check=True, **kwargs)


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def runtime_fingerprint(python, *inputs):
    # Neither the desktop commit nor ZIP metadata identifies a runtime change.
    digest = hashlib.sha256(python.encode("ascii"))
    for path in inputs:
        digest.update(b"\0" + path.name.encode("utf-8") + b"\0")
        digest.update(path.read_text(encoding="utf-8").encode("utf-8"))
    return digest.hexdigest()


def fetch(url, path, digest, size=None):
    if path.is_file() and (size is None or path.stat().st_size == size) and sha256(path) == digest:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    staged = path.with_name(path.name + ".partial")
    try:
        with urlopen(url, timeout=40) as response, staged.open("wb") as dest:
            if not response.geturl().startswith("https://"):
                raise RuntimeError("Pack asset redirected away from HTTPS")
            shutil.copyfileobj(response, dest, 1024 * 1024)
        if (size is not None and size != staged.stat().st_size) or sha256(staged) != digest:
            raise RuntimeError(f"Downloaded file did not match its pin: {path.name}")
        staged.replace(path)
    finally:
        staged.unlink(missing_ok=True)


def copy_windows_crt(interpreter):
    # Native wheels need the redistributable CRT on clean Windows installations.
    redist = Path(os.environ["VCToolsRedistDir"]) / "x64"
    dlls = sorted(redist.glob("Microsoft.VC*.CRT/*.dll"))
    if not dlls:
        raise RuntimeError("Run from an x64 Visual Studio developer shell with the MSVC CRT installed")
    for dll in dlls:
        shutil.copy2(dll, interpreter / dll.name)


def write_archive(bundle, archive):
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=5) as zip_file:
        for file in sorted(path for path in bundle.rglob("*") if path.is_file()):
            zip_file.write(file, file.relative_to(bundle).as_posix())


def extract_archive(archive, relocated, executable_mode):
    with zipfile.ZipFile(archive) as zip_file:
        entries = zip_file.infolist()
        zip_file.extractall(relocated)
        if executable_mode is not None:
            for entry in entries:
                if (entry.external_attr >> 16) & 0o111:
                    (relocated / entry.filename).chmod(executable_mode)
    return entries
