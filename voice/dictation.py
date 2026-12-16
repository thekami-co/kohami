"""Private, offline RNN-T dictation worker for the pinned Parakeet FP32 export."""

import hashlib
import json
import math
import os
from pathlib import Path
import struct
import sys
import tempfile


RATE = 16_000
MAX_AUDIO = 60 * RATE * 2
MAX_HEADER = 1024 * 1024
BLANK = 1024
FFT, WINDOW, HOP, MELS = 512, 400, 160, 128
ENCODER_SHA256 = "50083dd0b2af503b87ea8fcf9fd7d7dc15dda3130e4113017c8b37ed00418ba4"
CPU_EP = "CPUExecutionProvider"
# Opset 17, y = MatMul(a, b). Both 2x2 FP32 inputs are dynamic values.
PROBE_GRAPH = bytes.fromhex(
    "08083a590a110a01780a017912017a22064d61744d756c120570726f6265"
    "5a130a0178120e0a0c080112080a0208020a020802"
    "5a130a0179120e0a0c080112080a0208020a020802"
    "62130a017a120e0a0c080112080a0208020a02080242021011"
)


class DictationError(Exception):
    pass


def forbid_network(event, _args):
    if event in {"socket.connect", "socket.getaddrinfo", "socket.gethostbyname",
                 "socket.gethostbyaddr", "subprocess.Popen", "os.system"}:
        # Windows platform detection catches OSError and falls back without running `ver`.
        raise PermissionError("Dictation is offline")


def require(condition, message):
    if not condition:
        raise DictationError(message)


def asset_paths(assets):
    paths = []
    for key in ("encoder", "decoder", "tokenizer"):
        value = assets.get(key) if isinstance(assets, dict) else None
        path = Path(value) if isinstance(value, str) else None
        require(path is not None and path.is_absolute() and path.is_file(),
                f"The dictation {key} is missing. Reinstall dictation in Voice Settings.")
        if key != "tokenizer":
            require(path.with_suffix(path.suffix + ".data").is_file(),
                    f"Dictation {key} weights are missing. Reinstall dictation in Voice Settings.")
        paths.append(path)
    return paths


