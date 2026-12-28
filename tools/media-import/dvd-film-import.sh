#!/usr/bin/env bash
#
# dvd-film-import.sh — rip one film off a DVD / Blu-ray into the Lucina media library.
#
# Given a mounted disc, a VIDEO_TS / BDMV folder or a plain video file, it finds the main feature
# (the largest video title, skipping trailers and samples), checks it with ffprobe, renames it after
# the film — "The Movie (2006).mkv" — files it under the right category root, then hands that root to
# `lucina-media index-folder`.
#
# The VC-R014 additions, so a disc can also feed the TV Series / Anime shelves instead of Film:
#   --category film|dansk|series|anime   where to file it (default film)
#   --show NAME  --season N  --episode N  name it as an episode: "<Show> - S01E02" under Show/Season.
#
# The VC-R023 additions, because a player's passthrough re-numbers the AC3 substreams of an ARccOS disc:
# a track the disc's table calls 0x81 = da can come back out of a raw dump carrying English, and a
# bitmap-only dvd_subtitle track makes Vesta OCR at runtime. So a raw dump file (a VIDEO_TS VOB, or a
# `mux=ps` pass-through) is never shipped as-is: every audio stream is listened to with whisper and the
# one that really speaks --audio-lang is the one muxed (5.1 preferred over a 2.0 commentary), and a
# supplied .srt/.vtt is embedded as a native UTF-8 subrip track, default and tagged, beside the bitmap.
#
# TC-C053: a VIDEO_TS dump folder is built from the disc's own table, in one pass over its feature title.
# `lsdvd -a -s` names the titles, the audio and the subtitles, each with a language and a stream id, so the
# wanted language is chosen by that id and never by position. The film is what
# `ffmpeg -f dvdvideo -title N -i "<dump folder>"` reads: that input knows which part plays next, where the
# chapters are and how long the title runs, so there is no player pass, no appended VOB parts and no
# hand-built part list — and the index of every track to map is looked up in the probe of that same title.
# The film is built in a hidden folder beside its place on the bulk disk and moved into it; --dry-run says
# where it will stand before anything is built. That rule is about every film this files, so a single file
# that has to be muxed is settled, measured for room and built the same way — no path of this script builds
# a film in the scratch folder, which is on the disk the system lives on. What came out is then checked against the table: it must
# run as long as the title's own probe said, and whisper, listening at four points spread over the film,
# must hear the wanted language at most of the points where it found speech. A single file of joined VOB
# parts is refused on the evidence the file itself gives — its picture clock starts again — never on its
# length alone.
#
# Every tool this runs is read the way it writes: only its standard output is its answer. What a tool says
# about itself goes to the run's log, and where a run has no log it is kept aside for the run and printed
# only if that tool failed — never into the text that is parsed, and never thrown away. A real
# `ffprobe -f dvdvideo` of a dump folder writes three libdvdnav lines before its JSON, and a run that took
# them for JSON had no table, no length and no language for a disc that has all three; a run that printed
# them as news made an owner read a broken disc where the disc was fine.
#
# A dump folder is named for the film it holds: --title wins, and with no --title the folder's own name,
# cleaned, is the film's name. A folder whose name cleans to nothing is refused with the option that answers
# it, because a film filed under the scratch name it was built from is a film nobody can find again. A run
# that files no film is not such a refusal: it has no name to lose.
#
# It never overwrites an existing file, and --dry-run makes no changes at all. Where a run writes nothing, no
# reading about the shelf refuses it: --dry-run-audio answers the disc's table whatever the root, the free
# space or a film already filed says, and prints those readings as the note they are. And a refusal about a
# film that is already filed names the film and offers another name for the new copy — it never sends the
# operator to delete a finished one.
# The folder/download counterpart is ./media-import.sh (its parsing matches the library's series.rs).

set -euo pipefail

VERSION="dvd-film-import 1.2"

VIDEO_EXTS="mkv mp4 m4v webm avi mpg mpeg m2ts ts vob"
# A raw dump: MPEG-PS family. These are muxed to MKV (stream selection, native subtitles) instead of
# being copied through; an MKV that is already final is copied.
PS_EXTS="vob mpg mpeg m2ts ts ps m2v"
SUB_EXTS="srt vtt ass ssa"
FFPROBE="${FFPROBE:-ffprobe}"
FFMPEG="${FFMPEG:-ffmpeg}"
JQ="${JQ:-jq}"
LUCINA="${LUCINA_MEDIA:-lucina-media}"
LSDVD="${LSDVD:-lsdvd}"
# DVD_PROBE=off skips ffprobe; used only by --self-test, never for a real rip.
PROBE="${DVD_PROBE:-on}"
DEFAULT_SOURCE="${DVD_SOURCE:-/dev/sr0}"
# How hard ffprobe looks for streams. The default 5 MB / 5 s scan misses an audio stream that begins
# late in a raw dump and hands it back with zero channels, so the scan is opened up to the whole file.
PROBE_SIZE="${DVD_PROBE_SIZE:-4G}"
PROBE_USEC="${DVD_PROBE_USEC:-4G}"
# A DVD-Video stream never runs denser than about 10 MB/s, so a file holding more bytes per second of
# its own length than this cannot be a single title — it is joined parts with restarting timestamps.
DVD_MAX_BPS="${DVD_MAX_BYTES_PER_SEC:-10000000}"

# --- audio-language verification config ----------------------------------------------------------
AUDIO_LANG="${DVD_AUDIO_LANG:-da}"          # the language the film must speak
AUDIO_STREAM=""                             # --audio-stream: an explicit stream, never second-guessed
AUDIO_SAMPLE_START="${DVD_AUDIO_SAMPLE_START:-120}"   # seconds into the film to listen at
AUDIO_SAMPLE_SECS="${DVD_AUDIO_SAMPLE_SECS:-25}"      # how long to listen
AUDIO_SAMPLE_SHORT="${DVD_AUDIO_SAMPLE_SHORT:-30}"    # a dump too short for the window above
AUDIO_SAMPLE_POINTS="${DVD_AUDIO_SAMPLE_POINTS:-10 35 60 85}"  # per cent of the film's length to listen at
AUDIO_SPREAD_MIN="${DVD_LISTEN_SPREAD_MIN:-300}"      # under this many seconds one window is enough

# The film a dump folder built has to be as long as the title's own probe said, to the second; a film
# that is not is a read that stopped short or ran past the title, and nothing about it can be trusted.
DUR_TOLERANCE="${DVD_TITLE_DUR_TOLERANCE:-2}"
# Never listen inside the first three minutes of a film longer than ten minutes: that is where the studio
# logos are, and listening there is the mistake that refused a good disc.
AUDIO_FILM_MIN="${DVD_LISTEN_FILM_MIN:-600}"
AUDIO_FIRST_SEC="${DVD_LISTEN_AFTER:-180}"
# whisper: $WHISPER_BIN (or the library's $LUCINA_WHISPER_BIN), else whisper-gpu / whisper-cli.
WHISPER_BIN="${WHISPER_BIN:-${LUCINA_WHISPER_BIN:-}}"
WHISPER_MODEL="${WHISPER_MODEL:-${LUCINA_WHISPER_MODEL:-}}"
WHISPER_THREADS="${WHISPER_THREADS:-4}"
WHISPER_TIMEOUT="${WHISPER_TIMEOUT:-600}"

SUB_FILE=""                                 # --sub-file: a .srt/.vtt to embed as native subrip
DRY_RUN_AUDIO=0
DVD_LOG="${DVD_LOG:-on}"                    # off leaves the run's log file unwritten; used by --self-test
LOG_DIR_OPT="${DVD_LOG_DIR:-}"
LOG_FILE=""
TOOL_ERR=""                                 # the tools' own words, kept out of sight while there is no log
SRC_NAME=""
TITLE_ARG=""

# What the disc's own table decided, and what the title's own probe answered. Filled in by
# import_dump_folder.
VIDEO_TS_DIR=""; DISC_FOLDER=""; TABLE=""; TABLE_ROWS=""
FEATURE_TITLE=""; FEATURE_LEN=""; FEATURE_SEC=""; FEATURE_WHY=""
PROBE_JSON=""; PROBE_ROWS=""; TITLE_SEC=""
DISC_AUDIO_ORD=""; DISC_AUDIO_ID=""; DISC_AUDIO_CH=0; DISC_AUDIO_FMT=""; DISC_LANG=""; DISC_AUDIO_N=0
DISC_SUB_ORD=""; DISC_SUB_ID=""; DISC_SUB_N=0
ORIG_LANG=""; ORIG_AUDIO_ID=""; ORIG_SUB_ID=""
# The tracks the film keeps, one entry each: "<the title's stream index>|<language>|<channels>|<how>".
KEEP_AUDIO=(); KEEP_SUBS=()
BUILD_CMD=(); PROBE_TITLE_CMD=()
# The tracks the film keeps, as the print of them needs them: which probe index was wanted and which is the
# disc's own original, sound and subtitles each.
WANTED_AUDIO_PICK=""; ORIG_AUDIO_PICK=""; WANTED_SUB_PICK=""; ORIG_SUB_PICK=""
BUILD_TITLE=""; FINISH_DST=""; PLAN_DST=""; PLACE_NOTE=""; BUILDDIR=""
CATEGORY=""; CAT_ROOT=""

# Set by the verification: the audio stream to mux (0-based among audio streams, what -map 0:a:N
# wants), its ffprobe index (for cross-checking against lsdvd / VLC), and how the choice was made.
AUDIO_ORDINAL=-1
AUDIO_GLOBAL=-1
AUDIO_NOTE=""
SUB_ORDINAL=""                              # 0-based position of the subtitle track kept as backup
WORKDIR=""
MUX_ARGS=()
DETECTED=()                                 # per audio ordinal: the language heard, "" when unverified
LISTEN_SUMMARY=""                           # when named, detect_audio_language writes its vote to this file

# The scratch dir holds the audio samples and whisper's JSON; BUILDDIR is the hidden folder beside the
# film's place that the film is built in and moved out of. The trap stays here at the top level: set
# inside workdir() it would also fire in the command substitutions that call it, deleting the dir out
# from under the run. TOOL_ERR, the tools' own words kept out of sight, goes with the run too.
trap '[ -n "$WORKDIR" ] && rm -rf "$WORKDIR"; [ -n "$BUILDDIR" ] && rm -rf "$BUILDDIR"; [ -n "$TOOL_ERR" ] && rm -f "$TOOL_ERR" "$TOOL_ERR".*' EXIT

# --- categories ------------------------------------------------------------------------------
category_label() {
  case "$1" in
    film)   echo "Film" ;;
    dansk)  echo "Dansk film" ;;
    series) echo "TV Series" ;;
    anime)  echo "Anime" ;;
    *)      return 1 ;;
  esac
}

# A category's root is its setting and nothing else: the repository is public, so no folder of any one
# machine is written into it. The setting comes from the environment or from the library's own configuration,
# which main() sources; a run with neither refuses and names the setting (see category_setting).
category_root() {
  case "$1" in
    film)   printf '%s' "${FILM_DIR:-}" ;;
    dansk)  printf '%s' "${DANSK_FILM_DIR:-}" ;;
    series) printf '%s' "${TV_SERIES_DIR:-}" ;;
    anime)  printf '%s' "${ANIME_DIR:-}" ;;
    *)      return 1 ;;
  esac
}
# The setting a category's root is read from — the name a refusal has to say.
category_setting() {
  case "$1" in
    film)   printf '%s' FILM_DIR ;;
    dansk)  printf '%s' DANSK_FILM_DIR ;;
    series) printf '%s' TV_SERIES_DIR ;;
    anime)  printf '%s' ANIME_DIR ;;
    *)      return 1 ;;
  esac
}
category_is_series() { case "$1" in series|anime) return 0 ;; *) return 1 ;; esac; }
video_ext() { case " $VIDEO_EXTS " in *" ${1,,} "*) return 0 ;; *) return 1 ;; esac; }

# --- small helpers ---------------------------------------------------------------------------
pad2() { printf '%02d' "$((10#$1))"; }
is_number() { [[ "$1" =~ ^[0-9]+$ ]]; }
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

plausible_episode() {
  local n="$1"
  is_number "$n" || return 1
  n=$((10#$n))
  (( n >= 1 )) || return 1
  (( n >= 1900 && n <= 2099 )) && return 1
  case "$n" in 480|576|720|1080|1440|2160|4320) return 1 ;; esac
  return 0
}

# Turns a disc or file name into a clean film title: drop the extension, group tags and release junk,
# collapse separators. The result lands in the global CLEANED.
clean_title() {
  local r="$1"
  r="${r%.*}"                                # strip a trailing extension
  r="$(printf '%s' "$r" | sed -E 's/\[[^]]*\]//g; s/\([^)]*\)//g')"
  r="$(printf '%s' "$r" | sed -E 's/\b(19|20)[0-9]{2}\b//g')"        # the year is added back by --year
  r="$(printf '%s' "$r" | sed -E 's/[0-9]{3,4}[pi]//Ig; s/x ?26[45]//Ig; s/h ?26[45]//Ig; s/hevc//Ig; s/10 ?bit//Ig')"
  r="$(printf '%s' "$r" | sed -E 's/\b(dvdscr|web-?dl|web-?rip|hdrip|bluray|bdrip|brrip|hdtv|repack|proper|multi|dual|ac3|dts|dda|remux|extended|unrated|imax)\b//Ig')"
  r="${r//./ }"
  r="${r//_/ }"
  r="$(printf '%s' "$r" | tr -s '[:space:]' ' ' | sed -E 's/^ +//; s/ +$//')"
  CLEANED="$r"
}

# --- the tools, read the way they write -------------------------------------------------------------
#
# Six commands answer this script in text it parses: ffprobe, ffmpeg, lsdvd, df, jq and the listening
# tool. Every one of them is read the same way, and every one of them is run through `run_tool`:
#
#   * only its standard output is taken as the answer;
#   * its error stream never reaches the terminal of its own accord. It goes to the run's log when the run
#     has one; a run with no log (a dry run writes nothing, and DVD_LOG=off asks for none) appends it to a
#     file this run keeps aside, one per tool, which the run takes away with itself;
#   * those kept words are shown only when that tool failed — by `tool_no_answer` when its answer was
#     unusable, and by `show_tool_words` where a caller knows it exited badly. Nothing written there is
#     discarded: it is kept out of sight while the tools are still answering, and read back as the reason
#     when one of them did not;
#   * when the text in hand is not the answer expected, the run names the command and shows the first
#     lines of it, so the cause is in the message instead of in a trace.
#
# That is not tidiness. A real `ffprobe -f dvdvideo` writes three libdvdnav lines on its error stream
# before its JSON for every dump folder, and a real ffmpeg opens a file with its banner: a run that read
# both streams as the answer found no table, no length and no language on a disc whose table names seven
# streams and a Danish dub, and it said so with a jq parse error nobody could read as a cause. A run that
# merely *printed* them made an operator read a broken disc where the disc was fine.
#
# The rule holds for the two other tools this runs and reads — iconv, whose converted text becomes a
# subtitle, and the indexer, whose report is printed — and for `find`, which walks the dump: nowhere in the
# script is a command run with its two streams taken for one, or with its own words printed as news.

# The file this run keeps the tools' own words in is TOOL_ERR, made at the start of a run, one copy per tool
# so that the words shown for a failed command are that command's and not the last tool that talked. If it
# cannot be made the words stay on the run's error stream rather than vanish, and every message says so.
start_tool_err() {
  TOOL_ERR="$(mktemp "${TMPDIR:-/tmp}/dvd-tool-words.XXXXXX")" || TOOL_ERR=""
  [[ -n "$TOOL_ERR" ]] || echo "  note: the tools' own words cannot be kept aside this run; they stay on the run's error stream" >&2
}

# Where one tool's own words go: the run's log when it has one, this run's copy for that tool when it has
# no log to write to, and nothing when there is nowhere to keep them.
tool_err_file() {   # <the tool>
  local name="${1##*/}"
  if [[ -n "${LOG_FILE:-}" ]]; then printf '%s' "$LOG_FILE"; return 0; fi
  [[ -n "$TOOL_ERR" ]] || { printf ''; return 0; }
  printf '%s.%s' "$TOOL_ERR" "${name:-tool}"
}

# A tool, called the way this script reads tools: its standard output is its answer, its error stream goes
# to the run's log or to the copy kept for this run, and the tool's own exit status is what the caller sees.
run_tool() {
  local to; to="$(tool_err_file "${1:-}")"
  [[ -n "$to" ]] || to="/dev/stderr"      # nowhere to keep them: printed, never thrown away
  "$@" 2>>"$to"
}

# What a tool wrote about itself, printed where it can be read — which is only ever once that tool has
# failed. It is never lost: with a log it stands in it beside everything else the run said.
show_tool_words() {   # <the tool the message is about>
  local name="${1##*/}" f
  f="$(tool_err_file "$name")"
  if [[ -n "$LOG_FILE" ]]; then
    printf '  what %s wrote on its error stream is in the run'"'"'s log: %s\n' "$name" "$LOG_FILE" >&2
  elif [[ -z "$TOOL_ERR" ]]; then
    printf '  what %s wrote on its error stream is on the run'"'"'s error stream, above\n' "$name" >&2
  elif [[ -s "$f" ]]; then
    printf '  what %s wrote on its error stream, kept aside for this run and shown here because it failed:\n' "$name" >&2
    tail -n 8 "$f" | sed 's|^|    > |' >&2
  else
    printf '  %s wrote nothing on its error stream\n' "$name" >&2
  fi
}

# A tool came back with nothing the caller could use: say which tool, what it was meant to give, show the
# first lines of the text in hand and the words the tool itself wrote.
# <command> <what it was meant to give> <the text in hand>
#
# It reports and succeeds: the status a run ends with belongs to the caller, who knows whether the missing
# answer is a refusal or a note. A report that came back as a failure would, under `set -e`, end the run
# at the line that was only trying to explain.
tool_no_answer() {
  local name="${1##*/}" want="$2" text="${3:-}"
  printf '  %s gave no %s\n' "$name" "$want" >&2
  if [[ -n "${text//[[:space:]]/}" ]]; then
    printf '%s\n' "$text" | sed '/^[[:space:]]*$/d' | head -4 | sed 's/^/    | /' >&2
  else
    printf '    | (nothing on its standard output)\n' >&2
  fi
  show_tool_words "$name"
  return 0
}

# --- ffprobe validation ----------------------------------------------------------------------
validate_video() {
  local f="$1"
  [[ -f "$f" ]] || { echo "  missing: $f" >&2; return 1; }
  [[ -s "$f" ]] || { echo "  empty:   $f" >&2; return 1; }
  [[ "$PROBE" == "off" ]] && return 0
  if ! command -v "$FFPROBE" >/dev/null 2>&1; then
    echo "  $FFPROBE not found; refusing to import an unverified video" >&2; return 1
  fi
  if ! run_tool "$FFPROBE" -v error -select_streams v:0 -show_entries stream=codec_name -of csv=p=0 "$f" >/dev/null; then
    echo "  ffprobe found no video stream in $f" >&2
    show_tool_words "$FFPROBE"
    return 1
  fi
  return 0
}

# --- audio-language verification ----------------------------------------------------------------
#
# VLC's --sout-all re-numbers the AC3 substreams of an ARccOS disc, so the track lsdvd calls
# 0x81 = da can come back out of the dump speaking English — and a PS dump usually drops the language
# tags altogether, so there is nothing to trust but the audio itself. Every candidate is therefore
# listened to, and an import that cannot show the requested language fails loudly instead of shipping.

require_tool() {
  local name="$1" hint="${2:-}"
  if command -v "$name" >/dev/null 2>&1; then return 0; fi
  echo "  $name not found${hint:+; $hint}" >&2
  return 1
}

is_ps_source() { case " $PS_EXTS " in *" ${1,,} "*) return 0 ;; *) return 1 ;; esac; }
is_sub_file()  { case " $SUB_EXTS "  in *" ${1,,} "*) return 0 ;; *) return 1 ;; esac; }

# One ffprobe JSON dump, one line per stream:
#   ordinal | ffprobe index | codec | channels | layout | tag language | tag title | stream id
# The ordinal is what -map 0:a:N wants; the index and the stream id (0x80, 0x81 for sound; 0x20, 0x21 for
# subtitles) are what the disc and lsdvd talk about, so both are kept for the diagnostic table — a track
# is only reconcilable back to the disc through its id.
stream_rows() {   # <a|s> <file>
  local kind="$1" f="$2" json rc=0
  require_tool "$FFPROBE" || return 1
  require_tool "$JQ" "install jq, or point \$JQ at it" || return 1
  # The probe's standard output only: what it writes about the file goes to the log, or to the words this
  # run keeps aside until a tool has failed.
  json="$(run_tool "$FFPROBE" -v error -probesize "$PROBE_SIZE" -analyzeduration "$PROBE_USEC" \
    -select_streams "$kind" -show_streams -of json "$f")" || rc=$?
  if (( rc != 0 )) || [[ "$json" != *'"streams"'* ]]; then
    tool_no_answer "$FFPROBE" "a stream listing of $f (exit $rc)" "$json"
    return 1
  fi
  run_tool "$JQ" -r '(.streams // []) | to_entries[] |
    "\(.key)|\(.value.index)|\(.value.codec_name // "?")|\(.value.channels // 0)|\(.value.channel_layout // "-")|\(.value.tags.language // "-")|\(.value.tags.title // "-")|\(.value.id // "-")"' <<<"$json"
}

# An audio row that names no channels was not really found: it is a stream ffprobe saw late enough to
# count but not to read its layout. Such a row is never a candidate and never ships.
audio_row_usable() {   # <row>
  local ch; ch="$(cut -d'|' -f4 <<<"$1")"
  ch="${ch//[^0-9]/}"
  [[ -n "$ch" ]] && (( 10#$ch > 0 ))
}

# Rows that were not found, printed as their ordinals: "0 2", or "" when every row is usable.
unusable_audio_rows() {   # <rows>
  local rows="$1" line out=""
  while IFS= read -r line; do
    [[ -z "$line" ]] && continue
    audio_row_usable "$line" || out+="${out:+ }${line%%|*}"
  done <<<"$rows"
  printf '%s' "$out"
}

print_audio_table() {   # <rows> <heard: one language per line, "" where nothing was identified>
  local rows="$1" heard="${2:-}" line o idx codec ch layout tl tt sid h l
  local -a heard_rows=()
  if [[ -n "$heard" ]]; then
    while IFS= read -r l; do heard_rows+=("$l"); done <<<"$heard"
  fi
  printf '  %-3s %-7s %-6s %-4s %-11s %-5s %-6s %-7s %s\n' "#" "ffprobe" "codec" "ch" "layout" "tag" "heard" "id" "title"
  while IFS= read -r line; do
    [[ -z "$line" ]] && continue
    IFS='|' read -r o idx codec ch layout tl tt sid <<<"$line"
    h="${heard_rows[$o]:-}"
    [[ -z "$h" ]] && h="?"
    printf '  %-3s %-7s %-6s %-4s %-11s %-5s %-6s %-7s %s\n' "$o" "$idx" "$codec" "$ch" "$layout" "$tl" "$h" "$sid" "$tt"
  done <<<"$rows"
}

# whisper names a language as an ISO code or as a name, a disc's table as a two- or three-letter code;
# all of them land on the library's two letters.
norm_lang() {
  local l; l="$(lower "${1:-}")"; l="${l%% *}"
  case "$l" in
    da|dan|danish|dansk)      echo da ;;
    en|eng|english)           echo en ;;
    sv|swe|swedish|svenska)   echo sv ;;
    no|nb|nn|nor|nob|nno|norwegian|norsk) echo no ;;
    de|deu|ger|german|deutsch) echo de ;;
    fr|fra|french|francais)   echo fr ;;
    es|spa|spanish|espanol)   echo es ;;
    it|ita|italian|italiano)  echo it ;;
    nl|nld|dut|dutch|nederlands) echo nl ;;
    "fi"|fin|finnish|suomi)   echo "fi" ;;
    pl|pol|polish|polski)     echo pl ;;
    *)                        printf '%s' "${1:-}" ;;
  esac
}

# $WHISPER_BIN (or the library's $LUCINA_WHISPER_BIN) wins; else the gpu wrapper, else whisper.cpp.
whisper_runner() {
  if [[ -n "$WHISPER_BIN" ]]; then printf '%s' "$WHISPER_BIN"; return 0; fi
  local c
  for c in whisper-gpu "$HOME/bin/whisper-gpu" whisper-cli \
           "$HOME/Projects/whisper.cpp/build/bin/whisper-cli" scoped-whisper-cli; do
    if command -v "$c" >/dev/null 2>&1 || [[ -x "$c" ]]; then printf '%s' "$c"; return 0; fi
  done
  return 1
}

media_duration() {   # <file> -> seconds, or "" when ffprobe cannot say
  # An unreadable length is said once, by the run that needed it: the callers below all carry on with "",
  # so a probe that answers nothing would otherwise vanish into a film with no measured length.
  local d rc=0
  d="$(run_tool "$FFPROBE" -v error -show_entries format=duration -of csv=p=0 "$1")" || rc=$?
  if [[ "$d" =~ ^[0-9]+([.][0-9]+)?$ ]]; then printf '%s' "$d"; return 0; fi
  tool_no_answer "$FFPROBE" "length for $1 (exit $rc)" "$d"
  return 0
}

# The listening window: 25 s from 120 s in. A dump too short for that gets 30 s from the top.
sample_window() {   # <duration or ""> -> "<start> <secs>"
  local d="${1:-}"
  if [[ -z "$d" ]]; then printf '0 %s' "$AUDIO_SAMPLE_SHORT"; return 0; fi
  if awk -v d="$d" -v s="$AUDIO_SAMPLE_START" -v n="$AUDIO_SAMPLE_SECS" 'BEGIN{ exit !(d >= s + n) }'; then
    printf '%s %s' "$AUDIO_SAMPLE_START" "$AUDIO_SAMPLE_SECS"
  else
    printf '0 %s' "$AUDIO_SAMPLE_SHORT"
  fi
}

