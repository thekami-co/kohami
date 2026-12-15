"""Bundle a built Kohami executable with its private, relocatable dictation runtime."""

import argparse
import io
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import subprocess
import sys
import tempfile
import wave
import zipfile

from build_pack import fetch
from worker import read_frame, send


VOICE = Path(__file__).resolve().parent
PYTHON = "3.11.18"
WINDOWS = sys.platform == "win32"
EXE = "kohami.exe" if WINDOWS else "kohami"
PYTHON_EXE = Path("python.exe" if WINDOWS else "bin/python3.11")
SITE = Path("Lib/site-packages" if WINDOWS else "lib/python3.11/site-packages")


def run(*args, **kwargs):
    return subprocess.run([str(arg) for arg in args], check=True, **kwargs)


def build(args):
    if sys.platform not in {"win32", "linux"} or platform.machine().lower() not in {"amd64", "x86_64"}:
        raise RuntimeError("Build the dictation runtime on native Linux or Windows x86-64")
    if not args.app.is_file():
        raise FileNotFoundError(f"Build Kohami first; the executable was not found at {args.app}")
    args.out.mkdir(parents=True, exist_ok=True)
    run("uv", "--no-config", "python", "install", "--no-bin", PYTHON)
    managed = Path(run("uv", "--no-config", "python", "find", "--managed-python", PYTHON,
                       capture_output=True, text=True).stdout.strip())
    prefix = Path(run(managed, "-I", "-X", "utf8", "-c", "import sys; print(sys.base_prefix)",
                      capture_output=True, text=True, encoding="utf-8")
                  .stdout.strip())
    target = f"kohami-dictation-{'windows' if WINDOWS else 'linux'}-x86_64.zip"
    with tempfile.TemporaryDirectory(prefix="kohami-dictation-build-", dir=args.out) as temp:
        scratch = Path(temp).resolve()
        bundle = scratch / "bundle"
        runtime = bundle / "dictation-runtime"
        python = runtime / "python"
        shutil.copytree(prefix, python, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
        if WINDOWS:
            crt = Path(os.environ["VCToolsRedistDir"]) / "x64"
            dlls = sorted(crt.glob("Microsoft.VC*.CRT/*.dll"))
            if not dlls:
                raise RuntimeError("Run from an x64 Visual Studio developer shell with the MSVC CRT installed")
            for dll in dlls:
                shutil.copy2(dll, python / dll.name)
        run("uv", "--no-config", "pip", "sync", "--python", python / PYTHON_EXE,
            "--target", python / SITE, "--only-binary", ":all:", "--require-hashes", "--link-mode", "copy",
            VOICE / "dictation-requirements.txt")
        shutil.copy2(VOICE / "dictation.py", runtime / "dictation.py")
        shutil.copy2(args.app, bundle / EXE)
        archive = scratch / target
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=5) as zip_file:
            for file in sorted(bundle.rglob("*")):
                if file.is_file():
                    zip_file.write(file, file.relative_to(bundle).as_posix())
        # Verify from the ZIP, not the staging copy or a developer interpreter.
        moved = scratch / "relocated dictation é"
        shutil.rmtree(bundle)
        with zipfile.ZipFile(archive) as zip_file:
            zip_file.extractall(moved)
            if not WINDOWS:
                for entry in zip_file.infolist():
                    if (entry.external_attr >> 16) & 0o111:
                        (moved / entry.filename).chmod(0o755)
        smoke(moved / "dictation-runtime", args.gpu_sample, scratch / "models", args.supertonic_models)
        archive.replace(args.out / target)
    print(f"Bundled {args.out / target}")


