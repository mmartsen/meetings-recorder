# Shared helpers for the transcription hooks (sourced, not run). Installed by install.sh to
# ~/.local/share/meeting-recorder/hooks/lib/.
#
# Transcripts are handled as "segment TSV": one line per segment,
#   start<TAB>end<TAB>speaker<TAB>text
# with start/end in seconds and speaker a channel key from the recording's metadata ("me",
# "them") or empty when the recording isn't split by speaker.

_tx_have() { command -v "$1" >/dev/null 2>&1; }

# Prints the recording's channel keys, space-separated ("me them" when the mic is on the left
# channel and the call audio on the right), or nothing for a mixed recording.
tx_meta_channels() {
  if _tx_have jq; then
    jq -r '(.channels // []) | join(" ")' "$1" 2>/dev/null || true
  else
    python3 -c '
import json, sys
try: print(" ".join(json.load(open(sys.argv[1])).get("channels") or []))
except Exception: pass' "$1"
  fi
}

# Whisper JSON on stdin -> segment TSV, times shifted by $1 seconds (a chunk's offset in the
# recording), speaker $2. Understands whisper.cpp's -oj output (transcription[].offsets, ms)
# and OpenAI-style verbose_json / openai-whisper / faster-whisper (segments[], seconds).
# Fails if there are no segments at all (e.g. a model that returns plain text only).
tx_segments() {
  if _tx_have jq; then
    jq -r --argjson off "$1" --arg spk "$2" '
      if .transcription then .transcription[] | [.offsets.from / 1000, .offsets.to / 1000, .text]
      elif .segments then .segments[] | [.start, .end, .text]
      else error("no segments") end
      | [(.[0] + $off), (.[1] + $off), $spk,
         (.[2] | gsub("[\t\r\n]+"; " ") | sub("^ +"; "") | sub(" +$"; ""))]
      | @tsv'
  else
    python3 -c '
import json, re, sys
off, spk = float(sys.argv[1]), sys.argv[2]
d = json.load(sys.stdin)
if "transcription" in d:
    segs = [(s["offsets"]["from"] / 1000, s["offsets"]["to"] / 1000, s["text"]) for s in d["transcription"]]
else:
    segs = [(s["start"], s["end"], s["text"]) for s in d["segments"]]
for a, b, t in segs:
    print("%s\t%s\t%s\t%s" % (a + off, b + off, spk, re.sub(r"[\t\r\n]+", " ", t).strip()))' "$1" "$2"
  fi
}

