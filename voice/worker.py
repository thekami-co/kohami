import asyncio
import io
import json
import os
from pathlib import Path
import struct
import sys

MAX_HEADER = 1024 * 1024
MAX_AUDIO = 16 * 1024 * 1024
_aria_request_active = False


class VoiceError(Exception):
    pass


def gpu_error(backend):
    if backend == "amd":
        driver = ("Install AMD Software 26.2.2 or later on Windows 11."
                  if sys.platform == "win32" else
                  "Use a ROCm 6.4-supported Radeon GPU, install a compatible AMD driver, and grant access to /dev/kfd and /dev/dri.")
        return f"RVC could not run on a supported AMD GPU. {driver}"
    return "RVC could not run on a supported NVIDIA GPU. Install a driver compatible with CUDA 12.8."


def rvc_device(torch, backend):
    expected = ("amd" if torch.version.hip else "nvidia" if torch.version.cuda else None)
    if expected != backend:
        raise VoiceError("This RVC runtime does not match the installed GPU backend. Reinstall voice.")
    try:
        count = torch.cuda.device_count()
    except RuntimeError:
        count = 0
    for index in range(count):
        device = torch.device("cuda", index)  # ROCm uses PyTorch's CUDA device interface.
        try:
            value = torch.ones((32, 32), device=device)
            if (value @ value)[0, 0].item() == 32:
                torch.cuda.set_device(device)
                return device
        except RuntimeError:
            continue
    raise VoiceError(gpu_error(backend))


def block_network(event, args):
    if event in {"subprocess.Popen", "os.system"}:
        raise RuntimeError("Voice inference cannot launch subprocesses")
    if not _aria_request_active and event in {"socket.connect", "socket.getaddrinfo",
                                              "socket.gethostbyname", "socket.gethostbyaddr"}:
        raise RuntimeError("Voice inference is offline")


def aria_audio(text):
    global _aria_request_active
    try:
        from edge_tts import Communicate
    except ImportError:
        raise VoiceError("Microsoft Aria needs an updated voice runtime. Repair voice support.") from None
    import soundfile

    async def fetch():
        async for chunk in Communicate(text, "en-US-AriaNeural", connect_timeout=10,
                                       receive_timeout=20).stream():
            if chunk["type"] == "audio":
                if audio.tell() + len(chunk["data"]) > MAX_AUDIO:
                    raise VoiceError("Microsoft Aria returned too much audio for one reply.")
                audio.write(chunk["data"])

    with io.BytesIO() as audio:
        try:
            _aria_request_active = True
            asyncio.run(asyncio.wait_for(fetch(), timeout=45))
        except VoiceError:
            raise
        except Exception:
            raise VoiceError("Microsoft Aria couldn’t generate speech. Check your connection and retry.") from None
        finally:
            _aria_request_active = False
        audio.seek(0)
        try:
            return soundfile.read(audio, dtype="float32")
        except soundfile.LibsndfileError:
            raise VoiceError("Microsoft Aria returned unreadable audio.") from None


def read_frame(reader):
    size = reader.read(4)
    if not size:
        return None
    if len(size) != 4:
        raise EOFError
    length, = struct.unpack("<I", size)
    if not 0 < length <= MAX_HEADER:
        raise ValueError("Invalid frame length")
    header = json.loads(reader.read(length).decode("utf-8"))
    count = header["bytes"]
    if type(count) is not int or not 0 <= count <= MAX_AUDIO or count % 2:
        raise ValueError("Invalid PCM length")
    if type(header["id"]) is not int or not 0 <= header["id"] < 2**64:
        raise ValueError("Invalid request ID")
    pcm = reader.read(count)
    if len(pcm) != count:
        raise EOFError
    return header, pcm


