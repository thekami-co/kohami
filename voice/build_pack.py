"""Build a private pack from uv.lock, or assemble its release catalog."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from threading import Event, Timer
from urllib.parse import quote
import wave

from build_common import copy_windows_crt, extract_archive, fetch, run, runtime_fingerprint, write_archive

VOICE = Path(__file__).resolve().parent
PYTHON = "3.12.14"
OS = {"win32": "windows", "linux": "linux"}.get(sys.platform)
BACKENDS = ("nvidia", "amd")
PART_BYTES = 1_900_000_000  # GitHub releases limit individual assets to 2 GiB.
LICENSE = ("CPython PSF; CUDA/ROCm and other upstream terms "
           "and notices included in the verified runtime")
OFFLINE = dict(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1", HF_HUB_DISABLE_TELEMETRY="1",
               TORCH_FORCE_WEIGHTS_ONLY_LOAD="1")


def query(python, expression):
    return Path(run(python, "-I", "-c", expression, capture_output=True, text=True).stdout.strip())


def bundling_notices(bundle):
    source = bundle / "source"
    source.mkdir()
    for file in ("build_pack.py", "build_common.py", "pyproject.toml", "uv.lock"):
        shutil.copy2(VOICE / file, source / file)
    (bundle / "NOTICES.txt").write_text(
        "Kohami private speech runtime\n\n"
        "The Python distribution's notices are in python/. Dependency license notices are\n"
        "in the installed packages and their .dist-info directories.\n"
        "Torch components and bundled libraries retain their upstream notices.\n"
        "Model files are not redistributed in this pack; their upstream license\n"
        "information and exact downloads are shown by Kohami before installation.\n",
        encoding="utf-8",
    )


def split_archive(archive, out, revision):
    parts = []
    with archive.open("rb") as source:
        remaining = archive.stat().st_size
        while remaining:
            size = min(remaining, PART_BYTES)
            name = f"{archive.name}.{len(parts) + 1:03}"
            digest = hashlib.sha256()
            with (out / name).open("wb") as dest:
                left = size
                while left:
                    buf = source.read(min(left, 4 * 1024 * 1024))
                    if not buf:
                        raise RuntimeError("Pack archive truncated during release staging")
                    dest.write(buf)
                    digest.update(buf)
                    left -= len(buf)
            parts.append(dict(filename=name, bytes=size, sha256=digest.hexdigest(),
                              revision=revision, license=LICENSE))
            remaining -= size
    return parts


def build(args):
    if OS is None or platform.machine().lower() not in {"x86_64", "amd64"}:
        raise RuntimeError("Run the pack builder on native Linux or Windows x86-64")
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="kohami-pack-", dir=args.out.parent) as directory:
        scratch = Path(directory).resolve()
        env = dict(os.environ, UV_PROJECT_ENVIRONMENT=str(scratch / "build-env"),
                   UV_NO_CACHE="1", UV_LINK_MODE="hardlink")
        run("uv", "python", "install", "--no-bin", PYTHON, env=env)
        managed = Path(run("uv", "python", "find", "--managed-python", PYTHON,
                           capture_output=True, text=True, env=env).stdout.strip())
        run("uv", "sync", "--project", VOICE, "--locked", "--no-dev", "--python", managed,
            "--group", args.backend, "--no-binary-package", "pyworld", env=env)
        venv = scratch / "build-env" / ("Scripts/python.exe" if OS == "windows" else "bin/python")
        prefix = query(managed, "import sys; print(sys.base_prefix)")
        dependencies = query(venv, "import sysconfig; print(sysconfig.get_path('purelib'))")
        bundle = scratch / "bundle"
        interpreter = bundle / "python"
        ignore = shutil.ignore_patterns("__pycache__", "*.pyc")
        shutil.copytree(prefix, interpreter, symlinks=False, ignore=ignore)
        site = interpreter / ("Lib/site-packages" if OS == "windows" else "lib/python3.12/site-packages")
        site.mkdir(parents=True, exist_ok=True)
        for dependency in dependencies.iterdir():
            shutil.move(dependency, site / dependency.name)
        if OS == "windows":
            copy_windows_crt(interpreter)
        bundling_notices(bundle)
        shutil.copy2(VOICE / "worker.py", bundle / "worker.py")
        stem = f"kohami-voice-rvc-{args.backend}-{OS}-x86_64"
        archive = scratch / (stem + ".zip")
        write_archive(bundle, archive)
        shutil.rmtree(bundle)
        shutil.rmtree(scratch / "build-env")
        # Unzip under a path with spaces and Unicode, outside the build environment.
        relocated = scratch / "relocated voice é"
        entries = extract_archive(archive, relocated, 0o700 if OS == "linux" else None)
        unpacked_size = sum(entry.file_size for entry in entries)
        smoke(relocated, args.backend, args.models, require_gpu=args.require_gpu)
        shutil.rmtree(relocated)
        fingerprint = runtime_fingerprint(PYTHON, VOICE / "pyproject.toml", VOICE / "uv.lock", VOICE / "worker.py")
        record = dict(pack="rvc", backend=args.backend, os=OS, arch="x86_64", fingerprint=fingerprint,
                      unpacked_bytes=unpacked_size, parts=split_archive(archive, args.out, args.revision))
        (args.out / (stem + ".json")).write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")


def request(process, **record):
    payload = record.pop("payload", b"")
    header = json.dumps(dict(record, bytes=len(payload))).encode("utf-8")
    process.stdin.write(struct.pack("<I", len(header)) + header + payload)
    process.stdin.flush()


def response(process, request_id):
    size = process.stdout.read(4)
    if len(size) != 4:
        raise RuntimeError("Relocated voice worker closed unexpectedly")
    length, = struct.unpack("<I", size)
    if not 0 < length <= 1024 * 1024:
        raise RuntimeError("Invalid voice smoke response header length")
    raw = process.stdout.read(length)
    if len(raw) != length:
        raise RuntimeError("Relocated voice worker truncated its response header")
    header = json.loads(raw)
    if header["id"] != request_id:
        raise RuntimeError("Mismatched voice smoke response ID")
    count = header["bytes"]
    if type(count) is not int or not 0 <= count <= 16 * 1024 * 1024 or count % 2:
        raise RuntimeError("Invalid voice smoke response payload length")
    payload = process.stdout.read(count)
    if len(payload) != count:
        raise RuntimeError("Relocated voice worker truncated its response")
    return header, payload


SMOKE_FIXTURE = """
from pathlib import Path
import sys
import faiss
import numpy as np
import torch
from infer_rvc_python.lib.infer_pack.models import SynthesizerTrnMs256NSFsid

