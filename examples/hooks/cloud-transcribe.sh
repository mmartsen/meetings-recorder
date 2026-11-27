#!/usr/bin/env bash
# Kept so existing configs keep working: transcription is now the meeting-transcribe binary,
# installed next to meeting-recorder, with the same options. Point the hook's `command` at it
# directly and add "--backend", "cloud" (or just --provider); see `meeting-transcribe --help`.
bin="@BIN_DIR@/meeting-transcribe"
[[ -x $bin ]] || bin=meeting-transcribe
exec "$bin" --backend cloud "$@"