def send(writer, request_id, op, pcm=b"", **fields):
    header = json.dumps(dict(id=request_id, op=op, bytes=len(pcm), **fields),
                        ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if not 0 < len(header) <= MAX_HEADER or len(pcm) > MAX_AUDIO:
        raise VoiceError("Voice output exceeded the local worker limit.")
    writer.write(struct.pack("<I", len(header)))
    writer.write(header)
    writer.write(pcm)
    writer.flush()


def local_file(path):
    file = Path(path)
    if not file.is_absolute() or not file.is_file():
        raise VoiceError("A required local voice file is missing. Repair the voice installation or reselect your custom voice.")
    return file


def fingerprint(path):
    stat = local_file(path).stat()
    return stat.st_ino, stat.st_size, stat.st_mtime_ns


class Conversion:
    def __init__(self, paths, device, model, index, *, pitch, index_mix):
        from infer_rvc_python import BaseLoader
        from infer_rvc_python.lib.rmvpe import RMVPE
        from infer_rvc_python.main import load_hu_bert
        import torch

        hubert = Path(paths["hubert"])
        local_file(hubert / "config.json")
        local_file(hubert / "model.safetensors")
        rmvpe = local_file(paths["rmvpe"])
        self.torch = torch
        self.device = device
        self.engine = BaseLoader(only_cpu=False)
        config = self.engine.config
        if torch.device(config.device).type != "cuda":
            raise VoiceError("RVC requires GPU inference; the conversion engine selected an unsupported device.")
        config.device = str(device)
        self.engine.hu_bert_model = load_hu_bert(config, str(hubert))
        self.pitch = RMVPE(str(rmvpe), is_half=config.is_half, device=config.device)
        self.check_device(self.engine.hu_bert_model)
        self.check_device(self.pitch.model)
        if model:
            index = local_file(index) if index and index_mix else None
            self.load_voice(local_file(model), index, pitch, index_mix)

    def check_device(self, module):
        if any(param.device != self.device for param in module.parameters()):
            raise VoiceError("RVC models could not be placed on the selected GPU.")

    def load_voice(self, model, index, pitch, index_mix):
        from infer_rvc_python.lib.infer_pack.models import (
            SynthesizerTrnMs256NSFsid, SynthesizerTrnMs256NSFsid_nono,
            SynthesizerTrnMs768NSFsid, SynthesizerTrnMs768NSFsid_nono,
        )
        from infer_rvc_python.root_pipe import VC

        self.files = {path: fingerprint(path) for path in (model, index) if path}
        if model.suffix.lower() != ".pth":
            raise VoiceError("Choose an RVC WebUI v1 or v2 inference .pth file.")
        torch = self.torch
        try:
            checkpoint = torch.load(model, map_location="cpu", weights_only=True)
        except Exception:
            raise VoiceError("This RVC checkpoint could not be read safely. Choose a trusted RVC WebUI inference .pth file.") from None
        dimension = self.validate_checkpoint(checkpoint, torch)
        config = self.engine.config
        args = checkpoint["config"]
        weights = checkpoint["weight"]
        self.version = checkpoint.get("version", "v1")
        self.f0 = checkpoint.get("f0", 1)
        self.rate = args[-1]
        args[-3] = self.speakers = weights["emb_g.weight"].shape[0]
        generator = {
            (256, 1): SynthesizerTrnMs256NSFsid, (256, 0): SynthesizerTrnMs256NSFsid_nono,
            (768, 1): SynthesizerTrnMs768NSFsid, (768, 0): SynthesizerTrnMs768NSFsid_nono,
        }[dimension, self.f0]
        try:
            self.generator = generator(*args, is_half=config.is_half) if self.f0 else generator(*args)
            del self.generator.enc_q
            if self.generator.load_state_dict(weights, strict=False).missing_keys:
                raise VoiceError("This RVC checkpoint is missing weights required for inference.")
        except VoiceError:
            raise
        except (RuntimeError, TypeError, ValueError, IndexError):
            raise VoiceError("This RVC checkpoint has invalid or incompatible inference weights.") from None
        del checkpoint, weights
        dtype = torch.float16 if config.is_half else torch.float32
        self.generator.eval().to(device=self.device, dtype=dtype)
        self.check_device(self.generator)
        self.pipe = VC(self.rate, config)
        self.pipe.model_rmvpe = self.pitch
        self.engine.apply_conf(tag="agent", file_model=str(model), pitch_lvl=pitch,
                               pitch_algo="rmvpe", envelope_ratio=0.5)
        self.index = self.vectors = None
        self.index_rate = index_mix / 100 if index else 0.0
        if index:
            self.index, self.vectors = self.load_index(index, dimension)

    @staticmethod
    def load_index(index, dimension):
        import faiss

        if index.suffix.lower() != ".index":
            raise VoiceError("Choose a matching FAISS .index file.")
        try:
            with index.open("rb") as file:
                search_index = faiss.read_index(faiss.PyCallbackIOReader(file.read))
        except Exception:
            raise VoiceError("This FAISS index is unreadable.") from None
        if search_index.d != dimension or search_index.ntotal == 0:
            raise VoiceError(f"The FAISS index must be nonempty and contain {dimension}-dimensional vectors for this voice.")
        try:
            return search_index, search_index.reconstruct_n(0, search_index.ntotal)
        except Exception:
            raise VoiceError("The FAISS index cannot reconstruct its voice vectors. Choose a matching RVC index.") from None

    @staticmethod
    def validate_checkpoint(checkpoint, torch):
        if not isinstance(checkpoint, dict):
            raise VoiceError("This is not an RVC WebUI inference checkpoint.")
        dimension = {"v1": 256, "v2": 768}.get(checkpoint.get("version", "v1"))
        config = checkpoint.get("config")
        weights = checkpoint.get("weight")
        if (dimension is None or type(config) is not list or len(config) != 18
                or not isinstance(weights, dict) or not weights
                or checkpoint.get("f0", 1) not in (0, 1)
                or type(config[-1]) is not int or config[-1] not in (32000, 40000, 48000)):
            raise VoiceError("Unsupported RVC version, configuration or sample rate. Use a WebUI v1/v2 inference checkpoint.")
        embed = weights.get("emb_g.weight")
        phone = weights.get("enc_p.emb_phone.weight")
        if (not all(isinstance(t, torch.Tensor) for t in weights.values())
                or not isinstance(embed, torch.Tensor) or embed.ndim != 2
                or not 0 < embed.shape[0] or embed.shape[1] != config[-2]
                or not isinstance(phone, torch.Tensor) or phone.ndim != 2 or phone.shape[1] != dimension):
            raise VoiceError("This RVC checkpoint has invalid or incompatible inference weights.")
        return dimension

    def convert(self, samples, sample_rate):
        import numpy as np

        if any(fingerprint(path) != previous for path, previous in self.files.items()):
            raise VoiceError("The RVC voice files changed. Select your voice again.")
        with self.torch.inference_mode():
            result, rate = self.engine.infer(
                task_id="agent", params=self.engine.model_config["agent"],
                n_spk=self.speakers, tgt_sr=self.rate, net_g=self.generator,
                pipe=self.pipe, cpt=None, version=self.version, if_f0=self.f0,
                index_rate=self.index_rate,
                index=self.index, big_npy=self.vectors, inp_f0=None,
                input_audio_path=(samples, sample_rate),
                overwrite=False, type_output="array",
            )
        result = np.asarray(result)
        if result.ndim != 1 or not result.size or not np.isfinite(result).all():
            raise VoiceError("Custom voice conversion did not produce playable mono audio.")
        if np.issubdtype(result.dtype, np.floating):
            result = np.rint(np.clip(result, -1.0, 1.0) * 32767)
        if result.dtype != np.dtype("<i2"):
            result = np.clip(result, -32768, 32767).astype("<i2", copy=False)
        return result.tobytes(), int(rate)


class Models:
    def __init__(self, request):
        self.backend = request["backend"]
        if self.backend == "amd":
            # Prefer low startup latency over tuning convolutions for each new utterance shape.
            os.environ.setdefault("MIOPEN_FIND_MODE", "FAST")
            if sys.platform == "linux":
                # ROCm fails to load GPU kernels if inherited TMPDIR no longer exists.
                from tempfile import gettempdir

                os.environ["TMPDIR"] = gettempdir()
        try:
            import torch
        except OSError:
            raise VoiceError(gpu_error(self.backend)) from None
        device = rvc_device(torch, self.backend)
        paths = request["assets"]
        custom = request.get("rvc_model")
        pitch = request.get("rvc_pitch", 6)
        index_mix = request.get("rvc_index_mix", 90)
        if type(pitch) is not int or not -12 <= pitch <= 12:
            raise VoiceError("RVC pitch must be between −12 and +12 semitones.")
        if type(index_mix) is not int or not 0 <= index_mix <= 100:
            raise VoiceError("RVC index mix must be between 0% and 100%.")
        try:
            conversion = Conversion(paths, device, custom, request.get("rvc_index"),
                                    pitch=pitch, index_mix=index_mix)
        except VoiceError:
            raise
        except Exception:
            raise VoiceError("Could not load RVC on the GPU. Repair voice or select a compatible RVC model.") from None
        self.conversion = conversion if custom else None

    def speak(self, text):
        if not self.conversion:
            raise VoiceError("Select an RVC voice before playing replies.")
        samples, sample_rate = aria_audio(text)
        try:
            return self.conversion.convert(samples, sample_rate)
        except VoiceError:
            raise
        except RuntimeError:
            raise VoiceError(f"RVC conversion stopped on the GPU. {gpu_error(self.backend)}") from None
        except Exception:
            raise VoiceError("RVC conversion failed. Try again or select a compatible RVC model.") from None


class Supertonic:
    def __init__(self, model_dir):
        try:
            from supertonic import TTS
        except ImportError:
            raise VoiceError("Offline voice needs an updated Kohami desktop bundle.") from None

        model_dir = Path(model_dir)
        if not model_dir.is_absolute():
            raise VoiceError("Supertonic requires an absolute path to its local models.")
        try:
            # The pinned SDK uses ONNX Runtime's CPUExecutionProvider.
            self.tts = TTS(model="supertonic-3", model_dir=model_dir, auto_download=False)
            self.style = self.tts.get_voice_style("F1")
        except FileNotFoundError:
            raise VoiceError("Supertonic model files are missing. Install or repair offline voice in Voice Settings.") from None

    def speak(self, text):
        import numpy as np

        samples, _ = self.tts.synthesize(text, voice_style=self.style)
        if samples.size > MAX_AUDIO // 2:
            raise VoiceError("Voice output exceeded the local worker limit.")
        if samples.ndim != 2 or samples.shape[0] != 1 or not samples.size or not np.isfinite(samples).all():
            raise VoiceError("Supertonic did not produce playable mono audio.")
        np.clip(samples, -1.0, 1.0, out=samples)
        samples *= 32767
        np.rint(samples, out=samples)
        return samples.astype("<i2").tobytes(), int(self.tts.sample_rate)


def serve(reader, writer):
    errors = {
        "load": "Could not load local voice models. Repair the voice installation and retry.",
        "speak": "Could not synthesize this answer. Try Read aloud again.",
    }
    models = None
    while (frame := read_frame(reader)) is not None:
        request, pcm = frame
        request_id, op = request["id"], request["op"]
        if op not in errors or pcm:
            raise ValueError("Invalid worker request")
        try:
            if op == "load":
                models = None
                models = (Supertonic(request["supertonic_dir"]) if request["backend"] == "supertonic"
                          else Models(request))
                send(writer, request_id, "ready")
            elif models is None:
                raise VoiceError("Local voice is not loaded. Retry to start a fresh worker.")
            else:
                data, rate = models.speak(request["text"])
                send(writer, request_id, "audio", data, sample_rate=rate)
                send(writer, request_id, "done")
        except VoiceError as error:
            send(writer, request_id, "error", message=str(error))
        except Exception:
            send(writer, request_id, "error", message=errors[op])


def main():
    os.environ["TORCH_FORCE_WEIGHTS_ONLY_LOAD"] = "1"
    os.environ.pop("TORCH_FORCE_NO_WEIGHTS_ONLY_LOAD", None)
    # Native dependencies can write to fd 1; keep the framed pipe separate.
    with os.fdopen(os.dup(sys.stdout.fileno()), "wb") as protocol:
        os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
        # SciPy lazily imports numpy.testing, which probes CPU features via a subprocess.
        import numpy.testing

        sys.addaudithook(block_network)
        serve(sys.stdin.buffer, protocol)


if __name__ == "__main__":
    try:
        main()
    except (BrokenPipeError, EOFError, ValueError, KeyError, TypeError):
        # Never put request data, audio, or checkpoint paths in diagnostics.
        print("Local voice protocol closed.", file=sys.stderr)
        sys.exit(1)
