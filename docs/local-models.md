# Onboarding a local model on nezopt

Every local LLM or VLM weight that is downloaded has to reach three products by itself: **Lucina
Brain** (lucina-rs), **LucinaCode** (`oc-cli acp` behind `lucinacode-acp`, chosen from Secretary
Desktop, Web and iOS) and **Lucina Agents** (lucina-agentd). No client hardcodes a model and no
product is wired per weight: **the LucinaModel catalog is the single source of truth**, and a model
that lands in it is selectable everywhere.

Checked against this checkout on 2026-12-22. The catalog, the `~/bin` scripts and the two files
under `~/.config` are **out of tree**: they live on nezopt, the way the live settings are described
in [notes/raffy-provider-scan.md](notes/raffy-provider-scan.md). This document is the in-repo
description of the chain; `~/.claude/reference/local-models.md` on the host carries the operator
mirror of the checklist, including the measurements that cannot live in a public repo.

## The chain

```
~/models/lucinamodel/models/*.json       one entry per weight, measured on this card: window,
      │                                 aliases, modality, tier, size, lease, the effort it
      │  catalog.json indexes them      prefers, and the DeepSeek Harness fields
      ▼
~/bin/lucinamodel                        list · build · validate · scan · status · resolve
      │                                 the only tool that reads or writes the catalog
      ├──► ~/models/.nvme/<Model>       the weight itself, symlinked as ~/models/<Model>
      │                                 (PLE shards on /mnt/optane, cold weights on the MyBook)
      ▼
~/bin/llama-server-vulkan.sh             `lucinamodel resolve` gives the launch settings when a
      │                                 server starts: one code path, no arm per model. Each
      │                                 server runs under ~/bin/gpu-lease on the RX 7900 XTX
      ▼
~/bin/llama-server-qwen-proxy.py         the gateway: 127.0.0.1:11436, unit
      │  GET /v1/models → the catalog's entries, read per request, so an edit is live with no
      │  restart and no per-alias edit in the gateway
      ├──► Lucina Agents   ~/.config/lucina-agentd/acp.toml  [agents.lucinacode] models_url
      ├──► LucinaCode      ~/.local/bin/lucinacode-acp --model <id> --effort <off|low|medium|high|max>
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

The bytes are one half of a weight; the other half is its entry in the catalog (§2). A weight with
no entry is invisible to every product, and an entry with no bytes is a model a picker offers and no
run can start.

## 2 · The catalog: `/home/nez/models/lucinamodel/`

One JSON file per weight under `models/`, and `catalog.json` as the index — the ids and aliases the
products show, the entry each one is, and the order a picker lists them in. `~/bin/lucinamodel` is
the only thing that reads or writes it:

| Subcommand | What it does |
| --- | --- |
| `list` | the entries the catalog carries, as the products see them: id, aliases, window, modality, tier, size |
| `build` | turns a downloaded weight into an entry — the gguf's own metadata beside the measurement taken on this card — and writes `models/*.json` |
| `validate` | checks an entry, or the whole catalog, before it is served: the fields are plain data, the window and the lease are numbers, the aliases are clean ids, the bytes are where the entry says they are |
| `scan` | reconciles the catalog against `~/models/`: a weight with no entry, an entry with no bytes, a path that is a broken symlink |
| `status` | what the catalog says beside what the card is doing now — which servers are up, which lease each holds, which entry is the default |
| `resolve` | the read the launcher and the gateway make: an id or an alias in, the weight path, the measured window, the alias set, the sample settings and the lease out |

An entry is the record of one weight, and every downstream value comes from it — the gateway's
`/v1/models`, the launcher's launch, `lucinacode-acp`'s window and sampler settings, and what a
picker shows. No other file keeps a list of models:

- `context_window` — the window **measured** on this card at this quantisation, never the number the
  upstream advertises. It is what the gateway publishes and what `lucinacode-acp` sizes a run from.
- `aliases` — the ids every product shows and every `mode.env` names. A run may ask for a model
  under its id or under any of its aliases.
- `input`, `size_gib`, `storage_tier` — what a picker shows beside the window: text and/or image,
  how big the bytes are, which tier holds them.
- `default`, `default_reasoning` — which weight a run gets when it asks for none, and the reasoning
  effort that weight prefers.
- `lease_mb` — what the model claims from the GPU under `~/bin/gpu-lease`.
- The DeepSeek Harness fields (`gpu_gate`, `requestImagePixelBudget`, `retryPolicy`) — §8.

`build` writes the entry, `validate` is what makes it safe to serve, and `scan` is how a catalog
drifting from the disk is found.

## 3 · `~/bin/llama-server-vulkan.sh`

The only place a weight becomes a serving process, and it carries no `case` arm per model: it asks
`~/bin/lucinamodel resolve` for the settings of the id it was called with and launches on what the
entry says. The four values it needs are the entry's own:

- `CTX` — the measured context window, which the gateway publishes as `context_window` and what
  `lucinacode-acp` sizes a run from.
- `ALIASES` — the ids the gateway answers for this weight. These are the strings every product
  shows and every `mode.env` names, so the alias set is the model's public identity.
- `SAMPLE` — the sampler settings that fit the checkpoint (the temperature, top-p and thinking
  flags a given build was measured with).
- `LEASE_MB` — what the model claims from the GPU under `~/bin/gpu-lease`.

A new model is a catalog entry, not an edit here: `build` writes it, `validate` checks it, and the
next call launches it. What stays measured by hand is the window and the sample, because no file
carries a measurement of this card.

The budget is 24,560 MiB on the RX 7900 XTX with a 1,024 MiB reserve, and the lease is shared with
the other holders on the card: `lucina-vision` 11,000 MiB
([crates/lucina-server/src/share/vision.rs:270](../crates/lucina-server/src/share/vision.rs)),
`prompter` 1,200 MiB ([docs/prompter.md](prompter.md)), `media-prepare` 512 MiB
([docs/media-library.md](media-library.md)). A `LEASE_MB` that leaves no room for the model that
runs beside it does not fail at once: the other job is denied and shows it as
`budget: held …` in its own log.

These machine facts (the card, this budget, the leases, the runtimes and the gateways) have one
reviewed source: `lucina-house.json` **in the server's data directory** — host config, so it is not
repo content, and `deploy/facts/lucina-house.example.json` is only its shape with invented values.
The installer **seeds nothing**: that example is copied nowhere and read by no shipped binary (the
facts tests open it from the tree to check its shape), and it carries
`"example": true` so that if one somehow lands in the data directory the server reads it as if no
facts file existed and says this server has no house facts sheet it may read — none installed, or one
that still marks itself as the example — rather than presenting an
invented machine as the owner's. `LUCINA_HOUSE_FACTS_DIR` **wins outright**: set, the sheet is that
directory's `lucina-house.json` and the data directory is not consulted; unset, the sheet is always
`<data dir>/lucina-house.json`. There is no third choice — no checkout path is ever a default, and the
tree holds the example and nothing else. One function resolves the directory
(`lucina_tools::tools::house::facts_dir_from`), the registration and the refresh are both handed the
same `cfg.data_dir` and resolve through it, so the sheet the agent reads is the file the refresh wrote
(N8) rather than one of two locations that only agree while nobody sets anything.
`crates/lucina-server/src/facts.rs` reads the file and `refresh` rewrites only a gateway's `models`
and its `refreshed_at`, inside the file's own text; `house_facts` renders the sheet and says how old
each list is. The `## Boundaries` block leads every output, the warnings come next and the facts after
them, and the whole answer is bounded, so no clip
from the end can remove the owner's rules or the line that says the file is wrong here; those rules are constants in code, and a `false` written
into the file's `boundaries` is read as "not mine to decide", never as a switch.
This section and `crates/lucina-server/src/device.rs` (`MACHINES`) are its two documented consumers,
and `cargo test -p lucina-server --lib facts` keeps the example a shape and the refresh honest.
`the_installed_sheet_agrees_with_the_owner_machines` is the drift check between them: it asks the one
resolver (`facts_dir`, with `LUCINA_DATA_DIR` as its data directory) where the sheet is rather than
reading a setting of its own, then fails if a machine named in `MACHINES` is missing from the installed
sheet. Because the sheet is host config the operator runs it on `nezopt`
(`cargo test -p lucina-server --lib facts -- installed_sheet`), beside the 2-minute health timer —
where no directory is named, or nothing is installed in it, it prints a skip and passes. An exported
`LUCINA_HOUSE_FACTS_DIR` therefore makes it check exactly the file the server reads, and no test of this
module writes where the owner keeps his sheet (N8).

## 4 · `~/bin/llama-server-qwen-proxy.py` — the gateway

`127.0.0.1:11436`, a systemd user unit (`llama-server-qwen-proxy.service`), one key bearer shared
with its callers (`~/.config/llama-server-api.key`, or `QWEN_OPENAI_API_KEY` in
`~/.config/qwen-openai.env`; the key is host-side and never goes in this repo). It starts the
underlying `llama-server` on demand and stops it when idle, so a first call is a cold load.

- `GET /v1/models` reads the catalog when the request comes and answers the entries it carries, so a
  catalog edit is live on the next call: no restart, and no per-alias edit in the gateway. The
  answer is OpenAI-style `{"data":[ … ]}`, one entry per model, and beside `id` and
  `context_window` an entry carries `label`, `input`, `storage_tier`, `size_gib`, `default`,
  `default_reasoning` and `aliases` — what agentd shows a picker and what `lucinacode-acp` sizes a
  run from. `lease_mb` stays host-side: it is the launcher's number, not a client's.
- `context_window` is the field both agentd and `lucinacode-acp` read, so a weight with no catalog
  entry is invisible everywhere downstream — that is the whole integration.
- `DENSE_MODELS` carries the ids served on the dense path; a new alias that belongs there is added
  in the same change as its catalog entry.
- The gateway stays on loopback. Every consumer enforces it: agentd refuses a non-loopback
  `models_url` ([crates/lucina-agentd/src/providers/acp.rs:165](../crates/lucina-agentd/src/providers/acp.rs)),
  Secret Keep and Vault ingest refuse any other address, and a remote caller reaches it only through
  the tailnet fence for `nezopt:11436` (deploy/tetris, deploy/surya).

## 5 · Lucina Agents (lucina-agentd)

Nothing per model to add: [deploy/lucina-agentd/acp.toml](../deploy/lucina-agentd/acp.toml)
(installed as `~/.config/lucina-agentd/acp.toml`) already points the agent at the gateway list.

```toml
[agents.lucinacode]
label = "Local Models (LucinaCode)"
command = ["/home/nez/.local/bin/lucinacode-acp", "--model", "{model}", "--effort", "{effort}"]
default_model = "qwen3.8:27b-q4-72k"
models_url = "http://127.0.0.1:11436/v1/models"
```

`{model}` and `{effort}` are filled from the run: the model it asked for, and the reasoning effort it
asked for. A missing value takes its flag with it, so a run that asked for no effort is never handed
an `--effort` with nothing after it
([acp.rs:828](../crates/lucina-agentd/src/providers/acp.rs)).

agentd fetches that list in the background at start and again once the cache is 60 s old and the
providers are asked, and advertises it on `GET /providers` (and through lucina-rs on
`/v1/agents/providers`). A rich entry is read into what a person picks on: the `label` (or `name`) as
the model's name, one short line — `128k · Vision · nvme+optane · 32.1G` from the window, the
modality, the tier and the size — `isDefault`, and `defaultThinkingOptionId` when
`default_reasoning` names one of the five efforts
([acp.rs:297](../crates/lucina-agentd/src/providers/acp.rs),
[acp.rs:345](../crates/lucina-agentd/src/providers/acp.rs),
[acp.rs:355](../crates/lucina-agentd/src/providers/acp.rs)). An entry with nothing but
`context_window` is said the way it always was (`context 122880 tokens`), so a gateway that answers
less reads the same as before. The agent's own `default_model` wins over an entry's `default`.

A **new** run is refused when the list carries its model under neither its id nor one of its aliases,
and the refusal offers the canonical ids rather than the aliases
([acp.rs:501](../crates/lucina-agentd/src/providers/acp.rs),
[acp.rs:565](../crates/lucina-agentd/src/providers/acp.rs)). A resume is not judged: it carries the
model its session was created with. Edit `default_model` only to change what a run gets when it asks
for none.

## 6 · LucinaCode (lucinacode-acp, oc-cli)

[deploy/lucina-agentd/lucinacode-acp.sh](../deploy/lucina-agentd/lucinacode-acp.sh) (installed as
`~/.local/bin/lucinacode-acp`) takes the id agentd advertised as `--model <id>` and the effort as
`--effort <off|low|medium|high|max>`, sets `OC_MODEL=openai/<id>`, and sizes the run from the same
loopback `/v1/models` in **one** ask, so the window and the effort come out of the same answer:

- `OC_CONTEXT_WINDOW` is that model's measured `context_window`, taken at its word up to 131,072 —
  past that the card cannot hold the KV cache of these quants beside the other lease holders. The
  model is matched under its id or under any alias the gateway answers it for.
- `OC_COMPACT_BUFFER` is 40% of the window, so the harness compacts at 60% of it (§8).
- A model the list does not carry, a window that is not a number, and a gateway that cannot be asked
  within 2 s leave the base settings: 81,920 with a 32,768 buffer.
- The effort becomes `OC_EXTRA_BODY`
  ([lucinacode-acp.sh:36](../deploy/lucina-agentd/lucinacode-acp.sh)): thinking on with the budget
  the effort carries — 1,024 (low), 4,096 (medium), 8,192 (high), 16,384 (max) — at the sample the
  weights were measured with; or thinking **off** with a colder and stricter one (temperature 0.7,
  top-p 0.8, presence penalty 1.5). An effort that is none of the five is refused with a message and
  exit 2, from the command line and from the environment alike, and nothing reaches `oc-cli`.

`LUCINACODE_MODELS_URL` points it at another gateway on this machine: only `127.0.0.1`, `localhost`
or `[::1]` are asked, and anything else is refused with a message and the base settings stand.

The clients need no change: secretary-server maps `/v1/agents/providers` to agentd's `/providers`
([crates/secretary-server/src/agents.rs:684](../crates/secretary-server/src/agents.rs)), the Web
picker renders whatever list the provider reports
([web/src/components/agents/Pages.tsx:89](../web/src/components/agents/Pages.tsx)), secretary-mcp
reads the same route, and Desktop and iOS pick from what they are shown. A model in the catalog is
selectable on all three; nothing has to be released for it to appear.

## 7 · Lucina Brain (lucina-rs)

`~/.config/lucina-rs/mode.env` names the catalog ids each surface uses. These do not read
`/v1/models`: the id has to be one the catalog carries, or the call fails.

| Surface | Variables | Today's default |
| --- | --- | --- |
| Secret Keep and the About-you extractor | `LUCINA_SECRET_KEEP_QWEN_MODEL`, `LUCINA_SECRET_KEEP_QWEN_URL` (+ `LUCINA_ABOUT_QWEN_URL`) | `qwen3.8:27b-128k` on `http://127.0.0.1:11436/v1` ([secret_keep/local.rs:30-34](../crates/lucina-server/src/secret_keep/local.rs), [about/extract.rs:36](../crates/lucina-server/src/about/extract.rs)) |
| Notebooks | `LUCINA_NOTEBOOKS_QWEN_MODEL`, `LUCINA_NOTEBOOKS_QWEN_URL` | same ([notebooks.rs:74-75](../crates/lucina-server/src/notebooks.rs), [design/notebooks-api.md](design/notebooks-api.md)) |
| Vault ingest | `LUCINA_VAULT_INGEST_MODEL`, `LUCINA_VAULT_INGEST_QWEN_URL` | `qwen3.8:27b-q4-72k` ([design/vault-ingest.md](design/vault-ingest.md)) |
| Vision, for a multimodal weight | `LUCINA_VISION_MODEL`, `LUCINA_VISION_MMPROJ` (gguf paths) | gemma-4-12b-it-qat ([docs/share.md](share.md), [deploy/lucina-rs/share.env.example](../deploy/lucina-rs/share.env.example)) |
| Her turns | `LUCINA_MODEL_PROVIDER` with that provider's `*_MODEL` | the free Qoder CLI lane, the other free models behind it; DeepSeek answers only when he names it ([config.rs:721](../crates/lucina-server/src/config.rs), [design/qoder-provider.md](design/qoder-provider.md)) |

Set the line, back it up first, then `systemctl --user restart lucina-rs` — the running service
keeps the environment it started with.

## 8 · The DeepSeek Harness in the pipeline

The harness that runs these weights asks four things of a model, and each travels in its catalog
entry to the place that reads it:

- **`reasoning_effort`, end to end.** A run's thinking option reaches the agent as
  `thinking_option_id` — the `defaultThinkingOptionId` a picker offers, or what the person chose.
  agentd checks it as data before handing it over: at most 32 bytes of letters, digits, `_` and `-`,
  and anything else is dropped, so the agent runs with the effort it would have used anyway
  ([acp.rs:275](../crates/lucina-agentd/src/providers/acp.rs)). The effort then goes to the start
  script twice — as `{effort}` on the command line and as `LUCINACODE_REASONING_EFFORT` in its
  environment, so an agent whose command line carries no placeholder still gets it
  ([acp.rs:865](../crates/lucina-agentd/src/providers/acp.rs)). `lucinacode-acp.sh` settles on the
  first of `--effort`, the environment, the entry's `default_reasoning`, `medium`, and builds the
  sampler settings from it (§6). What the session started with is what `runtime_info` reports back,
  so a client shows the effort the turn runs on.
- **`gpu_gate`.** The VRAM headroom a switch to this weight needs beside the holders already on the
  card. It is read with the lease when a server is launched, so a weight that does not fit is not
  started and the run stays on the one that is loaded.
- **`requestImagePixelBudget`.** The pixel budget a request's images are downscaled to before the
  call, so an attachment cannot cost more context or VRAM than the weight was measured with.
- **`retryPolicy`.** What the harness does when a call fails — how many tries, and which failures are
  worth another — per weight, from the entry.
- **60% compaction.** `lucinacode-acp.sh` sizes a run from the entry's window and leaves the buffer
  at 40% of it, so the harness compacts at 60%: a turn never reaches the end of its context with
  nothing left to write. The buffer moves with the window — 13,107 of a 32,768 model, 52,428 of a
  131,072 one — which is why a small weight narrows the run and its compaction together.

Only the effort and the compaction are in this repository. `gpu_gate`, `requestImagePixelBudget` and
`retryPolicy` are read host-side, from the entry, by the launcher and the harness; this document says
what each is for, not where its code lives.

## Onboarding checklist

1. Land the weight in `~/models/.nvme/<Model>/`, check its sha256 against the source, and symlink
   `~/models/<Model>` to it. PLE shards go to `/mnt/optane/`.
2. `~/bin/lucinamodel build` its entry from the weight and the measurement taken on this card: the
   measured window, the `ALIASES` the products will show, the modality, the tier, the size, a
   `lease_mb` that fits beside the other holders, the effort it prefers, and the harness fields (§8).
3. `~/bin/lucinamodel validate` the entry, then `scan` to confirm the catalog and the disk agree and
   `status` to see what the card is holding.
4. The gateway takes no edit and no restart: `/v1/models` reads the catalog per request. `DENSE_MODELS`
   in `~/bin/llama-server-qwen-proxy.py` is the only place a weight still needs a hand, and only when
   it is served on the dense path.
5. Read the list back (**Verify**, below), then smoke one completion.
6. Leave acp.toml alone unless this weight becomes the default; `default_model` is the only line
   there that a new model changes. Restart the daemon and read `lagent providers --json`.
7. Nothing in `lucinacode-acp.sh`: check the sizing instead — a run takes the entry's window, capped
   at 131,072, a buffer of 40% of it, and the effort the picker offers.
8. Move the ids in `mode.env` for the Brain surfaces that should use the new weight, and restart
   lucina-rs.
9. Open the model picker on Web, Desktop and iOS and confirm the new id is offered, that an alias of
   it starts a turn, and that the thinking option a client picks is the one the turn runs on.
10. When a weight is retired: drop its catalog entry first, so no client can pick a dead model, then
    move the bytes to `~/mnt/mybook/nezopt-offload/models/`.

## Verify

The catalog carries it, and `resolve` answers it the way the launcher reads it:

```sh
~/bin/lucinamodel list
~/bin/lucinamodel resolve <alias>
~/bin/lucinamodel status
```

The gateway serves it, with the measured window and the effort it prefers:

```sh
curl -fsS http://127.0.0.1:11436/v1/models | jq '.data[] | {id, label, context_window, default_reasoning, aliases}'
```

agentd advertises it, and says whether it is the default and which effort it prefers:

```sh
lagent providers --json | jq '.[] | select(.id=="lucinacode") | .models[] | {id, label, description, isDefault, defaultThinkingOptionId}'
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
not in the HTTP error. An alias that is refused, or a picker that offers a model no run can start, is
a catalog that drifted from the disk: `scan` finds it.
