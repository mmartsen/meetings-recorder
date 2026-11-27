#!/usr/bin/env bash
# meeting-recorder pipeline hook: transcribe a recording with a cloud speech-to-text API.
#
# Works with any OpenAI-compatible /audio/transcriptions endpoint (OpenAI, Groq, OpenRouter,
# or a self-hosted server). Writes the transcript next to the recording:
#   2026-11-24_12-49-51_Google-Meet.opus  ->  2026-11-24_12-49-51_Google-Meet.txt (/.srt/.vtt)
#
# Options (put them in the hook's `args` in config.toml):
#   --provider openai|groq|openrouter|custom   (default: openai)
#   --model NAME          default: gpt-transcribe (openai), whisper-large-v3-turbo (groq),
#                         openai/gpt-transcribe (openrouter)
#   --base-url URL        API base, required for custom (e.g. http://localhost:8000/v1)
#   --api-key-file PATH   file containing only the API key
#                         (default: ~/.config/meeting-recorder/<provider>.key; falls back to
#                         $OPENAI_API_KEY / $GROQ_API_KEY / $OPENROUTER_API_KEY /
#                         $TRANSCRIBE_API_KEY)
#   --language CODE|auto  spoken language, e.g. en, uk, de                  (default: auto)
#   --prompt TEXT         names / jargon to help spelling, e.g. "Kubernetes, Anna Kowalski"
#   --chunk-minutes N     split audio into N-minute pieces (keeps uploads under 25 MB;
#                         0 = never split)                                  (default: 20)
#   --min-seconds N       skip recordings shorter than this                 (default: 10)
#   --force               transcribe (and pay) again even if the transcript files exist
#   --formats LIST        comma-separated: txt,srt,vtt                      (default: txt)
#                         srt/vtt need segment timestamps (verbose_json), which whisper-1 and
#                         whisper-large-v3* have but gpt-*-transcribe models don't; with them,
#                         the .txt gets one segment per line instead of one line per chunk.
#   --speakers auto|on|off  label who said what ("Me:" / "Them:"). Needs a recording made with
#                         the mic and call audio on separate channels (the default for
#                         capture_mode "both") and a model with timestamps (not gpt-*-transcribe).
#                         Each side is uploaded on its own, so this costs twice the audio
#                         minutes. auto = on when both are available         (default: auto)
#   --speaker-names A,B   names for the mic side and the call side           (default: Me,Them)
#   --echo auto|duck|off  with speakers instead of headphones the mic also records the call,
#                         so their words would be transcribed as yours too. auto = if that is
#                         detected, upload the mic side again with it muted while they talk;
#                         duck = always do that; off = never                 (default: auto)
#
# Can also be run by hand to (re)transcribe an old recording:
#   cloud-transcribe.sh --provider groq rec.opus rec.opus.json
# Recordings whose requested formats all exist already are skipped (see --force).
set -euo pipefail

provider=openai
model=
base_url=
key_file=
language=auto
prompt=
chunk_minutes=20
min_seconds=10
formats=txt
force=0
speakers=auto
speaker_names=Me,Them
echo=auto

# shellcheck source=lib/transcript.sh
source "$(dirname "$(realpath "$0")")/lib/transcript.sh"

usage() { sed -n '2,40p' "$0" >&2; exit 2; }

while [[ $# -gt 2 ]]; do
  case "$1" in
    --provider) provider=$2; shift 2 ;;
    --model) model=$2; shift 2 ;;
    --base-url) base_url=$2; shift 2 ;;
    --api-key-file) key_file=$2; shift 2 ;;
    --language) language=$2; shift 2 ;;
    --prompt) prompt=$2; shift 2 ;;
    --chunk-minutes) chunk_minutes=$2; shift 2 ;;
    --min-seconds) min_seconds=$2; shift 2 ;;
    --formats) formats=$2; shift 2 ;;
    --force) force=1; shift ;;
    --speakers) speakers=$2; shift 2 ;;
    --speaker-names) speaker_names=$2; shift 2 ;;
    --echo) echo=$2; shift 2 ;;
    *) echo "unknown option: $1" >&2; usage ;;
  esac
