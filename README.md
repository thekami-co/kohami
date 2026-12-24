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

## Chatting with Kohami

Kohami saves your chats on this computer, so you can pick up where you left off. You can give your assistant a name and a picture, and tell it how you’d like it to respond.

If an answer sounds off, try asking “Can you verify that against an official source?” Your local model writes a search query for you to review before it goes out to the web. You don’t need an API key. In **Settings → Web search**, you can let the model suggest searches or skip the review step.

You can copy code straight from a reply. When a Markdown code block has a language tag like `python`, `rust`, or `tsx`, Kohami highlights the code to match your theme.

Ask “List my Downloads folder” or type `/dir Downloads` or `/ls Downloads`. To organize files, attach a folder to the chat. Use `/mkdir Photos`, then `/move "Trip photo.jpg" "Photos\Trip photo.jpg"`. Windows, macOS, and Linux use the same built-in commands: `/dir` (`/ls`), `/type` (`/cat`), `/findstr` (`/grep`), `/md` (`/mkdir`), `/move` (`/mv`), and `/del` (`/rm`). Use relative paths with `\` or `/` and quote names with spaces.

Kohami asks before each change, including changes suggested by skills. Moves won’t overwrite files. Deletion is permanent. These commands don’t run a system shell.

Kohami follows your system theme by default. To stick with Kohami Light or Dark, pick one in **Settings → Appearance**. Both use Pleat’s colors.

## Talking to Kohami

In **Settings → Voice & audio**, download voice input (549 MB) to talk instead of typing, or spoken replies (145 MB) to hear answers out loud. For calls, install both.

Once you’ve downloaded the packs, voice works offline. You don’t need Python, a dedicated GPU, or a custom voice.

<details>
<summary>Use a custom voice</summary>

1. In **Settings → Voice & audio**, open the RVC model folder.
2. Make a subfolder for each voice. Put the WebUI `.pth` file there, along with its matching `.index` file if you have one. Kohami supports Flat and IVF-Flat indexes. Only use models you trust.
3. Select the voice in Kohami and install custom voice support (417 MB).

The first time you use a voice, Kohami converts it and saves a copy for next time. Your original files stay untouched. If you have an older GPU pack, you’ll need to update the model once. You don’t need to download a GPU runtime.

</details>

<details>
<summary>Check whether Kohami used your GPU</summary>

After you use a voice feature, open **Settings → Voice & audio → Last voice processing**. Check each feature separately. A mixed result means the CPU did some of the work.

Kohami tries the GPU first and falls back to the CPU. Integrated GPUs work with compatible drivers. Voice input uses Vulkan on Linux and Windows. Spoken replies and custom voices use WebGPU on Linux and DirectML on Windows.

</details>

<details>
<summary>Voice models and licenses</summary>

Voice input uses [NVIDIA Parakeet TDT 0.6B V3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). [Handy](https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf) converted the model to GGUF and quantized it to Q5_K_M.

Spoken replies use [Supertonic 3](https://huggingface.co/supertone-oss-archive/supertonic-3) with [sherpa-onnx INT8 weights](https://huggingface.co/SayedShaun/supertonic-3-sherpa-onnx-int8) for the vector estimator and vocoder (BigScience Open RAIL-M).

Kohami uses [ContentVec](https://github.com/shirohata/rvc-embedders-onnx) and [RMVPE](https://huggingface.co/Scicom-intl/rmvpe-onnx) to convert audio locally for custom voices.

</details>

<details>
<summary>Benchmark voice performance</summary>

The benchmark runs offline with synthetic speech. It won’t turn on your microphone, play sound, download models, or upload results.

Install the voice packs you want to test. The benchmark skips missing packs. To test RVC, select a custom voice too.

Close Kohami, then run the command for your setup from a folder you can write to.

Linux:

```bash
./Kohami.AppImage --benchmark
```

Windows (PowerShell):

```powershell
Start-Process .\Kohami.exe -ArgumentList '--benchmark' -NoNewWindow -Wait
```

From source:

```bash
cargo run --locked --bin kohami -- --benchmark
```

By default, `--benchmark` prints a comparison table and saves a timestamped `kohami-benchmark-*.json` report. Use `--benchmark results.json` to choose the filename. Kohami won’t overwrite an existing report.

To pipe the JSON to another command without saving a file, use `--benchmark --json`:

```bash
./Kohami.AppImage --benchmark --json | jq '.voice.rvc.warm'
```

Before you share a report, check the system and graphics driver details it contains. Kohami leaves out conversations, recordings, transcripts, and paths to custom voices.

How to read the results:

- **Cold and warm runs**: Both use the same phrase. The report lists model loading time and RVC conversion time separately.
- **Real-time factor**: A value below 1 means Kohami processed the audio faster than it would take to play it.
- **Frame times**: Compare how long it takes to render a frame offscreen with and without voice processing. This measures competition for resources, not desktop frame rate. The graphics test and voice workers may use different GPUs if you have more than one.
- **Memory**: Kohami samples each worker separately. A `null` means the counter was unavailable, not that the worker used no memory.
- **Speech consistency**: This compares duration, volume, and energy over time. It can’t tell you how good a voice sounds.

</details>

## Bugs and questions

Kohami is still in early development. If something breaks, [open a GitHub issue](https://github.com/thekami-co/kohami/issues). For pricing or purchase questions, [ask in TheKami Discord](https://www.thekami.tech/discord).
