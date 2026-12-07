#!/bin/sh
# Builds android/aoa-echo into target/aoa-echo/aoa-echo.apk with the Android
# SDK's own tools (no Gradle), signed with the SDK's debug key, which is
# made if missing. ANDROID_HOME defaults to where Android Studio puts the SDK;
# needs platform android-36 and build-tools 36.1.0.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
sdk=${ANDROID_HOME:-${LOCALAPPDATA:-$HOME}/Android/Sdk}
tools=$sdk/build-tools/36.1.0
jar=$sdk/platforms/android-36/android.jar
src=$here/android/aoa-echo
out=$here/target/aoa-echo
ext=; [ -f "$tools/aapt2.exe" ] && ext=.exe
bat=; [ -f "$tools/d8.bat" ] && bat=.bat

rm -rf "$out" && mkdir -p "$out/classes" "$out/dex"
"$tools/aapt2$ext" compile --dir "$src/res" -o "$out/res.zip"
"$tools/aapt2$ext" link -I "$jar" --manifest "$src/AndroidManifest.xml" \
  -o "$out/unsigned.apk" "$out/res.zip"
javac --release 17 -classpath "$jar" -d "$out/classes" \
  $(find "$src/src" -name '*.java')
"$tools/d8$bat" --release --min-api 26 --lib "$jar" --output "$out/dex" \
  $(find "$out/classes" -name '*.class')
(cd "$out/dex" && jar -uf "$out/unsigned.apk" classes.dex)
"$tools/zipalign$ext" -f 4 "$out/unsigned.apk" "$out/aligned.apk"

key=$HOME/.android/debug.keystore
if [ ! -f "$key" ]; then
  mkdir -p "$(dirname "$key")"
  keytool -genkeypair -keystore "$key" -storepass android -keypass android \
    -alias androiddebugkey -keyalg RSA -validity 10000 -dname "CN=Android Debug,O=Android,C=US"
fi
"$tools/apksigner$bat" sign --ks "$key" --ks-pass pass:android \
  --out "$out/aoa-echo.apk" "$out/aligned.apk"
echo "$out/aoa-echo.apk"