torch.manual_seed(1)
# Deterministic RVC weights exercise the real GPU models without packaging a personal voice.
config = [64, 16, 16, 16, 32, 2, 1, 3, 0.0, '1', [3], [[1, 3, 5]],
          [10, 8, 2, 2], 32, [20, 16, 4, 4], 1, 16, 32000]
net = SynthesizerTrnMs256NSFsid(*config, is_half=False)
del net.enc_q
torch.save(dict(config=config, weight=net.state_dict(), version='v1', f0=1), sys.argv[1])
index = faiss.IndexFlatL2(256)
index.add(np.random.default_rng(1).standard_normal((16, 256), dtype=np.float32))
faiss.write_index(index, str(Path(sys.argv[1]).with_suffix('.index')))
"""


def smoke(bundle, backend, model_root, require_gpu=False, *, python=None, sample_output=None):
    manifest = json.loads((VOICE / "assets.json").read_text(encoding="utf-8"))
    for asset in manifest["assets"]:
        fetch(asset["url"], model_root / asset["path"], asset["sha256"], asset["bytes"])
    models = model_root.resolve()
    assets = dict(hubert=str(models / "hubert"), rmvpe=str(models / "rmvpe.pt"))
    python = python or bundle / ("python/python.exe" if OS == "windows" else "python/bin/python3.12")
    worker = bundle / "worker.py"
    env = dict(os.environ, **OFFLINE)
    env["PATH"] = os.environ.get("SystemRoot", "C:\\Windows") + "\\System32" if OS == "windows" else "/usr/bin:/bin"
    for var in ("LD_LIBRARY_PATH", "LD_PRELOAD", "TORCH_FORCE_NO_WEIGHTS_ONLY_LOAD"):
        env.pop(var, None)
    run(python, "-I", "-c", """