class Features:
    def __init__(self, np):
        self.np = np
        hann = (0.5 - 0.5 * np.cos((2 * np.pi / WINDOW) * np.arange(WINDOW))).astype(np.float32)
        self.window = np.pad(hann, ((FFT - WINDOW) // 2,) * 2)
        freq = np.linspace(0, RATE / 2, FFT // 2 + 1, dtype=np.float32)
        # Slaney uses 200/3 Hz per mel below 1 kHz, then logarithmic spacing.
        logstep = math.log(6.4) / 27
        bank = np.linspace(0, 15 + math.log((RATE / 2) / 1_000) / logstep,
                           MELS + 2, dtype=np.float32)
        hz = np.where(bank < 15, (200 / 3) * bank, 1_000 * np.exp(logstep * (bank - 15)))
        spans = np.diff(hz)
        slopes = hz[None, :] - freq[:, None]
        self.filters = (np.maximum(0, np.minimum(-slopes[:, :-2] / spans[:-1],
                                                  slopes[:, 2:] / spans[1:]))
                        * (2 / (hz[2:] - hz[:-2])))

    def __call__(self, pcm):
        np = self.np
        samples = np.frombuffer(pcm, dtype="<i2").astype(np.float32)
        samples *= 1 / 32768
        padded = np.pad(samples, (FFT // 2,) * 2, mode="reflect")
        windows = np.lib.stride_tricks.sliding_window_view(padded, FFT)[::HOP]
        spectra = np.fft.rfft(windows * self.window)
        power = np.abs(spectra)
        np.square(power, out=power)
        mel = (power @ self.filters).T
        mel += 2**-24
        np.log(mel, out=mel)
        # torchaudio's reference export normalizes each mel bin across time using sample stddev.
        mel -= mel.mean(axis=1, keepdims=True, dtype=np.float64).astype(np.float32)
        mel /= mel.std(axis=1, keepdims=True, ddof=1) + 1e-5
        return np.ascontiguousarray(mel[None, :, :])


# The export stores some dynamic zero/false fills as ConstantOfShape and applies these
# four bool layout ops to the time mask. The WebGPU plugin lacks those kernels. Expand
# and int32 layout operations are equivalent; no weight, activation, or mask is downcast.
MASK_LAYOUT_OPS = {"/Slice": "Slice", "/Slice_1": "Slice", "/Tile": "Tile",
                   "/Transpose_1": "Transpose"}
SHAPE_MATH = {"Add", "Cast", "Concat", "Equal", "Expand", "Gather", "Identity", "Mul",
              "Reshape", "Slice", "Squeeze", "Sub", "Unsqueeze", "Where"}


def encoder_for_webgpu(path):
    import onnx
    from onnx import TensorProto as T, helper

    original = path.read_bytes()
    require(hashlib.sha256(original).hexdigest() == ENCODER_SHA256,
            "The dictation encoder does not match the supported model. Reinstall dictation in Voice Settings.")
    model = onnx.load_model_from_string(original)
    del original
    nodes = []
    for node in model.graph.node:
        if node.op_type == "ConstantOfShape":
            fill = T()
            fill.CopyFrom(node.attribute[0].t)
            fill.name = node.name + "/kai_fill"
            fill.ClearField("dims")  # the exported fill is one element; Expand expects a scalar
            model.graph.initializer.append(fill)
            nodes.append(helper.make_node("Expand", [fill.name, node.input[0]], node.output,
                                          name=node.name))
        elif MASK_LAYOUT_OPS.get(node.name) == node.op_type:
            source, target = node.input[0], node.output[0]
            before, after = node.name + "/kai_in", node.name + "/kai_out"
            nodes.append(helper.make_node("Cast", [source], [before], name=before, to=T.INT32))
            node.input[0], node.output[0] = before, after
            nodes.append(node)
            nodes.append(helper.make_node("Cast", [after], [target], name=after, to=T.BOOL))
        else:
            nodes.append(node)
    model.graph.ClearField("node")
    model.graph.node.extend(nodes)

    # Only dimension-derived integers/bools may be scheduled by ORT on the host.
    # Model values and float weights are never seeds; Range and mask operations are
    # deliberately not approved just because their inputs happen to be integers.
    integers = {T.INT32, T.INT64, T.BOOL}

    def small_constant(tensor):
        return (tensor.data_type in integers and not tensor.external_data and
                len(tensor.dims) <= 1 and math.prod(tensor.dims) <= 8)

    metadata = {tensor.name for tensor in model.graph.initializer if small_constant(tensor)}
    metadata.add("length")
    allowed = {}
    for node in model.graph.node:
        op = node.op_type
        if op == "Constant" and small_constant(node.attribute[0].t):
            metadata.update(node.output)
        elif (op == "Shape" or
              (op in SHAPE_MATH and all(value in metadata for value in node.input if value) and
               (op != "Cast" or node.attribute[0].i in integers))):
            allowed[node.name] = op
            metadata.update(node.output)
    return model.SerializeToString(), allowed


def verify_encoder_assignment(session, profile_path, allowed, gpu_ep):
    message = "This GPU driver cannot run the dictation encoder without CPU inference. Update the graphics driver."
    for subgraph in session.get_provider_graph_assignment_info():
        if subgraph.ep_name != gpu_ep:
            require(subgraph.ep_name == CPU_EP and all(
                allowed.get(node.name) == node.op_type for node in subgraph.get_nodes()), message)

    # Inspect the actual post-optimization execution as well. This file contains
    # only kernel metadata for synthetic silence; runtime requests are not profiled.
    with open(profile_path, encoding="utf-8") as profile:
        events = json.load(profile)
    required = {"Conv", "MatMul"}
    for event in events:
        name = event["name"]
        if event["cat"] != "Node" or not name.endswith("_kernel_time"):
            continue
        args = event["args"]
        op = args["op_name"]
        if args.get("provider") == gpu_ep:
            required.discard(op)
        else:
            require(args.get("provider") == CPU_EP and allowed.get(name.removesuffix("_kernel_time")) == op,
                    message)
            require(all(tag in {"int32", "int64", "bool"} and len(dims) <= 1 and math.prod(dims) <= 8
                        for field in ("input_type_shape", "output_type_shape")
                        for tensor in args[field] for tag, dims in tensor.items()), message)
    require(not required, message)


def _encode(np, session, features):
    hidden, length = session.run(["outputs", "encoded_lengths"], {
        "audio_signal": features, "length": np.array([features.shape[-1]], dtype=np.int64),
    })
    return hidden, int(length[0])


class Gpu:
    def __init__(self):
        os.environ["ORT_WEBGPU_EP_ALLOW_SOFTWARE_ADAPTER"] = "0"
        os.environ["OPENBLAS_NUM_THREADS"] = "1"
        try:
            import numpy
            import onnxruntime as ort
            import onnxruntime_ep_webgpu as webgpu
        except ImportError:
            raise DictationError("The private GPU runtime is incomplete. Reinstall the Kohami desktop app.") from None
        self.ort, self.np, self.name = ort, numpy, webgpu.get_ep_name()
        self.help = ("Install a current GPU driver that supports Vulkan, then restart Kohami."
                     if sys.platform == "win32" else
                     "Install the Vulkan loader and a current Vulkan driver for your GPU, then restart Kohami.")
        ort.set_default_logger_severity(4)
        try:
            ort.register_execution_provider_library("kai_webgpu", webgpu.get_library_path())
        except (RuntimeError, OSError):
            raise DictationError(f"Dictation could not start the bundled WebGPU provider. {self.help}") from None
        self.device = next((item for item in ort.get_ep_devices() if item.ep_name == self.name
                            and item.device.type == ort.OrtHardwareDeviceType.GPU
                            and item.device.vendor_id not in {0, 0x1414, 0x1AE0, 0x10005}), None)
        require(self.device is not None, f"Dictation needs a physical GPU. {self.help}")

    def _open_session(self, graph, opts):
        ort = self.ort
        opts.log_severity_level = 4
        opts.intra_op_num_threads = 1
        opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_BASIC
        # The Windows wheel also ships D3D12 with a preview Agility SDK; using
        # Vulkan explicitly avoids activating that runtime or requiring Developer Mode.
        opts.add_provider_for_devices([self.device], {
            "dawnBackendType": "Vulkan", "powerPreference": "high-performance",
            "preferredLayout": "NCHW", "enableInt64": "1", "preserveDevice": "1",
        })
        session = ort.InferenceSession(graph, opts, enable_fallback=False, read_config_from_model=False)
        require(self.name in session.get_providers(), f"Dictation could not start WebGPU. {self.help}")
        return session

    def session(self, graph):
        opts = self.ort.SessionOptions()
        opts.add_session_config_entry("session.disable_cpu_ep_fallback", "1")
        return self._open_session(graph, opts)

    def encoder(self, path):
        np = self.np
        graph, metadata = encoder_for_webgpu(path)
        with tempfile.TemporaryDirectory(prefix="kohami-dictation-") as stage:
            try:
                opts = self.ort.SessionOptions()
                opts.add_session_config_entry("session.model_external_initializers_file_folder_path", str(path.parent))
                opts.add_session_config_entry("session.record_ep_graph_assignment_info", "1")
                opts.enable_profiling = True
                opts.profile_file_prefix = str(Path(stage) / "shape")
                session = self._open_session(graph, opts)
                hidden, frames = _encode(np, session, np.zeros((1, MELS, 101), dtype=np.float32))
                profile = session.end_profiling()
            except Exception:
                raise DictationError("The dictation encoder could not load or execute on your GPU. "
                                      "Free GPU memory, update the graphics driver, or reinstall dictation.") from None
            verify_encoder_assignment(session, profile, metadata, self.name)
        require(frames == 13 and hidden.shape == (1, 1024, 13) and np.isfinite(hidden).all(),
                "Your GPU returned an invalid dictation encoder result. Update the graphics driver.")
        return session, hidden

    def probe(self):
        np = self.np
        try:
            session = self.session(PROBE_GRAPH)
            result, = session.run(None, {"x": np.array([[1, 2], [3, 4]], dtype=np.float32),
                                         "y": np.array([[5, 6], [7, 8]], dtype=np.float32)})
        except Exception:
            raise DictationError(f"Dictation could not execute a WebGPU test on your GPU. {self.help}") from None
        require(np.array_equal(result, [[19, 22], [43, 50]]),
                f"Your GPU returned an invalid WebGPU test result. {self.help}")


def decoder_inputs(np, encoded_frame):
    h = np.zeros((2, 1, 640), dtype=np.float32)
    return {"encoder_outputs": encoded_frame, "targets": np.array([[BLANK]], dtype=np.int32),
            "target_length": np.array([1], dtype=np.int32),
            "input_states_1": h, "input_states_2": h}


DECODER_OUTPUTS = ["outputs", "output_states_1", "output_states_2"]


def greedy_tokens(np, decoder, hidden, frames):
    inputs = decoder_inputs(np, None)
    tokens = []
    for t in range(frames):
        inputs["encoder_outputs"] = np.ascontiguousarray(hidden[:, :, t:t + 1])
        for _ in range(10):
            scores, next_h, next_c = decoder.run(DECODER_OUTPUTS, inputs)
            token = int(scores[0, 0, 0].argmax())
            if token == BLANK:
                break
            tokens.append(token)
            inputs["targets"][0, 0] = token
            inputs["input_states_1"], inputs["input_states_2"] = next_h, next_c
    return tokens


class Parakeet:
    def __init__(self, gpu, paths):
        import sentencepiece as spm

        encoder_path, decoder_path, tokenizer_path = paths
        self.np = np = gpu.np
        self.features = Features(np)
        self.encoder, hidden = gpu.encoder(encoder_path)
        try:
            self.decoder = gpu.session(decoder_path)
            result = self.decoder.run(DECODER_OUTPUTS, decoder_inputs(np, hidden[:, :, :1]))
        except Exception:
            raise DictationError("The dictation decoder could not run entirely on your GPU. "
                                  "Update the graphics driver or reinstall dictation.") from None
        require([item.shape for item in result] == [(1, 1, 1, BLANK + 1), (2, 1, 640), (2, 1, 640)]
                and all(np.isfinite(item).all() for item in result),
                "Your GPU returned an invalid dictation decoder result. Update the graphics driver.")
        try:
            self.tokenizer = spm.SentencePieceProcessor(model_file=str(tokenizer_path))
        except (RuntimeError, OSError):
            raise DictationError("The dictation tokenizer is unreadable. Reinstall dictation in Voice Settings.") from None
        require(self.tokenizer.get_piece_size() == BLANK,
                "The dictation tokenizer does not match the model. Reinstall dictation in Voice Settings.")

    def transcribe(self, pcm):
        # Centered reflect padding requires strictly more than FFT/2 samples.
        if len(pcm) <= FFT:
            return ""
        hidden, length = _encode(self.np, self.encoder, self.features(pcm))
        tokens = greedy_tokens(self.np, self.decoder, hidden, length)
        return self.tokenizer.decode(tokens).strip()


def read_frame(reader):
    size = reader.read(4)
    if not size:
        return None
    length, = struct.unpack("<I", size)
    if not 0 < length <= MAX_HEADER:
        raise ValueError("Invalid frame length")
    data = reader.read(length)
    if len(data) != length:
        raise EOFError
    header = json.loads(data)
    request_id, count = header["id"], header["bytes"]
    if type(request_id) is not int or not 0 <= request_id < 2**64:
        raise ValueError("Invalid request ID")
    if type(count) is not int or not 0 <= count <= MAX_AUDIO or count % 2:
        raise ValueError("Invalid PCM length")
    pcm = reader.read(count)
    if len(pcm) != count:
        raise EOFError
    return header, pcm


def send(writer, request_id, op, **fields):
    header = json.dumps(dict(id=request_id, op=op, bytes=0, **fields),
                        ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    writer.write(struct.pack("<I", len(header)))
    writer.write(header)
    writer.flush()


def serve(reader, writer):
    gpu = model = None
    while True:
        try:
            frame = read_frame(reader)
        except (OSError, EOFError, ValueError, KeyError, TypeError, struct.error):
            return 1
        if frame is None:
            return 0
        header, pcm = frame
        request_id, op = header["id"], header.get("op")
        try:
            if op == "load":
                require(not pcm, "A dictation load request cannot contain audio.")
                paths = asset_paths(header["assets"]) if "assets" in header else None
                if gpu is None:
                    candidate = Gpu()
                    candidate.probe()
                    gpu = candidate
                if paths is not None:
                    require(model is None, "Restart dictation before loading a different model.")
                    model = Parakeet(gpu, paths)
                send(writer, request_id, "ready")
            elif op == "transcribe":
                require(model is not None, "Install and load offline dictation first.")
                require(header.get("sample_rate") == RATE, "Dictation needs mono 16 kHz PCM audio.")
                send(writer, request_id, "transcript", text=model.transcribe(pcm))
            else:
                raise DictationError("Unknown dictation request.")
        except DictationError as error:
            send(writer, request_id, "error", message=str(error))
        except Exception:
            message = ("The GPU stopped during dictation. Retry, or restart Kohami if it keeps happening."
                       if op == "transcribe" else
                       "Dictation could not initialize. Reinstall the desktop runtime and dictation model, then retry.")
            send(writer, request_id, "error", message=message)


def main():
    sys.addaudithook(forbid_network)
    if sys.platform == "win32":
        import msvcrt

        msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
        msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    # Keep native-library diagnostics off the framed stdout pipe.
    with os.fdopen(os.dup(sys.stdout.fileno()), "wb") as protocol:
        os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
        return serve(sys.stdin.buffer, protocol)


if __name__ == "__main__":
    raise SystemExit(main())
