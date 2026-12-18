<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/kohami-pleat-welcome-dark.svg">
    <img src="assets/brand/kohami-pleat-welcome.svg" width="168" height="168" alt="Pleat, Kohami’s little origami mascot">
  </picture>
</p>

<h1 align="center">Kohami</h1>

<p align="center"><strong>Local AI, MAde easy for Cute people.</strong></p>

<p align="center">
  A desktop app for chatting with AI on your own computer.
</p>

<p align="center">
  <strong><a href="https://github.com/thekami-co/kohami/releases/latest">Download Kohami</a></strong> · <a href="https://www.thekami.tech/discord">Join TheKami Discord</a>
</p>

## Get started

1. **Install Kohami.** Open `Kohami-Setup.exe` on Windows (x64). On Linux (x86-64), make `Kohami.AppImage` executable and open it.
2. **Install and start [Ollama](https://ollama.com/download).** It runs the AI model on your computer.
3. **Open Kohami and pick a model.** Use a model you already have, or let Kohami download Qwen3 1.7B (about 1.4 GB). You can add voice during setup or later in Settings.

## What you can do

- **Chat locally.** Ask questions, brainstorm, or pick up an earlier conversation. Kohami saves your chat history on this device.
- **Read and copy code.** Markdown code blocks tagged with a supported language (like `python`, `rust`, or `tsx`) use syntax colors that match your theme.
- **Search the web without an API key.** Ask naturally, such as “Can you verify that against an official source?” Your local model drafts a query for you to review. You can enable model-suggested searches or skip query review in Settings → Web search.
- **Talk instead of typing.** Download voice input (549 MB) or spoken replies (145 MB) in Settings. Install both for calls. Both work offline without Python, a dedicated GPU, or a custom voice.
- **Choose a theme.** Kohami Light and Dark use Pleat’s colors. New profiles follow your device’s appearance. Pick a fixed theme in Settings → Appearance.
- **Make your assistant yours.** Give it a name, add a picture, and tell it how to respond.

Kohami is still in early development. We’re working on more fun stuff

Voice input uses [NVIDIA Parakeet TDT 0.6B V3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), [converted to GGUF and quantized to Q5_K_M by Handy](https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf) under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

Spoken replies use [Supertonic 3](https://huggingface.co/supertone-oss-archive/supertonic-3) with [sherpa-onnx INT8 weights](https://huggingface.co/SayedShaun/supertonic-3-sherpa-onnx-int8) for the vector estimator and vocoder (BigScience Open RAIL-M).

**Custom voices:** In Voice & audio, open the RVC model folder. Put each trusted WebUI `.pth` and its optional matching Flat or IVF-Flat `.index` in their own subfolder. Select the voice and install voice support. [Supertonic 3](https://huggingface.co/supertone-oss-archive/supertonic-3) reads replies locally; [ContentVec](https://github.com/shirohata/rvc-embedders-onnx) and [RMVPE](https://huggingface.co/Scicom-intl/rmvpe-onnx) convert the audio on CPU. The first use converts and caches the voice without modifying your files. Older GPU packs need a one-time model update; no Python or GPU runtime download is needed.

Found a bug? [Open a GitHub issue](https://github.com/thekami-co/kohami/issues). For pricing or purchase questions, [ask in TheKami Discord](https://www.thekami.tech/discord).
