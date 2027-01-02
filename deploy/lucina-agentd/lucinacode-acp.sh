#!/bin/sh
# lucinacode-acp: LucinaCode (opencode-rust `oc-cli acp`) on the local Qwen as an ACP provider for lucina-agentd
# (~/.config/lucina-agentd/acp.toml, section agents.lucinacode). Install as ~/.local/bin/lucinacode-acp, with the host build
# of oc-cli at ~/.local/bin/oc-cli. CodeCor on Juno offers it beside Claude, Codex and Mistral.
# The same model settings as the Juno app (LucinaOS crates/lucina-app-coder): Qwen behind the gateway, thinking on the
# effort the model prefers, compacting at 60% of the selected model's own window. Edits and commands run without asking
# (owner, 2026-12-31: a local model has full access). To ask again: drop OC_PERMISSIONS from the exec line below.
#
# `--model <id>` is the model agentd advertised for this provider and put into `{model}` of its
# acp.toml command: OC_MODEL becomes openai/<id>, and the window the run is sized from is that
# model's measured one — the gateway's `context_window`, taken at its word up to 131,072, since a
# weight sized past its own measurement loses quality rather than gaining context. The compaction
# buffer is the rest of it: the DeepSeek Harness compacts at 60% of the window, so a turn never
# reaches the end of its context with nothing left to write. A model the list does not carry, and a
# gateway that cannot be asked within 2 s, leave the base window of 81,920 (buffer 32,768). The
# model is matched under its id or under any alias the gateway answers it for.
#
# `--effort <off|low|medium|high|max>` is the reasoning effort agentd put into `{effort}` of its
# command, and LUCINACODE_REASONING_EFFORT carries the same ask for a run that set it through its
# environment. With neither, the gateway's `default_reasoning` for that model decides, and `medium`
# when it says nothing. The effort becomes OC_EXTRA_BODY: thinking on with the token budget and the
# sample the weight was measured with, or thinking off with a colder and stricter one. An effort that
# is none of the five on the command line is refused (only those five have a sampler setting); one
# carried in the environment as a clean token — a `xhigh` rewound from another agent — is warned about
# and ignored so the hand-off still launches, and refused only if it is not plain text.
#
# Set LUCINACODE_MODELS_URL to ask another gateway on this machine: only a plain loopback URL of
# `http://127.0.0.1`, `http://localhost` or `http://[::1]` with a numeric port and no user info, query
# or fragment is asked — anything else, a loopback host smuggled behind `user@` included, is refused
# with a message and the base settings stand. The id is data, never a command: it is quoted
# everywhere, and only an id of at most 128 characters made of what agentd advertises (letters,
# digits, space and `. : _ - /`) is accepted.

usage() {
    echo "usage: lucinacode-acp [--model <id>] [--effort <off|low|medium|high|max>]" >&2
}

# The sampler profile of an effort. `off` is a different model of conversation, not a smaller
# budget: no thinking block, a colder sample, and a presence penalty that keeps it from repeating.
extra_body() {
    case "$1" in
    off)
        printf '%s' '{"chat_template_kwargs":{"enable_thinking":false},"reasoning_budget":0,"temperature":0.7,"top_p":0.8,"top_k":20,"min_p":0.0,"presence_penalty":1.5}'
        return
        ;;
    esac
    case "$1" in
    low) budget=1024 ;;
    high) budget=8192 ;;
    max) budget=16384 ;;
    *) budget=4096 ;;
    esac
    printf '%s' '{"chat_template_kwargs":{"enable_thinking":true,"reasoning_effort":"'"$1"'"},"reasoning_budget":'"$budget"',"temperature":1.0,"top_p":0.95,"top_k":20,"min_p":0.0,"presence_penalty":0.0}'
}

# What a run gets when it asks for nothing: the gateway's default weight and the base window.
default_model="qwen3.8:27b-q4-72k"
base_window=81920
# The largest window a run is given, however much bigger the gateway says a weight takes: past this
# the card cannot hold the KV cache of these quants beside the other lease holders.
max_window=131072
# DSH compacts at 60% of the window, so the buffer is the rest of it.
buffer_pct=40

want=""
have=0
effort=""
while [ $# -gt 0 ]; do
    case "$1" in
    --model)
        [ $# -ge 2 ] || {
            usage
            exit 2
        }
        want=$2
        have=1
        shift 2
        ;;
    --effort)
        [ $# -ge 2 ] || {
            usage
            exit 2
        }
        effort=$2
        shift 2
        ;;
    *)
        usage
        exit 2
        ;;
    esac
done

# The effort stated on the command line is the operator's own ask: only the five have a sampler
# setting, so any other word — a clean one or a shell metacharacter — is refused before anything runs.
case "$effort" in
'') ;;
off | low | medium | high | max) ;;
*)
    echo "lucinacode-acp: refusing the effort '$effort': only off, low, medium, high and max have a sampler setting" >&2
    exit 2
    ;;
esac

# The effort carried in the environment when the command line said nothing: how agentd hands a run's
# choice to a script that takes no `{effort}`, and how a shell run sets it. A run rewound or handed off
# from another agent can carry an effort this script has no sampler for — Claude's `xhigh`, say. A clean
# token is warned about and dropped, so the hand-off still launches on the gateway's own preference; a
# value that is not plain text (a space, a newline, a shell metacharacter) never came from a curated
# scale, so it is refused outright.
if [ -z "$effort" ] && [ -n "${LUCINACODE_REASONING_EFFORT-}" ]; then
    env_effort=$LUCINACODE_REASONING_EFFORT
    case "$env_effort" in
    off | low | medium | high | max) effort=$env_effort ;;
    *[!A-Za-z0-9_-]*)
        echo "lucinacode-acp: refusing the effort '$env_effort': only off, low, medium, high and max are accepted, and the value must be plain text" >&2
        exit 2
        ;;
    *)
        echo "lucinacode-acp: ignoring the effort '$env_effort': only off, low, medium, high and max have a sampler setting; the model's preference stands" >&2
        ;;
    esac
