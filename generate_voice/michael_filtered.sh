#!/bin/sh
# Makes the voice michael_filtered. English: Kyutai's michael recording (VCTK p360, CC BY 4.0), a little higher and
# through a dashboard-speaker filter, cloned with voice.sh. German: Kyutai's German michael as it is, so the voice
# doesn't fall back to another one there. Takes voice.sh's switches (PLAY, INSTALL, PUSH).
set -eu
cd "$(dirname "$0")"
dir=out/work/michael_filtered
mkdir -p "$dir"

# fetch <url> <sha256> <file>
fetch() {
  if [ ! -f "$3" ]; then
    curl -sSfL -o "$3.part" "$1"
    mv "$3.part" "$3"
  fi
  echo "$2  $3" | shasum -a 256 -c --status || { echo "checksum mismatch: $3" >&2; rm -f "$3"; exit 1; }
}

raw=$dir/p360_023_enhanced.wav
fetch https://huggingface.co/kyutai/tts-voices/resolve/323332d33f997de8394f24a193e1a76df720e01a/vctk/p360_023_enhanced.wav \
  b6743e9195e5e3fd34fe9d1633ae93f7ffab787b249e45f6467d7d6f7a6ee6ad "$raw"

# +2 semitones, a steep 350 Hz–3.5 kHz band with a boxy 1.8 kHz peak, then a 1.5 ms comb and a flanger for metal.
pitch=1.12
ffmpeg -loglevel error -y -i "$raw" -ac 1 -filter_complex "\
aresample=24000,asetrate=24000*$pitch,aresample=24000,atempo=1/$pitch,\
highpass=f=350,highpass=f=350,lowpass=f=3500,lowpass=f=3500,equalizer=f=1800:t=q:w=1:g=4,\
acompressor=threshold=0.1:ratio=3:attack=5:release=80,\
asplit[a][b];[b]adelay=1.5:all=1[d];[a][d]amix=inputs=2:weights=1 0.5:normalize=0,\
flanger=delay=1:depth=1:speed=0.25:width=40,loudnorm=I=-18,aresample=24000" "$dir/reference.wav"

./voice.sh en "$dir/reference.wav" michael_filtered

de=out/michael_filtered_de.safetensors
fetch https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/a3055dcb533cf2ec90458008a01e7cef550bae2a/languages/german/embeddings/michael.safetensors \
  cf14510456e4a0047160f052ccaa35a24b012eddf260b593b64dfa9fa1fe6d73 "$de"
own=pocket/voices/de/michael_filtered.safetensors
if [ "${INSTALL:-0}" = 1 ]; then
  models=${PAL_MODELS:-../models}
  mkdir -p "$(dirname "$models/$own")"
  cp "$de" "$models/$own"
  echo "installed -> $models/$own"
fi
if [ "${PUSH:-0}" = 1 ]; then
  adb push "$de" "/storage/emulated/0/Android/data/io.github.marcomq.llmpal/files/models/$own"
fi
