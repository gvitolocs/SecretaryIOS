# Onboarding a local model on nezopt

Every local LLM or VLM weight that is downloaded has to reach three products by itself: **Lucina
Brain** (lucina-rs), **LucinaCode** (`oc-cli acp` behind `lucinacode-acp`, chosen from Secretary
Desktop, Web and iOS) and **Lucina Agents** (lucina-agentd). No client hardcodes a model and no
product is wired per weight: one host-side chain is the single source of truth, and a model that
lands in it is selectable everywhere.

Checked against this checkout on 2026-12-22. The `~/bin` scripts and the two files under
`~/.config` are **out of tree**: they live on nezopt, the way the live settings are described in
[notes/raffy-provider-scan.md](notes/raffy-provider-scan.md). This document is the in-repo
description of the chain; `~/.claude/reference/local-models.md` on the host carries the operator
mirror of the checklist, including the measurements that cannot live in a public repo.

## The chain

```
~/models/.nvme/<Model>            the weight lands on the NVMe hot tier
      │  symlinked as ~/models/<Model>   (PLE shards on /mnt/optane, cold weights on the MyBook)
      ▼
~/bin/llama-server-vulkan.sh      one `case "$MODEL"` arm per model: CTX · ALIASES · SAMPLE · LEASE_MB
      │                           each server runs under ~/bin/gpu-lease on the RX 7900 XTX
      ▼
~/bin/llama-server-qwen-proxy.py  the gateway: 127.0.0.1:11436, unit llama-server-qwen-proxy.service
      │  GET /v1/models → {id, context_window} for every alias it serves
      ├──► Lucina Agents   ~/.config/lucina-agentd/acp.toml  [agents.lucinacode] models_url
      ├──► LucinaCode      ~/.local/bin/lucinacode-acp --model <id>
      └──► Lucina Brain    ~/.config/lucina-rs/mode.env      (Secret Keep · About you · Notebooks · Vault ingest · Vision)
```

## 1 · The weight on disk

| Tier | Where | For what |
| --- | --- | --- |
| Hot (NVMe) | `~/models/.nvme/<Model>/`, symlinked into `~/models/<Model>/` | every weight a server may load now |
| Optane | `/mnt/optane/` | PLE shards, which a load reads constantly |
| Cold (MyBook) | `~/mnt/mybook/nezopt-offload/models/` | retired or rarely used weights, never a live load path |

The system disk is not a model store: it runs near full, and a weight written there squeezes the
service. `~/models/<Model>` is the path `mode.env` and the launcher point at, so the real bytes
must stay behind the symlink.

## 2 · `~/bin/llama-server-vulkan.sh`

The only place a weight becomes a serving process. A new model is one `case "$MODEL"` arm carrying
four measured values:

- `CTX` — the context window, **measured** on this card at this quantisation, never the number the
  upstream advertises. It is what the gateway publishes as `context_window` and what
  `lucinacode-acp` sizes a run from.
- `ALIASES` — the ids the gateway answers for this weight. These are the strings every product
  shows and every `mode.env` names, so the alias set is the model's public identity.
- `SAMPLE` — the sampler settings that fit the checkpoint (the temperature, top-p and thinking
  flags a given build was measured with).
- `LEASE_MB` — what the model claims from the GPU under `~/bin/gpu-lease`.

The budget is 24,560 MiB on the RX 7900 XTX with a 1,024 MiB reserve, and the lease is shared with
the other holders on the card: `lucina-vision` 11,000 MiB
([crates/lucina-server/src/share/vision.rs:270](../crates/lucina-server/src/share/vision.rs)),
`prompter` 1,200 MiB ([docs/prompter.md](prompter.md)), `media-prepare` 512 MiB
([docs/media-library.md](media-library.md)). A `LEASE_MB` that leaves no room for the model that
runs beside it does not fail at once: the other job is denied and shows it as
`budget: held …` in its own log.