fi

[ "$have" = 1 ] || want=$default_model
# The space in the set carries a backslash: dash ends the pattern at a literal space.
case "$want" in
"" | *[!A-Za-z0-9\ :._/-]*)
    echo "lucinacode-acp: refusing the model id '$want': only letters, digits, space and . : _ - / are allowed" >&2
    exit 2
    ;;
esac
[ "${#want}" -le 128 ] || {
    echo "lucinacode-acp: refusing the model id '$want': at most 128 characters" >&2
    exit 2
}

# Unset is the gateway of the example acp.toml; an empty value is refused below, as agentd refuses
# an empty `models_url`.
gateway_models="${LUCINACODE_MODELS_URL-http://127.0.0.1:11436/v1/models}"

window=""
preferred=""
# The same forms agentd accepts for `models_url`, and no other address: a run can set
# LUCINACODE_MODELS_URL through its environment, and it must not be able to send this script asking
# somewhere else. The scheme is dropped and the path cut off, and only what is left — the authority —
# is examined: a loopback host followed by a numeric port, with nothing else in it. User info is the
# trap that this closes: `http://127.0.0.1:80@evil.test/...` reads to a loose prefix match as
# loopback, but curl sends it to `evil.test`, so an authority carrying `@` (or a query, a fragment or
# whitespace) is refused, never asked. Asked directly (`--noproxy`), and with no redirect to follow,
# the answer is read once, so the window and the effort come out of the same single request.
gateway_ok=0
case "$gateway_models" in
http://*)
    auth=${gateway_models#http://}
    auth=${auth%%/*}
    case "$auth" in
    # A char outside a host:port set (user info `@`, a query `?`, a fragment `#`, whitespace, control
    # bytes): not a plain loopback address, so it is not asked.
    *[!A-Za-z0-9.:\[\]-]*) ;;
    127.0.0.1:*)
        port=${auth#127.0.0.1:}
        case "$port" in '' | *[!0-9]*) ;; *) gateway_ok=1 ;; esac
        ;;
    localhost:*)
        port=${auth#localhost:}
        case "$port" in '' | *[!0-9]*) ;; *) gateway_ok=1 ;; esac
        ;;
    \[::1\]:*)
        port=${auth#\[::1\]:}
        case "$port" in '' | *[!0-9]*) ;; *) gateway_ok=1 ;; esac
        ;;
    esac
    ;;
esac

if [ "$gateway_ok" = 1 ]; then
    listing=$(curl -s --fail --max-time 2 --noproxy '*' "$gateway_models" 2>/dev/null)
    entry=$(printf '%s' "$listing" |
        jq -c --arg id "$want" '[.data[]? | select(.id == $id or ((.aliases // []) | index($id)) != null)][0] // empty' 2>/dev/null |
        head -n 1)
    window=$(printf '%s' "$entry" | jq -r '.context_window? // empty' 2>/dev/null | head -n 1)
    preferred=$(printf '%s' "$entry" | jq -r '.default_reasoning? // empty' 2>/dev/null | head -n 1)
else
    echo "lucinacode-acp: not asking $gateway_models for the context window: only this machine (http://127.0.0.1, http://localhost, http://[::1]) is asked, so $base_window stands" >&2
fi

# The model's own window, capped, and the base when the gateway said nothing usable about it — which
# is also what a list that is not JSON, or a window that is not a plain number, leaves. A leading zero
# is not a number to `test` (dash reads `08` as an invalid octal), and a window under a kilobyte is no
# context window at all, so both fall back to the base rather than reaching a comparison.
case "$window" in
'' | 0* | *[!0-9]*) window=$base_window ;;
esac
[ "$window" -ge 1024 ] || window=$base_window
[ "$window" -le "$max_window" ] || window=$max_window

export OC_BASE_URL="http://127.0.0.1:11436/v1"
export OC_MODEL="openai/$want"
export OC_API_KEY_FILE="$HOME/.config/llama-server-api.key"
export OC_CONTEXT_WINDOW=$window
export OC_COMPACT_BUFFER=$((window * buffer_pct / 100))
# The effort the turn runs on: what was asked of it, else what the gateway prefers for this model,
# else what the Juno app uses. A preferred effort outside the five is no preference.
[ -n "$effort" ] || effort=$preferred
case "$effort" in
off | low | medium | high | max) ;;
*) effort=medium ;;
esac
export OC_EXTRA_BODY=$(extra_body "$effort")
export OC_DATA="${LUCINACODE_ACP_DATA:-$HOME/.local/share/lucinacode-acp}"

if [ "${LUCINACODE_FULL_ACCESS:-1}" = "0" ]; then
    exec env -u OC_BASE -u OPENAI_API_KEY -u OC_PERMISSIONS \
        "$HOME/.local/bin/oc-cli" acp
fi
exec env -u OC_BASE -u OPENAI_API_KEY \
    OC_PERMISSIONS='[{"action":"*","resource":"*","effect":"allow"}]' "$HOME/.local/bin/oc-cli" acp