def gpu_requests(sample, models):
    with wave.open(str(sample), "rb") as source:
        if (source.getnchannels(), source.getsampwidth(), source.getframerate()) != (1, 2, 16000):
            raise ValueError("GPU smoke sample must be 16 kHz mono PCM16 WAV")
        if not 512 < source.getnframes() <= 16000 * 10:
            raise ValueError("GPU smoke sample must be short speech (at most 10 seconds)")
        pcm = source.readframes(source.getnframes())
        if len(pcm) != source.getnframes() * 2:
            raise ValueError("GPU smoke sample is truncated")
    pins = json.loads((VOICE / "dictation-assets.json").read_text(encoding="utf-8"))
    for asset in pins["files"]:
        url = f'{pins["base_url"]}/{pins["revision"]}/{asset["name"]}'
        fetch(url, models / asset["name"], asset["sha256"], asset["bytes"])
    assets = {name: str(models / file) for name, file in
              (("encoder", "encoder.onnx"), ("decoder", "decoder_joint.onnx"),
               ("tokenizer", "tokenizer.model"))}
    return [({"id": 2, "op": "load", "assets": assets}, b""),
            ({"id": 3, "op": "transcribe", "sample_rate": 16000}, pcm)]


def smoke(runtime, gpu_sample, models, supertonic_models):
    python = runtime / "python" / PYTHON_EXE
    script = runtime / "dictation.py"
    env = dict(os.environ)
    for var in ("PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "LD_LIBRARY_PATH", "LD_PRELOAD"):
        env.pop(var, None)
    env["PATH"] = (str(Path(env["SystemRoot"]) / "System32") if WINDOWS else "/usr/bin:/bin")
    # Import all native wheels using only the relocated interpreter before testing IPC.
    run(python, "-I", "-c", "import numpy, onnx, onnxruntime, onnxruntime_ep_webgpu, sentencepiece, soundfile",
        cwd=runtime, env=env, timeout=20)
    run(python, "-I", "-c", UNIT_CHECKS, script, cwd=runtime, env=env, timeout=20)
    frames = [({"id": 1, "op": "transcribe", "sample_rate": 16000}, b"")]
    if gpu_sample is None:
        frames.append(({"id": 2, "op": "load"}, b""))
    else:
        frames.extend(gpu_requests(gpu_sample, models))
    requests = bytearray()
    for header, pcm in frames:
        encoded = json.dumps(dict(header, bytes=len(pcm))).encode()
        requests.extend(struct.pack("<I", len(encoded)) + encoded + pcm)
    reply = run(python, "-I", "-u", script, input=requests, capture_output=True,
                cwd=runtime, env=env, timeout=180 if gpu_sample else 30).stdout
    offset = 0
    for request, _ in frames:
        request_id = request["id"]
        if len(reply) - offset < 4:
            raise RuntimeError("Relocated dictation worker closed before replying")
        length, = struct.unpack_from("<I", reply, offset)
        start = offset + 4
        offset = start + length
        if not 0 < length <= 1024 * 1024 or offset > len(reply):
            raise RuntimeError("Invalid relocated dictation response length")
        response = json.loads(reply[start:offset])
        if (response["id"], response["bytes"]) != (request_id, 0):
            raise RuntimeError(f"Invalid relocated worker response: {response}")
        if request_id == 1 and response["op"] == "error" and "load offline dictation" in response["message"]:
            continue
        if request_id == 2 and response["op"] == "ready":
            print("Relocated worker executed WebGPU on a physical GPU.")
            continue
        if (request_id == 2 and gpu_sample is None and response["op"] == "error"
                and "needs a physical GPU" in response["message"]):
            print("Relocated worker loaded the WebGPU plugin and rejected this GPU-less runner.")
            continue
        if request_id == 3 and response["op"] == "transcript" and "hello" in response["text"].lower():
            print("Relocated worker transcribed speech using the pinned GPU encoder and decoder.")
            continue
        raise RuntimeError(f"Relocated worker smoke failed: {response}")
    if offset < len(reply):
        raise RuntimeError("Unframed output from relocated dictation worker")
    smoke_supertonic(python, runtime, env, supertonic_models)


def smoke_supertonic(python, runtime, env, models):
    requests = io.BytesIO()
    model_dir = models.resolve() if models is not None else runtime
    send(requests, 1, "load", backend="supertonic", supertonic_dir=str(model_dir))
    if models is not None:
        send(requests, 2, "speak", text="Hello from Supertonic.")
    # Match the app, which embeds the worker source rather than shipping a second copy.
    script = (VOICE / "worker.py").read_text(encoding="utf-8")
    reply = run(python, "-I", "-X", "utf8", "-u", "-c", script, input=requests.getvalue(),
                capture_output=True, cwd=runtime, env=env, timeout=60).stdout
    responses = io.BytesIO(reply)
    expected = [(1, "error")] if models is None else [(1, "ready"), (2, "audio"), (2, "done")]
    for request_id, op in expected:
        frame = read_frame(responses)
        if frame is None:
            raise RuntimeError("Relocated Supertonic worker closed before replying")
        header, pcm = frame
        if (header["id"], header["op"]) != (request_id, op):
            raise RuntimeError(f"Relocated Supertonic worker smoke failed: {header}")
        if op == "audio":
            if header.get("sample_rate") != 44100 or not any(pcm):
                raise RuntimeError("Relocated Supertonic worker did not return audible 44.1 kHz PCM")
        elif pcm:
            raise RuntimeError("Unexpected PCM from relocated Supertonic worker")
        if op == "error" and not header.get("message", "").startswith("Supertonic model files are missing."):
            raise RuntimeError(f"Relocated Supertonic worker smoke failed: {header}")
    if responses.read(1):
        raise RuntimeError("Unframed output from relocated Supertonic worker")
    if models is not None:
        print("Relocated worker synthesized speech on CPU using the installed Supertonic model.")


UNIT_CHECKS = """
import runpy
import sys
import numpy as np

worker = runpy.run_path(sys.argv[1])
features = worker['Features'](np)
# Centered reflection adds one frame at an exact hop boundary. Silence must stay
# finite and normalize to zero despite the log floor and zero sample variance.
silence = features(bytes(1600 * 2))
assert silence.shape == (1, 128, 11) and silence.dtype == np.float32
np.testing.assert_allclose(silence, 0, atol=2e-6)
samples = np.rint(12000 * np.sin(np.arange(1599) * (2 * np.pi * 440 / 16000))).astype('<i2')
speech = features(samples.tobytes())
assert speech.shape == (1, 128, 10)
np.testing.assert_allclose(speech.mean(axis=-1), 0, atol=1e-3)
np.testing.assert_allclose(speech[:, 15:35, :].std(axis=-1, ddof=1), 1, atol=0.01)

# The transducer may emit multiple tokens at a frame. Blank advances one frame
# but must discard the new predictor state instead of skipping the next token.
blank = worker['BLANK']
class Predictor:
    def run(self, _names, inputs):
        frame = int(inputs['encoder_outputs'][0, 0, 0])
        state = int(inputs['input_states_1'][0, 0, 0])
        token = int(inputs['targets'][0, 0])
        result, state = {
            (0, 0, blank): (7, 1), (0, 1, 7): (8, 2), (0, 2, 8): (blank, 99),
            (1, 2, 8): (9, 3), (1, 3, 9): (blank, 99),
        }[frame, state, token]
        scores = np.zeros((1, 1, 1, blank + 1), dtype=np.float32)
        scores[0, 0, 0, result] = 1
        next_state = np.full((2, 1, 640), state, dtype=np.float32)
        return scores, next_state, next_state
assert worker['greedy_tokens'](np, Predictor(), np.array([[[0, 1]]], dtype=np.float32), 2) == [7, 8, 9]
"""


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=Path("target/release") / EXE,
                        help="Path to the compiled Kohami executable")
    parser.add_argument("--out", type=Path, default=Path("dist/dictation"))
    parser.add_argument("--require-gpu", action="store_true", help="Require real-model GPU transcription")
    parser.add_argument("--gpu-sample", type=Path, help="Short 16 kHz mono PCM16 WAV containing 'hello'")
    parser.add_argument("--supertonic-models", type=Path,
                        help="Run real CPU inference with an installed Supertonic 3 models directory")
    args = parser.parse_args()
    if args.require_gpu != (args.gpu_sample is not None):
        parser.error("--require-gpu and --gpu-sample must be supplied together")
    if args.supertonic_models is not None and not args.supertonic_models.is_dir():
        parser.error("--supertonic-models must be an installed Supertonic 3 models directory")
    build(args)