## 3 · `~/bin/llama-server-qwen-proxy.py` — the gateway

`127.0.0.1:11436`, a systemd user unit (`llama-server-qwen-proxy.service`), one key bearer shared
with its callers (`~/.config/llama-server-api.key`, or `QWEN_OPENAI_API_KEY` in
`~/.config/qwen-openai.env`; the key is host-side and never goes in this repo). It starts the
underlying `llama-server` on demand and stops it when idle, so a first call is a cold load.

- `DENSE_MODELS` carries the ids served on the dense path; a new alias that belongs there is added
  in the same change as its `case` arm.
- `GET /v1/models` answers OpenAI-style `{"data":[{"id", "context_window", …}]}`, one entry per
  alias. `context_window` is the field both agentd and `lucinacode-acp` read, so a weight with no
  gateway entry is invisible everywhere downstream — that is the whole integration.
- The gateway stays on loopback. Every consumer enforces it: agentd refuses a non-loopback
  `models_url` ([crates/lucina-agentd/src/providers/acp.rs:142](../crates/lucina-agentd/src/providers/acp.rs)),
  Secret Keep and Vault ingest refuse any other address, and a remote caller reaches it only through
  the tailnet fence for `nezopt:11436` (deploy/tetris, deploy/surya).

## 4 · Lucina Agents (lucina-agentd)

Nothing per model to add: [deploy/lucina-agentd/acp.toml](../deploy/lucina-agentd/acp.toml)
(installed as `~/.config/lucina-agentd/acp.toml`) already points the agent at the gateway list.

```toml
[agents.lucinacode]
label = "Qwen (LucinaCode)"
command = ["/home/nez/.local/bin/lucinacode-acp", "--model", "{model}"]
default_model = "qwen3.8:27b-q4-72k"
models_url = "http://127.0.0.1:11436/v1/models"
```

agentd fetches that list in the background at start and again once the cache is 60 s old and the
providers are asked, advertises it on `GET /providers` (and through lucina-rs on
`/v1/agents/providers`) with `context <n> tokens` as each model's description, and refuses a **new**
run whose model is not in the list. A resume is not judged: it carries the model its session was
created with. Edit `default_model` only to change what a run gets when it asks for none.

## 5 · LucinaCode (lucinacode-acp, oc-cli)

[deploy/lucina-agentd/lucinacode-acp.sh](../deploy/lucina-agentd/lucinacode-acp.sh) (installed as
`~/.local/bin/lucinacode-acp`) takes the id agentd advertised as `--model <id>`, sets
`OC_MODEL=openai/<id>`, and clamps the run from the same loopback `/v1/models`: when the gateway
gives that model less than the base window of 81,920, `OC_CONTEXT_WINDOW` becomes the measured
window and `OC_COMPACT_BUFFER` shrinks in proportion from 32,768. A gateway that does not answer in
2 s leaves the base settings, and only `127.0.0.1`, `localhost` or `[::1]` are asked.
`LUCINACODE_MODELS_URL` points it at another gateway on this machine.

The clients need no change: secretary-server maps `/v1/agents/providers` to agentd's `/providers`
([crates/secretary-server/src/agents.rs:684](../crates/secretary-server/src/agents.rs)), the Web
picker renders whatever list the provider reports
([web/src/components/agents/Pages.tsx:89](../web/src/components/agents/Pages.tsx)), secretary-mcp
reads the same route, and Desktop and iOS pick from what they are shown. A model on the gateway is
selectable on all three; nothing has to be released for it to appear.

## 6 · Lucina Brain (lucina-rs)

`~/.config/lucina-rs/mode.env` names the gateway ids each surface uses. These do not read
`/v1/models`: the id has to exist on the gateway, or the call fails.