import edge_tts, numpy, soundfile, torch, torchaudio
import faiss, pyworld, torchvision, transformers
from infer_rvc_python import BaseLoader
""", cwd=bundle, env=env, timeout=90)

    def exchange(child, checkpoint):
        request(child, id=1, op="load", assets=assets, backend=backend)
        header, payload = response(child, 1)
        if (header["op"] == "error" and not payload
                and header["message"].startswith(f"RVC could not run on a supported {backend.upper()} GPU.")):
            if require_gpu:
                raise RuntimeError(header["message"])
            request(child, id=2, op="speak", text="No audio should be returned.")
            refused, payload = response(child, 2)
            if refused["op"] != "error" or payload:
                raise RuntimeError(f"Voice worker synthesized without GPU: {refused}")
            print(f"Relocated {backend} pack refused speech without a GPU.", flush=True)
            return
        if header["op"] != "ready" or payload:
            raise RuntimeError(f"Relocated voice worker did not become ready: {header}")
        request(child, id=2, op="speak", text="No audio should be returned.")
        header, payload = response(child, 2)
        if (header["op"] != "error" or payload
                or header.get("message") != "Select an RVC voice before playing replies."):
            raise RuntimeError(f"Voice worker synthesized without a selected model: {header}")
        run(python, "-I", "-c", SMOKE_FIXTURE, checkpoint, cwd=bundle, env=env, timeout=90)
        request(child, id=3, op="load", assets=assets, backend=backend, rvc_model=str(checkpoint),
                rvc_index=str(checkpoint.with_suffix(".index")))
        header, payload = response(child, 3)
        if header["op"] != "ready" or payload:
            raise RuntimeError(f"Relocated voice worker could not load the selected model: {header}")
        request(child, id=4, op="speak", text="Hello, how are you?")
        audio = bytearray()
        while True:
            header, payload = response(child, 4)
            if header["op"] == "done" and not payload:
                break
            if header["op"] != "audio" or header["sample_rate"] != 32000:
                raise RuntimeError(f"Voice worker did not return converted audio: {header}")
            audio.extend(payload)
        if len(audio) <= 2000 or not any(audio):
            raise RuntimeError("Voice worker did not synthesize playable RVC audio")
        if sample_output is not None:
            with wave.open(str(sample_output), "wb") as output:
                output.setparams((1, 2, 32000, 0, "NONE", "not compressed"))
                output.writeframes(audio)
        print(f"Relocated {backend} pack converted voice on the GPU.", flush=True)

    with tempfile.TemporaryDirectory(prefix="kohami-voice-smoke-") as directory:
        checkpoint = Path(directory).resolve() / "fixture.pth"

        def requests(child):
            try:
                exchange(child, checkpoint)
            finally:
                child.stdin.close()

        smoke_worker([python, "-I", "-u", worker], bundle, env, requests, timeout=240)


def smoke_worker(command, cwd, env, exchange, timeout=180):
    with subprocess.Popen(command, cwd=cwd, env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        expired = Event()

        def kill_on_timeout():
            expired.set()
            child.kill()

        watchdog = Timer(timeout, kill_on_timeout)
        watchdog.start()
        try:
            exchange(child)
            if child.stdout.read(1) or child.wait() != 0:
                raise RuntimeError("Relocated voice worker did not exit cleanly")
        except Exception as error:
            if expired.is_set():
                raise RuntimeError("Relocated voice worker smoke timed out") from error
            raise
        finally:
            watchdog.cancel()
            watchdog.join()
            if child.poll() is None:
                child.kill()
        if expired.is_set():
            raise RuntimeError("Relocated voice worker smoke timed out")


def catalog(args):
    if not re.fullmatch(r"[\w.-]+/[\w.-]+", args.repo) or not re.fullmatch(r"[\w.-]+", args.tag):
        raise ValueError("Expected a GitHub owner/repository and a simple release tag")
    manifest = json.loads((VOICE / "assets.json").read_text(encoding="utf-8"))
    systems = ("linux", "windows")
    packs = {}
    shared = {}
    revisions = set()
    # Each native builder hashes its own smoke-tested archive before uploading metadata.
    for source in args.fragments:
        record = json.loads(source.read_text(encoding="utf-8"))
        system = record["os"]
        parts = record["parts"]
        if (system not in systems or record["arch"] != "x86_64" or not parts
                or not re.fullmatch(r"[0-9a-f]{64}", record.get("fingerprint", ""))
                or type(record["unpacked_bytes"]) is not int or record["unpacked_bytes"] <= 0):
            raise RuntimeError(f"Invalid runtime metadata in {source}")
        if "pack" in record or "backend" in record:
            if record["pack"] != "rvc" or record["backend"] not in BACKENDS:
                raise RuntimeError(f"Unknown runtime pack in {source}")
            key = record["backend"], system
            records = packs
            stem = f"kohami-voice-rvc-{record['backend']}-{system}-x86_64.zip"
        else:
            if len(parts) != 1:
                raise RuntimeError(f"Expected a single shared archive in {source}")
            key = system
            records = shared
            stem = f"kohami-voice-shared-{system}-x86_64.zip"
        if key in records:
            raise RuntimeError(f"Duplicate runtime for {key}")
        records[key] = record
        for index, part in enumerate(parts, 1):
            artifact = part.pop("filename")
            expected = stem if records is shared else f"{stem}.{index:03}"
            if artifact != expected:
                raise RuntimeError(f"Unexpected filename or order for {artifact}")
            if (type(part["bytes"]) is not int or not 0 < part["bytes"] <= PART_BYTES
                    or not re.fullmatch(r"[0-9a-f]{64}", part["sha256"])
                    or not part["revision"].strip() or not part["license"].strip()):
                raise RuntimeError(f"Invalid archive metadata for {artifact}")
            revisions.add(part["revision"])
            part["url"] = f"https://github.com/{args.repo}/releases/download/{quote(args.tag)}/{quote(artifact)}"
    if len(packs) != len(BACKENDS) * len(systems) or len(shared) != len(systems):
        raise RuntimeError("Shared, NVIDIA and AMD runtimes for both Linux and Windows are required")
    if len(revisions) != 1:
        raise RuntimeError("All runtime archives must come from the same revision")
    manifest["runtime_packs"] = [packs[key] for key in sorted(packs)]
    manifest["shared_runtimes"] = [shared[key] for key in sorted(shared)]
    args.out.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    pack = commands.add_parser("pack")
    pack.add_argument("backend", choices=BACKENDS)
    pack.add_argument("--require-gpu", action="store_true")
    pack.add_argument("--revision", required=True)
    pack.add_argument("--out", type=Path, default=Path("dist/voice").resolve())
    pack.add_argument("--models", type=Path, default=Path("dist/models").resolve())
    release = commands.add_parser("catalog")
    release.add_argument("--repo", required=True)
    release.add_argument("--tag", required=True)
    release.add_argument("--out", type=Path, required=True)
    release.add_argument("fragments", type=Path, nargs="+")
    args = parser.parse_args()
    {"pack": build, "catalog": catalog}[args.command](args)


if __name__ == "__main__":
    main()