done
[[ $# -eq 2 ]] || usage
audio=$1
meta=$2
[[ -f $audio ]] || { echo "audio file not found: $audio" >&2; exit 1; }

config_dir=${XDG_CONFIG_HOME:-$HOME/.config}/meeting-recorder
case "$provider" in
  openai)
    base_url=${base_url:-https://api.openai.com/v1}
    model=${model:-gpt-transcribe}
    env_key=${OPENAI_API_KEY:-} ;;
  groq)
    base_url=${base_url:-https://api.groq.com/openai/v1}
    model=${model:-whisper-large-v3-turbo}
    env_key=${GROQ_API_KEY:-} ;;
  openrouter)
    # OpenRouter routes to OpenAI's STT models; names need the vendor prefix
    # (openai/gpt-transcribe, openai/whisper-1). It refuses audio below a $0.50 balance.
    base_url=${base_url:-https://openrouter.ai/api/v1}
    model=${model:-openai/gpt-transcribe}
    env_key=${OPENROUTER_API_KEY:-} ;;
  custom)
    [[ -n $base_url && -n $model ]] || { echo "--provider custom needs --base-url and --model" >&2; exit 2; }
    env_key=${TRANSCRIBE_API_KEY:-} ;;
  *) echo "unknown provider: $provider" >&2; usage ;;
esac

# srt/vtt are built from the segments of a verbose_json response.
timestamps=0
IFS=, read -ra fmts <<<"$formats"
for f in "${fmts[@]}"; do
  case "$f" in
    txt) ;;
    srt|vtt) timestamps=1 ;;
    *) echo "unsupported format: $f (use txt, srt, vtt)" >&2; exit 2 ;;
  esac
