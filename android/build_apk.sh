#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$ROOT/.." && pwd)"
SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"
BT="$SDK/build-tools/35.0.0"
PLATFORM="$SDK/platforms/android-35/android.jar"

BUILD="$ROOT/build"
DIST="$ROOT/dist"
RES_DIR="$ROOT/res"
KEYSTORE="$HOME/.android/debug.keystore"

rm -rf "$BUILD"
mkdir -p "$BUILD/compiled_res" "$BUILD/gen" "$BUILD/classes" "$BUILD/dex" "$DIST"
mkdir -p "$RES_DIR/mipmap-xxhdpi" "$RES_DIR/mipmap-xxxhdpi"

cp "$REPO_ROOT/web/public/icons/icon-192.png" "$RES_DIR/mipmap-xxhdpi/ic_launcher.png"
cp "$REPO_ROOT/web/public/icons/icon-512.png" "$RES_DIR/mipmap-xxxhdpi/ic_launcher.png"

if [ ! -f "$KEYSTORE" ]; then
  mkdir -p "$(dirname "$KEYSTORE")"
  keytool -genkeypair -v -keystore "$KEYSTORE" -storepass android -alias androiddebugkey \
    -keypass android -keyalg RSA -keysize 2048 -validity 10000 \
    -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi

"$BT/aapt2" compile --dir "$RES_DIR" -o "$BUILD/res.zip"
"$BT/aapt2" link \
  -I "$PLATFORM" \
  --manifest "$ROOT/AndroidManifest.xml" \
  -o "$BUILD/unsigned.apk" \
  --java "$BUILD/gen" \
  "$BUILD/res.zip"

javac --release 17 -cp "$PLATFORM" -d "$BUILD/classes" \
  "$BUILD/gen/com/quantpulse/terminal/R.java" \
  "$ROOT/src/com/quantpulse/terminal/"*.java

"$BT/d8" --lib "$PLATFORM" --min-api 26 --output "$BUILD/dex" \
  $(find "$BUILD/classes" -name '*.class')

(cd "$BUILD/dex" && zip -q "$BUILD/unsigned.apk" classes.dex)

"$BT/zipalign" -f -p 4 "$BUILD/unsigned.apk" "$BUILD/aligned.apk"
"$BT/apksigner" sign \
  --ks "$KEYSTORE" \
  --ks-pass pass:android \
  --ks-key-alias androiddebugkey \
  --key-pass pass:android \
  --out "$DIST/QuantPulse-debug.apk" \
  "$BUILD/aligned.apk"

"$BT/apksigner" verify "$DIST/QuantPulse-debug.apk"
ls -lh "$DIST/QuantPulse-debug.apk"
