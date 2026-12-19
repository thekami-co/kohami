#!/usr/bin/env bash
set -euo pipefail

dest=${1:?expected executable directory}
mkdir -p "$dest"
work=$(mktemp -d "$dest/.webgpu.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
wheel="$work/webgpu.whl"
curl -fsSL --retry 3 -o "$wheel" https://files.pythonhosted.org/packages/98/57/656e7b4071d754674fc9f749bcd9dc0229efc685b084ca71932a34d7cad4/onnxruntime_ep_webgpu-0.6.0-py3-none-manylinux_2_28_x86_64.whl
echo "791d991f2779ae23cdd273d4689413e798080cfa4b736012ec53da8cd14a7c79  $wheel" | sha256sum --check
# This wheel has one native library (Dawn included) and two notices. No Python runtime.
lib=libonnxruntime_providers_webgpu.so
[[ $(unzip -Z1 "$wheel" '*.so*') == "onnxruntime_ep_webgpu/$lib" ]]
unzip -qj "$wheel" "*/$lib" '*/licenses/LICENSE' '*/licenses/ThirdPartyNotices.txt' -d "$work"
chmod 755 "$work/$lib"
mv -f "$work/$lib" "$dest/$lib"
install -Dm644 -t "$dest/licenses/webgpu" "$work/LICENSE" "$work/ThirdPartyNotices.txt"
