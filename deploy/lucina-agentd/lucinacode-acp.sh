#!/bin/sh
# lucinacode-acp: LucinaCode (opencode-rust `oc-cli acp`) on the local Qwen as an ACP provider for lucina-agentd
# (~/.config/lucina-agentd/acp.toml, section agents.lucinacode). Install as ~/.local/bin/lucinacode-acp, with the host build
# of oc-cli at ~/.local/bin/oc-cli. CodeCor on Juno offers it beside Claude, Codex and Mistral.
# The same model settings as the Juno app (LucinaOS crates/lucina-app-coder): Qwen behind the gateway, thinking medium,
# compacting at 60% of 81,920 tokens. Edits and commands are asked of the client (agentd's permission book), never allowed here.
#
# `--model <id>` is the model agentd advertised for this provider and put into `{model}` of its
# acp.toml command: OC_MODEL becomes openai/<id>, and when the gateway gives that model a smaller
# context window than the 81,920 below, the window and the compaction buffer shrink in the same
# proportion. A gateway that cannot be asked within 2 s leaves today's settings. Set
# LUCINACODE_MODELS_URL to ask another gateway on this machine: only the loopback forms agentd
# accepts for `models_url` are asked, anything else is refused with a message and today's settings
# stand. Without `--model` this is exactly the script it always was. The id is data, never a
# command: it is quoted everywhere, and only an id of at most 128 characters made of what agentd
# advertises (letters, digits, space and `. : _ - /`) is accepted.

usage() {
    echo "usage: lucinacode-acp [--model <id>]" >&2
}

want=""
have=0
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
    *)
        usage
        exit 2
        ;;
    esac
done

base_window=81920
base_buffer=32768
# Unset is the gateway of the example acp.toml; an empty value is refused below, as agentd refuses
# an empty `models_url`.
gateway_models="${LUCINACODE_MODELS_URL-http://127.0.0.1:11436/v1/models}"

export OC_BASE_URL="http://127.0.0.1:11436/v1"
export OC_MODEL="openai/qwen3.8:27b-q4-72k"
export OC_API_KEY_FILE="$HOME/.config/llama-server-api.key"
export OC_CONTEXT_WINDOW=$base_window
export OC_COMPACT_BUFFER=$base_buffer
export OC_EXTRA_BODY='{"chat_template_kwargs":{"enable_thinking":true,"reasoning_effort":"medium"},"temperature":1.0,"top_p":0.95,"top_k":20,"min_p":0.0,"presence_penalty":0.0}'
export OC_DATA="${LUCINACODE_ACP_DATA:-$HOME/.local/share/lucinacode-acp}"

if [ "$have" = 1 ]; then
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
    OC_MODEL="openai/$want"
    # The same forms agentd accepts for `models_url`, and no other address: a run can set
    # LUCINACODE_MODELS_URL through its environment, and it must not be able to send this script
    # asking somewhere else. Asked directly (`--noproxy`), and with no redirect to follow.
    case "$gateway_models" in
    http://127.0.0.1:* | http://localhost:* | http://\[::1\]:*)
        window=$(curl -s --fail --max-time 2 --noproxy '*' "$gateway_models" 2>/dev/null |
            jq -r --arg id "$want" '.data[]? | select(.id == $id) | .context_window? // empty' 2>/dev/null |
            head -n 1)
        ;;
    *)
        echo "lucinacode-acp: not asking $gateway_models for the context window: only this machine (http://127.0.0.1, http://localhost, http://[::1]) is asked, so $base_window stands" >&2
        window=""
        ;;
    esac
    case "$window" in
    '' | *[!0-9]*) ;;
    *)
        if [ "$window" -gt 0 ] && [ "$window" -lt "$base_window" ]; then
            OC_CONTEXT_WINDOW=$window
            OC_COMPACT_BUFFER=$((window * base_buffer / base_window))
        fi
        ;;
    esac
fi

exec env -u OC_BASE -u OC_PERMISSIONS -u OPENAI_API_KEY "$HOME/.local/bin/oc-cli" acp