# The offsets, in seconds, a film is listened to. Spread over its own length so the studio logos at
# the start cannot speak for the film; a clip shorter than AUDIO_SPREAD_MIN gets the one window above.
# On a film longer than AUDIO_FILM_MIN no point is ever inside the first AUDIO_FIRST_SEC seconds.
listen_offsets() {   # <duration or ""> -> one offset per line, ascending, no repeats
  local d="${1:-}" p s prev=""
  if [[ -z "$d" ]] || ! awk -v d="$d" -v m="$AUDIO_SPREAD_MIN" 'BEGIN{ exit !(d >= m) }'; then
    sample_window "$d" | cut -d' ' -f1
    return 0
  fi
  local -a offs=()
  for p in $AUDIO_SAMPLE_POINTS; do
    is_number "$p" || continue
    s="$(awk -v d="$d" -v pc="$p" -v n="$AUDIO_SAMPLE_SECS" -v m="$AUDIO_FILM_MIN" -v f="$AUDIO_FIRST_SEC" 'BEGIN{
      s = int(d * pc / 100)
      if (d >= m && s < f) s = f              # the first minutes of a film are logos, not dialogue
      if (s + n > d) s = int(d - n)           # the window has to fit inside the film
      if (s < 0) s = 0
      print s }')"
    offs+=( "$s" )
  done
  (( ${#offs[@]} )) || { sample_window "$d" | cut -d' ' -f1; return 0; }
  printf '%s\n' "${offs[@]}" | sort -n -u
}

# The same offsets as one line, for the log.
listen_plan() {   # <duration or ""> -> "402s 2751s ... of 8767s"
  local d="${1:-}" o line
  line="$(listen_offsets "$d" | paste -sd' ' - | sed 's/ /s /g')"
  line="${line% }s"
  printf '%s of %ss' "${line:-0s}" "${d%.*}"
}

# What one listening pass decided, read back by the caller: "answer agree points speech strict".
# answer is the language the speech points most often said ("-" when none of them heard speech), agree
# how many said it, points how many were listened to, speech how many of those heard speech, and strict
# is 1 only when no other language was said as often — a tie decides nothing about a film.
speech_vote() {   # <values...>
  local v best="" bn=0 tie=0 n i
  for v in "$@"; do
    n=0
    for i in "$@"; do [[ "$i" == "$v" ]] && n=$((n + 1)); done
    if (( n > bn )); then best="$v"; bn=$n
    elif (( n == bn )) && [[ "$v" != "$best" ]]; then tie=1
    fi
  done
  printf '%s %s %s %s %s' "${best:--}" "$bn" "$#" "$#" "$(( tie ? 0 : 1 ))"
}

# The language that most of the listening points agree on; a tie goes to the first one heard.
majority() {   # <values...>
  local a; read -r a _ _ _ _ <<<"$(speech_vote "$@")"
  printf '%s' "$a"
}

extract_audio_sample() {   # <file> <ordinal> <out.wav> [start] [secs] — mono 16 kHz for whisper
  local f="$1" ord="$2" out="$3" ss="${4:-}" t="${5:-$AUDIO_SAMPLE_SECS}" d
  require_tool "$FFMPEG" || return 1
  # The length is read once: the window and the shortening below are both measured from that one number.
  d="$(media_duration "$f")"
  if [[ -z "$ss" ]]; then read -r ss t <<<"$(sample_window "$d")"; fi
  if [[ -n "$d" ]] && awk -v d="$d" -v ss="$ss" -v t="$t" 'BEGIN{ exit !(d > ss && (d - ss) < t) }'; then
    t="$(awk -v d="$d" -v ss="$ss" 'BEGIN{ printf "%g", d - ss }')"
  fi
  # What the sample is: the file ffmpeg writes. What ffmpeg says about itself is never the sample, so it
  # goes where every tool's words go, and it is shown here only because this call failed.
  if ! run_tool "$FFMPEG" -y -v error -ss "$ss" -t "$t" -i "$f" -map "0:a:$ord" \
       -ac 1 -ar 16000 -c:a pcm_s16le -f wav "$out" >/dev/null; then
    printf '  %s could not sample audio stream %s of %s\n' "${FFMPEG##*/}" "$ord" "$f" >&2
    show_tool_words "$FFMPEG"
    return 1
  fi
  [[ -s "$out" ]] || { printf '  %s wrote no sample for audio stream %s of %s\n' "${FFMPEG##*/}" "$ord" "$f" >&2; return 1; }
}

# One listening point: the language whisper hears on one stream from <start> seconds on, or nothing
# when it cannot tell.
listen_once() {   # <file> <ordinal> <start> <dir> <runner>
  local f="$1" ord="$2" ss="$3" dir="$4" runner="$5" d wav prefix log lang rc=0
  wav="$dir/audio-$ord.wav"; prefix="$dir/whisper-$ord"; log="$dir/whisper-$ord.log"
  : >"$log"
  if ! extract_audio_sample "$f" "$ord" "$wav" "$ss"; then
    echo "  note: could not sample audio stream $ord at ${ss}s" >&2; return 0
  fi
  # A stub of a sample makes whisper invent a language; that is worse than admitting it cannot tell.
  d="$(media_duration "$wav")"
  if [[ -z "$d" ]] || ! awk -v d="$d" 'BEGIN{ exit !(d >= 1) }'; then
    echo "  note: the ${ss}s sample of audio stream $ord was too short to identify" >&2; return 0
  fi

  local -a args=()
  if [[ -n "$WHISPER_MODEL" ]]; then args+=( -m "$WHISPER_MODEL" ); fi
  args+=( -l auto -t "$WHISPER_THREADS" -oj -of "$prefix" -f "$wav" )
  case "$runner" in *whisper-cli*|*scoped-whisper*) args+=( -ng ) ;; esac

  # Drop any earlier result for this prefix: a stale JSON read as a fresh identification is how the
  # wrong language gets reported as verified.
  rm -f "$prefix.json"
  local -a pre=()
  if command -v timeout >/dev/null 2>&1; then pre=( timeout "$WHISPER_TIMEOUT" ); fi
  # The runner's standard output is kept as its report. Its error stream, where a runner writes its own
  # progress, goes where every tool's words go: what a runner says about itself is never read back as the
  # language it heard, and it is not the run's news either.
  run_tool "${pre[@]}" "$runner" "${args[@]}" >"$log" || rc=$?
  if (( rc != 0 )); then
    printf '  note: %s exited %s on audio stream %s at %ss\n' "${runner##*/}" "$rc" "$ord" "$ss" >&2
    show_tool_words "$runner"
    return 0
  fi

  lang=""
  if [[ -f "$prefix.json" ]]; then
    lang="$(run_tool "$JQ" -r '.result.language // empty' "$prefix.json")" || {
      tool_no_answer "$JQ" "language in the runner's answer $prefix.json" "$(head -4 "$prefix.json")"
      lang=""; }
  fi
  # The older builds write no language into their JSON and say it on their standard output instead.
  if [[ -z "$lang" ]]; then
    lang="$(sed -nE 's/.*[Dd]etected language:[[:space:]]*([^ ,\]]+).*/\1/p' "$log" | head -1)"
  fi
  [[ -z "$lang" ]] && return 0
  norm_lang "$lang"
}

# What the runner heard at one point, so the log carries the words and not only a language code. The
# JSON shapes of the whisper builds differ, so they are tried in order and none is trusted over another.
whisper_words() {   # <dir> <ordinal>
  local j="$1/whisper-$2.json" t
  [[ -f "$j" ]] || { printf '%s' "-"; return 0; }
  t="$(run_tool "$JQ" -r '[(.transcription[]?.text? // empty), (.result.transcript? // empty), (.text? // empty)]
        | join(" ") | gsub("\\s+"; " ") | sub("^ "; "") | sub(" $"; "") | .[0:160]' "$j")" || t=""
  [[ -n "$t" ]] || { printf '%s' "-"; return 0; }
  printf '%s' "$t"
}

# Prints the language a stream speaks, taken at every listening point of the film, or nothing when no
# point could be identified. A stream that cannot be identified is never treated as a match — it is
# reported as unverified in the table. A point where nothing was heard is said out loud and kept out of
# the vote; what was heard at each point is printed as it is judged, and when $LISTEN_SUMMARY names a
# file the vote (points, speech, answer, agreement, whether it stood clear) is written there for the
# caller to report.
detect_audio_language() {   # <file> <ordinal>
  local f="$1" ord="$2" runner d off dir here k words answer agree points speech strict
  local -a offs=() langs=() recs=()
  runner="$(whisper_runner)" || return 0
  workdir || return 0
  d="$(media_duration "$f")"
  mapfile -t offs <<<"$(listen_offsets "$d")"
  for k in "${!offs[@]}"; do
    off="${offs[$k]}"
    [[ -n "$off" ]] || continue
    dir="$WORKDIR/pt$k"; mkdir -p "$dir"
    here="$(listen_once "$f" "$ord" "$off" "$dir" "$runner")"
    if [[ -z "$here" ]]; then
      printf '  audio stream %s at %ss: no speech heard\n' "$ord" "$off" >&2
      recs+=( "point $off - no speech heard" )
      continue
    fi
    here="$(norm_lang "$here")"
    words="$(whisper_words "$dir" "$ord")"
    printf '  audio stream %s at %ss: %s, heard "%s"\n' "$ord" "$off" "$here" "$words" >&2
    recs+=( "point $off $here $words" )
    langs+=( "$here" )
  done
  if (( ${#langs[@]} == 0 )); then
    echo "  note: audio stream $ord gave nothing to identify at any of the ${#offs[@]} listening points" >&2
    if [[ -n "$LISTEN_SUMMARY" ]]; then
      { printf 'vote %s 0 - 0 0\n' "${#offs[@]}"; (( ${#recs[@]} )) && printf '%s\n' "${recs[@]}"; } >"$LISTEN_SUMMARY"
    fi
    return 0
  fi
  read -r answer agree points speech strict <<<"$(speech_vote "${langs[@]}")"
  printf '  audio stream %s: %s at %s of %s listening points (%s of %s where speech was heard)\n' \
    "$ord" "$answer" "$agree" "${#offs[@]}" "$agree" "$speech" >&2
  if [[ -n "$LISTEN_SUMMARY" ]]; then
    { printf 'vote %s %s %s %s %s\n' "${#offs[@]}" "$speech" "$answer" "$agree" "$strict"
      printf '%s\n' "${recs[@]}"
    } >"$LISTEN_SUMMARY"
  fi
  printf '%s' "$answer"
}

# Sets AUDIO_ORDINAL / AUDIO_GLOBAL / AUDIO_NOTE, or fails loudly with the whole table on stderr.
# An explicit --audio-stream is the operator's call and is never second-guessed; anything else has to
# be heard speaking $AUDIO_LANG before it is muxed.
pick_audio_stream() {   # <file>
  local f="$1" rows runner heard="" line target best=-1 best_ch=-1 i det d identified=0
  rows="$(stream_rows a "$f")" || { echo "  cannot probe the audio streams of $f" >&2; return 1; }
  local -a list=()
  while IFS= read -r line; do [[ -n "$line" ]] && list+=("$line"); done <<<"$rows"
  (( ${#list[@]} )) || { echo "  no audio stream in $f" >&2; return 1; }

  # A stream ffprobe read with no channels is not a stream it found: name it, and never choose it.
  local dead; dead="$(unusable_audio_rows "$rows")"
  local -a usable=()
  for i in "${!list[@]}"; do
    if audio_row_usable "${list[$i]}"; then usable+=("$i"); else
      echo "  note: audio stream $i of ${f##*/} reports 0 channels — not counted as a found stream" >&2
    fi
  done
  (( ${#usable[@]} )) || {
    echo "  every audio stream of ${f##*/} was probed with 0 channels — refusing to mux a film whose audio cannot be read" >&2
    print_audio_table "$rows" ""
    echo "  give the VIDEO_TS dump folder so the languages come from the disc's own table, or pass --audio-stream <idx> if you are sure this file is sound" >&2
    return 1
  }

  if [[ -n "$AUDIO_STREAM" ]]; then
    if ! is_number "$AUDIO_STREAM" || (( 10#$AUDIO_STREAM >= ${#list[@]} )); then
      echo "  --audio-stream $AUDIO_STREAM is not one of the ${#list[@]} audio streams (0..$(( ${#list[@]} - 1 )))" >&2
      print_audio_table "$rows" ""
      return 1
    fi
    if ! audio_row_usable "${list[$((10#$AUDIO_STREAM))]}"; then
      echo "  --audio-stream $AUDIO_STREAM names a stream with 0 channels, so it cannot be muxed" >&2
      print_audio_table "$rows" ""
      echo "  choose one of the streams the table marks usable: ${usable[*]}" >&2
      return 1
    fi
    AUDIO_ORDINAL=$((10#$AUDIO_STREAM))
    IFS='|' read -r _ AUDIO_GLOBAL _ _ _ _ _ <<<"${list[$AUDIO_ORDINAL]}"
    AUDIO_NOTE="explicit --audio-stream; language not verified"
    echo "audio streams in ${f##*/} (--audio-stream override):"
    print_audio_table "$rows" ""
    echo "  -> muxing audio #$AUDIO_ORDINAL (ffprobe stream $AUDIO_GLOBAL): $AUDIO_NOTE"
    return 0
  fi

  runner="$(whisper_runner)" || runner=""
  DETECTED=()
  local d_film; d_film="$(media_duration "$f")"
  # Without a length there is no way to spread the listening over the film, and listening at the top of a
  # raw dump is the mistake that refused a good disc. The rule is about the length, not about the extension:
  # a container whose duration element was never written — a download cut short is the ordinary way — reads
  # no length either, and is refused the same, whatever it is called.
  if [[ -z "$d_film" ]]; then
    echo "  the length of ${f##*/} cannot be read, so it cannot be listened to over its film — refusing to judge it from its first seconds." >&2
    if is_ps_source "${f##*.}"; then
      echo "  give the VIDEO_TS folder of the dump instead ($f's parts belong to it); the disc's own table then names the language." >&2
    else
      echo "  a file whose length is missing is usually one that stopped early: check its size against what was downloaded, or give the VIDEO_TS folder if it came from a dump." >&2
      echo "  if you are sure what the file holds, --audio-stream <idx> names the track and the run says the film was shipped unheard." >&2
    fi
    return 1
  fi
  for i in "${!list[@]}"; do
    det=""
    if [[ -z "$runner" ]]; then :
    elif ! audio_row_usable "${list[$i]}"; then
      echo "  audio stream $i has 0 channels, so it is not listened to"
    else
      echo "  listening to audio stream $i at: $(listen_plan "$d_film") ..."
      det="$(detect_audio_language "$f" "$i")"
    fi
    DETECTED+=( "${det:-?}" )
  done
  heard="$(printf '%s\n' "${DETECTED[@]}")"
  echo "audio streams in ${f##*/}:"
  print_audio_table "$rows" "$heard"

  for d in "${DETECTED[@]}"; do
    if [[ "$d" != "?" ]]; then identified=$((identified + 1)); fi
  done

  target="$(norm_lang "$AUDIO_LANG")"
  for i in "${usable[@]}"; do
    IFS='|' read -r _ _ _ ch _ _ _ <<<"${list[$i]}"
    # The widest track in the target language wins, so a 5.1 feature beats a 2.0 commentary.
    if [[ "${DETECTED[$i]}" == "$target" ]] && (( ch > best_ch )); then best=$i; best_ch=$ch; fi
  done

  if (( best < 0 )); then
    # One stream and nothing heard on it: there is no other track to pick, so it ships — but loudly,
    # because its language is unknown. Two or more streams is where a wrong guess does the damage.
    if (( ${#usable[@]} == 1 )) && (( identified == 0 )); then
      best="${usable[0]}"
      AUDIO_ORDINAL=$best
      IFS='|' read -r _ AUDIO_GLOBAL _ _ _ _ _ <<<"${list[$best]}"
      AUDIO_NOTE="the only audio stream, and nothing was heard on it, so its language is unverified"
      echo "  WARNING: one audio stream whose language could not be identified — shipping it unverified against --audio-lang $AUDIO_LANG" >&2
      echo "  -> muxing audio #$AUDIO_ORDINAL (ffprobe stream $AUDIO_GLOBAL): $AUDIO_NOTE"
      return 0
    fi
    echo "  no audio stream speaks '$AUDIO_LANG' ($target) — refusing to mux this film in the wrong language" >&2
    if [[ -z "$runner" ]]; then
      echo "  no whisper runner: set WHISPER_BIN / LUCINA_WHISPER_BIN (and WHISPER_MODEL), or pass --audio-stream <idx>" >&2
    elif (( identified == 0 )); then
      echo "  whisper ($runner) identified no stream at all: check WHISPER_MODEL, or pass --audio-stream <idx>" >&2
    else
      echo "  pass --audio-stream <idx> to override, or --audio-lang <lang> if $AUDIO_LANG is not what this disc should speak" >&2
      [[ -z "$dead" ]] || echo "  a stream that reports 0 channels is not counted: when this is a dump, give its VIDEO_TS folder so the languages come from the disc's own table." >&2
    fi
    return 1
  fi

  AUDIO_ORDINAL=$best
  IFS='|' read -r _ AUDIO_GLOBAL _ _ _ _ _ <<<"${list[$best]}"
  AUDIO_NOTE="heard $target on #$best, the widest ($best_ch ch) track in that language"
  echo "  -> muxing audio #$AUDIO_ORDINAL (ffprobe stream $AUDIO_GLOBAL): $AUDIO_NOTE"
  return 0
}

# --- subtitles ------------------------------------------------------------------------------------

# The disc's own subtitle track, kept as a backup beside the native text one. SUB_ORDINAL is its
# 0-based position among the source's subtitle streams; "" when the disc has none.
load_sub_backup() {   # <file>
  local f="$1" rows line
  SUB_ORDINAL=""
  rows="$(stream_rows s "$f")" || return 1
  line="$(printf '%s\n' "$rows" | head -1)"
  [[ -z "$line" ]] && return 0
  IFS='|' read -r SUB_ORDINAL _ _ _ _ _ _ <<<"$line"
}

# A supplied .srt/.vtt becomes a native UTF-8 subrip track, so Vesta shows subtitles at once instead
# of OCRing a bitmap at runtime. DVD subs are often single-byte; convert those, loudly.
prepare_sub_file() {   # <path> -> the path to mux
  local f="$1" out
  [[ -f "$f" ]] || { echo "  --sub-file not found: $f" >&2; return 1; }
  [[ -s "$f" ]] || { echo "  --sub-file is empty: $f" >&2; return 1; }
  is_sub_file "${f##*.}" || { echo "  --sub-file wants .srt/.vtt/.ass/.ssa, got: $f" >&2; return 1; }
  if run_tool iconv -f UTF-8 -t UTF-8 "$f" >/dev/null; then printf '%s' "$f"; return 0; fi
  workdir || return 1
  out="$WORKDIR/subs.utf8.${f##*.}"
  # The converted text is what its standard output writes; the byte it could not map is what it says about
  # itself, and that goes with the other tools' words rather than into the subtitle or the bin.
  if ! run_tool iconv -f ISO-8859-1 -t UTF-8 "$f" >"$out" || [[ ! -s "$out" ]]; then
    printf '  --sub-file is neither UTF-8 nor ISO-8859-1: %s\n' "$f" >&2
    show_tool_words iconv
    return 1
  fi
  echo "  note: $f was not UTF-8; converted from ISO-8859-1" >&2
  printf '%s' "$out"
}

# The final MKV: the video, the one verified audio stream, the native text subtitle (tagged and
# default, so Vesta loads it immediately) and the disc's own subtitle tracks behind it as a backup.
build_mux_args() {   # <src> <dst.mkv>
  local src="$1" dst="$2" lang
  lang="$(norm_lang "$AUDIO_LANG")"
  # +genpts: a --sout mux=ps dump can hand over packets with no timestamp, which matroska refuses.
  MUX_ARGS=( -y -v error -fflags +genpts -i "$src" )
  if [[ -n "$SUB_FILE" ]]; then MUX_ARGS+=( -i "$SUB_FILE" ); fi
  MUX_ARGS+=( -map 0:v:0 -map "0:a:$AUDIO_ORDINAL" )
  if [[ -n "$SUB_FILE" ]]; then
    MUX_ARGS+=( -map 1:s:0 )                                  # the text track becomes subtitle 0
    if [[ -n "$SUB_ORDINAL" ]]; then MUX_ARGS+=( -map "0:s:$SUB_ORDINAL" ); fi
    MUX_ARGS+=( -c:v copy -c:a copy -c:s:0 srt -metadata:s:s:0 "language=$lang" -disposition:s:0 default )
    if [[ -n "$SUB_ORDINAL" ]]; then MUX_ARGS+=( -c:s:1 copy ); fi
  else
    MUX_ARGS+=( -c:v copy -c:a copy )
    if [[ -n "$SUB_ORDINAL" ]]; then MUX_ARGS+=( -map 0:s -c:s copy ); fi
  fi
  MUX_ARGS+=( "$dst" )
}

run_mux() {   # <src> <dst.mkv>
  require_tool "$FFMPEG" "apt install ffmpeg: the selected streams are muxed with it" || return 1
  if ! run_tool "$FFMPEG" "${MUX_ARGS[@]}" >/dev/null; then
    printf '  %s failed the mux of %s\n' "${FFMPEG##*/}" "${1##*/}" >&2
    show_tool_words "$FFMPEG"
    echo "  nothing was filed and the source is untouched; --dry-run prints the command, and --audio-stream <idx> names a stream ffmpeg may have refused." >&2
    return 1
  fi
}

sub_packet_count() {   # <file> <subtitle ordinal> -> packets, 0 when there is no such track
  local n rc=0
  n="$(run_tool "$FFPROBE" -v error -select_streams "s:$2" -count_packets -show_entries stream=nb_read_packets -of csv=p=0 "$1")" || rc=$?
  n="${n//[^0-9]/}"
  if [[ -z "$n" ]]; then
    tool_no_answer "$FFPROBE" "packet count for subtitle $2 of $1 (exit $rc)" "$n"
    n=0
  fi
  printf '%s' "$n"
}

# A subtitle track that muxed to nothing is the failure Vesta shows as "no subtitles at all": the
# track has to carry packets, not merely exist.
verify_sub_packets() {   # <mkv> <subtitle ordinal>
  local n; n="$(sub_packet_count "$1" "$2")"
  if (( n <= 0 )); then
    echo "  subtitle track $2 of ${1##*/} carries 0 packets — refusing to ship it" >&2
    echo "  re-run with --audio-lang <lang> naming a subtitle the disc's table really carries for the title, or without the disc's subtitles at all." >&2
    echo "  pass --sub-file with a .srt or .vtt to ship the film with a text subtitle in their place." >&2
    return 1
  fi
  echo "  subtitle track $2: $n packet(s)"
}

workdir() {
  if [[ -n "$WORKDIR" ]]; then return 0; fi
  WORKDIR="$(mktemp -d "${TMPDIR:-/tmp}/dvd-import.XXXXXX")" || return 1
}

# --- source discovery ------------------------------------------------------------------------

# A file printed the way the operator reads it back.
bytes_h() {   # <bytes>
  local n="${1:-0}"
  if command -v numfmt >/dev/null 2>&1; then
    numfmt --to=iec-i --suffix=B "$n" 2>/dev/null && return 0
  fi
  printf '%s B' "$n"
}

# The evidence that a file is several parts laid end to end: the film's own clock starts again part-way
# through it. One DVD-Video title runs one clock, so a jump back of more than two seconds on the picture
# track is a new part beginning — and the file then holds the bytes of several titles and the timeline of
# none of them. Only the picture is looked at: a commentary or subtitle that begins late is one clock too.
timestamp_restarts() {   # <file> -> 0 when the picture's stamps jump back over 2 s
  local n
  n="$(run_tool "$FFPROBE" -v error -probesize "$PROBE_SIZE" -analyzeduration "$PROBE_USEC" -select_streams v:0 \
        -show_entries packet=pts_time -of csv=p=0 "$1" |
    awk 'NF { gsub(/[^0-9.+-]/, "", $0); if ($0 !~ /[0-9]/) next; if (have && p - $0 > 2) b++; p = $0 + 0; have = 1 }
         END { printf "%d", b + 0 }')"
  n="${n//[^0-9]/}"
  [[ -n "$n" ]] && (( n > 0 ))
}

# A PS-family file is called joined only on that evidence. Bytes per second of its own length is not
# evidence: a camera or capture .ts at broadcast bitrate is denser than a DVD ever was, and it is one
# legal film — length alone never refuses anything.
looks_joined() {   # <file> -> 0 when the file's timestamps restart inside it
  local f="$1" d
  is_ps_source "${f##*.}" || return 1
  [[ -f "$f" ]] || return 1
  d="$(media_duration "$f")"
  [[ -n "$d" ]] || return 1
  timestamp_restarts "$f"
}

joined_note() {   # <file>
  local f="$1" d size
  d="$(media_duration "$f")"; size="$(stat -c '%s' "$f" 2>/dev/null || echo 0)"
  echo "  ${f##*/} starts its timestamps again inside itself, which is what joined VOB parts do: it holds $(bytes_h "$size") on the timeline of ${d%.*} s." >&2
  echo "  Give the VIDEO_TS folder of the dump instead ($f's parts belong to it); ffmpeg then reads the title in the disc's own play order." >&2
}

# The same suspicion, without the evidence: said out loud, and the run goes on with the file.
dense_note() {   # <file>
  local f="$1" d size
  is_ps_source "${f##*.}" || return 0
  d="$(media_duration "$f")"; [[ -n "$d" ]] || return 0
  size="$(stat -c '%s' "$f" 2>/dev/null || echo 0)"
  awk -v s="$size" -v d="$d" -v bps="$DVD_MAX_BPS" 'BEGIN{ exit !(s > d * bps) }' || return 0
  echo "  note: ${f##*/} holds $(bytes_h "$size") in ${d%.*} s, denser than a DVD-Video stream runs — but its timestamps do not restart, so it is read as one film." >&2
  echo "        if this file really is joined VOB parts, give the VIDEO_TS folder of the dump instead." >&2
}

# Every plausible video file under a source, one per line. For a mounted disc this walks VIDEO_TS /
# BDMV / STREAMS; for a plain file it is just that file. Hidden paths are skipped.
list_candidates() {
  local src="$1" ext f
  if [[ -f "$src" ]]; then
    ext="${src##*.}"
    video_ext "$ext" && printf '%s\n' "$src"
    return
  fi
  if [[ ! -d "$src" ]]; then echo "source not a file or directory: $src" >&2; return 1; fi
  while IFS= read -r -d '' f; do
    ext="${f##*.}"
    video_ext "$ext" && printf '%s\n' "$f"
  done < <(run_tool find "$src" -type f -not -path '*/.*' -print0)
}

# The main feature = the largest candidate, unless one is named trailer/sample/short.
# A --main-title N (a 1-based index into the sorted-by-size list) overrides the pick.
pick_main() {
  local src="$1" want_main="$2"
  local -a files=()
  local f
  while IFS= read -r f; do files+=("$f"); done < <(list_candidates "$src")
  (( ${#files[@]} )) || return 1
  if (( ${#files[@]} == 1 )); then printf '%s\n' "${files[0]}"; return 0; fi

  local -a sorted=()
  mapfile -t sorted < <(
    for f in "${files[@]}"; do
      printf '%s\t%s\n' "$(stat -c '%s' "$f" 2>/dev/null || echo 0)" "$f"
    done | sort -rn -k1 | cut -f2-
  )

  if [[ -n "$want_main" ]]; then
    printf '%s\n' "${sorted[$((want_main - 1))]}"
    return 0
  fi
  local local_re='trailer|sample|short|featurette|spot'
  local c
  for c in "${sorted[@]}"; do
    local bn; bn="$(basename "$c")"
    local lbn; lbn="$(lower "$bn")"
    if [[ "$lbn" =~ $local_re ]]; then continue; fi
    printf '%s\n' "$c"; return 0
  done
  # All were trailers: fall back to the largest.
  printf '%s\n' "${sorted[0]}"
}

# --- the disc's own table ----------------------------------------------------------------------
#
# A dump folder — a VIDEO_TS, or a folder that holds one — is what the disc's table was written for:
# `lsdvd -a -s <folder>` names every title with its length and every audio and subtitle stream with its
# language and stream id. The file the VOB parts were joined into has no tags and a timeline that
# restarts at every part, so there is nothing there to select by. Given a dump folder the table therefore
# picks the tracks by stream id, the muxer appends the parts onto one continuous timeline, and the
# listening afterwards checks the film that came out instead of guessing the choice from its minutes.

# The table as three kinds of row:
#   T <title> <length> <seconds> <vts or 0>
#   A <title> <ordinal> <stream id or "-"> <language> <format> <channels>
#   S <title> <ordinal> <stream id or "-"> <language>
# The ordinal is the stream's place in the title's own list, which is what a muxer counts; the stream id
# (0x81 for the second audio, 0x21 for the second subtitle) is what the disc calls it and what the operator
# reads in the table, so both are carried through the run. A listing that prints no id leaves it "-", and
# the track is then found by the language tag of the title's own probe — never by counting up from 0x80.
#
# lsdvd writes a stream either as one indented line ("\tAudio: 1, Language: en - English, Format: AC-3,
# Channels: 6, Stream id: 0x80") or as a header plus fields on the lines below it ("Audio info for title
# 24, stream 1" / "ID: 0x81, lang: da" / "format: ac3, 5.1 channels"), and the wording of the labels
# varies between builds. A stream's fields are therefore collected into one record — the marker line plus
# whatever follows it until the next marker — and read out of that, so both shapes land on the same row.
parse_disc_table() {   # stdin: the lsdvd -a -s output
  awk '
function lower(s) { return tolower(s) }
function numafter(s, re,   v) {
    if (!match(s, re)) return ""
    v = substr(s, RSTART, RLENGTH); gsub(/[^0-9]/, "", v); return v
}
function streamid(s) { if (match(s, /0x[0-9a-f]+/)) return substr(s, RSTART, RLENGTH); return "" }
function langof(s,   v) {
    if (!match(s, /lang(uage)?[ \t]*:[ \t]*[^,;() \t]+/)) return ""
    v = substr(s, RSTART, RLENGTH); sub(/^lang(uage)?[ \t]*:[ \t]*/, "", v); return v
}
function formatof(s,   v) {
    if (!match(s, /format[ \t]*:[ \t]*[^,;() \t]+/)) return ""
    v = substr(s, RSTART, RLENGTH); sub(/^format[ \t]*:[ \t]*/, "", v); return v
}
function chcount(v) { if (v ~ /^5/) return 6; if (v ~ /^7/) return 8; sub(/\..*$/, "", v); return v + 0 }
function channels(s,   v) {
    if (match(s, /channels[ \t]*:[ \t]*[0-9]+/))   { v = substr(s, RSTART, RLENGTH); sub(/^.*:[ \t]*/, "", v); return chcount(v) }
    if (match(s, /[0-9]+(\.[0-9]+)?[ \t]*channels/)) { v = substr(s, RSTART, RLENGTH); sub(/[ \t]*channels$/, "", v); return chcount(v) }
    if (match(s, /[0-9]+(\.[0-9]+)?[ \t]+ch\b/))     { v = substr(s, RSTART, RLENGTH); sub(/[ \t]+ch.*$/, "", v); return chcount(v) }
    if (s ~ /5\.1/) return 6
    if (s ~ /7\.1/) return 8
    if (match(s, /audio[ \t]+mode[ \t]*:[ \t]*[0-9]/)) { v = substr(s, RLENGTH, 1); return v + 0 }
    return 0
}
function hms2s(t,   p) { split(t, p, ":"); return p[1] * 3600 + p[2] * 60 + p[3] + 0 }
function hasinfo(   r) { r = rec; return streamid(r) != "" || langof(r) != "" }

# A record is closed when the next marker, the next title or the end of the output arrives. A record
# with neither a stream id nor a language says nothing about a stream, so it is dropped rather than
# counted — that is what keeps a bare "Audio info for title 24, stream 0" header from becoming a track.
function close_rec(   r, id, lang) {
    if (kind == "") return
    r = rec
    id = streamid(r)
    lang = langof(r)
    # A listing that names no stream id is left naming none. Filling one in from the place of the track turns
    # a choice by the id off the disc into a choice by counting, which is the mistake this path exists to
    # avoid: the marker numbers of a listing can skip, and the id printed as coming from the disc then
    # belongs to another stream. The probe of the title answers the language tag instead, and says it did.
    if (id == "") id = "-"
    if (kind == "A") {
        if (id != "-" || lang != "") printf "A %d %d %s %s %s %d\n", cur, ord, id, lang, formatof(r), channels(r)
    } else {
        if (id != "-" || lang != "") printf "S %d %d %s %s\n", cur, ord, id, lang
    }
    kind = ""; rec = ""
}
# ord is the stream place in the title list, counted from 0, which is what the muxers are told to take;
# a marker line that carries the number lsdvd gives ("Audio: 2") is read from it, and a listing that
# writes no number is counted instead.
function open(k, given,   n) {
    if (cur == "") return
    if (kind == k && !hasinfo()) {            # a header line and the marker under it name one stream
        if (given != "") ord = given - 1
        rec = rec " " line
        return
    }
    close_rec()
    kind = k; rec = line
    n = (k == "A") ? ++na : ++ns
    ord = (given != "") ? given - 1 : n - 1
}
# The whole listing is read in lower case: the field labels of lsdvd vary in capitalisation between
# builds, and every rule below is written once, in lower case.
{ line = lower($0); $0 = line }

# lsdvd writes "VTS: 02" on a line of its own under the title it belongs to; a build that puts it on the
# title line is read from there instead.
/[ \t]vts[ \t]*:[ \t]*[0-9]+/ && kind == "" && !/^[ \t]*title[ \t]*:/ { if (cur != "") tvts[cur] = numafter(line, "vts[ \t]*:[ \t]*[0-9]+") + 0 }

/^[ \t]*title[ \t]*:[ \t]*[0-9]+/ && !/info for title/ {
    close_rec()
    if ((c = numafter(line, "title[ \t]*:[ \t]*[0-9]+")) == "") next
    cur = c + 0                              # "Title: 02" and "info for title 2" are the same title
    na = 0; ns = 0
    v = numafter(line, "vts[ \t]*:[ \t]*[0-9]+")
    if (v != "") tvts[cur] = v + 0
    if (match(line, /length[ \t]*:[ \t]*[0-9]+:[0-9]+(:[0-9.]+)?/)) {
        L = substr(line, RSTART, RLENGTH); sub(/^length[ \t]*:[ \t]*/, "", L)
        if (!(cur in tleng)) { tleng[cur] = L; tsec[cur] = hms2s(L) }
    }
    next
}
/(audio|subpicture|subtitle) info for title[ \t]*[0-9]+/ {
    t = numafter(line, "info for title[ \t]*[0-9]+")
    if (t != "" && t + 0 != cur) { cur = t + 0; na = 0; ns = 0 }
    if (line ~ /audio/) open("A", ""); else open("S", "")
    next
}
/^[ \t]*audio[ \t]*:[ \t]*[0-9]+/ { open("A", numafter(line, "audio[ \t]*:[ \t]*[0-9]+")); next }
/^[ \t]*(subtitle|subpicture)[ \t]*:[ \t]*[0-9]+/ { open("S", numafter(line, "(subtitle|subpicture)[ \t]*:[ \t]*[0-9]+")); next }
kind != "" { rec = rec " " line; next }
END {
    close_rec()
    for (t in tleng) { v = (t in tvts) ? tvts[t] : 0; printf "T %d %s %d %d\n", t, tleng[t], int(tsec[t]), v }
}'
}

# Is this source a dump folder, and where is its VIDEO_TS? The parts are looked for without regard to
# case: a dump copied off another system can carry vts_02_1.vob, and it is the same disc.
is_dump_folder() {   # <src> -> 0 when it is a VIDEO_TS or holds one; sets VIDEO_TS_DIR
  local src="$1" d
  VIDEO_TS_DIR=""
  [[ -d "$src" ]] || return 1
  if [[ "$(lower "$(basename "$src")")" == "video_ts" ]]; then VIDEO_TS_DIR="$src"
  elif [[ -d "$src/VIDEO_TS" ]]; then VIDEO_TS_DIR="$src/VIDEO_TS"
  else
    for d in "$src"/*/VIDEO_TS; do [[ -d "$d" ]] && { VIDEO_TS_DIR="$d"; break; }; done   # dvdbackup mirrors the disc label in between
  fi
  [[ -n "$VIDEO_TS_DIR" ]] || return 1
  [[ -n "$(run_tool find "$VIDEO_TS_DIR" -maxdepth 1 -type f -iname 'VTS_*_*.VOB' -print -quit)" ]]
}

read_disc_table() {   # -> 0 when the folder's table was read and names a title with a length
  local rc=0
  require_tool "$LSDVD" "apt install lsdvd: a dump folder's own table is where the languages come from" || return 1
  # The listing on its standard output is the table. What lsdvd writes about the drive it could not find
  # is its error stream, and a line of that kind is not a title: it is kept to itself, and shown when the
  # reading failed.
  TABLE="$(run_tool "$LSDVD" -a -s "$VIDEO_TS_DIR")" || rc=$?
  if (( rc != 0 )); then
    echo "  note: $LSDVD exited $rc; parsing what it reported" >&2
    show_tool_words "$LSDVD"
  fi
  TABLE_ROWS="$(parse_disc_table <<<"$TABLE")"
  if ! grep -q '^T ' <<<"$TABLE_ROWS"; then
    tool_no_answer "$LSDVD" "title with a length for $VIDEO_TS_DIR" "$TABLE"
    echo "  the table of $VIDEO_TS_DIR names no title with a length, so the feature cannot be picked from it." >&2
    echo "  is the dump complete? if it is, name the feature title with --main-title N." >&2
    return 1
  fi
  return 0
}

# The feature title, by the rule the main title is picked with today — the longest one — but read off the
# disc's own table: when several titles share the longest length, the one carrying --audio-lang wins.
# --main-title N names a title number from the table instead.
pick_feature_title() {   # <title number or ""> -> the title number, or fails naming the choices
  local want="$1" target line t lang
  if [[ -n "$want" ]]; then
    # The table prints "Title: 02" and parses it to 2, so the number the operator reads back is taken too.
    is_number "$want" && want="$((10#$want))"
    if grep -q "^T $want " <<<"$TABLE_ROWS"; then printf '%s' "$want"; return 0; fi
    echo "  --main-title $want is not a title of this disc. The table gives:" >&2
    grep '^T ' <<<"$TABLE_ROWS" | awk '{ printf "    title %s  %s\n", $2, $3 }' >&2
    echo "  re-run with one of those numbers, or with no --main-title to take the longest." >&2
    return 1
  fi
  target="$(norm_lang "$AUDIO_LANG")"
  local -a wl=()
  while IFS= read -r line; do
    read -r _ t _ _ lang _ _ <<<"$line"
    [[ "$(norm_lang "$lang")" == "$target" ]] && wl+=("$t")
  done < <(grep '^A ' <<<"$TABLE_ROWS" || true)
  awk -v wantlist="${wl[*]}" '
    BEGIN { nw = split(wantlist, a, " "); for (i = 1; i <= nw; i++) has[a[i]] = 1 }
    $1 == "T" { nt++; tn[nt] = $2; ts[nt] = $4 + 0 }
    END {
      if (nt == 0) exit
      top = 0
      for (i = 1; i <= nt; i++) if (ts[i] > top) top = ts[i]
      best = ""
      for (i = 1; i <= nt; i++) if (ts[i] >= top - 1 && has[tn[i]]) { best = tn[i]; break }
      if (best == "") for (i = 1; i <= nt; i++) if (ts[i] >= top - 1) { best = tn[i]; break }
      print best
    }' <<<"$TABLE_ROWS"
}

# The audio stream the disc's table names for --audio-lang, by stream id: the widest one, so a 5.1
# feature beats a 2.0 commentary. A row the table gives no channels for is only taken when nothing
# better exists, and then said out loud — the built film has to show channels before it ships.
# Sets DISC_AUDIO_ORD / _ID / _CH / DISC_LANG.
select_disc_audio() {   # <title>
  local t="$1" row ord id lang fmt ch target best_ch=-1 first=""
  target="$(norm_lang "$AUDIO_LANG")"
  DISC_AUDIO_ORD=""; DISC_AUDIO_ID=""; DISC_AUDIO_CH=0; DISC_LANG=""; DISC_AUDIO_N=0; DISC_AUDIO_FMT=""
  local -a rows=()
  mapfile -t rows < <(awk -v t="$t" '$1 == "A" && $2 == t' <<<"$TABLE_ROWS")
  DISC_AUDIO_N=${#rows[@]}
  for row in "${rows[@]}"; do
    read -r _ _ ord id lang fmt ch <<<"$row"
    lang="$(norm_lang "$lang")"
    ch="${ch//[^0-9]/}"; ch="${ch:-0}"
    [[ "$lang" == "$target" ]] || continue
    [[ -z "$first" ]] && first="$ord $id $ch $fmt"
    (( ch > 0 )) || continue
    (( ch > best_ch )) || continue
    best_ch=$ch; DISC_AUDIO_ORD="$ord"; DISC_AUDIO_ID="$id"; DISC_AUDIO_CH="$ch"; DISC_LANG="$lang"; DISC_AUDIO_FMT="$fmt"
  done
  if [[ -z "$DISC_AUDIO_ORD" && -n "$first" ]]; then
    read -r DISC_AUDIO_ORD DISC_AUDIO_ID DISC_AUDIO_CH DISC_AUDIO_FMT <<<"$first"
    echo "  note: the table names $(want_id_says) in '$AUDIO_LANG' without a channel count"
  fi
  [[ -n "$DISC_AUDIO_ORD" ]]
}

# The subtitle stream the table names for --audio-lang, by id. Sets DISC_SUB_ORD / DISC_SUB_ID.
select_disc_sub() {   # <title>
  local t="$1" row ord id lang target
  target="$(norm_lang "$AUDIO_LANG")"
  DISC_SUB_ORD=""; DISC_SUB_ID=""; DISC_SUB_N=0
  local -a rows=()
  mapfile -t rows < <(awk -v t="$t" '$1 == "S" && $2 == t' <<<"$TABLE_ROWS")
  DISC_SUB_N=${#rows[@]}
  for row in "${rows[@]}"; do
    read -r _ _ ord id lang <<<"$row"
    if [[ "$(norm_lang "$lang")" == "$target" ]]; then DISC_SUB_ORD="$ord"; DISC_SUB_ID="$id"; return 0; fi
  done
  return 1
}

# --- the title, as ffmpeg's own dvdvideo input reads it ---------------------------------------------

s2hms() {   # <seconds> -> HH:MM:SS
  awk -v x="${1:-0}" 'BEGIN { x = int(x + 0.5); printf "%02d:%02d:%02d", int(x / 3600), int(x % 3600 / 60), x % 60 }'
}
# Does this host's ffmpeg read a disc folder through its own dvdvideo input? Everything else about a
# dump — which part plays next, where the chapters are, how long the title runs — that input knows and a
# hand-built list of parts does not, so when it is missing the run refuses instead of falling back.
# The list is read whole before it is searched: quitting the search early would kill ffmpeg on a closed
# pipe, and this script runs with pipefail, so a broken pipe would look like "no dvdvideo".
ffmpeg_has_dvdvideo() {
  command -v "$FFMPEG" >/dev/null 2>&1 || return 1
  local list rc=0
  list="$(run_tool "$FFMPEG" -hide_banner -demuxers)" || rc=$?
  if (( rc != 0 )) || [[ -z "$list" ]]; then
    tool_no_answer "$FFMPEG" "demuxer list (exit $rc)" "$list"
    return 1
  fi
  grep -Eq '(^|[[:space:]])dvdvideo([[:space:]]|$)' <<<"$list"
}

# "0x80", "128", "-" -> 128, 128, "". An id is only compared as a number: the table writes 0x81 and
# ffprobe writes 0x81, but a build that prints one of them differently must still find the same track.
id_num() {
  local v="${1//[^0-9A-Fa-fx]/}"
  [[ "$v" =~ ^0[xX][0-9A-Fa-f]+$ ]] && { printf '%s' "$((v))"; return 0; }
  [[ "$v" =~ ^[0-9]+$ ]] && { printf '%s' "$((10#$v))"; return 0; }
  printf ''
}

# The feature title exactly as the build will read it — the same -f dvdvideo -title N -i <dump folder>
# input. Sets PROBE_JSON, PROBE_ROWS ("index|codec_type|codec_name|channels|id|language") and TITLE_SEC.
# The title's own probe, as one list: the input the build reads and the entries every reader of the answer
# needs. Built apart from the run of it so that the self-test can put a small file in place of the dump
# folder and ask the real ffprobe the same question — a misspelled entry name costs nothing but an absent
# field, which only a real answer shows.
title_probe_cmd() {   # -> PROBE_TITLE_CMD
  PROBE_TITLE_CMD=( "$FFPROBE" -v error -f dvdvideo -title "$FEATURE_TITLE" -i "$DISC_FOLDER"
    -show_entries format=duration:stream=index,codec_type,codec_name,channels,id:stream_tags=language
    -of json )
}

probe_title() {
  local out rc=0
  PROBE_JSON=""; PROBE_ROWS=""; TITLE_SEC=""
  title_probe_cmd
  # The standard output is the whole answer, and only it. For a dump folder ffprobe writes three libdvdnav
  # lines on its error stream before this JSON: read as part of the answer they are no JSON at all, and the
  # run loses the table, the length and every language of a disc that has them.
  out="$(run_tool "${PROBE_TITLE_CMD[@]}")" || rc=$?
  if (( rc != 0 )) || [[ "$out" != *'"streams"'* ]]; then
    tool_no_answer "$FFPROBE" "JSON for title $FEATURE_TITLE of $DISC_FOLDER (exit $rc)" "$out"
    printf '  the dump may not hold that title whole: run --dry-run-audio to see the table, and name another title with --main-title N.\n' >&2
    return 1
  fi
  PROBE_JSON="$out"
  if ! PROBE_ROWS="$(run_tool "$JQ" -r '.streams[]? | [ (.index // "-"), (.codec_type // "-"), (.codec_name // "-"),
      ((.channels // 0) | tostring), ((.id // "-") | tostring), ((.tags.language // "-") | tostring) ]
      | join("|")' <<<"$PROBE_JSON")"; then
    tool_no_answer "$JQ" "stream rows out of the JSON of title $FEATURE_TITLE" "$PROBE_JSON"
    return 1
  fi
  if ! TITLE_SEC="$(printf '%s' "$PROBE_JSON" | run_tool "$JQ" -r '.format.duration // "-"')"; then
    tool_no_answer "$JQ" "the length out of the JSON of title $FEATURE_TITLE" "$PROBE_JSON"
    TITLE_SEC=""
  fi
  TITLE_SEC="${TITLE_SEC%%.*}"
  is_number "$TITLE_SEC" || {
    printf '  the probe gives no length for title %s, so the built film has nothing to be measured against.\n' "$FEATURE_TITLE" >&2
    printf '  run --dry-run-audio to see what the table claims, and re-run with --main-title N if the film is another title.\n' >&2
    return 1
  }
  grep -q '|video|' <<<"$PROBE_ROWS" || {
    printf '  title %s of %s carries no video stream, so it is not the film.\n' "$FEATURE_TITLE" "$DISC_FOLDER" >&2
    printf '  re-run with --main-title N naming a title of the table that does.\n' >&2
    return 1
  }
  return 0
}

# The probe row that answers the disc's table: the stream id first, the language tag second, and of the
# rows that answer, the one with the most channels. An audio row read with 0 channels is never an answer
# — that is the stream the default probe reported as found while it carried nothing.
# When the id that was asked for is in the listing but reads with no channels, the answer is nothing: the
# language tag cannot stand in for an id, because then a track the operator named is mapped as some other
# track and shipped without being heard. title_stream_dead_id says that case apart for the message.
# <audio|subtitle> <id or ""> <language or ""> -> "index|id|language|channels|how", or fails
find_title_stream() {
  local want="$1" sid="$2" slang="$3"
  local idx ctype cname ch pid lang nlang target sid_num pid_num found="" found_how="" best_ch=-1 id_dead=""
  target="$(norm_lang "$slang")"; sid_num="$(id_num "$sid")"
  while IFS='|' read -r idx ctype cname ch pid lang; do
    [[ "$ctype" == "$want" ]] || continue
    ch="${ch//[^0-9]/}"; ch="${ch:-0}"
    pid_num="$(id_num "$pid")"
    if [[ "$want" == "audio" && -n "$sid_num" && -n "$pid_num" && "$pid_num" == "$sid_num" ]] && (( ch <= 0 )); then
      id_dead="$pid"                 # the named id is in this title and carries no sound
    fi
    if [[ "$want" == "audio" ]]; then
      (( ch > 0 )) || continue      # a row read with 0 channels carries no sound, whatever its tag says
    else
      ch=0                          # a disc subtitle is a picture: it has no channels to prove
    fi
    if [[ -n "$sid_num" && -n "$pid_num" && "$pid_num" == "$sid_num" ]]; then
      printf '%s|%s|%s|%s|%s\n' "$idx" "$pid" "$lang" "$ch" "stream id"
      return 0
    fi
    # Compared on the normalised tag, printed as the probe wrote it: the operator has to see which of
    # "dan", "da" and "English" the disc actually tagged that stream.
    nlang="$(norm_lang "$lang")"
    [[ -n "$target" && "$nlang" == "$target" ]] || continue
    (( ch >= best_ch )) || continue
    best_ch=$ch; found="$idx|$pid|$lang|$ch"; found_how="language tag"
  done <<<"$PROBE_ROWS"
  [[ -z "$id_dead" ]] || return 1
  [[ -n "$found" ]] || return 1
  printf '%s|%s\n' "$found" "$found_how"
}

# The one case the refusal has to tell apart from an id that is simply not in the listing: the id was there
# and the probe read it with no channels. <id> [<audio|subtitle>] -> that id as the probe wrote it, or fails
title_stream_dead_id() {   # <id> [<want>]
  local want="${2:-audio}" sid_num pid_num idx ctype cname ch pid lang
  sid_num="$(id_num "$1")"
  [[ -n "$sid_num" ]] || return 1
  while IFS='|' read -r idx ctype cname ch pid lang; do
    [[ "$ctype" == "$want" ]] || continue
    pid_num="$(id_num "$pid")"
    [[ -n "$pid_num" && "$pid_num" == "$sid_num" ]] || continue
    ch="${ch//[^0-9]/}"; ch="${ch:-0}"
    (( ch > 0 )) && return 1
    printf '%s' "$pid"
    return 0
  done <<<"$PROBE_ROWS"
  return 1
}

# The disc's own original: the first audio row its table gives for the feature title, with the subtitle
# row of that same language. Printed, because which track is "the original" is a claim the operator sees.
select_disc_original() {
  local row id lang
  ORIG_LANG=""; ORIG_AUDIO_ID=""; ORIG_SUB_ID=""
  row="$(grep -E "^A ${FEATURE_TITLE} " <<<"$TABLE_ROWS" | head -1)"
  if [[ -n "$row" ]]; then
    read -r _ _ _ id lang _ _ <<<"$row"
    ORIG_AUDIO_ID="$id"; ORIG_LANG="$(norm_lang "$lang")"
  fi
  while IFS= read -r row; do
    read -r _ _ _ id lang <<<"$row"
    [[ -z "$lang" || "$lang" == "-" ]] && continue
    [[ "$(norm_lang "$lang")" == "$ORIG_LANG" ]] || continue
    ORIG_SUB_ID="$id"; break
  done < <(grep -E "^S ${FEATURE_TITLE} " <<<"$TABLE_ROWS" || true)
}

# The tracks the film is built from, chosen by id and language out of the probe, in the order they are
# mapped: the wanted sound first and default, the original sound behind it when it is another track; the
# wanted subtitles default, the original subtitles behind them when they are another track.
select_title_tracks() {
  local row orow srow orow2
  KEEP_AUDIO=(); KEEP_SUBS=(); WANTED_AUDIO_PICK=""; ORIG_AUDIO_PICK=""; WANTED_SUB_PICK=""; ORIG_SUB_PICK=""
  row="$(find_title_stream audio "$DISC_AUDIO_ID" "${DISC_LANG:-$AUDIO_LANG}")" || {
    local dead_id=""; dead_id="$(title_stream_dead_id "$DISC_AUDIO_ID")" || dead_id=""
    echo "  the table names $(want_id_says) ('$AUDIO_LANG') for title $FEATURE_TITLE, but title $FEATURE_TITLE as ffmpeg reads it has no such stream:" >&2
    print_title_streams audio >&2
    if [[ -n "$dead_id" ]]; then
      echo "  id $dead_id is in that list and was read with no channels, so it is not taken for another stream that carries the same tag." >&2
      if [[ -n "$AUDIO_STREAM" ]]; then
        echo "  --audio-stream was given that id by name, so nothing is mapped in its place: name the ordinal of a row above that carries sound, or re-dump this title." >&2
      else
        echo "  re-run with --audio-stream <0xNN> naming one of the ids above that carries sound, or --main-title N for another title." >&2
      fi
    elif [[ -n "$AUDIO_STREAM" ]]; then
      echo "  --audio-stream was given the id $DISC_AUDIO_ID and the title answers no such stream: name one of the ids above, or re-dump this title." >&2
    else
      echo "  re-run with --audio-stream <0xNN> naming an id from that list, or --main-title N for another title." >&2
    fi
    return 1
  }
  # The dead-id guard above only fires where the probe carried a row with that id. A named id the title
  # answers with no row at all falls through to the tag one step later, and the tag of another stream maps a
  # track nobody named — while --audio-stream is exactly the override that turns the listening off.
  # An ordinal is not such a naming: where the table printed no stream id there is no id to be missing, the
  # tag is the whole answer the disc gives for that row, and the run has always mapped the row it names.
  if [[ -n "$AUDIO_STREAM" ]] && [[ -n "$(id_num "$DISC_AUDIO_ID")" ]] && [[ "${row##*|}" == "language tag" ]]; then
    echo "  the table names $(want_id_says) ('$AUDIO_LANG') for title $FEATURE_TITLE, but title $FEATURE_TITLE as ffmpeg reads it has no such stream:" >&2
    print_title_streams audio >&2
    echo "  --audio-stream was given the id $DISC_AUDIO_ID and the title answers no such stream." >&2
    # An id of the list above is not something the option can be given back with: --audio-stream is read off
    # the disc's table, and an id only the probe printed is one no row of that table carries. The table's own
    # rows are what the option takes — its ids where it named any, its ordinals where it named none.
    echo "  what --audio-stream can name for title $FEATURE_TITLE is a row of the disc's own table:" >&2
    print_disc_audio >&2
    echo "  name the row there that carries the sound you want, or re-dump this title." >&2
    return 1
  fi
  KEEP_AUDIO+=( "$row" ); WANTED_AUDIO_PICK="${row%%|*}"
  if [[ -n "$ORIG_AUDIO_ID" || -n "$ORIG_LANG" ]] && orow="$(find_title_stream audio "$ORIG_AUDIO_ID" "$ORIG_LANG")"; then
    [[ "${orow%%|*}" == "$WANTED_AUDIO_PICK" ]] || { KEEP_AUDIO+=( "$orow" ); ORIG_AUDIO_PICK="${orow%%|*}"; }
  fi
  if srow="$(find_title_stream subtitle "$DISC_SUB_ID" "${DISC_LANG:-$AUDIO_LANG}")"; then
    KEEP_SUBS+=( "$srow" ); WANTED_SUB_PICK="${srow%%|*}"
    if [[ -n "$ORIG_SUB_ID" ]] && orow2="$(find_title_stream subtitle "$ORIG_SUB_ID" "$ORIG_LANG")"; then
      [[ "${orow2%%|*}" == "$WANTED_SUB_PICK" ]] || { KEEP_SUBS+=( "$orow2" ); ORIG_SUB_PICK="${orow2%%|*}"; }
    fi
  fi
  return 0
}

# What the probe of the title answers, so a refusal can be read against the disc's own table.
print_title_streams() {   # <audio|subtitle|"" for every stream>
  local want="${1:-}" idx ctype cname ch pid lang
  while IFS='|' read -r idx ctype cname ch pid lang; do
    [[ -n "$want" && "$ctype" != "$want" ]] && continue
    printf '    stream %s  id %s  %s %s  %s channel(s)  tag %s\n' "$idx" "${pid:--}" "$cname" "$ctype" "$ch" "${lang:--}"
  done <<<"${PROBE_ROWS:-}"
}

# How the run says what the table gave for one track: the id the listing printed, or the fact that it
# printed none — in which case the language tag of the title's own probe is what chose the track.
id_says() {
  case "$1" in
    ""|"-") printf 'the table names no id, the probe tag decides' ;;
    *)      printf 'table id %s' "$1" ;;
  esac
}

# Which of the tracks the film keeps a probe row is, so that each row can say what it carries: the track
# this run wanted, or the disc's own original. A film that keeps both is not two copies of one language.
track_role() {   # <probe index> <wanted index> <original index>
  if [[ -n "$2" && "$1" == "$2" ]]; then printf 'wanted'
  elif [[ -n "$3" && "$1" == "$3" ]]; then printf 'original'
  else printf 'kept'; fi
}

# The language a kept row carries, as the disc named it for that role; the probe's own tag when the table
# named none.
track_lang() {   # <role> <the row's probe tag>
  case "$1" in
    wanted)   printf '%s' "${AUDIO_LANG:-$2}" ;;
    original) printf '%s' "${ORIG_LANG:-$2}" ;;
    *)        printf '%s' "$2" ;;
  esac
}

# What the disc's table and the probe of the title decided, printed before anything is built: the operator
# has to see a wrong guess while there is still time to answer with --main-title / --audio-stream / --audio-lang.
print_disc_decisions() {
  local titles auds subs label nch row idx pid lang ch how role
  titles="$(grep '^T ' <<<"$TABLE_ROWS" | awk '{ printf "%s(%s) ", $2, $3 }')"
  auds="$(grep -E "^A $FEATURE_TITLE " <<<"$TABLE_ROWS" | awk '{ printf "#%s id=%s %s %s/%sch ", $3, $4, ($5 == "" ? "?" : $5), ($6 == "" ? "?" : $6), $7 + 0 }')"
  subs="$(grep -E "^S $FEATURE_TITLE " <<<"$TABLE_ROWS" | awk '{ printf "#%s id=%s %s ", $3, $4, ($5 == "" ? "?" : $5) }')"
  nch="$(grep -iE "^[[:space:]]*title:[[:space:]]*0*${FEATURE_TITLE}[[:space:],]" <<<"$TABLE" |
         sed -nE 's/.*chapters[[:space:]]*:[[:space:]]*([0-9]+).*/\1/Ip' | head -1 | tr -d ' \r')"
  label="$BUILD_TITLE"; [[ -n "$YEAR" ]] && label+=" ($YEAR)"
  [[ -n "$label" ]] || label="(none: what the source is called cleans to nothing, and this run files no film)"
  echo "=== the disc's table ==="
  printf 'dump:        %s\n' "$DISC_FOLDER"
  printf 'VIDEO_TS:    %s\n' "$VIDEO_TS_DIR"
  printf 'titles:      %s\n' "${titles% }"
  printf 'feature:     title %s (%s) - %s\n' "$FEATURE_TITLE" "$FEATURE_LEN" "$FEATURE_WHY"
  printf 'title runs:  %s (%s s), what ffmpeg reads with -f dvdvideo -title %s\n' "$(s2hms "$TITLE_SEC")" "$TITLE_SEC" "$FEATURE_TITLE"
  printf 'audio:       %s on title %s: %s\n' "$DISC_AUDIO_N" "$FEATURE_TITLE" "${auds% }"
  printf 'wanted:      %s -> %s\n' "$AUDIO_LANG" "$(id_says "$DISC_AUDIO_ID")"
  if [[ -n "$ORIG_AUDIO_ID" || -n "$ORIG_LANG" ]]; then
    printf 'original:    %s -> %s (the table'"'"'s first audio of title %s)\n' "${ORIG_LANG:-?}" "$(id_says "$ORIG_AUDIO_ID")" "$FEATURE_TITLE"
  fi
  if (( DISC_SUB_N > 0 )); then
    printf 'subtitles:   %s on title %s: %s\n' "$DISC_SUB_N" "$FEATURE_TITLE" "${subs% }"
    printf 'wanted:      %s -> %s\n' "$AUDIO_LANG" "$(id_says "$DISC_SUB_ID")"
    [[ -n "$ORIG_SUB_ID" ]] && printf 'original:    %s -> %s\n' "${ORIG_LANG:-?}" "$(id_says "$ORIG_SUB_ID")"
  else
    printf 'subtitles:   none on title %s\n' "$FEATURE_TITLE"
  fi
  echo "mapped:      the tracks ffmpeg's probe of the title answers for those ids, each with the language it carries"
  for row in "${KEEP_AUDIO[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"$row"
    role="$(track_role "$idx" "$WANTED_AUDIO_PICK" "$ORIG_AUDIO_PICK")"
    printf '             audio %s (%s) -> stream %s (id %s, %s, %s channel(s), by %s)\n' \
      "$(track_lang "$role" "$lang")" "$role" "$idx" "$pid" "$lang" "$ch" "$how"
  done
  for row in "${KEEP_SUBS[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"$row"
    role="$(track_role "$idx" "$WANTED_SUB_PICK" "$ORIG_SUB_PICK")"
    printf '             subs  %s (%s) -> stream %s (id %s, %s, by %s)\n' \
      "$(track_lang "$role" "$lang")" "$role" "$idx" "$pid" "$lang" "$how"
  done
  if [[ -n "$nch" ]]; then
    printf 'chapters:    -map_chapters 0, the table gives %s chapter(s) for title %s\n' "$nch" "$FEATURE_TITLE"
  else
    printf 'chapters:    -map_chapters 0, from the title as ffmpeg reads it\n'
  fi
  printf 'film:        %s\n' "$label"
  printf 'stored:      %s\n' "${PLAN_DST:-none: this run names no place to file the film in}"
}

# The film the build wrote, checked against what the disc promised: the length the probe gave the title,
# the tracks that table selected, and the wanted language heard at points spread over the film. Listening
# is a check of the result, never the way of choosing; when it cannot decide, the disc's own table stands.
# The wanted audio as the disc named it: "audio 0x81" when the table printed that id, and the language
# when it printed none. Messages about the film and its check read from here, so that a track is never
# described by a number nobody read off the disc.
want_id_says() {
  case "${DISC_AUDIO_ID:-}" in
    ""|"-") printf "the '%s' audio" "$AUDIO_LANG" ;;
    *)      printf 'audio %s' "$DISC_AUDIO_ID" ;;
  esac
}

# What --audio-stream has to be given to name the wanted track again: its id, or, when the table printed
# none, the place lsdvd counted it at (1-based), which the option takes too.
want_id_arg() {
  case "${DISC_AUDIO_ID:-}" in
    ""|"-") printf '%s' "$(( ${DISC_AUDIO_ORD:-0} + 1 ))" ;;
    *)      printf '%s' "$DISC_AUDIO_ID" ;;
  esac
}

verify_built_film() {   # <mkv>
  local mkv="$1" rows line d target dead haven
  local k ans agree points speech strict idx pid lang ch how
  rows="$(stream_rows a "$mkv")" || { echo "  cannot probe the built film: $mkv" >&2; return 1; }
  [[ -n "$rows" ]] || { echo "  the built film carries no audio stream at all: $mkv" >&2; return 1; }

  # The length: the whole title on one timeline, not the piece one part of it holds.
  d="$(media_duration "$mkv")"
  [[ -n "$d" ]] || {
    echo "  the built film gives no length, so it cannot be measured against the title it was built from" >&2
    echo "  nothing was filed, and the film this run built goes with the run: there is nothing to clear away." >&2
    echo "  re-run with --main-title N naming another title of the disc's table." >&2
    return 1
  }
  if awk -v d="$d" -v s="$TITLE_SEC" -v k="$DUR_TOLERANCE" 'BEGIN{ exit !(d < s - k || d > s + k) }'; then
    printf '  the film runs %s s but the probe of title %s says %s s — the build did not lay the title on one timeline\n' \
      "$(awk -v d="$d" 'BEGIN{ printf "%.0f", d }')" "$FEATURE_TITLE" "$(awk -v s="$TITLE_SEC" 'BEGIN{ printf "%.0f", s }')" >&2
    printf '  nothing was filed: the film this run built goes with the run, and the dump is untouched.\n' >&2
    printf '  re-run with --main-title N naming the title the table gives for the film.\n' >&2
    return 1
  fi
  printf '  length:   %s s against the title'"'"'s %s s — the whole title is there\n' \
    "$(awk -v d="$d" 'BEGIN{ printf "%.0f", d }')" "$TITLE_SEC"

  # The tracks: the wanted one has to be in the film and has to carry sound.
  haven="$(grep -c . <<<"$rows")"
  (( haven >= ${#KEEP_AUDIO[@]} )) || {
    printf '  the film carries %s audio stream(s) but the build mapped %s, so a track was lost\n' "$haven" "${#KEEP_AUDIO[@]}" >&2
    printf '  re-run with --audio-stream %s to ship the wanted track alone.\n' "$(want_id_arg)" >&2
    return 1
  }
  line="$(head -1 <<<"$rows")"
  audio_row_usable "$line" || {
    print_audio_table "$rows" ""
    echo "  the wanted audio stream of the built film reads with 0 channels, so it carries no sound" >&2
    echo "  re-run with --audio-stream <0xNN> naming another stream id of the title, or --main-title N for another title." >&2
    return 1
  }
  dead="$(unusable_audio_rows "$rows")"
  [[ -z "$dead" ]] || printf '  note: stream(s) %s of the built film read with 0 channels and are left as they came\n' "$dead"

  target="$(norm_lang "${DISC_LANG:-$AUDIO_LANG}")"
  if [[ -n "$AUDIO_STREAM" ]]; then
    # The operator named the track, so no ear decides — and the answer says which stream that put first, and
    # how it was found, because "the one you named" is only useful if the run also says what it mapped.
    IFS='|' read -r idx pid lang ch how <<<"${KEEP_AUDIO[0]:-}"
    printf '  audio: --audio-stream %s was named, so the film is not listened to\n' "$AUDIO_STREAM"
    printf '  audio: stream 0 of the film is the one mapped from the title'"'"'s stream id %s, %s channel(s), found by %s\n' \
      "${pid:--}" "${ch:-0}" "${how:--}"
    return 0
  fi

  # Every kept stream is listened to at the same points spread over the film; the wanted one is the one
  # the film ships on, so it is the one the check can refuse over.
  for k in "${!KEEP_AUDIO[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"${KEEP_AUDIO[$k]}"
    printf '  audio: listening to stream %s of the film (table id %s, %s) at: %s\n' "$k" "$pid" "$lang" "$(listen_plan "$d")"
    LISTEN_SUMMARY="$WORKDIR/listen-$k.txt"
    ans="$(detect_audio_language "$mkv" "$k")"
    points=""; speech=""; strict=""; ans=""; agree=""
    read -r _ points speech ans agree strict < <(grep -m1 '^vote ' "$LISTEN_SUMMARY" 2>/dev/null)
    if (( k > 0 )); then
      printf '  note: stream %s was heard as %s at %s of %s points — kept as the original, it decides nothing\n' \
        "$k" "${ans:-nothing}" "${agree:-0}" "${points:-0}"
      continue
    fi
    if [[ -z "$points" ]] || (( speech < 2 || strict != 1 )); then
      printf '  audio: the check could not decide (%s of %s points heard speech, the answer was "%s") — keeping the film.\n' \
        "${speech:-0}" "${points:-0}" "${ans:-nothing}" >&2
      printf '        the disc'"'"'s table is the ground: %s of title %s is "%s".\n' "$(want_id_says)" "$FEATURE_TITLE" "$AUDIO_LANG" >&2
      return 0
    fi
    if [[ "$ans" != "$target" ]]; then
      echo "  the built film disagrees with the disc's table:" >&2
      printf '    the table:  %s of title %s is "%s" (%s)\n' "$(want_id_says)" "$FEATURE_TITLE" "$AUDIO_LANG" "$target" >&2
      printf '    the film:   stream %s was heard %s times at %s of %s points, most of them "%s"\n' "$k" "$agree" "$speech" "$points" "$ans" >&2
      grep '^point ' "$LISTEN_SUMMARY" 2>/dev/null | sed 's/^/      /' >&2
      print_audio_table "$rows" ""
      printf '  pass --audio-stream %s to ship the track the table names anyway, --audio-lang %s if the disc'"'"'s table is the one that is wrong, or --main-title N for another title.\n' \
        "$(want_id_arg)" "$ans" >&2
      return 1
    fi
    printf '  audio: the film speaks %s at %s of %s points, which is what the table said for %s\n' "$ans" "$agree" "$points" "$(want_id_says)"
  done
  return 0
}

# --- building the film, in one pass over the title ---------------------------------------------------
#
# One command, one input: the dump folder through ffmpeg's own dvdvideo demuxer at the title the disc's
# table named. That input follows the disc's play order over the VOB parts, knows the chapters and lays
# the title on one continuous timeline, so nothing here joins, appends or re-dumps anything — joining the
# parts restarts every timestamp at each part, which is the file that probes as its first minutes, carries
# no language tag and loses the subtitle timeline.

show_cmd() {   # print a command the way the shell reads it
  local arg line=""
  for arg in "$@"; do printf -v arg %q "$arg"; line+="$arg "; done
  printf '  run: %s\n' "${line% }"
}

# The name a language is shown under in the film's own tracks: the disc writes two letters, a player reads
# a word, and the operator has to recognise the track they are being offered.
lang_name() {
  case "$(norm_lang "$1")" in
    da) echo Danish ;;   en) echo English ;; sv) echo Swedish ;;  no) echo Norwegian ;;
    de) echo German ;;   fr) echo French ;;  es) echo Spanish ;;  it) echo Italian ;;
    nl) echo Dutch ;;    fi) echo Finnish ;; pl) echo Polish ;;   *) printf '%s' "${1:-Unknown}" ;;
  esac
}

# The three-letter code of a language: what an MKV holds in its language tag and what a player reads, and
# what the title's own probe writes. A language this list does not carry is written as it was said, which
# is what the film ends up holding for it — no code is invented for it here.
lang3() {
  case "$(norm_lang "${1:-}")" in
    da) echo dan ;;  en) echo eng ;;  sv) echo swe ;;  no) echo nor ;;  de) echo deu ;;
    fr) echo fra ;;  es) echo spa ;;  it) echo ita ;;  nl) echo nld ;;  fi) echo fin ;;
    pl) echo pol ;;  *) printf '%s' "${1:-}" ;;
  esac
}

