#!/usr/bin/env bash
set -euo pipefail

mkdir -p dist
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

curl -fsSL -o "$work/linuxdeploy" https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage
curl -fsSL -o "$work/runtime" https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
sha256sum --check <<EOF
c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d  $work/linuxdeploy
2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d  $work/runtime
EOF
chmod +x "$work/linuxdeploy"

# Package without FUSE on the runner. Cargo already stripped the executable.
export APPIMAGE_EXTRACT_AND_RUN=1 NO_STRIP=1
export LDAI_OUTPUT="$PWD/dist/Kohami.AppImage" LDAI_RUNTIME_FILE="$work/runtime"
cp assets/brand/kohami-app-icon.svg "$work/kohami.svg"
install -Dm644 vendor/vc-convert/LICENSE "$work/AppDir/usr/share/licenses/kohami/vc-convert.txt"
install -Dm644 voice/vocal-model.LICENSE "$work/AppDir/usr/share/licenses/kohami/vocal-model.txt"
install -Dm644 -t "$work/AppDir/usr/share/licenses/kohami" voice/transcribe.{LICENSE,THIRD-PARTY-LICENSES}
if [[ -n ${ORT_LIB_LOCATION:-} ]]; then
  export LD_LIBRARY_PATH="$ORT_LIB_LOCATION${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  install -Dm644 -t "$work/AppDir/usr/share/licenses/kohami/onnxruntime" \
    "$ORT_LIB_LOCATION/../LICENSE" "$ORT_LIB_LOCATION/../ThirdPartyNotices.txt"
fi
"$work/linuxdeploy" --appdir "$work/AppDir" --executable target/release/kohami \
  --desktop-file packaging/app.kohami.Kohami.desktop --icon-file "$work/kohami.svg"

# Stage optional modules after dependency resolution: never bundle a Vulkan loader/ICD.
while read -r lib; do
  install -Dm755 "target/release/$lib" "$work/AppDir/usr/lib/$lib"
done < target/release/transcribe.libs
grep -q ggml-cpu target/release/transcribe.libs
grep -q ggml-vulkan target/release/transcribe.libs
bash packaging/webgpu.sh "$work/AppDir/usr/bin"
(cd "$work" && ./linuxdeploy --appimage-extract >/dev/null)
"$work/squashfs-root/usr/bin/linuxdeploy-plugin-appimage" --appdir "$work/AppDir"
