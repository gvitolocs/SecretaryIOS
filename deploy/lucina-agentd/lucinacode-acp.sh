#!/bin/sh
# lucinacode-acp: LucinaCode (opencode-rust `oc-cli acp`) on the local Qwen as an ACP provider for lucina-agentd
# (~/.config/lucina-agentd/acp.toml, section agents.lucinacode). Install as ~/.local/bin/lucinacode-acp, with the host build
# of oc-cli at ~/.local/bin/oc-cli. CodeCor on Juno offers it beside Claude, Codex and Mistral.
# The same model settings as the Juno app (LucinaOS crates/lucina-app-coder): Qwen behind the gateway, thinking on the
# effort the model prefers, compacting at 60% of the selected model's own window. Edits and commands are asked of the
# client (agentd's permission book), never allowed here.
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
# sample the weight was measured with, or thinking off with a colder and stricter one. An effort
# that is none of the five is refused: only those five have a sampler setting behind them.
#
# Set LUCINACODE_MODELS_URL to ask another gateway on this machine: only the loopback forms agentd
# accepts for `models_url` are asked, anything else is refused with a message and the base settings
# stand. The id is data, never a command: it is quoted everywhere, and only an id of at most 128
# characters made of what agentd advertises (letters, digits, space and `. : _ - /`) is accepted.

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

# The effort asked through the environment rather than the command line, when no `--effort` came:
# how agentd hands a run's choice to a script that takes no `{effort}`, and how a shell run sets it.
[ -n "$effort" ] || effort="${LUCINACODE_REASONING_EFFORT-}"
case "$effort" in
'') ;;
off | low | medium | high | max) ;;
*)
    echo "lucinacode-acp: refusing the effort '$effort': only off, low, medium, high and max have a sampler setting" >&2
    exit 2
    ;;
esac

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
# LUCINACODE_MODELS_URL through its environment, and it must not be able to send this script
# asking somewhere else. Asked directly (`--noproxy`), and with no redirect to follow. The answer is
# read once, into a variable, so the window and the effort come out of the same single request.
case "$gateway_models" in
http://127.0.0.1:* | http://localhost:* | http://\[::1\]:*)
    listing=$(curl -s --fail --max-time 2 --noproxy '*' "$gateway_models" 2>/dev/null)
    entry=$(printf '%s' "$listing" |
        jq -c --arg id "$want" '[.data[]? | select(.id == $id or ((.aliases // []) | index($id)) != null)][0] // empty' 2>/dev/null |
        head -n 1)
    window=$(printf '%s' "$entry" | jq -r '.context_window? // empty' 2>/dev/null | head -n 1)
    preferred=$(printf '%s' "$entry" | jq -r '.default_reasoning? // empty' 2>/dev/null | head -n 1)
    ;;
*)
    echo "lucinacode-acp: not asking $gateway_models for the context window: only this machine (http://127.0.0.1, http://localhost, http://[::1]) is asked, so $base_window stands" >&2
    ;;
esac

# The model's own window, capped, and the base when the gateway said nothing usable about it — which
# is also what a list that is not JSON, or a window that is not a number, leaves.
case "$window" in
'' | 0 | *[!0-9]*) window=$base_window ;;
esac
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

exec env -u OC_BASE -u OC_PERMISSIONS -u OPENAI_API_KEY "$HOME/.local/bin/oc-cli" acp