# The tag one built track is written with: the probe's own three letters where it gave them, and the code of
# the language this run knows the track carries where the disc tagged nothing.
# <the probe's tag or "-"> <the language the track carries>
lang_tag() {
  local t="${1:-}"
  [[ "$t" =~ ^[A-Za-z][A-Za-z][A-Za-z]$ ]] && { lower "$t"; return 0; }
  lang3 "${2:-$t}"
}

# The nearest folder that exists, so a path that is not created yet can still be asked which disk it is on.
probe_dir() {   # <path>
  local d="$1"
  while [[ ! -d "$d" && "$d" != "/" ]]; do d="$(dirname "$d")"; done
  printf '%s' "$d"
}

# df's own row for a path, read off its standard output with the header left out: a line of the header
# taken for a row answers "Available" where a number of kilobytes was asked for. What df says about a path
# it cannot read is kept with the other tools' words and shown in the message, never read as the answer.
df_row() {   # <path> -> the row, or nothing when df gave none
  local d row out rc=0
  d="$(probe_dir "$1")"
  out="$(run_tool df -Pk "$d")" || rc=$?
  row="$(awk 'NR > 1 && NF { last = $0 } END { if (last != "") print last }' <<<"$out")"
  [[ -n "$row" ]] || { tool_no_answer df "row for $d (exit $rc)" "$out"; return 1; }
  printf '%s\n' "$row"
}

volume_of() {   # <path> -> the filesystem it stands on
  local row; row="$(df_row "$1")" || return 1
  printf '%s' "${row%% *}"
}

free_kb() {   # <path> -> KB free on its filesystem
  # Column 4 of df -P is Available; the field before the mount point is the capacity *percentage*, and
  # reading that instead makes every real disk look like it has a couple of kilobytes left.
  local row; row="$(df_row "$1")" || return 1
  awk '{ printf "%d", $4 + 0 }' <<<"$row"
}

need_kb() {   # <folder> -> KB the dump holds, which is what the film costs to build
  # The bytes the dump's files hold, summed — never the blocks they occupy. A block count belongs to the
  # filesystem it was taken on: the same 2 MiB dump read as 2.0 MiB on one host and 2.1 MiB on another, so
  # a rule about the room a build needs said different things in different places. What the files hold is
  # one number, and it is the number the film is made of.
  local d="$1"
  run_tool find "$d" -type f -printf '%s\n' |
    awk 'NF { n = 1; s += $1 } END { if (n) printf "%d", s / 1024 }'
}

# What a dump folder calls the film when --title was not passed: the folder's own name, cleaned, which is
# the default the help promises. A folder named for the part of the disc it holds (VIDEO_TS, BDMV) names no
# film, so its parent is asked instead. Nothing usable comes back when neither has a name to clean.
disc_label() {   # <src> -> the cleaned folder name, or nothing
  local src="${1%/}" n
  n="${src##*/}"
  case "$(lower "$n")" in ""|video_ts|bdmv) n="${src%/*}"; n="${n##*/}" ;; esac
  clean_title "$n"
  printf '%s' "$CLEANED"
}