| Surface | Variables | Today's default |
| --- | --- | --- |
| Secret Keep and the About-you extractor | `LUCINA_SECRET_KEEP_QWEN_MODEL`, `LUCINA_SECRET_KEEP_QWEN_URL` (+ `LUCINA_ABOUT_QWEN_URL`) | `qwen3.8:27b-128k` on `http://127.0.0.1:11436/v1` ([secret_keep/local.rs:30-34](../crates/lucina-server/src/secret_keep/local.rs), [about/extract.rs:36](../crates/lucina-server/src/about/extract.rs)) |
| Notebooks | `LUCINA_NOTEBOOKS_QWEN_MODEL`, `LUCINA_NOTEBOOKS_QWEN_URL` | same ([notebooks.rs:74-75](../crates/lucina-server/src/notebooks.rs), [design/notebooks-api.md](design/notebooks-api.md)) |
| Vault ingest | `LUCINA_VAULT_INGEST_MODEL`, `LUCINA_VAULT_INGEST_QWEN_URL` | `qwen3.8:27b-q4-72k` ([design/vault-ingest.md](design/vault-ingest.md)) |
| Vision, for a multimodal weight | `LUCINA_VISION_MODEL`, `LUCINA_VISION_MMPROJ` (gguf paths) | gemma-4-12b-it-qat ([docs/share.md](share.md), [deploy/lucina-rs/share.env.example](../deploy/lucina-rs/share.env.example)) |
| Her turns | `LUCINA_MODEL_PROVIDER` with that provider's `*_MODEL` | DeepSeek; a local weight takes the turns only when he promotes it on purpose ([config.rs:703](../crates/lucina-server/src/config.rs)) |

Set the line, back it up first, then `systemctl --user restart lucina-rs` — the running service
keeps the environment it started with.

## Onboarding checklist

1. Land the weight in `~/models/.nvme/<Model>/`, check its sha256 against the source, and symlink
   `~/models/<Model>` to it. PLE shards go to `/mnt/optane/`.
2. Add the `case "$MODEL"` arm in `~/bin/llama-server-vulkan.sh`: measured `CTX`, the `ALIASES` the
   products will show, `SAMPLE`, and a `LEASE_MB` that fits beside the other holders.
3. Add the aliases to the gateway (`~/bin/llama-server-qwen-proxy.py`), with `DENSE_MODELS` where it
   applies, and restart it: `systemctl --user restart llama-server-qwen-proxy`.
4. Read the list back (**Verify**, below), then smoke one completion.
5. Leave acp.toml alone unless this weight becomes the default; `default_model` is the only line
   there that a new model changes. Restart the daemon and read `lagent providers --json`.
6. Nothing in `lucinacode-acp.sh`: check the clamp instead — a model with a small `CTX` must shrink
   the window and the buffer together.
7. Move the ids in `mode.env` for the Brain surfaces that should use the new weight, and restart
   lucina-rs.
8. Open the model picker on Web, Desktop and iOS and confirm the new id is offered and a turn runs.
9. When a weight is retired: delete its `case` arm and its gateway aliases first, so no client can
   pick a dead model, then move the bytes to `~/mnt/mybook/nezopt-offload/models/`.

## Verify

The gateway carries it, with the measured window:

```sh
curl -fsS http://127.0.0.1:11436/v1/models | jq '.data[] | {id, context_window}'
```

agentd advertises it, and says whether it is the default:

```sh
lagent providers --json | jq '.[] | select(.id=="lucinacode") | .models[] | {id, isDefault, description}'
```

One live turn, the card, and the gateway's own log:

```sh
curl -fsS http://127.0.0.1:11436/v1/chat/completions \
  -H "Authorization: Bearer $(cat ~/.config/llama-server-api.key)" -H 'content-type: application/json' \
  -d '{"model":"<id>","messages":[{"role":"user","content":"reply with the word ok"}],"max_tokens":8}'
~/bin/gpu-lease status
journalctl --user -u llama-server-qwen-proxy.service -n 20
```

The chat completion is the only test that proves the whole chain: it pays the cold load, takes the
lease, and answers through the alias the products show. A deny or a stall shows up in the journal,
not in the HTTP error.