# Segment TSV on stdin (any order, several chunks/speakers) -> cleaned TSV sorted by start:
#  - drops empty segments;
#  - caps each segment's end at the next start of the same speaker (Whisper rounds a chunk's
#    last segment up past the chunk end, overlapping the next chunk's first one);
#  - drops "me" segments that are an echo of the other side: with speakers instead of
#    headphones the mic also picks up the call audio, so the same words show up on both
#    channels. A "me" segment overlapping a "them" segment in time, with >= 60% of its words
#    also in that segment, is treated as echo.
tx_merge() {
  awk -F'\t' '$4 != ""' |
    sort -t $'\t' -k3,3 -k1,1g |
    awk -F'\t' -v OFS='\t' '
      { s[NR] = $1; e[NR] = $2; k[NR] = $3; t[NR] = $4 }
      END { for (i = 1; i <= NR; i++) {
              if (i < NR && k[i] == k[i + 1] && e[i] > s[i + 1]) e[i] = s[i + 1]
              print s[i], e[i], k[i], t[i] } }' |
    sort -t $'\t' -k1,1g |
    awk -F'\t' -v OFS='\t' '
      function words(str, set,   n, i, w, a) {
        str = tolower(str)
        gsub(/[.,!?;:"()«»…—–]|-/, " ", str)
        n = split(str, a, / +/)
        for (i = 1; i <= n; i++) if (a[i] != "") set[a[i]] = 1
      }
      { s[NR] = $1 + 0; e[NR] = $2 + 0; k[NR] = $3; t[NR] = $4 }
      END {
        for (i = 1; i <= NR; i++) {
          echo = 0
          if (k[i] == "me") {
            split("", mine); words(t[i], mine)
            total = 0; for (w in mine) total++
            for (j = 1; j <= NR && !echo && total > 0; j++) {
              if (k[j] == "me" || k[j] == "") continue
              if (s[j] > e[i] + 1 || e[j] < s[i] - 1) continue
              split("", theirs); words(t[j], theirs)
              common = 0; for (w in mine) if (w in theirs) common++
              if (common / total >= 0.6) echo = 1
            }
          }
          if (!echo) print s[i], e[i], k[i], t[i]
        }
      }'
}

# Segment TSV on stdin -> transcript in format $1 (txt, srt, vtt or json). $2 maps speaker keys
# to display names, e.g. "me=Me,them=Them"; keys without a name are shown as-is.
#   txt: "[00:01:23] Me: ..." with consecutive segments of one speaker joined into one line;
#        without speakers, one segment per line.
#   srt: "Me: ..." cues.  vtt: "<v Me>..." voice tags.  json: {"segments": [...]}.
tx_render() {
  awk -F'\t' -v fmt="$1" -v names="$2" '
    BEGIN {
      n = split(names, pairs, ",")
      for (i = 1; i <= n; i++) { split(pairs[i], kv, "="); label[kv[1]] = kv[2] }
      if (fmt == "vtt") printf "WEBVTT\n\n"
      if (fmt == "json") printf "{\"segments\": ["
    }
    function name(key) { return (key in label) ? label[key] : key }
    function ts(t, sep,   ms) { ms = int(t * 1000 + 0.5)
      return sprintf("%02d:%02d:%02d%s%03d", int(ms / 3600000), int(ms / 60000) % 60,
                     int(ms / 1000) % 60, sep, ms % 1000) }
    function jstr(str) { gsub(/\\/, "\\\\", str); gsub(/"/, "\\\"", str); return "\"" str "\"" }
    fmt == "txt" && $3 == "" { print $4; next }
    fmt == "txt" {
      if ($3 != cur) {
        if (line != "") print line
        cur = $3; line = "[" substr(ts($1, "."), 1, 8) "] " name($3) ": " $4
      } else line = line " " $4
      next
    }
    fmt == "srt" { cues++; print cues; print ts($1, ",") " --> " ts($2, ",")
                   print ($3 == "" ? "" : name($3) ": ") $4; print ""; next }
    fmt == "vtt" { print ts($1, ".") " --> " ts($2, ".")
                   print ($3 == "" ? "" : "<v " name($3) ">") $4; print ""; next }
    fmt == "json" {
      printf "%s\n  {\"start\": %.3f, \"end\": %.3f, \"speaker\": %s, \"text\": %s}",
        (cues++ ? "," : ""), $1, $2, ($3 == "" ? "null" : jstr(name($3))), jstr($4)
    }
    END {
      if (fmt == "txt" && line != "") print line
      if (fmt == "json") printf "%s]}\n", (cues ? "\n" : "")
    }'
}

# "Me,Them" (the --speaker-names option) -> "me=Me,them=Them" for tx_render.
tx_names() {
  local me=${1%%,*} them=${1#*,}
  printf 'me=%s,them=%s' "$me" "$them"
}

# Index of channel key $1 among the remaining arguments (the metadata's channel list), or
# nothing if it isn't there.
tx_channel_index() {
  local key=$1 i=0 c
  shift
  for c in "$@"; do
    if [[ $c == "$key" ]]; then echo "$i"; return; fi
    i=$((i + 1))
  done
}

# ffmpeg -filter_complex graph: channel $1 of input 0 as mono. With $2, it is ducked (turned
# down ~20 dB) whenever channel $2 is louder than -40 dB: removes the call audio the mic picked
# up from speakers, at the cost of also muting you while the other side talks.
tx_channel_filter() {
  if [[ -n ${2:-} ]]; then
    printf '[0:a]pan=mono|c0=c%s[main];[0:a]pan=mono|c0=c%s[side];' "$1" "$2"
    printf '[main][side]sidechaincompress=threshold=0.01:ratio=20:attack=5:release=300:knee=1'
  else
    printf '[0:a]pan=mono|c0=c%s' "$1"
  fi
}

# Segment TSV of both sides on stdin -> fraction (0..1) of the "them" side's words (4+ letters,
# so "the"/"and" don't count) that the "me" side also has within 2 s. High means the mic
# recorded the call audio as well (speakers, no echo cancellation). Segments are long, so each
# word's time is estimated from its position in the segment; otherwise a topic word you said
# a few seconds before them would count as echo.
tx_echo_ratio() {
  awk -F'\t' '
    {
      str = tolower($4)
      gsub(/[.,!?;:"()«»…—–]|-/, " ", str)
      n = split(str, a, / +/)
      for (i = 1; i <= n; i++) {
        if (length(a[i]) < 4) continue
        at = $1 + ($2 - $1) * (i - 0.5) / n
        if ($3 == "me") mine[a[i]] = mine[a[i]] " " at
        else if ($3 == "them") { nt++; tw[nt] = a[i]; tt[nt] = at }
      }
    }
    END {
      for (i = 1; i <= nt; i++) {
        if (!(tw[i] in mine)) continue
        m = split(mine[tw[i]], times, " ")
        for (j = 1; j <= m; j++) {
          d = times[j] - tt[i]
          if (d >= -2 && d <= 2) { found++; break }
        }
      }
      printf "%.2f\n", nt ? found / nt : 0
    }'
}