# The name the film is filed under: --title when one was passed, the dump folder's own name otherwise. It
# is settled here, before a place is worked out, because the place is made from it: a name that cleans to
# nothing has no folder under it, and the film would stand as the scratch name it was built from.
film_name() {   # <src> -> BUILD_TITLE, or refuses naming the option that answers it
  local src="$1" what base
  base="${src%/}"; base="${base##*/}"
  if [[ -n "$TITLE_ARG" ]]; then
    BUILD_TITLE="$TITLE_ARG"; what="the name passed with --title \"$TITLE_ARG\""
  else
    BUILD_TITLE="$(disc_label "$src")"
    if [[ -d "$src" ]]; then what="the dump folder's name \"$base\""; else what="the file's name \"$base\""; fi
  fi
  clean_title "$BUILD_TITLE"
  [[ -n "$CLEANED" ]] || {
    printf '  %s gives no film name to file this film under, so there is no place to build it in.\n' "$what" >&2
    if (( DRY_RUN_AUDIO )); then
      # The name is what a film is filed under, and a question about the disc files nothing: the reading that
      # came out empty is about the source's name, not about the disc it holds. Said as the note it is, with no
      # name invented from the scratch folder the dump was copied into.
      printf '  nothing is filed by this run, so the film is left unnamed: pass --title "NAME" to name one.\n' >&2
      BUILD_TITLE=""
      return 0
    fi
    printf '  re-run with --title "NAME" naming the film (--year YYYY adds the year); nothing was built.\n' >&2
    return 1
  }
  return 0
}

# A film is several gigabytes and the owner's rule is that it stands on the bulk disk, never on the system
# disk, so the place it will be filed in is decided — and proven to be a place — before anything is built.
# Both paths that file a film come through here: <what the film is measured against> is the dump's VIDEO_TS
# or the single file, and <the extension the film carries> is mkv for a built film or the file's own for one
# that is taken as it stands. Sets PLAN_DST; --dry-run prints it and touches nothing. The refusals that come
# from what a shelf holds — no place named for the film, the system disk, too little room, a film already
# filed — are readings about building a film, so --dry-run-audio, which builds nothing, is told each of them
# and answers anyway. A reading that could not be taken at all still stops the run: there is no answer about
# the disk to print when the disk answered nothing.
plan_film_place() {   # <the source the film is built from> <extension>
  local size_src="${1:-$VIDEO_TS_DIR}" ext="${2:-mkv}"
  local homevol sysvol dest vol what room_word
  # Two readings make a place, and neither of them is a fact about the disc: the shelf a category files to,
  # and the name the film stands under there. Where one is missing there is no place to read a disk or a room
  # from at all, so the place is said to be unnamed — and a run that writes nothing is a question about the
  # disc, which a missing shelf or a source called nothing is not a reason to leave unanswered.
  if [[ -z "$CAT_ROOT" || -z "$BUILD_TITLE" ]]; then
    [[ -n "$CAT_ROOT" ]] || printf '  no root is set for category %s (%s): this film has no shelf to stand in.\n' "$CATEGORY" "$(category_setting "$CATEGORY")" >&2
    [[ -n "$BUILD_TITLE" ]] || printf '  no film name to file it under: what the source is called cleans to nothing.\n' >&2
    if (( DRY_RUN_AUDIO )); then
      printf '  the place is left unnamed; the answer about the disc does not depend on it.\n' >&2
      PLAN_DST=""
      return 0
    fi
    printf '  set what is missing and re-run; nothing was built, copied or filed.\n' >&2
    return 1
  fi
  PLAN_DST="$(plan_target "$CATEGORY" "$CAT_ROOT" "film.$ext" "$BUILD_TITLE" "$YEAR")"
  [[ -n "$PLAN_DST" ]] || {
    echo "  the place to file the film could not be worked out from category '$CATEGORY' (root '$CAT_ROOT')." >&2
    echo "  pass --category film|dansk|series|anime, and set its root (FILM_DIR, DANSK_FILM_DIR, TV_SERIES_DIR, ANIME_DIR) to a folder on the bulk disk." >&2
    return 1
  }
  dest="$(dirname "$PLAN_DST")"
  # A film already on the shelf is a reason not to build, so it refuses a run that would write one. It is no
  # reason at all to refuse a question about the disc: --dry-run-audio writes nothing, and the operator
  # asking which stream is which is not sent away by a film that happens to be filed.
  if [[ -e "$PLAN_DST" ]]; then
    printf '  the film is already filed: %s\n' "$PLAN_DST" >&2
    printf '  nothing is built over it. Name the new copy with --title, or move that file elsewhere first.\n' >&2
    (( DRY_RUN_AUDIO )) || return 1
  fi
  homevol="$(volume_of "$HOME" || true)"
  sysvol="$(volume_of / || true)"
  vol="$(volume_of "$dest" || true)"
  # Which disk a place stands on is asked of the place, not read off its name: a root outside the home
  # directory can stand on the system disk just as well, and a message that blames the system disk has to
  # have looked at the disk. The home folder is one of the places the system lives, so it is compared too.
  if [[ -n "$vol" ]] && [[ "$vol" == "$sysvol" || "$vol" == "$homevol" ]]; then
    printf '  %s stands on the system disk (%s); a film is stored on the bulk disk.\n' "$dest" "$vol" >&2
    printf '  point the root of category %s at a folder on the bulk disk (FILM_DIR / DANSK_FILM_DIR / TV_SERIES_DIR / ANIME_DIR) and re-run.\n' "$CATEGORY" >&2
    (( DRY_RUN_AUDIO )) || return 1
  fi
  local need free
  what="dump"; room_word="dump"
  if [[ ! -d "$size_src" ]]; then what="source"; room_word="${size_src##*/}"; fi
  need="$(need_kb "$size_src" || true)"
  if ! is_number "$need"; then
    printf '  the size of the %s (%s) could not be read, so the room it needs is unknown.\n' "$what" "$size_src" >&2
    printf '  check that find can walk it: the bytes its files hold are the measure, and nothing was built.\n' >&2
    show_tool_words find
    return 1
  fi
  free="$(free_kb "$dest" || true)"
  if ! is_number "$free"; then
    echo "  the room on the destination filesystem could not be read, so the build did not start." >&2
    echo "  check that df works for $dest, or name another root with FILM_DIR / DANSK_FILM_DIR." >&2
    return 1
  fi
  if (( free <= need )); then
    printf '  %s holds %s but %s has only %s free — building the film there would fill the disk.\n' \
      "${size_src##*/}" "$(bytes_h $(( need * 1024 )))" "$dest" "$(bytes_h $(( free * 1024 )))" >&2
    printf '  free room on it, or point the root of category %s at a bigger disk (FILM_DIR, DANSK_FILM_DIR) and re-run.\n' "$CATEGORY" >&2
    (( DRY_RUN_AUDIO )) || return 1
  fi
  printf 'room:        %s of %s, %s free on %s\n' "$(bytes_h $(( need * 1024 )))" "$room_word" "$(bytes_h $(( free * 1024 )))" "$dest"
  return 0
}

# The hidden folder beside the film's place, or the refusal that says that disk cannot be written. Both paths
# that build a film start here, so a root that is not writable is said the same sentence either way.
start_film_build() {
  start_build_dir || {
    echo "  the film cannot be built beside $(dirname "$PLAN_DST"): that folder is not writable." >&2
    echo "  point the root of category $CATEGORY at a disk you can write (FILM_DIR, DANSK_FILM_DIR, TV_SERIES_DIR, ANIME_DIR) and re-run." >&2
    return 1
  }
}

# The hidden folder the film is built in: beside its place, on the same volume, so the last step is a
# rename and never a copy of several gigabytes.
start_build_dir() {
  local dest; dest="$(dirname "$PLAN_DST")"
  mkdir -p "$dest" || return 1
  BUILDDIR="$(mktemp -d "$dest/.dvd-import-build.XXXXXX")" || return 1
}

# The film, in one pass: the title's streams mapped by the index the probe of the title gave them, the
# chapters carried along, each track tagged with its language and named, the wanted sound and the wanted
# subtitle the ones a player starts on. A --sub-file text track goes in ahead of the disc's own, which is
# what makes Vesta load a subtitle without waiting for it.
#
# Two options take their stream specifier differently and getting it wrong is an ffmpeg that refuses the
# whole list: `-metadata:s:` is followed by a stream specifier of its own (`s:a:0` = the first audio), while
# `-disposition` is itself keyed by that specifier, so it is written `-disposition:a:0` and
# `-disposition:s:0`. Written the metadata way, ffmpeg reads `s` and then `a` as two stream types and answers
# "Stream type specified multiple times" before it opens a single file.
# The language tag is the three-letter code of an MKV, which is what a player reads; the readable name stays
# in the track's title.
# Both inputs are named before the first output option. An -i that comes after a -map is read by the tool as
# an option of the file it follows, and it refuses the whole list: "Option map ... cannot be applied to input
# url x.srt". The supplied subtitle is mapped ahead of the disc's own so that it is the film's s:0, which is
# the stream the tags and the default disposition below are written for.
build_dvd_film() {   # <dst> -> BUILD_CMD
  local dst="$1" row idx pid lang ch how role n=0 m=0
  BUILD_CMD=( "$FFMPEG" -nostdin -y -v error -f dvdvideo -title "$FEATURE_TITLE" -i "$DISC_FOLDER" )
  [[ -n "$SUB_FILE" ]] && BUILD_CMD+=( -i "$SUB_FILE" )
  BUILD_CMD+=( -map 0:v:0 )
  for row in "${KEEP_AUDIO[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"$row"
    BUILD_CMD+=( -map "0:$idx" )
  done
  [[ -n "$SUB_FILE" ]] && BUILD_CMD+=( -map 1:s:0 )
  for row in "${KEEP_SUBS[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"$row"
    BUILD_CMD+=( -map "0:$idx" )
  done
  BUILD_CMD+=( -c copy -map_chapters 0 )
  for row in "${KEEP_AUDIO[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"$row"
    role="$(track_role "$idx" "$WANTED_AUDIO_PICK" "$ORIG_AUDIO_PICK")"
    lang="$(lang_tag "$lang" "$(track_lang "$role" "$lang")")"
    BUILD_CMD+=( -metadata:s:a:$n "language=$lang"
      -metadata:s:a:$n "title=$(lang_name "$lang") (stream id $pid)" )
    (( n == 0 )) && BUILD_CMD+=( -disposition:a:$n default ) || BUILD_CMD+=( -disposition:a:$n 0 )
    n=$(( n + 1 ))
  done
  if [[ -n "$SUB_FILE" ]]; then
    lang="$(lang3 "$AUDIO_LANG")"
    BUILD_CMD+=( -c:s:0 srt -metadata:s:s:0 "language=$lang"
      -metadata:s:s:0 "title=$(lang_name "$lang") (supplied)" -disposition:s:0 default )
    m=1
  fi
  for row in "${KEEP_SUBS[@]}"; do
    IFS='|' read -r idx pid lang ch how <<<"$row"
    role="$(track_role "$idx" "$WANTED_SUB_PICK" "$ORIG_SUB_PICK")"
    lang="$(lang_tag "$lang" "$(track_lang "$role" "$lang")")"
    BUILD_CMD+=( -metadata:s:s:$m "language=$lang"
      -metadata:s:s:$m "title=$(lang_name "$lang") (stream id $pid)" )
    (( m == 0 )) && BUILD_CMD+=( -disposition:s:$m default ) || BUILD_CMD+=( -disposition:s:$m 0 )
    m=$(( m + 1 ))
  done
  BUILD_CMD+=( "$dst" )
}

# The film into its place: it was built beside it on the same volume, so this is a rename. Nothing is
# ever written over a film that is already there.
place_built_film() {   # <built>
  local built="$1"
  [[ -f "$built" ]] || { echo "  the build left no film at $built" >&2; return 1; }
  if [[ -e "$PLAN_DST" ]]; then
    printf '  the film is already filed: %s\n' "$PLAN_DST" >&2
    printf '  it stands there untouched, and the copy this run built at %s goes with the run.\n' "$built" >&2
    printf '  to have this film here instead, move the filed one elsewhere yourself; to keep both, re-run with --title naming the new one.\n' >&2
    return 1
  fi
  mv -- "$built" "$PLAN_DST" || return 1
  printf '  -> %s\n' "$PLAN_DST"
  FINISH_DST="$PLAN_DST"
  return 0
}

# --- a dump folder, from the table to the shelf -------------------------------------------------------
#
# Given a dump folder this is the whole import: the disc's own table names the feature title, its audio and
# its subtitles, each with a language and a stream id; ffmpeg's dvdvideo input reads that same title onto
# one continuous timeline, with its chapters; the tracks that film keeps are mapped by the stream index the
# title's own probe answers for those ids; the place the film is filed in is decided — and shown — before
# anything is built, the film is built beside it, checked against the title it came from, and moved in.
# Listening with whisper is the last check of the result, never the way of choosing.

import_dump_folder() {   # <src> -> builds, verifies and files the film
  local src="$1" n_tied built="" subord=""

  require_tool "$FFPROBE" || return 1
  require_tool "$FFMPEG" || return 1
  require_tool "$JQ" "install jq, or point \$JQ at it" || return 1
  if ! ffmpeg_has_dvdvideo; then
    echo "  this ffmpeg reads no dvdvideo input, and a dump folder is built with nothing else." >&2
    echo "  install an ffmpeg whose -demuxers list names dvdvideo (or point FFMPEG at one) and re-run; the dump is untouched." >&2
    return 1
  fi

  read_disc_table || return 1
  FEATURE_TITLE="$(pick_feature_title "$WANT_MAIN")" || return 1
  [[ -n "$FEATURE_TITLE" ]] || {
    echo "  the table of $VIDEO_TS_DIR names no title with a length, so the feature cannot be picked from it." >&2
    echo "  is the dump complete? re-run with --main-title N once you know which title holds the film." >&2
    return 1
  }
  DISC_FOLDER="$(dirname "$VIDEO_TS_DIR")"
  FEATURE_LEN="$(awk -v t="$FEATURE_TITLE" '$1 == "T" && $2 == t { print $3 }' <<<"$TABLE_ROWS")"
  FEATURE_SEC="$(awk -v t="$FEATURE_TITLE" '$1 == "T" && $2 == t { print $4 }' <<<"$TABLE_ROWS")"
  n_tied="$(awk -v t="$FEATURE_TITLE" '$1 == "T" { s[$4]++; if ($2 == t) me = $4 } END { print s[me] + 0 }' <<<"$TABLE_ROWS")"
  if [[ -n "$WANT_MAIN" ]]; then FEATURE_WHY="named by --main-title"
  elif (( n_tied > 1 )); then FEATURE_WHY="longest in the table, the tie broken by the title that carries '$AUDIO_LANG'"
  else FEATURE_WHY="the longest title in the table"; fi

  # The title exactly as the build will read it. Every index below comes from this probe, so the tracks
  # that are chosen are the tracks that are mapped, and no part list is ever assembled by hand.
  probe_title || return 1

  # The audio the table names for --audio-lang. --audio-stream may name its id (0x81) or its ordinal (1),
  # and then the table's language claim is the operator's to overrule.
  DISC_AUDIO_ORD=""; DISC_AUDIO_ID=""; DISC_AUDIO_CH=0; DISC_LANG=""; DISC_AUDIO_N=0; DISC_AUDIO_FMT=""
  if [[ -n "$AUDIO_STREAM" ]]; then
    DISC_AUDIO_N="$(grep -cE "^A $FEATURE_TITLE " <<<"$TABLE_ROWS")"
    if [[ "$(lower "$AUDIO_STREAM")" =~ ^0x[0-9a-f]+$ ]]; then
      read -r _ _ DISC_AUDIO_ORD DISC_AUDIO_ID DISC_LANG _ DISC_AUDIO_CH <<<"$(grep -E "^A $FEATURE_TITLE " <<<"$TABLE_ROWS" | grep -iF " $(lower "$AUDIO_STREAM") ")"
    elif is_number "$AUDIO_STREAM"; then
      read -r _ _ DISC_AUDIO_ORD DISC_AUDIO_ID DISC_LANG _ DISC_AUDIO_CH <<<"$(awk -v t="$FEATURE_TITLE" -v n="$((10#$AUDIO_STREAM))" \
        '$1 == "A" && $2 == t && $3 + 0 == n' <<<"$TABLE_ROWS")"
    fi
    if [[ -z "$DISC_AUDIO_ORD" ]]; then
      echo "  --audio-stream $AUDIO_STREAM is no stream of title $FEATURE_TITLE. The table gives:" >&2
      print_disc_audio >&2
      echo "  re-run with one of those ids, or with no --audio-stream to take the table's own choice." >&2
      return 1
    fi
    echo "  audio: --audio-stream $AUDIO_STREAM names id $DISC_AUDIO_ID (ordinal $DISC_AUDIO_ORD); the table's language claim is not enforced"
  elif ! select_disc_audio "$FEATURE_TITLE"; then
    echo "  the disc's table names no audio in '$AUDIO_LANG' for title $FEATURE_TITLE:" >&2
    print_disc_audio >&2
    echo "  pass --audio-stream <id or ordinal> for the track that is the dub, or --audio-lang <lang> if this disc is not a $AUDIO_LANG one." >&2
    return 1
  fi

  select_disc_sub "$FEATURE_TITLE" || { DISC_SUB_ORD=""; DISC_SUB_ID=""; }
  DISC_SUB_N="$(grep -cE "^S $FEATURE_TITLE " <<<"$TABLE_ROWS")"
  DISC_LANG="${DISC_LANG:-$(norm_lang "$AUDIO_LANG")}"
  select_disc_original
  select_title_tracks || return 1

  film_name "$src" || return 1

  # Where the film will stand, and whether it can: decided and shown here, before a byte is built.
  plan_film_place || return 1
  print_disc_decisions

  if (( DRY_RUN_AUDIO )); then
    echo
    echo "(--dry-run-audio: this is what the disc's table and the title's own probe said; nothing was built, written or indexed)"
    return 0
  fi

  echo
  echo "=== build ==="
  if (( DRY_RUN )); then
    [[ -n "$SUB_FILE" ]] && echo "  the subtitles you passed would be converted to UTF-8 first: $SUB_FILE"
    build_dvd_film "$(dirname "$PLAN_DST")/.dvd-import-build/film.mkv"
    show_cmd "${BUILD_CMD[@]}"
    echo "        one pass over title $FEATURE_TITLE of $DISC_FOLDER: the disc's own play order, the disc's own chapters"
    echo "  would move: $(dirname "$PLAN_DST")/.dvd-import-build/film.mkv -> $PLAN_DST"
    echo
    echo "=== checks, on the film this builds ==="
    printf '  the film must run %s s, the length the probe of title %s gives it, within %s s\n' "$TITLE_SEC" "$FEATURE_TITLE" "$DUR_TOLERANCE"
    printf '  its audio is listened to at: %s — where speech is heard it must mostly say %s, which is what the table claims for %s\n' \
      "$(listen_plan "$TITLE_SEC")" "$AUDIO_LANG" "$(want_id_says)"
    if (( ${#KEEP_SUBS[@]} )) || [[ -n "$SUB_FILE" ]]; then
      echo "  the subtitle track must carry packets, or the film is refused"
    else
      echo "  no disc subtitle in '$AUDIO_LANG' to check"
    fi
    echo
    echo "(dry run: nothing was built, written or indexed)"
    return 0
  fi

  start_film_build || return 1
  built="$BUILDDIR/film.mkv"
  if [[ -n "$SUB_FILE" ]]; then
    SUB_FILE="$(prepare_sub_file "$SUB_FILE")" || return 1
  fi
  build_dvd_film "$built"
  show_cmd "${BUILD_CMD[@]}"
  echo "  build: one pass over title $FEATURE_TITLE of $DISC_FOLDER, $(want_id_says) mapped first"
  if ! run_tool "${BUILD_CMD[@]}" >/dev/null; then
    echo "  the build failed" >&2
    show_tool_words "${FFMPEG##*/}"
    echo "  the dump is untouched and nothing was filed; re-run with --main-title N naming another title of the table." >&2
    return 1
  fi

  echo
  echo "=== checks ==="
  verify_built_film "$built" || {
    echo "  the built film was refused and is not filed: $built" >&2
    echo "  the dump is untouched; the option the message above names is the way to answer it." >&2
    return 1
  }
  if [[ -n "$SUB_FILE" ]] || (( ${#KEEP_SUBS[@]} )); then
    subord=0
    verify_sub_packets "$built" "$subord" || return 1
  else
    echo "  note: no '$AUDIO_LANG' subtitle stream taken from this disc; Vesta will show none"
  fi
  place_built_film "$built" || return 1
  rmdir "$BUILDDIR" 2>/dev/null || true
  BUILDDIR=""
  return 0
}


# The table's audio rows of the feature title, the way the operator reads them back: what to pass to
# --audio-stream, and which of them the disc claims speaks which language.
print_disc_audio() {
  grep -E "^A ${FEATURE_TITLE:-0} " <<<"${TABLE_ROWS:-}" |
    awk '{ printf "    ordinal %s  id %s  %s  %s %s channel(s)\n", $3, $4, ($5 == "" ? "?" : $5), $6, $7 }'
}

plan_target() {
  local category="$1" root="$2" vid="$3" title="$4" year="$5"
  local ext; ext="${vid##*.}"

  if [[ -n "$SHOW" ]] && category_is_series "$category"; then
    local season="$SEASON" episode="$EPISODE" season_dir name target
    [[ -z "$season" ]] && season=1
    if [[ "$season" == "0" ]]; then season_dir="Specials"; else season_dir="Season $(pad2 "$season")"; fi
    name="$SHOW"
    if is_number "$episode" && plausible_episode "$episode"; then
      name+=" - S$(pad2 "$season")E$(pad2 "$episode")"
      [[ -n "$EPTITLE" ]] && name+=" - $EPTITLE"
    fi
    printf '%s/%s/%s/%s.%s\n' "$root" "$SHOW" "$season_dir" "$name" "$(lower "$ext")"
    return
  fi

  clean_title "$title"
  local t="$CLEANED"
  [[ -z "$t" ]] && t="$(basename "${vid%.*}")"
  [[ -n "$year" ]] && t+=" ($year)"
  printf '%s/%s.%s\n' "$root" "$t" "$(lower "$ext")"
}

place() {
  local src="$1" dst="$2" verb
  verb="copy"; [[ "$MOVE" == "1" ]] && verb="move"
  if [[ "$DRY_RUN" == "1" ]]; then echo "  would $verb: $src -> $dst"; return 0; fi
  if [[ -e "$dst" ]]; then echo "  skip (exists): $dst" >&2; return 0; fi
  mkdir -p "$(dirname "$dst")"
  if [[ "$MOVE" == "1" ]]; then mv -- "$src" "$dst"; else cp -p -- "$src" "$dst"; fi
}

# --- self test -------------------------------------------------------------------------------
TESTFAIL=0
assert_eq()  { if [[ "$1" == "$2" ]]; then echo "  ok   $3"; else echo "FAIL   $3: got [$1] want [$2]"; TESTFAIL=$((TESTFAIL + 1)); fi; }
assert_has() { if grep -qF -- "$2" <<<"$1"; then echo "  ok   $3"; else echo "FAIL   $3 (missing: $2)"; printf '%s\n' "$1" | sed 's/^/       /'; TESTFAIL=$((TESTFAIL + 1)); fi; }
assert_gt()  { if (( $1 > $2 )); then echo "  ok   $3"; else echo "FAIL   $3: $1 is not > $2"; TESTFAIL=$((TESTFAIL + 1)); fi; }

# An error the shell itself raised is not a detail of a failing run, it is the run breaking: a command this
# script does not define, a variable it never set, a line it cannot parse. Such a line used to print past the
# assertions and be lost with the terminal, and a case could pass beside it — a dry run that named the film
# by nothing at all did exactly that. Every case of this self-test is read for these three words, every case
# that trips is reported and the number of them is said at the end of the scan.
FAULT_WORDS='command not found|unbound variable|syntax error'
# What the scan found, where a caller can read it without being stopped by it: FAULT_TRIPS counts the cases
# that tripped and FAULTED names them, so the scan can report every one of them and say the number at the end.
FAULT_TRIPS=0
FAULTED=()
case_fault() {   # <the text a case has in hand> <what the case is>
  local bad
  bad="$(grep -nE "$FAULT_WORDS" <<<"${1:-}" | sed -n '1,6p' || true)"
  [[ -n "$bad" ]] || return 0
  echo "FAIL   $2: the script wrote an error of its own"
  printf '%s\n' "$bad" | sed 's/^/       /'
  FAULT_TRIPS=$((FAULT_TRIPS + 1))
  FAULTED+=( "$2" )
  TESTFAIL=$((TESTFAIL + 1))
  return 1
}

# The one way a case of the self-test keeps the words of a run: cap_run <name> <command ...> writes both
# streams of that command to a file of its own, reads them back into <name> for the case to assert on, and
# registers <name> in CAPTURED — which is the list the scan at the end of the suite reads for the three words
# above. A case cannot keep a run without joining that list, which is the whole point: nine cases used to send
# a function's output to a file under $tmp that no scan ever looked at, and an error the script wrote to itself
# inside one of those runs — a command it does not define, a variable it never set — passed the case unseen,
# because the exit status the case expected was the same either way.
#
# The command runs in this shell, so the answers a function of the script leaves behind (AUDIO_ORDINAL, the
# stream it chose) stay readable by the case, as they did when the text went to a file. With -s it runs apart
# from this shell instead, exactly as $( ... ) did, for the two cases that ask a function of the script a
# question whose state must not outlive the asking. The command's exit status is what cap_run returns, so the
# caller's `rc=0; cap_run ... || rc=$?` reads the run's own status.
CAPTURED=()
cap_run() {
  local __name="" __rc=0 __sub=0
  [[ "${1:-}" != "-s" ]] || { __sub=1; shift; }
  __name="${1:?cap_run: no variable named}"; shift
  CAPTURED+=( "$__name" )
  if (( __sub )); then ( "$@" >"$CAP_DIR/$__name" 2>&1 ) || __rc=$?
  else "$@" >"$CAP_DIR/$__name" 2>&1 || __rc=$?; fi
  printf -v "$__name" '%s' "$(<"$CAP_DIR/$__name")"
  return "$__rc"
}

# Asked of the suite's own text, so the rule above holds for the cases that do not exist yet: a `2>&1` left in
# self_test is either the helper's or a probe for whether a tool is installed. Anywhere else it is a run whose
# words go somewhere the scan never looks, which is the hole this closes. It lives outside self_test because
# the pattern it greps for must not be one of the lines it counts.
assert_no_unread_capture() {
  local body all kept
  body="$(declare -f self_test)"
  all="$(grep -c '2>&1' <<<"$body" || true)"
  kept="$(grep '2>&1' <<<"$body" | grep -c 'command -v' || true)"
  assert_eq "$all" "$kept" \
    "every redirection the suite writes is the helper's or a question about a tool: no run is kept where the scan cannot read it"
}

# The very command list a case in front of it has, with the dump folder swapped for a small file the case
# built itself: the input a test can make, and everything after the input left exactly as the script built
# it. The tool itself is dropped (the caller names the one it means to run), -f dvdvideo and -title N go with
# the dump input, and the argument of the first -i becomes the file. A later -i names something the case
# built itself — a supplied subtitle file is the one — and stands where the script put it.
# <out array> <the file to read instead> <the command the script built...>
real_tool_list() {
  local -n _rtl_out="$1"; local fixture="$2"; shift 2
  local -a argv=("$@")
  local i swapped=0
  _rtl_out=()
  for (( i = 1; i < ${#argv[@]}; i++ )); do
    case "${argv[$i]}" in
      -f)     [[ "${argv[$((i + 1))]:-}" == "dvdvideo" ]] && { i=$((i + 1)); continue; } ;;
      -title) i=$((i + 1)); continue ;;
      -i)     if (( swapped == 0 )); then _rtl_out+=( -i "$fixture" ); swapped=1; else _rtl_out+=( -i "${argv[$((i + 1))]:-}" ); fi
              i=$((i + 1)); continue ;;
    esac
    _rtl_out+=( "${argv[$i]}" )
  done
}

self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' RETURN
  local me; me="$(cd "${BASH_SOURCE[0]%/*}" && printf '%s/%s' "$PWD" "${BASH_SOURCE[0]##*/}")"
  # The error stream of everything the cases run inside this shell is kept, and read at the end, so that a
  # function the script lost cannot pass a case by printing its absence where nobody looks. The cases that
  # run the script as a child keep their own copy in their text, and are read for the same three words.
  local serr="$tmp/selftest-stderr"
  # The one place the words of a captured run are kept, and the list of the names they were kept under.
  local CAP_DIR="$tmp/captured"; mkdir -p "$CAP_DIR"; CAPTURED=()
  exec 3>&2 2>"$serr"
  TESTFAIL=0
  PROBE=off DRY_RUN=1 MOVE=0 FAILED=0
  SHOW=""; SEASON=""; EPISODE=""; EPTITLE=""; YEAR=""; WANT_MAIN=""
  AUDIO_STREAM=""; SUB_FILE=""; DRY_RUN_AUDIO=0
  AUDIO_ORDINAL=-1; AUDIO_GLOBAL=-1; AUDIO_NOTE=""; SUB_ORDINAL=""
  DETECTED=(); MUX_ARGS=(); WORKDIR=""

  echo "title cleanup:"
  clean_title "The.Matrix.1999.1080p.BluRay.x264"
  assert_eq "$CLEANED" "The Matrix" "release junk stripped"
  assert_eq "$(clean_and_show "Monster House (2006) - Dansk dub")" "Monster House - Dansk dub" "parens and year gone"

  echo "main title pick:"
  mkdir -p "$tmp/dvd/VIDEO_TS"
  echo "small trailer" > "$tmp/dvd/VIDEO_TS/VTS_01_1.VOB"      # not the feature (we make 02 bigger)
  head -c 400 /dev/zero > "$tmp/dvd/VIDEO_TS/VTS_02_1.VOB"     # largest → main feature
  head -c 100 /dev/zero > "$tmp/dvd/VIDEO_TS/VTS_03_1.VOB"
  assert_eq "$(basename "$(pick_main "$tmp/dvd" "")")" "VTS_02_1.VOB" "largest title is the main feature"
  assert_eq "$(basename "$(pick_main "$tmp/dvd" "1")")" "VTS_02_1.VOB" "explicit main title 1 is largest"

  echo "single-film target:"
  local out; out="$(FILM_DIR="$tmp/out" plan_target film "$tmp/out" "$tmp/dvd/VIDEO_TS/VTS_02_1.VOB" "Monster House" "2006")"
  assert_eq "$out" "$tmp/out/Monster House (2006).vob" "film path is <root>/<Title> (<year>).<ext>"

  echo "episode target (--show/--season/--episode):"
  SHOW="Kaiji"; SEASON="1"; EPISODE="6"; EPTITLE=""
  local eout; eout="$(plan_target anime "$tmp/anime" "$tmp/dvd/VIDEO_TS/VTS_02_1.VOB" "unused" "")"
  assert_eq "$eout" "$tmp/anime/Kaiji/Season 01/Kaiji - S01E06.vob" "episode path from --show overrides"

  echo "language, dump kinds and the listening window:"
  assert_eq "$(norm_lang "Danish")" "da" "a language name normalizes"
  assert_eq "$(norm_lang "DA")" "da" "a language code normalizes"
  assert_eq "$(norm_lang "swedish")" "sv" "swedish normalizes"
  assert_eq "$(norm_lang "en")" "en" "english stays english"
  assert_eq "$(is_ps_source vob && echo yes)" "yes" "a VOB is a raw dump"
  assert_eq "$(is_ps_source mkv || echo no)" "no" "an MKV is not a raw dump"
  assert_eq "$(is_sub_file vtt && echo yes)" "yes" "a .vtt is a subtitle file"
  assert_eq "$(is_sub_file idx || echo no)" "no" "an .idx alone is not a subtitle file"
  assert_eq "$(sample_window 200)" "120 25" "a long dump listens at 120 s for 25 s"
  assert_eq "$(sample_window 6)" "0 30" "a short dump listens from the top"
  assert_eq "$(sample_window "")" "0 30" "an unknown duration listens from the top"

  echo "listening points over a real film:"
  assert_eq "$(listen_offsets 8767 | paste -sd' ' -)" "876 3068 5260 7451" "a film is listened to at 10, 35, 60 and 85 per cent of its length"
  assert_eq "$(listen_offsets 8767 | head -1)" "876" "the start of the film is never the first point"
  assert_eq "$(listen_offsets 610 | paste -sd' ' -)" "180 213 366 518" "a point that would fall in the first minutes is moved past them"
  assert_eq "$(listen_offsets 610 | head -1)" "180" "no point of a feature is inside its first three minutes"
  assert_eq "$(listen_offsets 6 | paste -sd' ' -)" "0" "a six second clip keeps the one window"
  assert_eq "$(listen_offsets 200 | paste -sd' ' -)" "120" "a clip shorter than a film keeps the one window"
  assert_eq "$(listen_offsets "" | paste -sd' ' -)" "0" "an unknown length falls back to the legacy window"
  assert_eq "$(AUDIO_SAMPLE_POINTS="10 10 35"; listen_offsets 8767 | paste -sd' ' -)" "876 3068" "the same point is never listened to twice"
  assert_eq "$(majority en en da en)" "en" "the language most points agree on wins"
  assert_eq "$(majority en da)" "en" "a tie goes to the first one heard"

  echo "streams ffprobe cannot read are not found:"
  assert_eq "$(audio_row_usable "0|2|ac3|6|5.1|da|-" && echo yes || echo no)" "yes" "a stream with channels is usable"
  assert_eq "$(audio_row_usable "1|3|ac3|0|-|-|-" && echo yes || echo no)" "no" "a stream with 0 channels is not accepted as found"
  assert_eq "$(unusable_audio_rows "$(printf '0|2|ac3|6|5.1|da|-\n1|3|ac3|0|-|-|-\n2|4|ac3|2|stereo|en|-')" )" "1" "the unusable stream is named by its ordinal"

  # The ARccOS shape: da 5.1, en 5.1 and an en 2.0 commentary, plus subtitle files to embed.
  if command -v ffmpeg >/dev/null 2>&1 && command -v "$JQ" >/dev/null 2>&1 && command -v "$FFPROBE" >/dev/null 2>&1; then
    local a51 a20 rc=0
    workdir || true                              # the samples and whisper's JSON land here
    a51='aevalsrc=0.1*sin(2*PI*300*t)|0.1*sin(2*PI*300*t)|0.1*sin(2*PI*300*t)|0.1*sin(2*PI*300*t)|0.1*sin(2*PI*300*t)|0.1*sin(2*PI*300*t):s=48000:d=6'
    a20='aevalsrc=0.1*sin(2*PI*500*t)|0.1*sin(2*PI*500*t):s=48000:d=6'
    ffmpeg -y -v error -f lavfi -i "testsrc=size=64x64:rate=5:duration=6" \
      -f lavfi -i "$a51" -f lavfi -i "$a51" -f lavfi -i "$a20" \
      -map 0:v -map 1:a -map 2:a -map 3:a -c:v libx264 -pix_fmt yuv420p -c:a ac3 \
      -metadata:s:a:0 "language=da" -metadata:s:a:1 "language=en" \
      -metadata:s:a:2 "language=en" -metadata:s:a:2 "title=Commentary 2.0" \
      "$tmp/three.mkv" 2>/dev/null

    mkdir -p "$tmp/bin"
    cat >"$tmp/bin/whisper-gpu" <<'FAKE'
#!/usr/bin/env bash
# Stands in for whisper-gpu: answers with the language $FAKE_WHISPER_LANGS names for this sample
# ("da:en:en"), or with no JSON at all when the entry is "?" — whisper could not tell.
# $FAKE_WHISPER_POINTS overrides that per listening point ("en:en:en da:en:en ...", one group per
# point in the order the film is listened to), so a track can speak another language up front.
# Its progress lines go on the error stream, where a real runner writes them; the JSON it writes to
# the named file is the answer, and nothing the runner says about itself is read as one.
of=""; wav=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    -of) of="${2:-}"; shift 2 ;;
    -f)  wav="${2:-}"; shift 2 ;;
    *)   shift ;;
  esac
done
base="${wav##*/}"; ord="${base#audio-}"; ord="${ord%.wav}"
pt="${of%/*}"; pt="${pt##*/}"; pt="${pt#pt}"; case "$pt" in ''|*[!0-9]*) pt=0 ;; esac
if [[ -n "${FAKE_WHISPER_POINTS:-}" ]]; then
  IFS=' ' read -ra groups <<<"$FAKE_WHISPER_POINTS"
  IFS=':' read -ra langs <<<"${groups[$pt]:-?}"
else
  IFS=':' read -ra langs <<<"${FAKE_WHISPER_LANGS:-?}"
fi
lang="${langs[$ord]:-?}"
printf 'whisper: %s — 25.0 s of audio, 4 threads\n' "$wav" >&2
[[ -z "$lang" || "$lang" == "?" ]] && exit 0
printf '{"result":{"language":"%s","transcript":"sample text %s"}}\n' "$lang" "$lang" >"$of.json"
FAKE
    chmod +x "$tmp/bin/whisper-gpu"

    # Wrappers in front of the real tools: they answer only what a test needs to pretend about and
    # hand everything else on, so the fixtures stay real files the checks run against. They write what
    # the real tools write on their ERROR stream too, because that is the shape a run has to survive:
    # a real ffprobe of a dump folder says the three libdvdnav lines before its JSON, and a real one
    # opens a file with its banner. Only the standard output is the answer, never both streams.
    export REAL_FFPROBE="$(command -v "$FFPROBE")" REAL_FFMPEG="$(command -v "$FFMPEG")" REAL_DF="$(command -v df)"
    export REAL_BIN_DIR="$tmp/bin"
    # The three lines every `ffprobe/ffmpeg -f dvdvideo` on a dumped folder writes, and the banner a file
    # opens with. The address is this process's, so no test can read a line by matching the one it saw.
    cat >"$tmp/bin/tool-stderr" <<'FAKE'
#!/usr/bin/env bash
# What the real disc tools write on their error stream, in their own shape. $1 is "disc" for a dump
# folder read through dvdvideo, "file" for a plain file. Written by the ffprobe and ffmpeg fakes.
addr="$(printf '0x%012x' $(( 0x5dcdd7940000 + 16 * $$ )))"
case "$1" in
  disc)
    printf "[dvdvideo @ %s] libdvdread: Couldn't find device name.\n" "$addr" >&2
    printf "[dvdvideo @ %s] libdvdnav: Couldn't find device name.\n" "$addr" >&2
    printf "[dvdvideo @ %s] libdvdnav: Can't read name block. Probably not a DVD-ROM device.\n" "$addr" >&2
    ;;
  file)
    printf 'ffprobe version 7.1.1-3ubuntu0.24.04.1 Copyright (c) 2000-2024 the FFmpeg developers\n' >&2
    printf '  built with gcc 13 (Ubuntu 13.2.0-23.4)\n' >&2
    ;;
esac
FAKE
    cat >"$tmp/bin/ffprobe" <<'FAKE'
#!/usr/bin/env bash
# Stands in for ffprobe: answers the probe of a disc title from $FAKE_DVD_JSON, the stream dump from
# $FAKE_STREAMS and the duration from $FAKE_DURATION when those name something, else runs the real ffprobe.
case "$*" in
  *"-f dvdvideo"*) "$REAL_BIN_DIR/tool-stderr" disc ;;
  *)               "$REAL_BIN_DIR/tool-stderr" file ;;