done
want() { [[ ,$formats, == *,$1,* ]]; }
# These models only return plain text, no segment timestamps.
no_timestamps=0
[[ ${model#*/} == gpt-*transcribe* ]] && no_timestamps=1
# Fail before uploading anything.
if [[ $timestamps -eq 1 && $no_timestamps -eq 1 ]]; then
  echo "$model can't return timestamps, so it can't produce srt/vtt;" \
    "use --model whisper-1 (openrouter: openai/whisper-1) or --formats txt" >&2
  exit 2
fi

# Split by speaker? The metadata lists who is on each channel ("me them") for recordings made
# with separate channels; older/mixed recordings have no list. Merging the two sides by time
# needs segment timestamps.
read -ra channels <<<"$(tx_meta_channels "$meta")"
split=0
case "$speakers" in
  auto)
    if [[ ${#channels[@]} -gt 1 && $no_timestamps -eq 1 ]]; then
      echo "note: $model has no timestamps, so the transcript isn't split by speaker" \
        "(use e.g. --model whisper-1 for that)"
    elif [[ ${#channels[@]} -gt 1 ]]; then
      split=1
    fi ;;
  on)
    if [[ ${#channels[@]} -lt 2 ]]; then
      echo "--speakers on: $(basename "$audio") has no separate channels (mixed recording)" >&2
      exit 1
    fi
    if [[ $no_timestamps -eq 1 ]]; then
      echo "--speakers on: $model can't return timestamps; use e.g. --model whisper-1" >&2
      exit 2
    fi
    split=1 ;;
  off) ;;
  *) echo "--speakers must be auto, on or off" >&2; exit 2 ;;
esac
case "$echo" in auto|duck|off) ;; *) echo "--echo must be auto, duck or off" >&2; exit 2 ;; esac
[[ $split -eq 1 ]] && timestamps=1

# Skip short recordings (test calls, false starts) using the metadata's duration.
duration=$(grep -o '"duration_secs": *[0-9]*' "$meta" 2>/dev/null | grep -o '[0-9]*$' || true)
if [[ -n $duration && $duration -lt $min_seconds ]]; then
  echo "skipping $(basename "$audio"): ${duration}s < --min-seconds $min_seconds"
  exit 0
fi

dir=$(dirname "$audio")
name=$(basename "$audio")
base="$dir/${name%.*}"

# One run per recording at a time (a pipeline run and a manual re-run, or both hooks), keyed
# on the resolved path so relative and absolute invocations share the lock.
key=$(realpath "$audio" | sha1sum | cut -c1-16)
exec 8>"${XDG_RUNTIME_DIR:-/tmp}/meeting-recorder-transcribe-$key.lock"
flock 8

# Already transcribed? Outputs are only ever moved into place complete, so an existing file
# means a previous run finished (an empty one is a recording with no speech in it).
if [[ $force -eq 0 ]]; then
  missing=0
  IFS=, read -ra want_fmts <<<"$formats"
  for f in "${want_fmts[@]}"; do [[ -e $base.$f ]] || missing=1; done
  if [[ $missing -eq 0 ]]; then
    echo "skipping $name: already transcribed ($formats exist; use --force to redo)"
    exit 0
  fi
fi

# Copy into place via a temp name in the same directory, then rename: a killed run never
# leaves a half-written transcript that the check above would mistake for a finished one.
place() { cp "$1" "$2.partial.$$" && mv -f "$2.partial.$$" "$2"; }

key_file=${key_file:-$config_dir/$provider.key}
if [[ -f $key_file ]]; then
  api_key=$(tr -d '[:space:]' <"$key_file")
else
  api_key=$env_key
fi
if [[ -z $api_key && $provider != custom ]]; then
  echo "no API key: put it in $key_file (chmod 600) or set the provider's env var" >&2
  exit 1
fi

json_text() {
  if command -v jq >/dev/null 2>&1; then
    jq -r '.text // empty'
  else
    python3 -c 'import json,sys; print(json.load(sys.stdin).get("text", ""))'
  fi
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
chmod 700 "$work"

# The key goes to curl via a header file, so it never shows up in `ps` or in logs.
headers="$work/headers"
: >"$headers"
chmod 600 "$headers"
if [[ -n $api_key ]]; then printf 'Authorization: Bearer %s\n' "$api_key" >"$headers"; fi

# Speech only needs 16 kHz mono; Opus at 24 kbit/s is ~11 MB per hour and accepted by both
# OpenAI, Groq and OpenRouter (as .ogg). Split into chunks so each upload stays well under 25 MB.
# encode PREFIX: both sides mixed. encode PREFIX CH [DUCK_CH]: channel CH only, ducked while
# channel DUCK_CH is loud (see --echo). Writes PREFIX_000.ogg, PREFIX_001.ogg, ...
encode() {
  local prefix=$1 filter_args=(-ac 1) segment_args=()
  if [[ $# -gt 1 ]]; then filter_args=(-filter_complex "$(tx_channel_filter "$2" "${3:-}")"); fi
  rm -f "$prefix"_*.ogg
  if [[ $chunk_minutes -gt 0 ]]; then
    segment_args=(-f segment -segment_time $((chunk_minutes * 60)) -reset_timestamps 1)
    ffmpeg -nostdin -v error -y -i "$audio" -vn "${filter_args[@]}" -ar 16000 -c:a libopus \
      -b:a 24k "${segment_args[@]}" "${prefix}_%03d.ogg"
  else
    ffmpeg -nostdin -v error -y -i "$audio" -vn "${filter_args[@]}" -ar 16000 -c:a libopus \
      -b:a 24k "${prefix}_000.ogg"
  fi
}

format_args=(-F "response_format=json")
if [[ $timestamps -eq 1 ]]; then
  format_args=(-F "response_format=verbose_json" -F "timestamp_granularities[]=segment")
fi

lang_args=()
if [[ $language != auto ]]; then
  # gpt-transcribe takes a list of languages; older models a single `language`.
  if [[ ${model#*/} == gpt-transcribe* ]]; then
    lang_args=(-F "languages[]=$language")
  else
    lang_args=(-F "language=$language")
  fi
fi
prompt_args=()
if [[ -n $prompt ]]; then prompt_args=(--form-string "prompt=$prompt"); fi

# upload PREFIX OUT [SPEAKER]: transcribe PREFIX_*.ogg in order into OUT, as segment TSV (with
# timestamps; SPEAKER goes in the speaker column) or plain text, one line per chunk.
upload() {
  local prefix=$1 out=$2 speaker=${3:-} offset=0 chunk response len
  : >"$out"
  for chunk in "$prefix"_*.ogg; do
    response=$(curl -sS --fail-with-body --retry 3 --retry-delay 5 --max-time 900 \
      -H @"$headers" \
      -F "file=@$chunk;type=audio/ogg" \
      -F "model=$model" \
      "${format_args[@]}" "${lang_args[@]}" "${prompt_args[@]}" \
      "$base_url/audio/transcriptions") || {
        echo "API request failed for $(basename "$chunk"): $response" >&2
        exit 1
      }
    if [[ $timestamps -eq 1 ]]; then
      tx_segments "$offset" "$speaker" <<<"$response" >>"$out" || {
        echo "no segment timestamps in the response for $(basename "$chunk");" \
          "$model probably doesn't support verbose_json, use --formats txt" >&2
        exit 1
      }
      # Use the chunk's real length, not chunk_minutes, so later timestamps don't drift.
      len=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$chunk")
      offset=$(awk -v a="$offset" -v b="$len" 'BEGIN { printf "%.3f", a + b }')
    else
      printf '%s\n' "$(json_text <<<"$response")" >>"$out"
    fi
  done
}

if [[ $split -eq 1 ]]; then
  # Each side on its own, then merged by time. Echo: with speakers instead of headphones the
  # mic also picks up the call audio, so their words would show up as "Me" as well. If that
  # happened (or with --echo duck), redo the mic side ducked while the call side is loud. Not
  # done by default because ducking also drops what you say while they are talking.
  me=$(tx_channel_index me "${channels[@]}")
  them=$(tx_channel_index them "${channels[@]}")
  echo "transcribing $name with $provider/$model, by speaker: ${channels[*]}"
  for i in "${!channels[@]}"; do
    if [[ $echo == duck && -n $me && -n $them && $i == "$me" ]]; then
      encode "$work/ch$i" "$i" "$them"
    else
      encode "$work/ch$i" "$i"
    fi
    upload "$work/ch$i" "$work/ch$i.tsv" "${channels[$i]}"
  done
  if [[ $echo == auto && -n $me && -n $them ]]; then
    ratio=$(cat "$work/ch$me.tsv" "$work/ch$them.tsv" | tx_echo_ratio)
    echo "echo check: ${ratio} of the call side's words also heard on the mic"
    if awk -v r="$ratio" 'BEGIN { exit !(r >= 0.4) }'; then
      echo "mic picks up the call audio (speakers?); uploading the mic side again with the call side ducked"
      encode "$work/ch$me" "$me" "$them"
      upload "$work/ch$me" "$work/ch$me.tsv" "${channels[$me]}"
    fi
  fi
  cat "$work"/ch*.tsv >"$work/segments.tsv"
else
  encode "$work/chunk"
  chunks=("$work"/chunk_*.ogg)
  echo "transcribing $name with $provider/$model (${#chunks[@]} chunk(s))"
  if [[ $timestamps -eq 1 ]]; then
    upload "$work/chunk" "$work/segments.tsv"
  else
    upload "$work/chunk" "$work/transcript.txt"
  fi
fi

if [[ $timestamps -eq 1 ]]; then
  tx_merge <"$work/segments.tsv" >"$work/merged.tsv"
  names=$(tx_names "$speaker_names")
  for f in txt srt vtt; do tx_render "$f" "$names" <"$work/merged.tsv" >"$work/transcript.$f"; done
fi

# Move results into place only now, so a failed run never overwrites an existing transcript.
written=()
for f in txt srt vtt; do
  if want "$f"; then place "$work/transcript.$f" "$base.$f"; written+=("$base.$f"); fi
done
echo "done: ${written[*]}"