esac
case "$*" in
  *"-f dvdvideo"*) [[ -n "${FAKE_DVD_JSON:-}" ]] && { cat "$FAKE_DVD_JSON"; exit 0; } ;;
esac
case "$*" in
  *-show_streams*)  [[ -n "${FAKE_STREAMS:-}" ]]  && { cat "$FAKE_STREAMS"; exit 0; } ;;
esac
case "$*" in
  # "none" stands for a probe that will not answer for the length at all. A duration read as 0 would look
  # like an answer and let a run listen from the top of a film it cannot measure.
  *format=duration*) [[ -n "${FAKE_DURATION:-}" ]] && { [[ "$FAKE_DURATION" == none ]] && exit 1; printf '%s\n' "$FAKE_DURATION"; exit 0; } ;;
esac
exec "$REAL_FFPROBE" "$@"
FAKE
    cat >"$tmp/bin/ffmpeg" <<'FAKE'
#!/usr/bin/env bash
# Stands in for ffmpeg: answers the demuxer list (without dvdvideo when FAKE_NO_DVDVIDEO=1), records a
# dvdvideo build in $FAKE_BUILD_LOG and writes $FAKE_FILM where it was told to put the film, records the
# -ss/-t/-i and the file it was told to write in, of every call that is not a dvdvideo build, in
# $FAKE_TOOL_LOG, and writes $FAKE_WAV instead of a sample. The last argument is what a case reads to see
# which disk a film was built on.
argv=("$@")
case "${argv[*]}" in
  *-demuxers*)
    printf 'Formats:\n D.. = Demuxing supported\n'
    [[ "${FAKE_NO_DVDVIDEO:-}" == "1" ]] || printf ' D   dvdvideo        DVD-Video\n'
    # A long list, so a search that stops at its first match leaves the writer holding a closed pipe.
    [[ -n "${FAKE_DEMUX_PAD:-}" ]] && seq 1 "$FAKE_DEMUX_PAD" | sed 's/^/ EE pad/'
    printf ' D   mpegts          MPEG-TS\n'
    exit 0 ;;
esac
case "${argv[*]}" in
  *"-f dvdvideo"*)
    "$REAL_BIN_DIR/tool-stderr" disc
    printf 'ffmpeg %s\n' "${argv[*]}" >>"${FAKE_BUILD_LOG:-/dev/null}"
    dst="${argv[-1]}"
    [[ -n "${FAKE_FILM:-}" ]] && cp "$FAKE_FILM" "$dst"
    exit 0 ;;
esac
ss=""; t=""; inp=""
for ((i = 0; i < ${#argv[@]}; i++)); do
  case "${argv[$i]}" in
    -ss) ss="${argv[++i]:-}" ;;
    -t)  t="${argv[++i]:-}" ;;
    -i)  inp="${argv[++i]:-}" ;;
  esac
done
"$REAL_BIN_DIR/tool-stderr" file
printf 'ss=%s t=%s i=%s out=%s\n' "$ss" "$t" "$inp" "${argv[-1]}" >>"${FAKE_TOOL_LOG:-/dev/null}"
if [[ -n "${FAKE_WAV:-}" && "${argv[*]}" == *"-f wav"* ]]; then cp "$FAKE_WAV" "${argv[-1]}"; exit 0; fi
exec "$REAL_FFMPEG" "${argv[@]}"
FAKE
    cat >"$tmp/bin/df" <<'FAKE'
#!/usr/bin/env bash
# Stands in for df: one row, printed the way df prints it, so a destination disk that is too small
# can be pretended. The free column is what the run must read; a real df never prints 953 TB free,
# so a run that read a different column would refuse every build here and say nothing about room.
# FAKE_DF_NOROW=1 is the shape of a df that cannot read the path: its header and nothing else on its
# standard output, and its own words on its error stream.
# The filesystem named first is pretended the same way, because the rule about the bulk disk is a rule about
# which filesystem a place stands on, and one scratch folder cannot be both this machine's system disk and a
# second disk: "/", the home folder and every prefix in FAKE_DF_SYS answer as the filesystem the system lives
# on, anywhere else as the bulk disk. FAKE_DF_SYS is how a case puts one of its own folders on the system
# disk, which is the only way that rule can be tested where every test folder shares one real disk.
if [[ "${FAKE_DF_NOROW:-}" == "1" ]]; then
  printf 'Filesystem     1024-blocks    Used Available Capacity Mounted on\n'
  printf 'df: %s: cannot stat: No such file or directory\n' "${*}" >&2
  exit 1
fi
target="${*: -1}"
fs=fakedisk
syslist=( / "${HOME:-/no-such-home}" )
if [[ -n "${FAKE_DF_SYS:-}" ]]; then IFS=':' read -ra sysextra <<<"$FAKE_DF_SYS"; syslist+=( "${sysextra[@]}" ); fi
for s in "${syslist[@]}"; do
  [[ -n "$s" ]] || continue
  [[ "$target" == "$s" || "$target" == "$s"/* ]] && fs=rootdisk
done
if [[ -n "${FAKE_DF_FREE:-}" ]]; then
  printf 'Filesystem     1024-blocks    Used Available Capacity Mounted on\n%s       128000000 64000000 %s      50%% /fake\n' "$fs" "$FAKE_DF_FREE"
else
  printf 'Filesystem     1024-blocks    Used Available Capacity Mounted on\n%s 999999999999 0 999999999999 1%% /fake\n' "$fs"
fi
exit 0
FAKE
    chmod +x "$tmp/bin/tool-stderr" "$tmp/bin/ffprobe" "$tmp/bin/ffmpeg" "$tmp/bin/df"
    local real_ffprobe="$FFPROBE" real_ffmpeg="$FFMPEG"
    # Every run of a function of this script is kept in a name of its own, like the runs of the script as a
    # child: cap_run registers the name, and the scan at the end of the suite reads every one of them.
    local picktxt="" notxt="" byiddisp="" byidpast="" onetxt="" oneentxt="" spreadtxt="" spread2txt=""
    local spread3txt="" zerocht="" zerocht2="" nolentxt="" nolentxt2="" durtxt="" suboktxt=""
    local validtxt="" samptxt="" demuxtxt="" buildtxt="" subtxt=""

    if [[ -f "$tmp/three.mkv" ]]; then
      WHISPER_BIN="$tmp/bin/whisper-gpu"
      export FAKE_WHISPER_LANGS="da:en:en"
      echo "audio language verification:"
      local picktxt="" notxt=""
      rc=0; cap_run picktxt pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "0" "the disc passes when a track speaks da"
      assert_eq "$AUDIO_ORDINAL" "0" "the da 5.1 track is the one muxed"
      assert_eq "$AUDIO_GLOBAL" "1" "its ffprobe index is kept for the lsdvd cross-check"
      assert_has "$picktxt" "heard da on #0" "the choice is explained"
      assert_has "$picktxt" "Commentary 2.0" "the table lists every probed stream"

      export FAKE_WHISPER_LANGS="en:en:en"
      rc=0; cap_run notxt pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "1" "a disc with no da track fails instead of shipping English"
      assert_has "$notxt" "refusing to mux this film in the wrong language" "the failure is loud"
      assert_has "$notxt" "--audio-stream" "it names the override"

      AUDIO_STREAM="2"
      rc=0; cap_run byiddisp pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "0" "--audio-stream skips the language check"
      assert_eq "$AUDIO_ORDINAL" "2" "the stream the operator named is muxed"
      AUDIO_STREAM="9"
      rc=0; cap_run byidpast pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "1" "an out-of-range --audio-stream fails"
      AUDIO_STREAM=""

      # A lone stream has nothing to choose between, so it ships — with a warning, and only when
      # whisper could not identify it. One whisper names as English still fails --audio-lang da.
      ffmpeg -y -v error -f lavfi -i "testsrc=size=64x64:rate=5:duration=6" -f lavfi -i "$a51" \
        -map 0:v -map 1:a -c:v libx264 -pix_fmt yuv420p -c:a ac3 "$tmp/one.mkv" 2>/dev/null
      export FAKE_WHISPER_LANGS="?"
      rc=0; cap_run onetxt pick_audio_stream "$tmp/one.mkv" || rc=$?
      assert_eq "$rc" "0" "a lone unidentifiable stream ships rather than blocking the import"
      assert_eq "$AUDIO_ORDINAL" "0" "the lone stream is the one muxed"
      assert_has "$onetxt" "WARNING" "shipping it unverified is called out"
      export FAKE_WHISPER_LANGS="en"
      rc=0; cap_run oneentxt pick_audio_stream "$tmp/one.mkv" || rc=$?
      assert_eq "$rc" "1" "a lone stream whisper names as English still fails --audio-lang da"

      # Listening happens over the whole film, not at the start of it, and a stream ffprobe only
      # half-read is no candidate. The tools are the real ones behind wrappers that pretend a length.
      echo "listening over the whole film:"
      FFPROBE="$tmp/bin/ffprobe"; FFMPEG="$tmp/bin/ffmpeg"
      ffmpeg -y -v error -f lavfi -i "$a20" -ac 1 -ar 16000 -c:a pcm_s16le -f wav "$tmp/sample.wav" 2>/dev/null
      export FAKE_WAV="$tmp/sample.wav" FAKE_TOOL_LOG="$tmp/tools.log" FAKE_DURATION="8767"
      : >"$tmp/tools.log"
      export FAKE_WHISPER_LANGS="da"
      rc=0; cap_run spreadtxt pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "0" "agreement at the listening points lets the film through"
      assert_eq "$(cut -d' ' -f1 "$tmp/tools.log" | cut -d= -f2 | sort -n -u | paste -sd' ' -)" \
        "876 3068 5260 7451" "the film is sampled at four points spread over its length"
      assert_eq "$(grep -c '^ss=0 ' "$tmp/tools.log" || true)" "0" "the very start of a film is never listened to"
      export FAKE_WHISPER_POINTS="en:en:en da:en:da da:en:da da:en:da"
      rc=0; cap_run spread2txt pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "0" "a point that disagrees with the rest does not sink the film"
      assert_eq "$AUDIO_ORDINAL" "0" "the majority of the listening points decides"
      export FAKE_WHISPER_POINTS="en:en:en en:en:da en:en:en en:en:en"
      rc=0; cap_run spread3txt pick_audio_stream "$tmp/three.mkv" || rc=$?
      assert_eq "$rc" "1" "one agreeing point is not enough to call a stream the dub"
      unset FAKE_WAV FAKE_DURATION FAKE_WHISPER_POINTS

      echo "a stream that begins late is found:"
      ffmpeg -y -v error -f lavfi -i "testsrc=size=352x240:rate=25:duration=14" \
        -f lavfi -i "$a51" -f lavfi -itsoffset 9 -i "$a20" \
        -map 0:v -c:v mpeg2video -q:v 8 -map 1:a -c:a ac3 -map 2:a -c:a ac3 -b:a 128k \
        -f dvd "$tmp/late.mpg" 2>/dev/null
      if [[ -f "$tmp/late.mpg" ]]; then
        local lrows
        lrows="$(stream_rows a "$tmp/late.mpg")"
        assert_eq "$(printf '%s\n' "$lrows" | grep -c .)" "2" "both audio streams of a raw dump are probed, the one that starts late too"
        assert_eq "$(printf '%s\n' "$lrows" | awk -F'|' 'NR==2{print $4}')" "2" "and it is found with its channels, not 0"
        printf '  (the default scan reads %s channels for that stream)\n' \
          "$("$real_ffprobe" -v error -select_streams a -show_streams -of json "$tmp/late.mpg" 2>/dev/null | "$JQ" -r '(.streams // [])[1].channels // 0')"
        # The measured shape: a danish stream that comes back with 0 channels is not a candidate.
        printf '%s\n' '{"streams":[{"index":2,"codec_name":"ac3","channels":6,"tags":{"language":"eng"}},
          {"index":3,"codec_name":"ac3","channels":0,"tags":{"language":"dan"}}]}' >"$tmp/zeroch.json"
        export FAKE_STREAMS="$tmp/zeroch.json" FAKE_WHISPER_LANGS="en:da"
        rc=0; cap_run zerocht pick_audio_stream "$tmp/three.mkv" || rc=$?
        assert_eq "$rc" "1" "a stream read with 0 channels is not accepted as the dub"
        assert_has "$zerocht" "0 channels" "it says how few channels it read"
        assert_has "$zerocht" "VIDEO_TS" "and the refusal names the remedy"
        AUDIO_STREAM="1"
        rc=0; cap_run zerocht2 pick_audio_stream "$tmp/three.mkv" || rc=$?
        assert_eq "$rc" "1" "not even --audio-stream can name a stream read with 0 channels"
        AUDIO_STREAM=""
        unset FAKE_STREAMS
        # A length the probe will not answer is no licence to listen from the top: what sits there is the
        # studio's logo, and judging a film by it is the reading that refused a good Danish disc.
        : >"$tmp/tools.log"
        rc=0; FAKE_DURATION=none cap_run nolentxt pick_audio_stream "$tmp/late.mpg" || rc=$?
        assert_eq "$rc" "1" "a raw dump whose length cannot be read is refused, not judged from its first seconds"
        assert_has "$nolentxt" "cannot be read" "and the refusal says what could not be read"
        assert_has "$nolentxt" "give the VIDEO_TS folder" "and names the folder whose table carries the languages"
        assert_eq "$(grep -c '^ss=' "$tmp/tools.log" || true)" "0" "and no sample of it is taken at all"

        # The same length, the other kind of input. A .mkv is muxed as soon as --sub-file is given, and a
        # download that stopped early has no duration element to read — the rule cannot depend on the extension,
        # because the failure it prevents is the listening, not the container.
        : >"$tmp/tools.log"
        rc=0; FAKE_DURATION=none cap_run nolentxt2 pick_audio_stream "$tmp/three.mkv" || rc=$?
        assert_eq "$rc" "1" "a container whose length cannot be read is refused too"
        assert_has "$nolentxt2" "the length of three.mkv cannot be read" "naming the file and what is missing"
        assert_has "$nolentxt2" "usually one that stopped early" "and the ordinary reason for it"
        assert_has "$nolentxt2" "shipped unheard" "naming the override together with what it costs"
        assert_eq "$(grep -c '^ss=' "$tmp/tools.log" || true)" "0" "and it is never sampled, at the top or anywhere"
      else
        echo "  skip: ffmpeg could not build the raw-dump fixture"
      fi

      echo "a file is called joined only where its timestamps start again:"
      mkdir -p "$tmp/joined"
      # The evidence, made for real: two MPEG-PS files of their own length, laid end to end.
      ffmpeg -y -v error -f lavfi -i "testsrc=size=352x240:rate=25:duration=8" -f lavfi -i "$a20" \
        -map 0:v -c:v mpeg2video -q:v 8 -map 1:a -c:a ac3 -b:a 128k -f dvd "$tmp/partA.mpg" 2>/dev/null
      ffmpeg -y -v error -f lavfi -i "testsrc=size=352x240:rate=25:duration=8" -f lavfi -i "$a20" \
        -map 0:v -c:v mpeg2video -q:v 8 -map 1:a -c:a ac3 -b:a 128k -f dvd "$tmp/partB.mpg" 2>/dev/null
      local d37="" d38="" rc2
      if [[ -f "$tmp/partA.mpg" && -f "$tmp/partB.mpg" ]]; then
        cat "$tmp/partA.mpg" "$tmp/partB.mpg" >"$tmp/joined/cat-joined.VOB"
        assert_eq "$(timestamp_restarts "$tmp/joined/cat-joined.VOB" && echo yes || echo no)" "yes" \
          "the stamps of a concatenation start again, and that is what is measured"
        assert_eq "$(looks_joined "$tmp/joined/cat-joined.VOB" && echo joined || echo whole)" "joined" \
          "so the concatenation is the file that is called joined"
        rc2=0; cap_run d37 env HOME="$tmp/home" FILM_DIR="$tmp/out" DANSK_FILM_DIR="$tmp/out" \
                FFPROBE="$tmp/bin/ffprobe" FFMPEG="$tmp/bin/ffmpeg" \
                LSDVD="$tmp/bin/lsdvd" WHISPER_BIN="$tmp/bin/whisper-gpu" \
                bash "$me" --dry-run --no-index --category dansk "$tmp/joined/cat-joined.VOB"  || rc2=$?
        assert_eq "$rc2" "1" "the run stops on a file whose parts restart"
        assert_has "$d37" "starts its timestamps again" "it says what the file is"
        assert_has "$d37" "VIDEO_TS" "and which folder to give instead"
        assert_eq "$(grep -c 'listening to audio stream' <<<"$d37")" "0" "it is never listened to at the start instead"
      else
        echo "  skip: ffmpeg could not build the joined-parts fixture"
      fi
      # A real VOB of its own length, made the way a disc's file is: its clock starts late because the
      # title it belongs to begins part way into it, a later cell runs on from there, and it is big enough
      # to read as minutes. One clock, so nothing starts again, and the whole film is kept.
      ffmpeg -y -v error -f lavfi -i "testsrc=size=352x240:rate=25:duration=6" \
        -c:v mpeg2video -q:v 3 -muxrate 8M -output_ts_offset 200 -f dvd "$tmp/v041.VOB" 2>/dev/null
      if [[ -f "$tmp/v041.VOB" ]]; then
        truncate -s 12M "$tmp/v041.VOB"
        assert_eq "$(FFPROBE="$real_ffprobe"
                   looks_joined "$tmp/v041.VOB" && echo joined || echo whole)" "whole" \
          "a real VOB whose own clock starts late and runs on is not called joined, though it reads as minutes"
      else
        echo "  skip: ffmpeg could not build the late-clock VOB fixture"
      fi
      # The other shape: many bytes, a short read, and no restart anywhere. Length alone never refuses.
      truncate -s 50M "$tmp/joined/VTS_01_1.VOB"
      export FAKE_DURATION="4"
      assert_eq "$(timestamp_restarts "$tmp/joined/VTS_01_1.VOB" && echo yes || echo no)" "no" \
        "a file with no stamps to restart shows no restart"
      assert_eq "$(looks_joined "$tmp/joined/VTS_01_1.VOB" && echo joined || echo whole)" "whole" \
        "and 50 MB read as 4 s is not called joined on its length alone"
      assert_eq "$(looks_joined "$tmp/three.mkv" && echo joined || echo whole)" "whole" "a finished MKV is never called joined"
      if [[ -f "$tmp/late.mpg" ]]; then
        assert_eq "$(looks_joined "$tmp/late.mpg" && echo joined || echo whole)" "whole" "a real VOB of its own length is not called joined"
      fi
      rc2=0; cap_run d38 env HOME="$tmp/home" FILM_DIR="$tmp/out" DANSK_FILM_DIR="$tmp/out" \
              FFPROBE="$tmp/bin/ffprobe" FFMPEG="$tmp/bin/ffmpeg" \
              LSDVD="$tmp/bin/lsdvd" WHISPER_BIN="$tmp/bin/whisper-gpu" \
              bash "$me" --dry-run --no-index --category dansk "$tmp/joined/VTS_01_1.VOB"  || rc2=$?
      assert_has "$d38" "denser than a DVD" "the density is said out loud as a note"
      assert_has "$d38" "do not restart" "and the note says why the file is kept"
      unset FAKE_DURATION
      FFPROBE="$real_ffprobe"; FFMPEG="$real_ffmpeg"
      WHISPER_BIN=""
      unset FAKE_WHISPER_LANGS FAKE_TOOL_LOG

      echo "subtitles:"
      printf 'WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nHej med dig\n' >"$tmp/da.vtt"
      printf '1\n00:00:01,000 --> 00:00:02,000\nHej med dig\n' >"$tmp/da.srt"
      printf '1\n00:00:01,000 --> 00:00:02,000\nH\370lj med dig\n' >"$tmp/latin.srt"
      assert_eq "$(prepare_sub_file "$tmp/da.vtt")" "$tmp/da.vtt" "a UTF-8 .vtt is muxed as it is"
      assert_eq "$(prepare_sub_file "$tmp/da.srt")" "$tmp/da.srt" "a UTF-8 .srt is muxed as it is"
      local conv; conv="$(prepare_sub_file "$tmp/latin.srt" 2>/dev/null)"
      assert_has "$(cat "$conv" 2>/dev/null)" "Hølj" "a single-byte DVD sub is converted to UTF-8"

      AUDIO_ORDINAL=0; SUB_ORDINAL=""; SUB_FILE="$tmp/da.vtt"
      build_mux_args "$tmp/three.mkv" "$tmp/subbed.mkv"
      rc=0; "$FFMPEG" "${MUX_ARGS[@]}" || rc=$?
      assert_eq "$rc" "0" "the native subrip mux runs"
      assert_eq "$("$FFPROBE" -v error -select_streams s:0 -show_entries stream=codec_name -of csv=p=0 "$tmp/subbed.mkv")" \
        "subrip" "the supplied subtitle is a native subrip track, not a bitmap"
      assert_eq "$("$FFPROBE" -v error -select_streams s:0 -show_entries stream_tags=language -of csv=p=0 "$tmp/subbed.mkv")" \
        "da" "the track is tagged with the target language"
      assert_eq "$("$FFPROBE" -v error -select_streams s:0 -show_entries stream_disposition=default -of csv=p=0 "$tmp/subbed.mkv")" \
        "1" "and marked default, so Vesta loads it without waiting"
      assert_gt "$(sub_packet_count "$tmp/subbed.mkv" 0)" 0 "the muxed track carries packets"
      rc=0; cap_run suboktxt verify_sub_packets "$tmp/subbed.mkv" 0 || rc=$?
      assert_eq "$rc" "0" "the integrity check passes on a real track"
      local submsg=""; rc=0; cap_run submsg verify_sub_packets "$tmp/three.mkv" 0 || rc=$?
      assert_eq "$rc" "1" "a track with no packets fails the integrity check"
      assert_has "$submsg" "carries 0 packets" "and the refusal says what it found"
      assert_has "$submsg" "--audio-lang" "naming the subtitle language the disc really carries"
      assert_has "$submsg" "--sub-file" "or a text subtitle to ship in its place"

      # With nothing supplied, the disc's own subtitle tracks are kept as they are, not trimmed.
      SUB_FILE=""; SUB_ORDINAL="1"
      build_mux_args "$tmp/three.mkv" "$tmp/plain.mkv"
      assert_has "${MUX_ARGS[*]}" "-map 0:s" "the disc's own subtitle tracks are all kept"
      SUB_ORDINAL=""

      # --- a dump folder: its own table names the tracks, ffmpeg's own input builds the film ----------------
      echo "a dump folder is built through ffmpeg's own dvdvideo input:"
      mkdir -p "$tmp/dump/VIDEO_TS" "$tmp/home" "$tmp/out" "$tmp/home/Videos" "$tmp/lower/VIDEO_TS"
      truncate -s 4M "$tmp/dump/VIDEO_TS/VTS_01_0.VOB"          # the menu, and the larger VTS: neither is the film
      truncate -s 4M "$tmp/dump/VIDEO_TS/VTS_01_1.VOB"
      truncate -s 1M "$tmp/dump/VIDEO_TS/VTS_02_1.VOB"
      truncate -s 1M "$tmp/dump/VIDEO_TS/VTS_02_2.VOB"
      truncate -s 1M "$tmp/dump/VIDEO_TS/VTS_02_3.VOB"
      truncate -s 1M "$tmp/lower/VIDEO_TS/vts_01_1.vob"          # the same disc copied off another system
      truncate -s 1M "$tmp/lower/VIDEO_TS/vts_02_1.vob"
      cat >"$tmp/bin/lsdvd" <<'FAKE'
#!/usr/bin/env bash
# Stands in for lsdvd, in the shape /usr/bin/lsdvd writes: one line per title with its VTS, then an
# indented line per stream ("Audio: 2, Language: da - Danish, Format: AC-3, Channels: 6, …, Stream id:
# 0x81"). This is the incident's disc: English first, the Danish dub second, a Norwegian commentary third
# and the Danish subtitle second. FAKE_LSDVD_STYLE=perstream writes the other listing shape. FAKE_LSDVD_NODA=1
# takes the Danish tracks off the disc, FAKE_LSDVD_NOID=1 leaves the Stream id: fields out altogether.
# A -c call (the chapter listing) is recorded and answers nothing: the chapters come with the title, so the
# run must not need it. Its listing is the standard output; what it says about the drive it could not
# find goes on the error stream, which is not the table and never reaches the parser.
printf 'lsdvd %s\n' "$*" >>"${FAKE_LSDVD_LOG:-/dev/null}"
{ printf 'libdvdnav: Using dvdnav version 6.3.5\n'; printf 'libdvdread: Can%s open file for reading (VIDEO_TS.IFO)\n' "'t"; } >&2
if [[ "${1:-}" == "-c" ]]; then exit 0; fi
# FAKE_LSDVD_WARN=1 adds an error-stream line shaped exactly like a title of its own. A run that read the
# error stream as the table would take that longer title for the film, so it is the test of which stream is
# the answer.
if [[ "${FAKE_LSDVD_WARN:-}" == "1" ]]; then
  printf 'libdvdread: No matching device for %s\n' "$*" >&2
  printf 'Title: 07, Length: 03:00:00.000 \tVTS: 07, TTN: 01, Chapters: 01, Cells: 01, Audio streams: 00, Subpictures: 00\n' >&2
fi
noda=0; [[ "${FAKE_LSDVD_NODA:-}" == "1" ]] && noda=1
# Some lsdvd builds print no "Stream id:" at all, leaving the tracks named by language only.
idsuf() { [[ "${FAKE_LSDVD_NOID:-}" == "1" ]] || printf ', Stream id: %s' "$1"; }
printf 'Disc Title: MONSTER_HOUSE\n'
printf 'Title: 01, Length: 00:02:11.000 \tVTS: 01, TTN: 01, Chapters: 02, Cells: 02, Audio streams: 01, Subpictures: 01\n'
printf 'Title: 02, Length: 02:26:07.140 \tVTS: 02, TTN: 01, Chapters: 22, Cells: 22, Audio streams: %02d, Subpictures: %02d\n' "$((3 - noda))" "$((2 - noda))"
if [[ "${FAKE_LSDVD_STYLE:-plain}" == "perstream" ]]; then
  printf 'Audio info for title 2, stream 0\n'
  printf '\tID: 0x80, Language: en - English, Format: AC-3, Channels: 6\n'
  printf 'Subpicture info for title 2, stream 0\n'
  printf '\tID: 0x20, Language: en - English\n'
  if (( ! noda )); then
    printf 'Audio info for title 2, stream 1\n'
    printf '\tID: 0x81, Language: da - Danish, Format: AC-3, Channels: 6\n'
    printf 'Subpicture info for title 2, stream 1\n'
    printf '\tID: 0x21, Language: da - Danish\n'
  fi
  printf 'Audio info for title 2, stream 2\n'
  printf '\tID: 0x82, Language: no - Norwegian, Format: AC-3, Channels: 2\n'
else
  printf '\tAudio: 1, Language: en - English, Format: AC-3, Frequency: 48000, Quantization: 16, Channels: 6, AP: 0, Content: NORMAL%s\n' "$(idsuf 0x80)"
  printf '\tSubtitle: 01, Language: en - English%s\n' "$(idsuf 0x20)"
  if (( ! noda )); then
    printf '\tAudio: 2, Language: da - Danish, Format: AC-3, Frequency: 48000, Quantization: 16, Channels: 6, AP: 0, Content: NORMAL%s\n' "$(idsuf 0x81)"
    printf '\tSubtitle: 02, Language: da - Danish%s\n' "$(idsuf 0x21)"
  fi
  printf '\tAudio: 3, Language: no - Norwegian, Format: AC-3, Frequency: 48000, Quantization: 16, Channels: 2, AP: 0, Content: COMMENTARY%s\n' "$(idsuf 0x82)"
fi
# FAKE_LSDVD_FAIL=1: the table is reported whole and the run still ends on a failing status, which is what a
# real lsdvd does when it read the folder but could not open the device behind it. The answer came through,
# so the film is still picked; the tool failed, so its words are shown.
if [[ "${FAKE_LSDVD_FAIL:-}" == "1" ]]; then
  printf 'libdvdread: No matching device found\n' >&2
  exit 3
fi
FAKE
      chmod +x "$tmp/bin/lsdvd"

      # What ffmpeg's own probe of title 2 answers for this disc: the tracks with their indexes and stream
      # ids, and the title's length. The indexes here are deliberately NOT the table's order — 0x81 is
      # stream 2 — so a build that mapped by position instead of by id would show it.
      cat >"$tmp/probe2.json" <<'JSON'
{"programs":[],"streams":[
 {"index":0,"codec_name":"mpeg2video","codec_type":"video","id":"0xe0"},
 {"index":1,"codec_name":"ac3","codec_type":"audio","channels":6,"id":"0x80","tags":{"language":"eng"}},
 {"index":2,"codec_name":"ac3","codec_type":"audio","channels":6,"id":"0x81","tags":{"language":"dan"}},
 {"index":3,"codec_name":"ac3","codec_type":"audio","channels":2,"id":"0x82","tags":{"language":"nor"}},
 {"index":4,"codec_name":"dvd_subtitle","codec_type":"subtitle","id":"0x20","tags":{"language":"eng"}},
 {"index":5,"codec_name":"dvd_subtitle","codec_type":"subtitle","id":"0x21","tags":{"language":"dan"}}],
 "format":{"duration":"8767.008000"}}
JSON
      # The same title read badly: the Danish stream comes back with no channels, which is not a found track.
      sed 's|"channels":6,"id":"0x81"|"channels":0,"id":"0x81"|' "$tmp/probe2.json" >"$tmp/probe2-zeroch.json"
      # The same title read badly, with the sharper trap: the Danish id comes back with no channels *and*
      # another stream carries the dan tag. An answer that fell through to the tag would map a stream nobody
      # asked for — and with --audio-stream the listening that might have noticed is off by design.
      sed -e 's|"channels":6,"id":"0x81"|"channels":0,"id":"0x81"|' -e 's|"language":"nor"|"language":"dan"|' \
        "$tmp/probe2.json" >"$tmp/probe2-tagged.json"
      [[ "$(grep -c '"channels":0,"id":"0x81"' "$tmp/probe2-tagged.json")" == "1" ]] || echo "  note: the tagged-substitute probe fixture did not build"
      # The same title with that id gone from its rows altogether — the demuxer numbered the streams
      # differently from the disc's table, which is the mismatch this whole change was written for. The dan
      # tag is still on a stream; the id the table (and --audio-stream) names is on none of them.
      sed 's|"id":"0x81"|"id":"0x85"|' "$tmp/probe2.json" >"$tmp/probe2-noid.json"
      [[ "$(grep -c '"id":"0x85"' "$tmp/probe2-noid.json")" == "1" && "$(grep -c '"id":"0x81"' "$tmp/probe2-noid.json")" == "0" ]] || \
        echo "  note: the shifted-id probe fixture did not build"


      # The film a correct build of that title leaves behind: the dub first, the original behind it, both
      # subtitle tracks as text, and each track tagged with the three-letter code an MKV carries.
      printf '1\n00:00:01,000 --> 00:00:02,000\nHello there\n' >"$tmp/en.srt"
      local -a disc_film_cmds=( "$FFMPEG" -y -v error
        -f lavfi -i "testsrc=size=64x64:rate=5:duration=6" -f lavfi -i "$a51" -f lavfi -i "$a20"
        -i "$tmp/da.srt" -i "$tmp/en.srt"
        -map 0:v -map 1:a -map 2:a -map 3:s -map 4:s -c:v libx264 -pix_fmt yuv420p -c:a ac3 -c:s srt
        -metadata:s:a:0 language=dan -metadata:s:a:1 language=eng
        -metadata:s:s:0 language=dan -metadata:s:s:1 language=eng
        -disposition:a:0 default -disposition:s:0 default "$tmp/disc-film.mkv" )
      "${disc_film_cmds[@]}" 2>/dev/null || true

      local -a denv=( HOME="$tmp/home" TMPDIR="$tmp" PATH="$tmp/bin:$PATH"
        FILM_DIR="$tmp/out" DANSK_FILM_DIR="$tmp/out" DVD_LOG=off
        FFPROBE="$tmp/bin/ffprobe" FFMPEG="$tmp/bin/ffmpeg" WHISPER_BIN="$tmp/bin/whisper-gpu"
        LSDVD="$tmp/bin/lsdvd" JQ="$JQ" )
      local d1="" d1b="" d1c="" d2="" d3="" d4="" d5="" d6="" d7="" d8="" d8b="" d8c="" d9="" d9b="" d10="" d10b="" d11="" d11b="" d11c="" d12="" d13="" d13log="" d14="" d15="" d16="" d17="" d18="" d19="" d20="" d21="" d22="" d23="" d24="" d25="" d26="" d27="" d28="" d29="" d30="" d31="" d32="" d33="" d34="" d35="" d36="" d39="" d40="" d41="" d42="" d43="" d44="" d45="" d46="" d47="" drc
      local tiny rvar

      : >"$tmp/build.log"; : >"$tmp/lsdvd.log"
      drc=0; cap_run d1 env "${denv[@]}" FAKE_BUILD_LOG="$tmp/build.log" FAKE_LSDVD_LOG="$tmp/lsdvd.log" \
              FAKE_DVD_JSON="$tmp/probe2.json" bash "$me" --dry-run --no-index --category dansk \
              --title "Monster House" --year 2006 "$tmp/dump"  || drc=$?
      assert_eq "$drc" "0" "a dump folder is read from its own table"
      assert_has "$d1" "feature:     title 2 (02:26:07.140) - the longest title in the table" "the longest title of the table is the feature"
      assert_has "$d1" "wanted:      da -> table id 0x81" "the Danish dub is the one the table names, by its stream id"
      assert_has "$d1" "audio da (wanted) -> stream 2 (id 0x81, dan, 6 channel(s), by stream id)" "and the title's own probe answers that id with a stream index"
      assert_has "$d1" "audio en (original) -> stream 1 (id 0x80, eng, 6 channel(s), by stream id)" "the original track is printed as the original, in its own language"
      assert_has "$d1" "subs  da (wanted) -> stream 5 (id 0x21, dan, by stream id)" "the Danish subtitle by its id too"
      assert_has "$d1" "subs  en (original) -> stream 4 (id 0x20, eng, by stream id)" "and the subtitle behind it as the original"
      assert_has "$d1" "original:    en -> table id 0x80" "the table's first audio of the title is the original"
      assert_has "$d1" "-f dvdvideo -title 2 -i $tmp/dump" "the film is built from the dump folder through ffmpeg's own dvdvideo input"
      assert_has "$d1" "-map 0:v:0 -map 0:2 -map 0:1 -map 0:5 -map 0:4" "the tracks are mapped by the index of their id, the dub first"
      assert_has "$d1" "-map_chapters 0" "the chapters come along with the title"
      assert_has "$d1" "-metadata:s:a:0 language=dan" "each track is tagged with the three-letter code an MKV carries"
      assert_has "$d1" "-disposition:a:0 default" "the dub is the track a player starts on"
      assert_has "$d1" "-disposition:a:1 0" "and the original is named the way ffmpeg reads an audio disposition"
      assert_has "$d1" "-disposition:s:0 default" "the subtitle the player loads at once, named the same way"
      assert_has "$d1" "stored:      $tmp/out/Monster House (2006).mkv" "the run says where the film will stand, before building it"
      assert_has "$d1" "would move: $tmp/out/.dvd-import-build/film.mkv -> $tmp/out/Monster House (2006).mkv" \
        "and that it is moved into place from the hidden folder beside it"
      assert_has "$d1" "876s 3068s 5260s 7451s" "the checks will listen at four points spread over the film"
      assert_eq "$(grep -cE 'cvlc|mkvmerge|VTS_02_1.VOB' <<<"$d1")" "0" "no player pass, no part list, nothing appended by hand"
      assert_eq "$(grep -cE 'VTS_[0-9]+_[0-9]+\.[Vv][Oo][Bb]' <<<"$d1")" "0" \
        "and no part of the dump is named to the builder, the menu VTS or another title's included"
      assert_eq "$(grep -c 'lsdvd -c' "$tmp/lsdvd.log" || true)" "0" "and no chapter listing is needed from lsdvd"
      assert_eq "$(wc -l <"$tmp/build.log")" "0" "a dry run runs no build tool"
      assert_eq "$(find "$tmp/out" -type f | wc -l)" "0" "and files no film"

      drc=0; cap_run d1b env "${denv[@]}" FAKE_LSDVD_STYLE=perstream FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --title "Per Stream" --year 2006 "$tmp/dump"  || drc=$?
      assert_has "$d1b" "wanted:      da -> table id 0x81" "a listing that writes one stream per header gives the same choice"
      assert_has "$d1b" "-map 0:v:0 -map 0:2 -map 0:1 -map 0:5 -map 0:4" "including which streams of the title are mapped"

      # A listing that prints no Stream id: at all — which is what some lsdvd builds do. Counting the
      # tracks up from 0x80 would here invent the id 0x81 and print it as if it came off the disc.
      drc=0; cap_run d1c env "${denv[@]}" FAKE_LSDVD_NOID=1 FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --title "No Ids" "$tmp/dump"  || drc=$?
      assert_eq "$drc" "0" "a table that names no stream id still builds"
      assert_has "$d1c" "wanted:      da -> the table names no id, the probe tag decides" \
        "and the run says the id was never read off the disc"
      assert_has "$d1c" "audio da (wanted) -> stream 2 (id 0x81, dan, 6 channel(s), by language tag)" \
        "the track it maps is the one the probe of the title tags dan"
      assert_eq "$(grep -c 'table id 0x81' <<<"$d1c")" "0" "no id is invented from the track's place in the listing"

      # The pairing the last round lost: a table that names no stream id at all, asked for one of its rows by
      # ordinal — the only form such a disc can be given, and the one want_id_arg recommends. No id was named,
      # so there is no id for the title to be missing: the row the ordinal counted to is mapped as it was
      # before that guard existed, and the answer says the tag is what chose it.
      : >"$tmp/build-ord.log"
      drc=0; cap_run d43 env "${denv[@]}" FAKE_LSDVD_NOID=1 FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_BUILD_LOG="$tmp/build-ord.log" bash "$me" --dry-run --no-index --category dansk \
              --audio-stream 1 --title "Ordinal No Ids" --year 2006 "$tmp/dump"  || drc=$?
      assert_eq "$drc" "0" "--audio-stream <ordinal> is not refused on a table that names no ids"
      assert_has "$d43" "audio: --audio-stream 1 names id - (ordinal 1)" \
        "the ordinal is read off the table, and no id is claimed for a listing that printed none"
      assert_has "$d43" "audio da (wanted) -> stream 2 (id 0x81, dan, 6 channel(s), by language tag)" \
        "the row it names is the one mapped, by the tag the disc leaves the choice to"
      assert_has "$d43" "-map 0:v:0 -map 0:2 -map 0:1 -map 0:5 -map 0:4" "and that stream is what the build maps first"
      assert_eq "$(wc -l <"$tmp/build-ord.log")" "0" "and a dry run of it builds nothing"

      # The same disc, an ordinal the table has no row for: that is refused, and the refusal says what the
      # option can be given for this disc, which for a listing of no ids is an ordinal and never an id.
      drc=0; cap_run d44 env "${denv[@]}" FAKE_LSDVD_NOID=1 FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --audio-stream 9 \
              --title "Ordinal Past The End" --year 2006 "$tmp/dump"  || drc=$?
      assert_eq "$drc" "1" "an ordinal past the last row of the table is refused"
      assert_has "$d44" "--audio-stream 9 is no stream of title 2" "and the refusal says the row is not there"
      assert_has "$d44" "ordinal 1  id -  da" "and lists the ordinals this disc can be given"
      assert_eq "$(grep -c 'id 0x8' <<<"$d44")" "0" "with no id invented for a table that named none"

      drc=0; cap_run d7 env "${denv[@]}" FAKE_LSDVD_NODA=1 FAKE_DVD_JSON="$tmp/probe2.json" bash "$me" --dry-run \
            --no-index --category dansk --title "English Only" "$tmp/dump"  || drc=$?
      assert_eq "$drc" "1" "a disc whose table names no Danish audio is refused"
      assert_has "$d7" "names no audio in 'da'" "which is said in plain words"
      assert_has "$d7" "ordinal 0  id 0x80" "the table the disc does have is shown"
      assert_has "$d7" "--audio-lang" "and both overrides are named"

      drc=0; cap_run d8c env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe2.json" bash "$me" --dry-run --no-index --category dansk \
            --main-title 02 --title "Zero Padded" "$tmp/dump"  || drc=$?
      assert_eq "$drc" "0" "--main-title 02, the form the table prints, names the title"
      assert_has "$d8c" "feature:     title 2 (02:26:07.140) - named by --main-title" "and it is the title it names"

      : >"$tmp/build-dry.log"
      drc=0; cap_run d9b env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG="$tmp/build-dry.log" \
            bash "$me" --dry-run-audio --no-index --category dansk --title "Lower Case" "$tmp/lower"  || drc=$?
      assert_eq "$drc" "0" "a dump whose files are lower case is read from its table"
      assert_has "$d9b" "wanted:      da -> table id 0x81" "with the same choice, and no part-list remedy that cannot help"
      assert_has "$d9b" "nothing was built, written or indexed" "--dry-run-audio prints the table and stops there"
      assert_eq "$(wc -l <"$tmp/build-dry.log")" "0" "and runs no build tool on the way"

      drc=0; cap_run d10b env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe2-zeroch.json" bash "$me" --dry-run --no-index \
            --category dansk --title "No Channels" "$tmp/dump"  || drc=$?
      assert_eq "$drc" "1" "a Danish stream that probes with 0 channels is not accepted as found"
      assert_has "$d10b" "no such stream" "the run says the id the table names has no track behind it"
      assert_has "$d10b" "0 channel(s)" "and shows what the title's probe really read"
      assert_has "$d10b" "--audio-stream" "with the option that answers it"

      drc=0; cap_run d11c env "${denv[@]}" FAKE_NO_DVDVIDEO=1 FAKE_DVD_JSON="$tmp/probe2.json" bash "$me" --dry-run \
            --no-index --category dansk --title "No Input" "$tmp/dump"  || drc=$?
      assert_eq "$drc" "1" "a host whose ffmpeg reads no dvdvideo is refused"
      assert_has "$d11c" "no dvdvideo input" "and it says so plainly"
      assert_has "$d11c" "-demuxers" "naming the list that proves it"
      assert_eq "$(grep -c 'lsdvd -a' <<<"$d11c")" "0" "and nothing else is tried in its place"

      # The check reads the whole list before it searches it: ffmpeg 8 prints several hundred demuxers, and
      # a search that stops at its first match leaves ffmpeg writing into a closed pipe, which this script's
      # pipefail would report as "no dvdvideo" — refusing every disc on a host that can build them.
      drc=0; cap_run d14 env "${denv[@]}" FAKE_DEMUX_PAD=20000 FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
             bash "$me" --dry-run --no-index --category dansk --title "Long List" "$tmp/dump"  || drc=$?
      assert_eq "$drc" "0" "a host with a long demuxer list is not mistaken for one without dvdvideo"

      if [[ -f "$tmp/disc-film.mkv" ]]; then
        : >"$tmp/build2.log"; : >"$tmp/tools2.log"
        drc=0; cap_run d2 env "${denv[@]}" FAKE_BUILD_LOG="$tmp/build2.log" FAKE_TOOL_LOG="$tmp/tools2.log" \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 \
              FAKE_WAV="$tmp/sample.wav" FAKE_WHISPER_POINTS="da:en da:en da:en da:en" \
              bash "$me" --no-index --category dansk --title "Monster House" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "the film the table describes is built and passes its checks"
        assert_has "$d2" "audio: the film speaks da at 4 of 4 points, which is what the table said for audio 0x81" \
          "listening to the built film agrees with the table"
        assert_has "$d2" 'heard "sample text da"' "and the words that were heard are said, at every point"
        assert_has "$d2" "stream 1 was heard as en at 4 of 4 points" "every kept stream is listened to, the original too"
        assert_eq "$(grep -c '^ss=0 ' "$tmp/tools2.log" || true)" "0" "the start of the film is never what it is judged on"
        assert_has "$(cat "$tmp/build2.log")" "-f dvdvideo -title 2 -i $tmp/dump" "one pass over the title built the film"
        assert_has "$(cat "$tmp/build2.log")" "-map_chapters 0" "with the chapters of the title"
        assert_eq "$(cat "$tmp/build2.log" | grep -c ' ')" "1" "once: no second mux, no re-dump"
        assert_eq "$("$real_ffprobe" -v error -select_streams a:0 -show_entries stream_tags=language -of csv=p=0 \
          "$tmp/out/Monster House (2006).mkv")" "dan" "the film stands where the run said it would, with the dub first"
        assert_eq "$("$real_ffprobe" -v error -select_streams s:0 -show_entries stream=codec_name -of csv=p=0 \
          "$tmp/out/Monster House (2006).mkv")" "subrip" "and its subtitle is a text track"
        assert_eq "$(find "$tmp/out" -maxdepth 1 -name '.dvd-import-build*' | wc -l)" "0" "the hidden build folder is gone with the run"

        drc=0; cap_run d3 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 FAKE_WAV="$tmp/sample.wav" \
              FAKE_WHISPER_POINTS="en:en en:en en:en en:en" \
              bash "$me" --no-index --category dansk --title "Wrong House" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a film that speaks something else than the table promised is refused"
        assert_has "$d3" "disagrees with the disc's table" "and the refusal says what disagrees"
        assert_has "$d3" "the table:  audio 0x81" "the table's claim, printed"
        assert_has "$d3" "stream 0 was heard 4 times at 4 of 4 points, most of them \"en\"" "and what the ears made of it, point by point"
        assert_has "$d3" "point 876 en sample text en" "the words heard at each of those points"
        assert_has "$d3" "--audio-stream 0x81" "with the stream id the disc's table named quoted in the answer"
        assert_eq "$(find "$tmp/out" -name 'Wrong House*' | wc -l)" "0" "the refused film is not filed"

        drc=0; cap_run d4 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 FAKE_WAV="$tmp/sample.wav" \
              FAKE_WHISPER_POINTS="en:en en:en en:en da:en" \
              bash "$me" --no-index --category dansk --title "Mostly English" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "one agreeing point out of four is not enough to call the track the dub"

        # A check that cannot decide keeps the film: no speech where it listened, and an even split.
        drc=0; cap_run d5 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 FAKE_WAV="$tmp/sample.wav" \
              FAKE_WHISPER_POINTS="?:? ?:? ?:? ?:?" \
              bash "$me" --no-index --category dansk --title "Silent Check" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "a listening check that hears nothing does not sink the film"
        assert_has "$d5" "the check could not decide" "it says the check could not decide"
        assert_has "$d5" "no speech heard" "and that it heard no speech"
        assert_has "$d5" "the disc's table is the ground: audio 0x81" "naming the table as the ground the language ships on"
        assert_has "$d5" "audio stream 0 at 876s: no speech heard" "point by point, as it was heard"
        assert_eq "$("$real_ffprobe" -v error -select_streams a:0 -show_entries stream_tags=language -of csv=p=0 \
          "$tmp/out/Silent Check (2006).mkv")" "dan" "and the film is filed"

        drc=0; cap_run d6 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 FAKE_WAV="$tmp/sample.wav" \
              FAKE_WHISPER_POINTS="en:en da:en en:en da:en" \
              bash "$me" --no-index --category dansk --title "Even Split" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "an even split between two languages decides nothing about the film"
        assert_has "$d6" "the check could not decide" "it is said to be undecided, not a disagreement"

        # The film has to be the title: a build that came out short is refused with both numbers.
        drc=0; cap_run d8 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=106 FAKE_WAV="$tmp/sample.wav" \
              bash "$me" --no-index --category dansk --title "Short Film" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a film that did not come out as long as its title is refused"
        assert_has "$d8" "the film runs 106 s but the probe of title 2 says 8767 s" "with both numbers, as measured"
        assert_has "$d8" "--main-title" "and the option that answers it"
        assert_eq "$(find "$tmp/out" -name 'Short Film*' | wc -l)" "0" "it is not filed"
        assert_has "$d8" "nothing was filed: the film this run built goes with the run" "and the answer says where the built film went"
        assert_eq "$(grep -c 'delete' <<<"$d8" || true)" "0" "never sending the operator to delete a folder the run removes"
        assert_eq "$(find "$tmp/out" -maxdepth 1 -name '.dvd-import-build*' | wc -l)" "0" "which really is gone when the run ends"

        # The other direction, which the old rule only warned about: a film longer than the title it was
        # built from read past that title, and that is the same failure to lay one title on one timeline.
        drc=0; cap_run d8b env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
               FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=9100 FAKE_WAV="$tmp/sample.wav" \
               bash "$me" --no-index --category dansk --title "Long Film" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a film that came out longer than its title is refused too"
        assert_has "$d8b" "the film runs 9100 s but the probe of title 2 says 8767 s" "with both numbers again"
        assert_eq "$(find "$tmp/out" -name 'Long Film*' | wc -l)" "0" "and it is not filed either"

        # --audio-stream is the operator's call: the table's claim is not enforced by ear.
        : >"$tmp/tools6.log"
        drc=0; cap_run d9 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG="$tmp/tools6.log" \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 \
              FAKE_WAV="$tmp/sample.wav" \
              bash "$me" --no-index --category dansk --audio-stream 0x81 --title "Named Stream" --year 2006 \
              "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "--audio-stream 0x81 names the track by its id and builds"
        assert_has "$d9" "was named, so the film is not listened to" "and says the film was not listened to"
        assert_eq "$(grep -c '^ss=[0-9]' "$tmp/tools6.log" || true)" "0" "so no sample is taken at all"
        assert_has "$d9" "stream 0 of the film is the one mapped from the title's stream id 0x81, 6 channel(s), found by stream id" \
          "and the answer says which stream was mapped, by what it was found, and that no ear judged it"

        # The same id on a disc whose probe reads it dead, while another stream carries its tag. Answering that
        # by the tag maps a track nobody named, and --audio-stream is exactly the override that turns the
        # listening off — so the run refuses, and says the id it was given.
        : >"$tmp/build-tag.log"; : >"$tmp/tools-tag.log"
        drc=0; cap_run d34 env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe2-tagged.json" FAKE_FILM="$tmp/disc-film.mkv" \
               FAKE_BUILD_LOG="$tmp/build-tag.log" FAKE_TOOL_LOG="$tmp/tools-tag.log" FAKE_DURATION=8767 \
               bash "$me" --no-index --category dansk --audio-stream 0x81 --title "Named Dead Id" --year 2006 \
               "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "--audio-stream 0x81 refuses instead of mapping the stream that happens to carry the tag"
        assert_has "$d34" "no such stream" "and says the id that was named has nothing behind it"
        assert_has "$d34" "id 0x81 is in that list and was read with no channels" "naming the id and what the probe read"
        assert_has "$d34" "nothing is mapped in its place" "and refusing the substitution outright"
        assert_eq "$(grep -c 'by language tag' <<<"$d34" || true)" "0" "no line of this answer credits the language tag"
        assert_eq "$(wc -l <"$tmp/build-tag.log")" "0" "so no film was built"
        assert_eq "$(grep -c ' out=' "$tmp/tools-tag.log" || true)" "0" "and no sample was taken either"
        assert_eq "$(find "$tmp/out" -name 'Named Dead Id*' | wc -l)" "0" "and nothing was filed"

        # The same disc with no override: the table named the id, the probe read it dead, and the tag of a
        # different stream is not that track. The remedy is the listing the probe did answer.
        drc=0; cap_run d35 env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe2-tagged.json" FAKE_BUILD_LOG=/dev/null \
              FAKE_TOOL_LOG=/dev/null FAKE_DURATION=8767 \
              bash "$me" --dry-run --no-index --category dansk --title "Dead Id No Override" "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "the same title without the override is refused too"
        assert_has "$d35" "no such stream" "for the same reason: the id the table named is dead"
        assert_has "$d35" "--audio-stream <0xNN>" "and the remedy offers the ids the title really answers with"
        assert_eq "$(grep -c 'by language tag' <<<"$d35" || true)" "0" "and the answer never credits the tag"

        # The third shape of the same fault: the named id is in no row of the title at all, so the dead-id
        # guard has nothing to catch and the language match answers with a stream nobody named. The refusal
        # is the same one, and it prints the ids the probe really carries.
        : >"$tmp/build-noid.log"; : >"$tmp/tools-noid.log"
        drc=0; cap_run d39 env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe2-noid.json" FAKE_FILM="$tmp/disc-film.mkv" \
               FAKE_BUILD_LOG="$tmp/build-noid.log" FAKE_TOOL_LOG="$tmp/tools-noid.log" FAKE_DURATION=8767 \
               bash "$me" --no-index --category dansk --audio-stream 0x81 --title "Shifted Ids" --year 2006 \
               "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "--audio-stream 0x81 refuses when no stream of the title carries that id"
        assert_has "$d39" "answers no such stream" "and says the id it was named is not one the title answers"
        assert_has "$d39" "stream 2  id 0x85  ac3 audio  6 channel(s)  tag dan" \
          "and prints the rows the probe does carry, id and all"
        # Every id of that probe list is one --audio-stream cannot be given back with: the option is read off the
        # disc's table, and 0x85 is in no row of it. The list the operator can choose from is the table's own.
        assert_has "$d39" "ordinal 1  id 0x81  da  ac-3 6 channel(s)" \
          "so the rows printed as the answer are the disc's table, the id and the ordinal of each of its rows"
        assert_eq "$(grep -c 'name one of the ids above' <<<"$d39" || true)" "0" \
          "and the answer never points at the probe's ids as if the option read them"
        assert_eq "$(grep -c 'by language tag' <<<"$d39" || true)" "0" "no line of this answer credits the language tag"
        assert_eq "$(grep -c 'mapped from the title' <<<"$d39" || true)" "0" "and no stream is ever reported as the one it mapped"
        assert_eq "$(wc -l <"$tmp/build-noid.log")" "0" "so no film was built"
        assert_eq "$(grep -c ' out=' "$tmp/tools-noid.log" || true)" "0" "and no sample was taken either"
        assert_eq "$(find "$tmp/out" -name 'Shifted Ids*' | wc -l)" "0" "and nothing was filed"

        # --sub-file on the dump path adds a second input to the same build. Where it stands in the list is the
        # whole question — an -i written after a -map belongs to nothing and the tool refuses the run — so the
        # order is pinned here as text and asked of the real ffmpeg in the class below.
        printf '1\n00:00:01,000 --> 00:00:02,000\nHej med dig\n' >"$tmp/sup-d36.srt"
        drc=0; cap_run d36 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" \
              bash "$me" --dry-run --no-index --category dansk --title "Supplied Subs" --year 2006 \
              --sub-file "$tmp/sup-d36.srt" "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "a dump built with a subtitle the operator supplied still runs"
        assert_has "$d36" "-i $tmp/dump -i $tmp/sup-d36.srt -map 0:v:0" \
          "both inputs are named before the first output option"
        assert_has "$d36" "-map 1:s:0 -map 0:5 -map 0:4" \
          "the supplied track is mapped ahead of the disc's own two, so it is the film's s:0"
        assert_has "$d36" "-metadata:s:s:0 language=dan" \
          "the supplied track carries the language the run was asked for, and is the one a player loads"
        assert_has "$d36" "-disposition:s:0 default" "it is the default subtitle of the film"
        assert_eq "$(grep -cE 'metadata:s:s:0 title=Danish.*supplied' <<<"$d36" || true)" "1" \
          "and its title says the track was supplied, not taken off the disc"
        assert_has "$d36" "-metadata:s:s:1 language=dan" "the disc's Danish subtitle is kept behind it as s:1"
        assert_has "$d36" "-disposition:s:1 0" "and is not the default track"
        assert_has "$d36" "-disposition:s:2 0" "nor is the original after it"
        assert_has "$d36" "the subtitle track must carry packets" "and the built film is checked for packets in it"

        # Where the film may stand: the owner's rule is the bulk disk, and the disk has to hold it.
        drc=0; cap_run d10 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null DANSK_FILM_DIR="$tmp/home/Videos" \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 \
              bash "$me" --no-index --category dansk --title "System Disk" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a film is not filed on the system disk"
        assert_has "$d10" "stands on the system disk" "which is said before anything is built"
        assert_has "$d10" "bulk disk" "with the root to point at instead"

        # The guard decides by the filesystem a place stands on, not by the folder's name. A root that is
        # nowhere near the home directory but stands on the disk the system lives on is the same refusal:
        # the fake df answers "/"+$HOME+FAKE_DF_SYS as that filesystem, so this is the only way to have a
        # second folder on the system disk where every test folder shares one real disk.
        mkdir -p "$tmp/system-films"
        drc=0; cap_run d26 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_DF_SYS="$tmp/system-films" \
              DANSK_FILM_DIR="$tmp/system-films" FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 \
              bash "$me" --no-index --category dansk --title "Outside Home" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a destination outside the home directory but on the system disk is refused too"
        assert_has "$d26" "stands on the system disk (rootdisk)" "and the refusal names the filesystem it read"
        assert_has "$d26" "DANSK_FILM_DIR" "and the root it wants pointed at the bulk disk"
        assert_eq "$(find "$tmp/system-films" -type f | wc -l)" "0" "and nothing was built there"
        assert_has "$d10" "system disk (rootdisk)" "the home folder is refused for the same read reason"

        # The two remaining reasons a placement refuses are reasons not to *build*. A run that builds nothing
        # is not refused by them: the operator asking what a disc holds gets the answer, with the disk said
        # out loud as the note it is.
        drc=0; cap_run d41 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_DF_SYS="$tmp/system-films" \
              DANSK_FILM_DIR="$tmp/system-films" FAKE_DVD_JSON="$tmp/probe2.json" \
              bash "$me" --dry-run-audio --no-index --category dansk --title "Asked On System" "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "the question is answered even where a film may not be filed"
        assert_has "$d41" "stands on the system disk (rootdisk)" "the disk is said, not silently accepted"
        assert_has "$d41" "wanted:      da -> table id 0x81" "and the disc's own table is what comes back"
        assert_has "$d41" "nothing was built, written or indexed" "with the run saying it wrote nothing"
        assert_eq "$(find "$tmp/system-films" -type f | wc -l)" "0" "and nothing at all was put on that disk"

        drc=0; cap_run d42 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_TOOL_LOG=/dev/null FAKE_DF_FREE=100 \
              FAKE_DVD_JSON="$tmp/probe2.json" \
              bash "$me" --dry-run-audio --no-index --category dansk --title "Asked No Room" "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "a disk too small for the film still answers a question about the disc"
        assert_has "$d42" "would fill the disk" "the room is said as the note it is"
        assert_has "$d42" "audio da (wanted) -> stream 2" "and the table of the title comes back whole"
        assert_eq "$(grep -cE 'delete|remove|rm -' <<<"$d42" || true)" "0" "and the answer offers no removal of anything"

        # The rule is about every film this files, not only the ones built off a dump folder: a single file that
        # has to be muxed is a film of several gigabytes on the host, and the path that used to build it in the
        # scratch folder built it on the disk the system lives on. Where a run writes is read off the tool — the
        # fake ffmpeg records the file every call was told to write — so this is a fact about the command, not
        # about what the script prints.
        if [[ -f "$tmp/partA.mpg" ]]; then
          : >"$tmp/tools-file.log"
          drc=0; cap_run d27 env "${denv[@]}" FAKE_TOOL_LOG="$tmp/tools-file.log" FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --no-index --category dansk --audio-stream 0 --title "Built Beside" --year 2006 \
                 "$tmp/partA.mpg"  || drc=$?
          assert_eq "$drc" "0" "a single file that has to be muxed is imported"
          assert_has "$(cat "$tmp/tools-file.log")" "out=$tmp/out/.dvd-import-build" \
            "and ffmpeg wrote it into the hidden folder beside its place"
          assert_eq "$(grep ' out=' "$tmp/tools-file.log" | grep -vc "out=$tmp/out/\.dvd-import-build" || true)" "0" \
            "no pass of the run wrote a film anywhere else"
          assert_eq "$(grep -c 'feature\.mkv' "$tmp/tools-file.log" || true)" "0" \
            "and the scratch name this path used to build under is gone from its commands"
          assert_eq "$(find "$tmp/out" -maxdepth 1 -name 'Built Beside (2006).mkv' | wc -l)" "1" \
            "and the film stands where the plan said it would"
          assert_eq "$(find "$tmp/out" -maxdepth 1 -name '.dvd-import-build*' | wc -l)" "0" \
            "its build folder taken away with the run"

          drc=0; cap_run d28 env "${denv[@]}" FAKE_TOOL_LOG=/dev/null FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --dry-run --no-index --category dansk --audio-stream 0 --title "Preview Build" --year 2006 \
                 "$tmp/partA.mpg"  || drc=$?
          assert_eq "$drc" "0" "a dry run of a single file answers without building it"
          assert_has "$d28" "would move: $tmp/out/.dvd-import-build/film.mkv -> $tmp/out/Preview Build (2006).mkv" \
            "and names the folder beside the place as the one the film would be moved in from"
          assert_eq "$(find "$tmp/out" -maxdepth 1 -name '.dvd-import-build*' | wc -l)" "0" \
            "touching no folder while it answers"

          mkdir -p "$tmp/system-file"
          : >"$tmp/tools-file2.log"
          drc=0; cap_run d29 env "${denv[@]}" FAKE_DF_SYS="$tmp/system-file" DANSK_FILM_DIR="$tmp/system-file" \
                 FAKE_TOOL_LOG="$tmp/tools-file2.log" FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --no-index --category dansk --audio-stream 0 --title "File On System Disk" --year 2006 \
                 "$tmp/partA.mpg"  || drc=$?
          assert_eq "$drc" "1" "a single file is refused the system disk before its first pass runs"
          assert_has "$d29" "stands on the system disk (rootdisk)" "said the one sentence both paths say for it"
          assert_eq "$(grep -c ' out=' "$tmp/tools-file2.log" || true)" "0" "so no pass wrote a film anywhere"
          assert_eq "$(find "$tmp/system-file" -mindepth 1 | wc -l)" "0" "and nothing at all was put on that disk"

          # A film that is only copied through is a film too: the same refusal, before a byte is copied.
          drc=0; cap_run d32 env "${denv[@]}" FAKE_DF_SYS="$tmp/system-file" DANSK_FILM_DIR="$tmp/system-file" \
                 FAKE_TOOL_LOG=/dev/null FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --no-index --category dansk --title "Copied Through" --year 2006 "$tmp/three.mkv"  || drc=$?
          assert_eq "$drc" "1" "a film that needs no build is refused the system disk before it is copied"
          assert_has "$d32" "stands on the system disk (rootdisk)" "the same sentence, whichever path it comes down"
          assert_eq "$(find "$tmp/system-file" -mindepth 1 | wc -l)" "0" "and nothing was copied there either"

          # Both halves of the rule are read before the build, not after it: the room the film needs against the
          # room the disk has, and a film already on the shelf.
          drc=0; cap_run d30 env "${denv[@]}" FAKE_DF_FREE=100 FAKE_TOOL_LOG=/dev/null FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --no-index --category dansk --audio-stream 0 --title "No Room File" --year 2006 \
                 "$tmp/partA.mpg"  || drc=$?
          assert_eq "$drc" "1" "the room is read for a single file before anything is built"
          assert_has "$d30" "partA.mpg holds" "naming the source the room was measured against"
          assert_has "$d30" "building the film there would fill the disk" "and the rule it was refused by"

          : >"$tmp/out/Already Built (2006).mkv"
          drc=0; cap_run d31 env "${denv[@]}" FAKE_TOOL_LOG=/dev/null FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --no-index --category dansk --audio-stream 0 --title "Already Built" --year 2006 \
                 "$tmp/partA.mpg"  || drc=$?
          assert_eq "$drc" "1" "a single file is not built at all when its film is already filed"
          assert_has "$d31" "the film is already filed" "and the run says so before the first pass"
          assert_eq "$(grep -cE 'delete|remove|rm -' <<<"$d31" || true)" "0" \
            "and its remedy never offers to clear away the film that is already filed"
          assert_eq "$(wc -c <"$tmp/out/Already Built (2006).mkv")" "0" "leaving the filed film exactly as it was"

          # The same shelf, asked a question instead of told to file: a film already on it says nothing about
          # which stream of a file is which, so the run answers it and writes nothing.
          : >"$tmp/out/Already Asked (2006).mkv"; : >"$tmp/tools-ask.log"
          drc=0; cap_run d40 env "${denv[@]}" FAKE_TOOL_LOG="$tmp/tools-ask.log" FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                 bash "$me" --dry-run-audio --no-index --category dansk --audio-stream 0 \
                 --title "Already Asked" --year 2006 "$tmp/partA.mpg"  || drc=$?
          assert_eq "$drc" "0" "a read-only question about a file is not refused because its film is filed"
          assert_has "$d40" "audio streams in partA.mpg" "it answers with the stream table it promised"
          assert_has "$d40" "the film is already filed: $tmp/out/Already Asked (2006).mkv" \
            "and says what stands there, as the note it is"
          assert_has "$d40" "nothing was written, muxed or indexed" "and nothing was touched by the asking"
          assert_eq "$(grep -c ' out=' "$tmp/tools-ask.log" || true)" "0" "no pass of the tool was run for it"
          assert_eq "$(wc -c <"$tmp/out/Already Asked (2006).mkv")" "0" "the filed film stands exactly as it stood"
          assert_eq "$(grep -cE 'delete|remove|rm -' <<<"$d40" || true)" "0" \
            "and no answer of this run offers to delete it"
        else
          echo "  skip: ffmpeg could not build the single-file fixture"
        fi

        # The same length, the same rule, a different container: --sub-file makes an .mkv a film that has to be
        # built, and a file whose duration element was never written — a download cut short, the ordinary way —
        # reads no length. What sits at second 0 is a logo, not the language of the film.
        : >"$tmp/tools-file3.log"
        drc=0; cap_run d33 env "${denv[@]}" FAKE_DURATION=none FAKE_TOOL_LOG="$tmp/tools-file3.log" FAKE_BUILD_LOG=/dev/null \
               bash "$me" --no-index --category dansk --title "Truncated" --year 2006 \
               --sub-file "$tmp/da.srt" "$tmp/three.mkv"  || drc=$?
        assert_eq "$drc" "1" "an .mkv with no length to measure is refused, not listened to from its first seconds"
        assert_has "$d33" "the length of three.mkv cannot be read" "and the refusal says what it could not read"
        assert_has "$d33" "usually one that stopped early" "and the shape of file that answers like this"
        assert_eq "$(grep -c '^ss=' "$tmp/tools-file3.log" || true)" "0" "so no sample of it was taken at all"
        assert_eq "$(grep -c ' out=' "$tmp/tools-file3.log" || true)" "0" "and no film was built from it"
        assert_eq "$(find "$tmp/out" -name 'Truncated*' | wc -l)" "0" "and nothing was filed"

        # The repository is public, so no folder of any one machine is written into it: a category's root comes
        # from its setting, and the script's own help and defaults name no home, no mount and no disk.
        for rvar in film dansk series anime; do
          assert_eq "$(unset FILM_DIR DANSK_FILM_DIR TV_SERIES_DIR ANIME_DIR; category_root "$rvar")" "" \
            "with its setting unset the $rvar category has no root of any machine to fall back on"
        done
        # With neither the setting nor the library's configuration, the run refuses before it reads a disc, and
        # names the setting it wants — the message is the fix, for whoever's machine this is run on next.
        : >"$tmp/build-noroot.log"
        drc=0; cap_run d23 env "${denv[@]}" FILM_DIR= FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG="$tmp/build-noroot.log" \
              bash "$me" --no-index --category film --title "No Root" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "2" "a run with no root set anywhere for its category is refused"
        assert_has "$d23" "no root for category 'film'" "and the refusal says what is missing"
        assert_has "$d23" "FILM_DIR" "naming the setting to set"
        assert_has "$d23" ".config/lucina-media/env" "and the library's own configuration it is read from otherwise"
        assert_eq "$(wc -l <"$tmp/build-noroot.log")" "0" "and the refusal comes before a single frame is built"
        drc=0; cap_run d24 env "${denv[@]}" TV_SERIES_DIR= FAKE_DVD_JSON="$tmp/probe2.json" \
              bash "$me" --dry-run --no-index --category series --title "No Shelf" --year 2006 "$tmp/dump"  || drc=$?
        assert_has "$d24" "TV_SERIES_DIR" "and the setting named is that category's own, not one fixed string"
        # The library's configuration is the other way a root arrives, and it is still the one that wins: what
        # it sets is the folder the film is filed under, whatever the empty setting in the environment said.
        mkdir -p "$tmp/home/.config/lucina-media" "$tmp/out-config"
        printf 'export DANSK_FILM_DIR=%q\n' "$tmp/out-config" >"$tmp/home/.config/lucina-media/env"
        drc=0; cap_run d25 env "${denv[@]}" DANSK_FILM_DIR= FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --title "From The Config" --year 2006 \
              "$tmp/dump"  || drc=$?
        rm -f "$tmp/home/.config/lucina-media/env"
        assert_eq "$drc" "0" "a root set in the library's configuration is enough, with the setting empty"
        assert_has "$d25" "stored:      $tmp/out-config/From The Config (2006).mkv" "and it is the folder the film is filed under"

        mkdir -p "$tmp/bigdump/VIDEO_TS"
        dd if=/dev/zero of="$tmp/bigdump/VIDEO_TS/VTS_02_1.VOB" bs=1M count=2 status=none 2>/dev/null ||
          truncate -s 2M "$tmp/bigdump/VIDEO_TS/VTS_02_1.VOB"
        drc=0; cap_run d11 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_DF_FREE=100 FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 \
              bash "$me" --no-index --category dansk --title "No Room" --year 2006 "$tmp/bigdump"  || drc=$?
        assert_eq "$drc" "1" "a destination without room for the film is refused"
        # The same disk with room to spare: what is read has to be df's Available column. The field before
        # the mount point is the capacity *percentage*, and a disk with 1 GiB free reads as "0" that way.
        drc=0; cap_run d11b env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_DF_FREE=1048576 FAKE_DVD_JSON="$tmp/probe2.json" \
                 bash "$me" --dry-run --no-index --category dansk --title "Roomy Disk" --year 2006 \
                 "$tmp/bigdump"  || drc=$?
        assert_has "$d11b" "room:        2.0MiB of dump, 1.0GiB free on" \
          "the room measured is the space free on the filesystem, not a percentage"
        assert_has "$d11" "has only" "it says what is free there and what the dump holds"
        assert_has "$d11" "bigger disk" "and names the root to change"
        assert_eq "$(find "$tmp/out" -name 'No Room*' | wc -l)" "0" "nothing was built into place"

        # The dump's size is the bytes its files hold: one figure on every filesystem. A count of occupied
        # blocks is another figure per filesystem — the host read this same 2 MiB fixture as 2.1 MiB — and
        # it is the bytes that answer whether a disk has room for the film. Small files make the two
        # answers disagree loudly: eight of 512 bytes are 4 KiB, and no block count says that.
        mkdir -p "$tmp/tinydump/VIDEO_TS"
        for tiny in 1 2 3 4 5 6 7 8; do head -c 512 /dev/zero >"$tmp/tinydump/VIDEO_TS/VTS_02_$tiny.VOB"; done
        assert_eq "$(need_kb "$tmp/tinydump/VIDEO_TS")" "4" "eight files of 512 bytes are 4 KiB of dump"
        drc=0; cap_run d19 env "${denv[@]}" FAKE_BUILD_LOG=/dev/null FAKE_DF_FREE=20 FAKE_DVD_JSON="$tmp/probe2.json" \
              bash "$me" --dry-run --no-index --category dansk --title "Byte Sized" --year 2006 \
              "$tmp/tinydump"  || drc=$?
        assert_eq "$drc" "0" "and 20 KiB free is room for it, which a block count of the same dump denies"
        assert_has "$d19" "room:        4.0KiB of dump, 20KiB free on" "said as the bytes it measured"

        # A length the probe will not answer is a figure the run is missing, and it has to be said out
        # loud: every caller of this carries on with an empty string, so silence there is a film measured
        # against nothing at all.
        FAKE_DURATION=none FFPROBE="$tmp/bin/ffprobe" cap_run durtxt media_duration "$tmp/dump/VIDEO_TS/VTS_02_1.VOB"
        assert_has "$durtxt" "ffprobe gave no length for" \
          "the message names the read that failed and the file it was asked about"
        assert_has "$durtxt" "(nothing on its standard output)" \
          "and says plainly that the answer was an empty one"

        # What a tool says about itself is never its answer, and it is not the terminal's either. A probe that
        # comes back with its own words and no JSON is refused by name, with the lines that came back shown and
        # the words the tool wrote with them, so the next person reads a cause rather than "parse error at
        # line 1, column 10".
        cat >"$tmp/probe-junk.out" <<'TXT'
[dvdvideo @ 0x5dcdd794d2c0] libdvdnav: Couldn't find device name.
[dvdvideo @ 0x5dcdd794d2c0] libdvdnav: Can't read name block. Probably not a DVD-ROM device.
TXT
        drc=0; cap_run d16 env "${denv[@]}" FAKE_DVD_JSON="$tmp/probe-junk.out" bash "$me" --dry-run --no-index \
              --category dansk --title "Junk Answer" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a probe that answers with its own words is refused"
        assert_has "$d16" "ffprobe gave no JSON for title 2" "the message names the command it was reading"
        assert_has "$d16" "| [dvdvideo @ " "and shows the text that stood where the JSON should be"
        assert_has "$d16" "what ffprobe wrote on its error stream, kept aside for this run and shown here because it failed" "and shows its own words, because this tool failed"
        assert_has "$d16" "] libdvdnav: Couldn't find device name." "the words themselves, not only the promise of them"
        assert_eq "$(grep -c 'jq: parse error' <<<"$d16" || true)" "0" "and no parse error is left as the whole reason"

        # A warning shaped exactly like a title of the disc is the sharper case: read as the table it would
        # pick another film, and the run would never say so.
        drc=0; cap_run d17 env "${denv[@]}" FAKE_LSDVD_WARN=1 FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --title "Warned Disc" --year 2006 \
              "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "what lsdvd says about the drive is not one of its titles"
        assert_has "$d17" "feature:     title 2 (02:26:07.140)" "the film is still the title its listing names"
        assert_eq "$(grep -c 'title 7 (' <<<"$d17" || true)" "0" "so the longer warning never becomes the feature"
        # A tool that answered is not quoted at the operator. The words go where the run keeps them — the log
        # of a run that has one (d13), the copy aside of a dry run that has none, shown by d16 — and a run
        # where nothing failed prints none of them. An owner reading a dry run of a fine disc was made to
        # read "Couldn't find device name" as news about the disc.
        assert_eq "$(grep -cE 'libdvdread|libdvdnav' <<<"$d17" || true)" "0" \
          "and a dry run whose tools answered prints none of their own words"

        # The other half of the same rule: a tool that came back failed has its words shown, because that is
        # the run's reason. Here it is lsdvd that fails, with the table still on its standard output.
        drc=0; cap_run d20 env "${denv[@]}" FAKE_LSDVD_FAIL=1 FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --title "Failing Reader" --year 2006 \
              "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "a tool that answered is not treated as a failed read"
        assert_has "$d20" "exited 3" "the run says the status lsdvd left behind"
        assert_has "$d20" "shown here because it failed" "and shows that tool's own words, because it failed"
        assert_has "$d20" "> libdvdread: No matching device found" "the words themselves, not the promise of them"
        assert_has "$d20" "feature:     title 2" "and the film is still the title the table named"

        # The name a dump folder is filed under when --title was never passed. A run of this on the host's
        # real dump printed an empty film name and a destination ending in the scratch file's own name, which
        # is the same failure as filing a film under "feature.mkv": the folder is asked, and a folder that
        # answers with nothing is refused instead.
        cp -r "$tmp/dump" "$tmp/The.Matrix.1999.1080p.BluRay"
        mkdir -p "$tmp/out-named" "$tmp/out-nameless"
        drc=0; cap_run d21 env "${denv[@]}" FILM_DIR="$tmp/out-named" DANSK_FILM_DIR="$tmp/out-named" \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run-audio --no-index --category dansk "$tmp/The.Matrix.1999.1080p.BluRay"  || drc=$?
        assert_eq "$drc" "0" "an answer-only run of a named dump folder needs no --title"
        assert_has "$d21" "film:        The Matrix" "the film is named from the folder's own name, cleaned"
        assert_has "$d21" "stored:      $tmp/out-named/The Matrix.mkv" "and that name is the place it says it would stand in"

        mkdir -p "$tmp/1080p"
        cp -r "$tmp/dump/VIDEO_TS" "$tmp/1080p/VIDEO_TS"
        drc=0; cap_run d22 env "${denv[@]}" FILM_DIR="$tmp/out-nameless" DANSK_FILM_DIR="$tmp/out-nameless" \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk "$tmp/1080p"  || drc=$?
        assert_eq "$drc" "1" "a folder whose name cleans to nothing gives no film, and a run that files stops there"
        assert_has "$d22" "gives no film name to file this film under" "and says what is missing in plain words"
        assert_has "$d22" 're-run with --title "NAME"' "and names the option that answers it"
        assert_eq "$(grep -c 'feature.mkv' <<<"$d22" || true)" "0" "the scratch name never stands where the film was asked for"
        assert_eq "$(find "$tmp/out-nameless" -type f | wc -l)" "0" "and no film was filed under any name"

        # The same source, the question that files nothing. Naming a film is what a run needs a name for, and
        # a run that writes nothing has no film to name: the empty reading is a note about the folder's name,
        # never a reason to leave the disc's table unread.
        drc=0; cap_run d45 env "${denv[@]}" FILM_DIR="$tmp/out-nameless" DANSK_FILM_DIR="$tmp/out-nameless" \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run-audio --no-index --category dansk "$tmp/1080p"  || drc=$?
        assert_eq "$drc" "0" "the read-only question about a folder with no name in it is answered, not refused"
        assert_has "$d45" "feature:     title 2 (02:26:07.140)" "the dump's own table is printed as it is for any disc"
        assert_has "$d45" "wanted:      da ->" "with the sound that table names for the wanted language"
        assert_has "$d45" "gives no film name to file this film under" "the reading that came out empty is said as a note"
        assert_has "$d45" "the place is left unnamed" "and the answer is said not to depend on a shelf"
        assert_has "$d45" "film:        (none:" "the film is named as unnamed, not by the folder it was copied into"
        assert_has "$d45" "stored:      none:" "and so is the place it would have stood in"
        assert_has "$d45" "nothing was built, written or indexed" "and the run closes on what it left undone"
        assert_eq "$(find "$tmp/out-nameless" -type f | wc -l)" "0" "and nothing came of it on disk"

        # The same, over a single file: the file path reaches the naming and the place from the other side, and
        # the review's own input was a source whose name says nothing.
        if [[ -f "$tmp/partA.mpg" ]]; then
          cp "$tmp/partA.mpg" "$tmp/1080p.mpg"
          drc=0; cap_run d46 env "${denv[@]}" FILM_DIR="$tmp/out-nameless" DANSK_FILM_DIR="$tmp/out-nameless" \
                FAKE_TOOL_LOG=/dev/null FAKE_BUILD_LOG=/dev/null FAKE_DURATION=8 \
                bash "$me" --dry-run-audio --no-index --category dansk --audio-stream 0 "$tmp/1080p.mpg"  || drc=$?
          assert_eq "$drc" "0" "the read-only question about a file with no name in it is answered too"
          assert_has "$d46" "main title:" "the file was opened, which is what the refusal used to prevent"
          assert_has "$d46" "gives no film name to file this film under" "and the empty name is a line of the answer"
          assert_has "$d46" "the place is left unnamed" "with no shelf named for it, because nothing is filed"
          assert_has "$d46" "nothing was written, muxed or indexed" "and it ends as the promise says it ends"
          assert_eq "$(find "$tmp/out-nameless" -type f | wc -l)" "0" "and no film was filed under the scratch name"
        fi

        # A category with no root set anywhere at all used to be refused before the disc was opened, with the
        # words "Nothing was read" — a shelf setting answering a question about a disc.
        mkdir -p "$tmp/home-noroot"
        drc=0; cap_run d47 env "${denv[@]}" HOME="$tmp/home-noroot" FILM_DIR= DANSK_FILM_DIR= \
              FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run-audio --no-index --category dansk "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "a question about the disc outlives the shelf setting it was refused by"
        assert_has "$d47" "no root is set for category dansk" "it says the shelf is the thing that is missing"
        assert_has "$d47" "DANSK_FILM_DIR" "and names the setting that answers it"
        assert_has "$d47" "feature:     title 2 (02:26:07.140)" "and the disc is read all the same"
        assert_has "$d47" "Dansk film <- (no root set" "the line the shelf is printed in says there is none"
        assert_has "$d47" "stored:      none:" "and no destination is made up for the film to stand in"
        assert_eq "$(grep -c 'Nothing was read' <<<"$d47" || true)" "0" "and the run never claims nothing was read"
        assert_eq "$(find "$tmp/home-noroot" -type f | wc -l)" "0" "no configuration of the library was written either"

        # A disk df will not answer for is not guessed at: the rule says the room has to be read.
        drc=0; cap_run d18 env "${denv[@]}" FAKE_DF_NOROW=1 FAKE_DVD_JSON="$tmp/probe2.json" FAKE_BUILD_LOG=/dev/null \
              bash "$me" --dry-run --no-index --category dansk --title "Silent Disk" --year 2006 \
              "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a destination df answers nothing for is not built into"
        assert_has "$d18" "df gave no row for" "the message names df and the path it was asked about"
        assert_has "$d18" "the room on the destination filesystem could not be read" "and which rule went unmeasured"

        # A film that is already on the shelf is not built over, and not built at all.
        : >"$tmp/out/Already There (2006).mkv"
        : >"$tmp/build3.log"
        drc=0; cap_run d12 env "${denv[@]}" FAKE_BUILD_LOG="$tmp/build3.log" FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_DURATION=8767 \
              bash "$me" --no-index --category dansk --title "Already There" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "an existing film is never written over"
        assert_has "$d12" "the film is already filed" "and the run says so before building"
        assert_eq "$(grep -cE 'delete|remove|rm -' <<<"$d12" || true)" "0" \
          "and the way it offers is naming another film, never clearing the one on the shelf"
        assert_eq "$(wc -l <"$tmp/build3.log")" "0" "so no build was run for it"

        # What a refusal may send the operator to. A refused build leaves nothing behind: the hidden folder is
        # the run's own and the EXIT trap takes it away, so an answer that reads "delete <that path>" orders a
        # removal of a file that is not there, and hides which film — the one already on the shelf — is the one
        # the operator has to decide about. Both wordings are asked here as the script says them.
        local vmsg="" vrc=0
        FFPROBE="$tmp/bin/ffprobe"
        vrc=0; FAKE_DURATION=none cap_run -s vmsg verify_built_film "$tmp/three.mkv" || vrc=$?
        FFPROBE="$real_ffprobe"
        assert_eq "$vrc" "1" "a built film whose length cannot be read is refused"
        assert_has "$vmsg" "gives no length" "and the refusal says what it could not read"
        assert_has "$vmsg" "goes with the run" "and says where that film went"
        assert_eq "$(grep -c 'delete' <<<"$vmsg" || true)" "0" "without naming a file for the operator to delete"
        assert_has "$vmsg" "--main-title" "and the option that answers it"

        local plc="" plc_rc=0 saved_plan="$PLAN_DST"
        echo film >"$tmp/shelf-copy.mkv"
        PLAN_DST="$tmp/out/Already Filed.mkv"; : >"$PLAN_DST"
        plc_rc=0; cap_run -s plc place_built_film "$tmp/shelf-copy.mkv" || plc_rc=$?
        PLAN_DST="$saved_plan"
        assert_eq "$plc_rc" "1" "a film already on the shelf is not written over"
        assert_has "$plc" "the film is already filed: $tmp/out/Already Filed.mkv" "and the answer says what is there"
        assert_has "$plc" "goes with the run" "and that the built copy is the run's own to take away"
        assert_eq "$(grep -cE 'delete|remove|rm -' <<<"$plc" || true)" "0" \
          "never telling the operator to destroy a film, neither the built copy nor the filed one"
        assert_has "$plc" "move the filed one elsewhere" "while naming the film that is really theirs to move"
        assert_eq "$(cat "$tmp/out/Already Filed.mkv")" "" "the filed film stands exactly as it stood"

        # A length that cannot be read is a refusal, never a reason to listen from the top of the film.
        : >"$tmp/tool5.log"
        drc=0; cap_run d15 env "${denv[@]}" FAKE_DURATION=none FAKE_DVD_JSON="$tmp/probe2.json" \
              FAKE_FILM="$tmp/disc-film.mkv" FAKE_BUILD_LOG="$tmp/build5.log" \
              FAKE_TOOL_LOG="$tmp/tool5.log" FAKE_WAV="$tmp/sample.wav" \
              bash "$me" --no-index --category dansk --title "No Length" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "1" "a run that cannot read a length refuses"
        assert_has "$d15" "no length" "and says the length is what it could not read"
        assert_eq "$(grep -c '^ss=0 ' "$tmp/tool5.log")" "0" "and takes no sample from the top of the film"
        assert_eq "$(find "$tmp/out-nolen" -name '*.mkv' 2>/dev/null | wc -l)" "0" "and files nothing"

        # The run's log, beside the film folder's logs: the whole answer to "what happened to that disc".
        drc=0; cap_run d13 env "${denv[@]}" DVD_LOG=on DVD_LOG_DIR="$tmp/logs" FAKE_BUILD_LOG=/dev/null \
              FAKE_TOOL_LOG=/dev/null FAKE_DVD_JSON="$tmp/probe2.json" FAKE_FILM="$tmp/disc-film.mkv" \
              FAKE_DURATION=8767 FAKE_WAV="$tmp/sample.wav" FAKE_WHISPER_POINTS="da:en da:en da:en da:en" \
              bash "$me" --no-index --category dansk --title "Logged Run" --year 2006 "$tmp/dump"  || drc=$?
        assert_eq "$drc" "0" "a real run of a dump folder logs itself"
        assert_eq "$(find "$tmp/logs" -name 'dvd-import-*.log' | wc -l)" "1" "one log, in the folder the run was told to use"
        assert_has "$(cat "$(find "$tmp/logs" -name 'dvd-import-*.log' | head -1)" 2>/dev/null)" \
          "=== the disc's table ===" "and the log holds what the table decided"
        assert_has "$(cat "$(find "$tmp/logs" -name 'dvd-import-*.log' | head -1)" 2>/dev/null)" \
          "Logged Run (2006)" "including the film it filed"
        # The rule holds of a real run too, where there is a log to write to: the tools' words stand in it and
        # nowhere else. Reading both streams as one is where this started — a drive's own complaints taken for
        # the disc's table.
        assert_eq "$(grep -cE 'libdvdnav|libdvdread' <<<"$d13" || true)" "0" \
          "and a run that has a log prints none of the tools' words at the terminal"
        # The host's failure, end to end: what the probe wrote about the drive stands in the log, and the
        # answer it wrote as its JSON still chose the track the table named. Merged, those two cannot both
        # be true — the same three lines that filled the log would have stood where the JSON belongs.
        d13log="$(find "$tmp/logs" -name 'dvd-import-*.log' | head -1)"
        assert_has "$(cat "$d13log")" "libdvdnav: Can't read name block" \
          "the tool's own words reached the log instead of the parser or the bin"
        assert_has "$(cat "$d13log")" "audio da (wanted) -> stream 2 (id 0x81" \
          "and the disc's answer came through them intact"
        assert_has "$(cat "$d13log")" "audio en (original) -> stream 1 (id 0x80" \
          "the original track reads as the original in the log the run leaves behind"
        unset FAKE_TOOL_LOG
      else
        echo "  skip: ffmpeg could not build the disc-film fixture"
      fi

      # --- H8, the class: every list is asked of the tool it is written for ---------------------------------
      #
      # Everything above runs the script's option lists against a stand-in ffmpeg that accepts any option,
      # which is precisely why the first real build of the dump was refused in two seconds: -disposition:s:a:0
      # is not an option anyone can type, and only the tool it belongs to says so. So every argument list the
      # script hands to ffmpeg or ffprobe is exercised here once against the real tool, on a small file this
      # case builds itself — one video, two audio and two subtitle streams carrying language tags, the shape
      # the dump's feature title has, English first and the Danish dub second so a build that mapped by
      # position could not pass the original off as the wanted track. Where a list names the dump folder as
      # its input, the case swaps that file in with real_tool_list and runs the rest of the list as it stands.
      #
      # The lists, and the case that runs each for real:
      #   validate_video      here, "the real ffprobe takes the list validate_video asks with"
      #   stream_rows a|s     here, on the fixture the case probed to build its own rows from
      #   media_duration      here, and again on the sample below
      #   timestamp_restarts  here, "the real ffprobe reads the picture stamps of one film"
      #   extract_audio_sample / run_tool ffmpeg -f wav
      #                       here, "the real ffmpeg takes the sampling list"
      #   probe_title         here, through title_probe_cmd: the same -show_entries spec, the same -of json
      #   build_dvd_film      here, through BUILD_CMD: the maps, the copies, the chapters, the metadata,
      #                       the dispositions — the list that refused the host's build — and again below with
      #                       --sub-file, where the same list carries a second input
      #   build_mux_args      above, "the native subrip mux runs" (the real ffmpeg, the real probe after it)
      #   sub_packet_count    above, "the muxed track carries packets"
      #   ffmpeg_has_dvdvideo here, "the real ffmpeg answers the demuxer list the host is read from"
      # A host without these tools is said to be without them, and why: a case that vanished quietly is how
      # a list went back to being proven against a stand-in.
      if ! command -v ffmpeg >/dev/null 2>&1 || ! command -v ffprobe >/dev/null 2>&1 || ! command -v "$JQ" >/dev/null 2>&1; then
        echo "  skip: no real ffmpeg / ffprobe / jq on this host, so the option lists were not asked of them"
      else
        local rsrc="$tmp/real-src.mkv" rout="$tmp/real-build.mkv" rsub="$tmp/real-sub.mkv"
        printf '1\n00:00:01,000 --> 00:00:02,000\nHello there\n' >"$tmp/real-en.srt"
        printf '1\n00:00:01,000 --> 00:00:02,000\nHej med dig\n'  >"$tmp/real-da.srt"
        # The text the operator supplies is said differently from the disc's own Danish track on purpose: a
        # build that wrote the disc's track into the slot the supplied one was tagged in has to show up.
        printf '1\n00:00:01,500 --> 00:00:03,000\nTeksten er indtalt\n' >"$tmp/real-supplied.srt"
        ffmpeg -nostdin -y -v error \
          -f lavfi -i "testsrc=size=64x64:rate=5:duration=4" -f lavfi -i "$a51" -f lavfi -i "$a51" \
          -i "$tmp/real-en.srt" -i "$tmp/real-da.srt" \
          -map 0:v -map 1:a -map 2:a -map 3:s -map 4:s \
          -c:v libx264 -pix_fmt yuv420p -c:a ac3 -c:s srt \
          -metadata:s:a:0 language=eng -metadata:s:a:1 language=dan \
          -metadata:s:s:0 language=eng -metadata:s:s:1 language=dan \
          "$rsrc" 2>/dev/null

        if [[ ! -f "$rsrc" ]]; then
          echo "  skip: the real ffmpeg would not build the few-second file these lists are run on"
        else
          echo "the option lists, asked of the tools they are written for:"
          local rrows rjson rdur rsamp rsdur rc0 awant aorig swant sorig ach asch
          local -a ptl=() rbl=() rsbl=()
          local rprobe="$PROBE"

          # validate_video: -select_streams v:0 -show_entries stream=codec_name -of csv=p=0. PROBE is off for
          # the rest of the self-test, which is the switch that skips this probe, so it is turned on here.
          rc0=0; PROBE=on; cap_run validtxt validate_video "$rsrc" || rc0=$?
          PROBE="$rprobe"
          assert_eq "$rc0" "0" "the real ffprobe takes the list validate_video asks with"

          # stream_rows: the listing the disc's tracks are chosen from, and the rows the case itself builds
          # its KEEP_AUDIO/KEEP_SUBS from, so what follows is read off a real answer and not typed in.
          rc0=0; rrows="$(stream_rows a "$rsrc")" || rc0=$?
          assert_eq "$rc0" "0" "the real ffprobe takes the stream listing list"
          assert_eq "$(cut -d'|' -f6 <<<"$rrows" | paste -sd, -)" "eng,dan" \
            "the real ffprobe answers the audio listing with both tagged streams"
          assert_eq "$(awk -F'|' '$4+0 > 0' <<<"$rrows" | wc -l)" "2" \
            "and reads both with channels, so either could be the one muxed"
          assert_eq "$(stream_rows s "$rsrc" | cut -d'|' -f6 | paste -sd, -)" "eng,dan" \
            "and the same listing answers for the subtitles"

          # media_duration, the one option list the length of every film and every sample is read with.
          rdur="$(media_duration "$rsrc")"
          assert_eq "$([[ "$rdur" =~ ^[0-9]+([.][0-9]+)$ ]] && echo seconds || echo "$rdur")" "seconds" \
            "the real ffprobe answers the length list with seconds"

          # timestamp_restarts: -show_entries packet=pts_time, the evidence a file is joined parts.
          assert_eq "$(timestamp_restarts "$rsrc" && echo restarts || echo whole)" "whole" \
            "the real ffprobe reads the picture stamps of one film and finds no restart"

          # extract_audio_sample: the -ss/-t/-map/-ac/-ar/-f wav list whisper is fed from.
          rc0=0; cap_run samptxt extract_audio_sample "$rsrc" 0 "$tmp/real-sample.wav" 1 2 || rc0=$?
          rsdur="$(media_duration "$tmp/real-sample.wav")"
          assert_eq "$rc0" "0" "the real ffmpeg takes the sampling list"
          assert_eq "$(awk -v d="${rsdur:-0}" 'BEGIN{ print (d >= 1) ? "yes" : "no" }')" "yes" \
            "and the sample it writes is long enough to be listened to"

          # probe_title's list: the entries it asks for, from the real tool. A wrong entry name is not an
          # error — ffprobe answers 0 and leaves the field out — so the fields are what is asserted.
          FEATURE_TITLE="2"; DISC_FOLDER="$tmp/dump"
          title_probe_cmd
          real_tool_list ptl "$rsrc" "${PROBE_TITLE_CMD[@]}"
          rc0=0; rjson="$( "$real_ffprobe" "${ptl[@]}" 2>/dev/null )" || rc0=$?
          assert_eq "$rc0" "0" "the real ffprobe takes the title probe's list"
          assert_eq "$(run_tool "$JQ" -r '[.streams[]? | select(.codec_type == "audio")] | length' <<<"$rjson")" "2" \
            "the title probe's own -show_entries gives the rows the run reads: the type, and both audio streams"
          assert_eq "$(run_tool "$JQ" -r '[.streams[]? | select(.codec_type == "audio" and .channels > 0)] | length' <<<"$rjson")" "2" \
            "the channels it counts the widest track by"
          assert_eq "$(run_tool "$JQ" -r '[.streams[]? | .tags.language // empty] | join(",")' <<<"$rjson")" "eng,dan,eng,dan" \
            "and the language tag of every stream, which is what an id the table never printed falls back to"
          assert_eq "$([[ "$(run_tool "$JQ" -r '.format.duration // "-"' <<<"$rjson")" =~ ^[0-9] ]] && echo yes || echo no)" "yes" \
            "and the length of the whole, which is what the built film is measured against"

          # ffmpeg_has_dvdvideo: -hide_banner -demuxers, the list this host's read is decided from.
          rc0=0; cap_run demuxtxt ffmpeg_has_dvdvideo || rc0=$?
          assert_eq "$rc0" "0" "the real ffmpeg answers the demuxer list the host is read from"
          assert_eq "$(grep -c 'gave no demuxer list' <<<"$demuxtxt" || true)" "0" \
            "and reading it whole costs the run nothing"

          # BUILD_CMD: the film, in one pass. The rows are the fixture's own probe indexes, the ids the disc's.
          awant="$(awk -F'|' '$6 == "dan" { print $2; exit }' <<<"$rrows")"
          ach="$(awk -F'|' '$6 == "dan" { print $4; exit }' <<<"$rrows")"
          aorig="$(awk -F'|' '$6 == "eng" { print $2; exit }' <<<"$rrows")"
          asch="$(awk -F'|' '$6 == "eng" { print $4; exit }' <<<"$rrows")"
          rc0=0; rrows="$(stream_rows s "$rsrc")" || rc0=$?
          assert_eq "$rc0" "0" "and the subtitle listing is taken by the real ffprobe too"
          swant="$(awk -F'|' '$6 == "dan" { print $2; exit }' <<<"$rrows")"
          sorig="$(awk -F'|' '$6 == "eng" { print $2; exit }' <<<"$rrows")"
          KEEP_AUDIO=( "$awant|0x81|dan|$ach|stream id" "$aorig|0x80|eng|$asch|stream id" )
          KEEP_SUBS=( "$swant|0x21|dan|0|stream id" "$sorig|0x20|eng|0|stream id" )
          WANTED_AUDIO_PICK="$awant"; ORIG_AUDIO_PICK="$aorig"
          WANTED_SUB_PICK="$swant"; ORIG_SUB_PICK="$sorig"
          SUB_FILE=""; BUILDDIR=""
          build_dvd_film "$rout"
          assert_has "${BUILD_CMD[*]}" "-map 0:v:0 -map 0:$awant -map 0:$aorig -map 0:$swant -map 0:$sorig" \
            "the list maps the dub ahead of the original, each by the index the real probe gave it"

          real_tool_list rbl "$rsrc" "${BUILD_CMD[@]}"
          assert_eq "$(grep -c 'dvdvideo' <<<"${rbl[*]}")" "0" "the dump input is all that was swapped out"
          assert_has "${rbl[*]}" "-map_chapters 0" "the chapters still come with the title"
          assert_has "${rbl[*]}" "-c copy" "the streams are copied, not re-encoded"
          rc0=0; cap_run buildtxt "$real_ffmpeg" "${rbl[@]}" || rc0=$?
          if (( rc0 != 0 )); then
            printf '  the real ffmpeg refused the build list (exit %s); its own words:\n' "$rc0"
            printf '%s\n' "$buildtxt" | sed -n '1,4p' | sed 's/^/    > /'
          fi
          assert_eq "$rc0" "0" "the real ffmpeg takes the build list the script writes"
          if (( rc0 == 0 )); then
            rc0=0; rrows="$(stream_rows a "$rout")" || rc0=$?
            assert_eq "$rc0" "0" "the real ffprobe reads the film the real ffmpeg just built"
            assert_eq "$(cut -d'|' -f6 <<<"$rrows" | paste -sd, -)" "dan,eng" \
              "the built film carries the wanted audio first and the original second"
            assert_eq "$(cut -d'|' -f3 <<<"$rrows" | paste -sd, -)" "ac3,ac3" \
              "both copied through, as the list said"
            assert_eq "$("$real_ffprobe" -v error -select_streams a:0 -show_entries stream_disposition=default -of csv=p=0 "$rout")" "1" \
              "the wanted audio is the one a player starts on"
            assert_eq "$("$real_ffprobe" -v error -select_streams a:1 -show_entries stream_disposition=default -of csv=p=0 "$rout")" "0" \
              "the original is not, and the disposition was read as an audio specifier, not as metadata's"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:0 -show_entries stream_disposition=default -of csv=p=0 "$rout")" "1" \
              "the wanted subtitle is default"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:1 -show_entries stream_disposition=default -of csv=p=0 "$rout")" "0" \
              "and the subtitle behind it is not"
            assert_eq "$(stream_rows s "$rout" | cut -d'|' -f6 | paste -sd, -)" "dan,eng" \
              "every track keeps the three-letter tag an MKV player reads"
            assert_eq "$("$real_ffprobe" -v error -select_streams a:0 -show_entries stream_tags=title -of csv=p=0 "$rout")" \
              "Danish (stream id 0x81)" "and the readable name the disc's id is written into"
          fi

          # The same build with --sub-file: a second input joins the list, and where it stands is what the tool
          # judges. This is the branch no case had ever run — the stand-in ffmpeg copies a fixture for any list,
          # so a build the host refuses would still have passed the whole suite.
          local sup0="" sup1="" sup2=""
          AUDIO_LANG="da"; SUB_FILE="$tmp/real-supplied.srt"
          build_dvd_film "$rsub"
          assert_has "${BUILD_CMD[*]}" "-i $tmp/dump -i $tmp/real-supplied.srt -map 0:v:0" \
            "the supplied subtitle is named with the other input, ahead of every output option"
          assert_has "${BUILD_CMD[*]}" "-map 1:s:0 -map 0:$swant -map 0:$sorig" \
            "and it is mapped first of the three text tracks, so it is the film's s:0"
          real_tool_list rsbl "$rsrc" "${BUILD_CMD[@]}"
          assert_eq "$(grep -o ' -i ' <<<"${rsbl[*]}" | wc -l)" "2" \
            "the swap leaves the supplied input alone: the list still hands the tool two of them"
          assert_has "${rsbl[*]}" "-i $tmp/real-supplied.srt" "and it is read as the file this case wrote"
          rc0=0; cap_run subtxt "$real_ffmpeg" "${rsbl[@]}" || rc0=$?
          if (( rc0 != 0 )); then
            printf '  the real ffmpeg refused the build list with --sub-file (exit %s); its own words:\n' "$rc0"
            printf '%s\n' "$subtxt" | sed -n '1,4p' | sed 's/^/    > /'
          fi
          assert_eq "$rc0" "0" "the real ffmpeg takes the build list that carries a supplied subtitle"
          if (( rc0 == 0 )); then
            sup0="$( "$real_ffmpeg" -v error -i "$rsub" -map 0:s:0 -f srt - 2>/dev/null )"
            sup1="$( "$real_ffmpeg" -v error -i "$rsub" -map 0:s:1 -f srt - 2>/dev/null )"
            sup2="$( "$real_ffmpeg" -v error -i "$rsub" -map 0:s:2 -f srt - 2>/dev/null )"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:0 -show_entries stream=codec_name -of csv=p=0 "$rsub")" "subrip" \
              "the supplied text is in the film as a native subrip track"
            assert_eq "$(grep -c 'Teksten er indtalt' <<<"$sup0" || true)" "1" \
              "and it says the lines the operator's file holds"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:0 -show_entries stream_tags=language -of csv=p=0 "$rsub")" "dan" \
              "tagged with the language the run was asked for"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:0 -show_entries stream_tags=title -of csv=p=0 "$rsub")" \
              "Danish (supplied)" "and named as the track the operator handed it"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:0 -show_entries stream_disposition=default -of csv=p=0 "$rsub")" "1" \
              "it is the subtitle a player loads"
            assert_eq "$(stream_rows s "$rsub" | cut -d'|' -f6 | paste -sd, -)" "dan,dan,eng" \
              "the disc's own two text tracks are kept, behind the supplied one"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:1 -show_entries stream_tags=title -of csv=p=0 "$rsub")" \
              "Danish (stream id 0x21)" "and each of them keeps the name the disc's id is written into"
            assert_eq "$(grep -c 'Hej med dig' <<<"$sup1" || true)" "1" \
              "the Danish track off the disc still says its own lines, in the slot its tag was written for"
            assert_eq "$(grep -c 'Hello there' <<<"$sup2" || true)" "1" \
              "and so does the original behind it"
            assert_eq "$(grep -c 'Teksten er indtalt' <<<"$sup1$sup2" || true)" "0" \
              "no text stands twice in this film: what the supplied file said is only in s:0"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:1 -show_entries stream_disposition=default -of csv=p=0 "$rsub")" "0" \
              "neither of them is default: one default text track is all the film carries"
            assert_eq "$("$real_ffprobe" -v error -select_streams s:2 -show_entries stream_disposition=default -of csv=p=0 "$rsub")" "0" \
              "the original subtitle least of all"
            assert_eq "$(cut -d'|' -f6 <<<"$(stream_rows a "$rsub")" | paste -sd, -)" "dan,eng" \
              "adding a text track left the sound of the film as it was"
            assert_eq "$("$real_ffprobe" -v error -select_streams a:0 -show_entries stream_disposition=default -of csv=p=0 "$rsub")" "1" \
              "the dub is still the track a player starts on, and its disposition was not shifted by the input"
          fi

          PROBE="$rprobe"; KEEP_AUDIO=(); KEEP_SUBS=(); BUILD_CMD=(); PROBE_TITLE_CMD=()
          WANTED_AUDIO_PICK=""; ORIG_AUDIO_PICK=""; WANTED_SUB_PICK=""; ORIG_SUB_PICK=""
          SUB_FILE=""; AUDIO_LANG="da"
        fi
      fi
    else
      echo "  skip: ffmpeg could not build the audio fixture"
    fi
  else
    echo "  skip: ffmpeg / jq / ffprobe not available"
  fi

  # The error stream is the terminal again, and every case's text is read for the three words before the
  # count is printed: a case that passed while the script complained about itself did not pass. The names read
  # here are the ones cap_run registered as the cases captured, so the list is what the suite keeps rather
  # than what was remembered to write beside it — and the check after the loop asks the suite's own text that
  # nothing was kept by any other means.
  #
  # Every case that trips is reported and none of them stops the scan: the suite runs under `set -e`, so a
  # case_fault left unanswered here would end the run at the first fault, hiding the cases behind it and the
  # count of them. The status is tolerated, the names are gathered as they trip, and the number is said at the
  # end of the scan.
  exec 2>&3 3>&-
  local cvar cnames=""
  FAULT_TRIPS=0; FAULTED=()
  case_fault "$(cat "$serr" 2>/dev/null)" "what the cases wrote on the script's error stream" || true
  for cvar in "${CAPTURED[@]}"; do
    case_fault "${!cvar-}" "the run captured in \$$cvar" || true
  done
  for cvar in "${FAULTED[@]}"; do cnames+="  $cvar"$'\n'; done
  printf '  the fault-word scan read the %s runs the suite captured and its error stream: %s tripped it\n' \
    "${#CAPTURED[@]}" "$FAULT_TRIPS"
  [[ -z "$cnames" ]] || printf '%s' "$cnames"
  assert_no_unread_capture

  if (( TESTFAIL == 0 )); then echo "self-test: all passed"; return 0; else echo "self-test: $TESTFAIL failed"; return 1; fi
}

# clean_title writes to CLEANED; this returns it for a test one-liner.
clean_and_show() { clean_title "$1"; printf '%s' "$CLEANED"; }

usage() {
  cat <<'USAGE'
dvd-film-import.sh — rip the main feature of a DVD / Blu-ray into the Lucina library.

usage: dvd-film-import.sh [options] [SOURCE]

  SOURCE                 a mounted disc, a VIDEO_TS/BDMV folder, a folder holding a VIDEO_TS dump
                         of one, or a video file (default: $DVD_SOURCE, else /dev/sr0)
  --title NAME           film name (default: SOURCE name, cleaned)
  --year YYYY            add the year: "Name (YYYY)"
  --main-title N         the title the disc's table numbers N (a file: the Nth largest video title)
  --move                 move instead of copy
  --dry-run              print what would happen, change nothing
  --no-index             do not run `lucina-media index-folder` afterwards
  --self-test            check title/pick/naming in a temp dir, touch nothing
  --help                 this message

VC-R014 options (file a disc onto the series shelves):
  --category film|dansk|series|anime   where to file it (default: film)
  --show NAME --season N --episode N   name it as "<Show> - S##E##" under Show/Season

VC-R023 options (the right audio language, and subtitles that load at once):
  --audio-lang LANG      the language the film must speak (default: da)
  --audio-stream IDX     mux that audio stream instead; skips the language check entirely. For a dump
                         folder IDX may be the stream id the table prints (0x81) or its ordinal (1). An id
                         that the title's own probe reads with no channels is refused: no other stream is
                         mapped in its place, and the answer says which stream was mapped and that it was
                         not checked by ear. An id none of the title's rows carries is refused by the same
                         sentence, which prints the rows the probe answers and the rows of the disc's own
                         table: the table is what the option reads, so its ids where it named any and its
                         ordinals where it named none are the values this disc can be given — the stream that
                         happens to carry the wanted tag never stands in for the one that was named.
  --dry-run-audio        print what the disc's table says (or identify every stream of a file), then stop.
                         It is a question about the disc and writes nothing, so no reading of the shelf —
                         the root, the free space, a film already filed — refuses it, and a source whose own
                         name cleans to nothing is no reason to leave the disc unread: those lines are
                         printed as the note they are and the answer comes back.
  --sub-file PATH        a .srt/.vtt embedded as a native UTF-8 subrip track (tagged and default), written
                         as the film's first text track; the tracks the title carries are kept behind it

TC-C053 (a dump folder — a VIDEO_TS, or a folder holding one — is built from the disc's own table, in one
pass over the title it names as the feature):
  The table gives the titles, the audio and the subtitles, each with a language and a stream id, and the
  wanted language is chosen by that id, never by its place in a list. The film is what
  `ffmpeg -f dvdvideo -title N -i "<dump folder>"` reads: that input lays the title's parts on one
  timeline and knows its chapters, so there is no player pass, no appended parts and no hand-built list —
  and the stream index of every track is taken from the probe of that same title, by id and language.
  The wanted sound is mapped first and default, the disc's own sound second when it is a different one,
  the wanted subtitle default, the disc's other subtitles too when they differ, and the chapters with the
  title (-map_chapters 0). Each of those tracks is printed with the language it carries and its role —
  "audio da (wanted) -> stream 2", "audio en (original) -> stream 1" — because a film that keeps the
  disc's own sound is not two copies of one language. If this host's ffmpeg reads no dvdvideo input the
  run refuses and says so: there is no second way to build a dump folder. Every track is tagged with the
  three-letter code an MKV holds and a player reads (dan, eng) and titled with the language and the stream id
  the table gave; a default is set with -disposition:a:0 / -disposition:s:0, the specifier ffmpeg itself takes
  for that option — written the -metadata:s: way it is "Stream type specified multiple times" and no film.
  What was built is then checked against the table. It must run as long as the title's own probe said,
  within DVD_TITLE_DUR_TOLERANCE, both numbers printed when it does not. And it is listened to at
  DVD_AUDIO_SAMPLE_POINTS per cent of its length — never inside the first DVD_LISTEN_AFTER seconds of a
  film longer than DVD_LISTEN_FILM_MIN, which is where the studio logos are — with the words kept in the
  log. The points where speech was heard decide, by majority: no-speech points count neither way, a
  majority against the table refuses the film and prints both claims, and a check that cannot decide (one
  speech point, or an even split) keeps the film and says it could not decide, because the disc's table is
  the ground the language ships on. A stream named with --audio-stream is shipped unheard, and said so. An id
  named there is mapped or refused: a row of the title carries it and reads with no channels, or no row carries
  it at all, and either way the stream that merely holds the wanted tag is not mapped in its place.
  A length the probe will not answer is never a reason to listen from the top, for any kind of input: such a
  file is refused with the words "the length ... cannot be read", naming the folder to give instead, or the
  shape of file that answers this way when it is a container.
  Where a film will stand is decided before anything is built, whichever kind of source it came from, and
  --dry-run prints it: the film is built in a hidden folder beside that place, on the same volume, and moved
  into it. Never the system disk, never over a film that already exists, never where the source does not fit.
  Those three are readings about a film that is going to be built, so a run that builds nothing — --dry-run-audio —
  prints them and answers the question anyway.
  A single .VOB or .mpg that has to be muxed is held to the same three readings, so no path of this script
  builds a film in the scratch folder it samples audio in. The disk a place stands on is read
  from the filesystem it is on and compared with the ones the root and the home folder are on, so a root
  outside the home directory is refused by the same sentence when it is the system disk all the same. With no
  --title the film is named from the dump folder's own name, cleaned; a folder whose name cleans to nothing is
  refused with --title named as the answer, because a film filed under the scratch name it was built from is a
  film nobody can find again.
  Every refusal names what to do next, and says what stands where it stands: a refused build leaves no film
  behind — the hidden build folder is the run's own and goes with it — so no answer sends the operator to
  delete a file that is already gone. Nor does any answer about a film that is already filed offer to delete
  it: it names the film on the shelf and offers another name for this one, or the filed one moved elsewhere
  by the operator. A real run is logged in the log folder beside the films. What a
  tool says about itself goes into that log, never into the text this parses; a run that writes no log (any
  dry run, or DVD_LOG=off) keeps those words for the run and prints them only if that tool failed, and takes
  them away with itself.

A raw dump file — a VIDEO_TS VOB, or a player's `mux=ps` pass-through — is muxed to MKV; an MKV that is
already final is copied through untouched. A player re-numbers the AC3 substreams of an ARccOS disc, so on
the mux path every audio stream is identified by ear with whisper and the widest track that really speaks
--audio-lang is muxed (a 5.1 feature beats a 2.0 director commentary). When no track matches, the import
fails loudly with the whole stream table rather than shipping English: set WHISPER_BIN /
LUCINA_WHISPER_BIN and WHISPER_MODEL, or pass --audio-stream. One audio stream and no whisper runner is
shipped with a warning, as there is nothing to choose between. A subtitle track that carries no packets is
refused, and the two options that answer it are named.
Eight VOB parts joined by cat carry the bytes of a film and the stamps of its first part: such a file is
refused before anything is listened to — on its own restarting timestamps, never on its length — and the
VIDEO_TS folder is what to give instead.

Knobs: LSDVD, FFPROBE, FFMPEG (the tools).
Whisper knobs: WHISPER_BIN, WHISPER_MODEL, WHISPER_THREADS (4), WHISPER_TIMEOUT (600 s).
Listening: DVD_AUDIO_SAMPLE_POINTS ("10 35 60 85"), DVD_LISTEN_SPREAD_MIN (300 s: below it one window),
DVD_LISTEN_FILM_MIN (600 s: a film this long or longer is never listened to inside its first minutes),
DVD_LISTEN_AFTER (180 s: that many seconds to keep clear of), DVD_AUDIO_SAMPLE_START (120 s),
DVD_AUDIO_SAMPLE_SECS (25), DVD_AUDIO_SAMPLE_SHORT (30).
Probing: DVD_PROBE_SIZE / DVD_PROBE_USEC (4G: how far ffprobe looks for a stream that starts late),
DVD_MAX_BYTES_PER_SEC (10000000: the ceiling a DVD-Video stream runs at; a file denser than that is said
out loud as a note, and only a file whose own timestamps restart is called joined).
Building: DVD_TITLE_DUR_TOLERANCE (2 s: how far the built film may be from the length the title's probe gave).
Log: DVD_LOG=off skips it, DVD_LOG_DIR names the folder (default <category root>/logs).

Defaults: film->Film, dansk->Dansk film, series->TV Series, anime->Anime.
Roots: FILM_DIR, DANSK_FILM_DIR, TV_SERIES_DIR, ANIME_DIR — the setting of the category being filed, taken from
  the environment or from the library's own configuration (~/.config/lucina-media/env). No folder of any
  machine is written into this script: with neither, the run refuses and names the setting to set.
USAGE
}

# A run takes an hour or five, so everything it said is kept beside the films it files — the log is what
# a later question about a disc is answered from, and it is also where the tools' own words go. A dry run
# writes nothing at all, so it logs nothing; what its tools said stays in the copy kept for that run.
open_log() {   # <root> <name>
  local root="$1" slug dir lfile
  [[ "$DVD_LOG" == "off" ]] && return 0
  (( DRY_RUN || DRY_RUN_AUDIO )) && return 0
  [[ -n "$LOG_FILE" ]] && return 0
  slug="$(printf '%s' "${2:-disc}" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9' '-' | sed -E 's/-+/-/g; s/^-//; s/-$//')"
  dir="${LOG_DIR_OPT:-$root/logs}"
  lfile="$dir/dvd-import-${slug:-disc}-$(date +%Y%m%d-%H%M%S).log"
  mkdir -p "$dir" || { echo "  note: no log; $dir cannot be written" >&2; return 0; }
  # LOG_FILE only once the file it names can be written: every tool's error stream is aimed at it from
  # here on, and a name that stands for nothing would fail the tool that was only being run.
  LOG_FILE="$lfile"
  exec > >(tee -a "$LOG_FILE") 2>&1
  # What the tools wrote before there was a log to write to stands in this log too: the log is the whole
  # answer about the run, and a tool that ran early is not exempt from it.
  if [[ -n "$TOOL_ERR" ]]; then
    local kept
    for kept in "$TOOL_ERR".*; do
      [[ -f "$kept" ]] || continue
      cat -- "$kept" >>"$LOG_FILE"
      rm -f -- "$kept"
    done
    rm -f -- "$TOOL_ERR"
  fi
  echo "log: $LOG_FILE"
}

# Everything the run decided and did, in one block, so the answer to "what happened to that disc" is in
# one place — and every refusal says what to do next.
finish_import() {   # <category> <root> <label>
  local category="$1" root="$2" label="$3" res rc=0
  (( FAILED )) && { echo "nothing imported" >&2; return 1; }
  (( DRY_RUN )) && { echo "(dry run: nothing was written or indexed)"; return 0; }
  (( NO_INDEX )) && { echo "(--no-index: not indexing)"; return 0; }
  command -v "$LUCINA" >/dev/null 2>&1 || { echo "note: $LUCINA not found; skipped indexing" >&2; return 0; }
  # Read the same way as every other tool here: its standard output is its answer, and its own words go to
  # the log rather than being pasted into the line this prints.
  res="$(run_tool "$LUCINA" index-folder "$label" "$root")" || rc=$?
  if (( rc != 0 )); then
    printf 'index failed (exit %s)\n' "$rc" >&2
    show_tool_words "$LUCINA"
    return 1
  fi
  echo "$res"
  echo "catalog check: '$label' now indexes $root"
}

main() {
  local src="$DEFAULT_SOURCE" title=""
  start_tool_err                                # before the first tool runs: its own words need somewhere
  SHOW=""; SEASON=""; EPISODE=""; EPTITLE=""; YEAR=""; WANT_MAIN=""
  DRY_RUN=0; MOVE=0; NO_INDEX=0; FAILED=0; category="film"
  AUDIO_STREAM=""; SUB_FILE=""; DRY_RUN_AUDIO=0
  AUDIO_ORDINAL=-1; AUDIO_GLOBAL=-1; AUDIO_NOTE=""; SUB_ORDINAL=""
  DETECTED=(); MUX_ARGS=(); LISTEN_SUMMARY=""
  TABLE=""; TABLE_ROWS=""; FEATURE_TITLE=""; FEATURE_LEN=""; FEATURE_SEC=""; FEATURE_WHY=""
  DISC_FOLDER=""; VIDEO_TS_DIR=""; PROBE_JSON=""; PROBE_ROWS=""; TITLE_SEC=""
  DISC_AUDIO_ORD=""; DISC_AUDIO_ID=""; DISC_LANG=""; DISC_SUB_ORD=""; DISC_SUB_ID=""; DISC_AUDIO_N=0; DISC_SUB_N=0
  ORIG_LANG=""; ORIG_AUDIO_ID=""; ORIG_SUB_ID=""
  KEEP_AUDIO=(); KEEP_SUBS=(); BUILD_CMD=(); PROBE_TITLE_CMD=()
  WANTED_AUDIO_PICK=""; ORIG_AUDIO_PICK=""; WANTED_SUB_PICK=""; ORIG_SUB_PICK=""
  BUILD_TITLE=""; FINISH_DST=""; PLAN_DST=""; PLACE_NOTE=""; TITLE_ARG=""; CATEGORY=""; CAT_ROOT=""

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --title)       title="${2:-}"; shift 2 ;;
      --title=*)     title="${1#*=}"; shift ;;
      --year)        YEAR="${2:-}"; shift 2 ;;
      --year=*)      YEAR="${1#*=}"; shift ;;
      --main-title)  WANT_MAIN="${2:-}"; shift 2 ;;
      --main-title=*) WANT_MAIN="${1#*=}"; shift ;;
      --category)    category="${2:-}"; shift 2 ;;
      --category=*)  category="${1#*=}"; shift ;;
      --show)        SHOW="${2:-}"; shift 2 ;;
      --show=*)      SHOW="${1#*=}"; shift ;;
      --season)      SEASON="${2:-}"; shift 2 ;;
      --season=*)    SEASON="${1#*=}"; shift ;;
      --episode)     EPISODE="${2:-}"; shift 2 ;;
      --episode=*)   EPISODE="${1#*=}"; shift ;;
      --audio-lang)   AUDIO_LANG="${2:-}"; shift 2 ;;
      --audio-lang=*) AUDIO_LANG="${1#*=}"; shift ;;
      --audio-stream)   AUDIO_STREAM="${2:-}"; shift 2 ;;
      --audio-stream=*) AUDIO_STREAM="${1#*=}"; shift ;;
      --sub-file)     SUB_FILE="${2:-}"; shift 2 ;;
      --sub-file=*)   SUB_FILE="${1#*=}"; shift ;;
      --dry-run-audio) DRY_RUN_AUDIO=1; shift ;;
      --move)        MOVE=1; shift ;;
      --dry-run)     DRY_RUN=1; shift ;;
      --no-index)    NO_INDEX=1; shift ;;
      --self-test)   self_test; exit $? ;;
      --version)     echo "$VERSION"; exit 0 ;;
      --help|-h)     usage; exit 0 ;;
      --)            shift; [[ $# -gt 0 ]] && src="$1" ;;
      -*)            echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
      *)             src="$1"; shift ;;
    esac
  done

  local label root setting
  label="$(category_label "$category")" || { echo "bad --category '$category' (film|dansk|series|anime)" >&2; exit 2; }
  setting="$(category_setting "$category")" || { echo "bad --category '$category'" >&2; exit 2; }
  root="$(category_root "$category")"

  if [[ -r "$HOME/.config/lucina-media/env" ]]; then
    # shellcheck disable=SC1090,SC1091
    set -a; . "$HOME/.config/lucina-media/env"; set +a
    root="$(category_root "$category")"
  fi

  # No shelf of any one machine is written into this script, so a category with no root set in either place is
  # a run that has been told nothing about where its films stand: it says so, and says what to tell it, before
  # it reads a disc or writes a byte. A run that writes nothing is the exception the promise makes: the shelf
  # it is missing is not an answer about the disc, and the disc is read anyway.
  if [[ -z "$root" ]] && (( ! DRY_RUN_AUDIO )); then
    echo "no root for category '$category': set $setting to the folder those films live in," >&2
    echo "  or set it in the library's own configuration, \$HOME/.config/lucina-media/env. Nothing was read." >&2
    exit 2
  fi

  TITLE_ARG="$title"
  CATEGORY="$category"; CAT_ROOT="$root"
  open_log "$root" "${title:-$(basename "${src%/}")}"
  echo "$label <- ${root:-(no root set: this category files nowhere)}"

  # A dump folder is a different job: the disc's own table names the languages, the title is read and built
  # through ffmpeg's own dvdvideo input. A single file is read the way it always was — which on a file of joined
  # parts is exactly the mistake that used to ship the wrong language, and is refused before anything is
  # listened to. Which kind of source this is, both are held to one rule about where a film is built and filed.
  if is_dump_folder "$src"; then
    workdir || { echo "cannot create a work directory" >&2; exit 1; }
    if ! import_dump_folder "$src"; then
      FAILED=1
      echo "nothing imported; the dump itself was left alone" >&2
      exit 1
    fi
    (( DRY_RUN || DRY_RUN_AUDIO )) && return 0
    finish_import "$category" "$root" "$label"
    return $?
  fi

  local vid ext mux=0 dst="" sub_track=""
  if ! vid="$(pick_main "$src" "$WANT_MAIN")"; then
    echo "no video titles found at: $src" >&2
    echo "  give the dump folder that holds VIDEO_TS (or the .VOB/.MKV file itself): dvd-film-import.sh <dump folder>" >&2
    exit 1
  fi
  echo "main title: $vid"
  # A concatenation of the parts is not a film: refused on its own timestamps, before anything is listened to.
  if looks_joined "$vid"; then joined_note "$vid"; exit 1; fi
  dense_note "$vid"
  validate_video "$vid" || { FAILED=1; echo "video failed validation: $vid (probe it yourself; if this is a dump, give its VIDEO_TS folder)" >&2; exit 1; }
  ext="${vid##*.}"
  # A raw dump — a VIDEO_TS VOB or a `cvlc --sout-all ... mux=ps` file — has streams to choose
  # between, so it is verified and muxed to MKV. An MKV that is already final is copied through,
  # unless a subtitle is being added to it.
  if is_ps_source "$ext" || [[ -n "$SUB_FILE" ]]; then mux=1; fi

  # Verification listens with whisper, which needs the scratch dir. It is made here, in this shell,
  # so the command substitutions below inherit it instead of each making — and losing — its own.
  if (( DRY_RUN_AUDIO )) || (( mux )); then
    workdir || { echo "cannot create a work directory" >&2; exit 1; }
  fi

  # The owner's rule is about every film this files, not only the ones built off a dump folder: the name, the
  # place and the disk are settled — and the room read — before anything is listened to, built or copied, and
  # a film that has to be built is built in the hidden folder beside its place. Nothing this script builds
  # stands in the scratch dir on the system disk, where several gigabytes of film is the failure this rule
  # exists to prevent.
  local film_ext="$ext"; (( mux )) && film_ext="mkv"
  film_name "$src" || { FAILED=1; exit 1; }
  plan_film_place "$vid" "$film_ext" || { FAILED=1; echo "nothing was built, copied or filed" >&2; exit 1; }

  if (( DRY_RUN_AUDIO )); then
    pick_audio_stream "$vid" || { echo "audio verification failed; nothing imported" >&2; exit 1; }
    echo "(--dry-run-audio: nothing was written, muxed or indexed)"
    return 0
  fi

  if (( mux )); then
    pick_audio_stream "$vid" || { echo "audio language not verified; nothing imported" >&2; exit 1; }
    load_sub_backup "$vid" || { echo "cannot probe the subtitles of $vid" >&2; exit 1; }
    if [[ -n "$SUB_FILE" ]]; then
      sub_track="$(prepare_sub_file "$SUB_FILE")" || { echo "subtitle file unusable; nothing imported" >&2; exit 1; }
      SUB_FILE="$sub_track"
    fi
    if (( DRY_RUN )); then
      # The preview names the folder the film will be moved out of, the same stable name a dump run prints.
      build_mux_args "$vid" "$(dirname "$PLAN_DST")/.dvd-import-build/film.mkv"
      echo "  would mux: $FFMPEG ${MUX_ARGS[*]}"
      echo "  would move: $(dirname "$PLAN_DST")/.dvd-import-build/film.mkv -> $PLAN_DST"
    else
      start_film_build || { FAILED=1; exit 1; }
      dst="$BUILDDIR/film.mkv"
      build_mux_args "$vid" "$dst"
      run_mux "$vid" "$dst" || { echo "mux failed; nothing imported" >&2; exit 1; }
      # With --sub-file the native text track is subtitle 0; otherwise the disc's own track is.
      if [[ -n "$SUB_FILE" || -n "$SUB_ORDINAL" ]]; then
        verify_sub_packets "$dst" 0 || { echo "subtitle integrity failed; nothing imported" >&2; exit 1; }
      else
        echo "  note: no subtitle track on this dump; Vesta will show none" >&2
      fi
    fi
  fi

  # Into the place that was decided for it: renamed in from the folder beside it, or — where nothing had to
  # be built — taken as it stands. Nothing is ever written over a film that is already there.
  if (( mux )); then
    if (( DRY_RUN )); then
      echo "  -> $PLAN_DST"
    else
      place_built_film "$dst" || { FAILED=1; echo "the film was built and not filed; the source is untouched" >&2; exit 1; }
      rmdir "$BUILDDIR" 2>/dev/null || true
      BUILDDIR=""
    fi
  else
    echo "  -> $PLAN_DST"
    place "$vid" "$PLAN_DST"
  fi
  finish_import "$category" "$root" "$label"
}

main "$@"
