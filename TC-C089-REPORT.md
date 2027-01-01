# TC-C089 Report: Answer Picture Questions from the Picture, in One Call

- Lead: TC
- Run: TC-R428
- Change: TC-C089
- Fixes: TURN-51, TURN-52

## 1. Prompt Order Before TC-C089

Both share paths receive `memory` built by `context::prepare_keyed` (`crates/lucina-server/src/context.rs`), which joins sections in this order:
`metadata`, owner live-state/memory blocks (`about`, `presence`, `vocabulary`, `other_surface`, `trading`, `expansions`, `calendar`, `notes`, `attachments`, `tasks`, `shopping`, `reminders`, `delegations`, `parcels`, `notifications`), `recent` (`Recent chat turns:`), and `honcho` (Honcho memory, when enabled by policy).

Both paths receive `t.message` built by `share::share_message` (`crates/lucina-server/src/share/mod.rs`), which prints `[optional quick-action instruction]` + `Owner's question or note: "<note>"` (or `Note with the file: "<note>"`) **before** `<Shared content>...</Shared content>`.

Both paths format the user message with `Prompts::user_block(user_label, memory, message)` (`crates/lucina-server/src/prompts.rs`), which prints `User:`, then `Memory context:\n<memory>`, then optional `TURN_REPLY` (`replyTo`), then `Message:\n<message>`.

### One-call prompt (`share_turn::one_call` -> `Planner::generate_reply`) — BEFORE

1. **system text** (`messages[0]`, `role: "system"`):
   `Prompts::reply_system(...)` (date/time, public web rule, persona, persona background, memory/conciseness/recency/honesty/mail/readability/computer/consistency/timezone/language rules, `OWNER_LANGUAGE_RULE`) + `t.extra_system` (`SHARE_SYSTEM`, optional device facts, optional named-sources list) + `CONTENT_IS_MATERIAL` + optional `TURN_SYSTEM` (live game block via `with_turn_system`).
2. **memory** (`messages[1]`, `role: "user"`, inside `Memory context:`):
   metadata and owner live-state/memory blocks.
3. **recent conversation** (`messages[1]`, `role: "user"`, inside `Memory context:`):
   `Recent chat turns:` (clipped to the context policy budget), followed by Honcho **memory** when enabled.
4. *(optional `TURN_REPLY` quote, if `replyTo` was set)*
5. **his note** (`messages[1]`, `role: "user"`, start of `Message:`):
   `[optional quick-action instruction]` + `Owner's question or note: "<note>"`.
6. **Shared content** (`messages[1]`, `role: "user"`, end of `Message:`):
   `<Shared content>...</Shared content>`.

### Tool-loop prompt (`share_turn::run` -> `agent::run`) — BEFORE

1. **system text** (`messages[0]`, `role: "system"`):
   `Prompts::agent_system(...)` (wrapping `Prompts::reply_system(...)` with `t.extra_system`, `{scope}`, note/shopping/reminder tool rule, `CONTENT_IS_MATERIAL`, and tool-use guidance; `agent::run` may append a route hint when `cfg.router` is set).
2. **memory** (`messages[1]`, `role: "user"`, inside `Memory context:`):
   metadata and owner live-state/memory blocks.
3. **recent conversation** (`messages[1]`, `role: "user"`, inside `Memory context:`):
   `Recent chat turns:` (clipped to policy budget), followed by Honcho **memory** when enabled.
4. *(optional `TURN_REPLY` quote, if `replyTo` was set)*
5. **his note** (`messages[1]`, `role: "user"`, start of `Message:`):
   `[optional quick-action instruction]` + `Owner's question or note: "<note>"`.
6. **Shared content** (`messages[1]`, `role: "user"`, end of `Message:`):
   `<Shared content>...</Shared content>`.

On **both** paths before TC-C089, **his note** sat right after `Memory context:` / `Recent chat turns:` and *before* `<Shared content>...</Shared content>`, and neither prompt stated that the question is about the shared content while earlier conversation is background only.

## 2. Changes Made

Only `crates/lucina-server/src/chat/share_turn.rs` and `crates/lucina-server/tests/share.rs` were modified (`should_use_full_plan`, `Settings`, `chat.rs`, and `planner.rs` were left unchanged).

1. **Picture-only chat confidence floor (`crates/lucina-server/src/chat/share_turn.rs`)**:
   - Added `pub(crate) const PICTURE_CHAT_CONFIDENCE_MIN: f64 = 0.6;` with a comment explaining its scope.
   - Updated `answered_by_one_call` (which `one_call` gates on `t.picture_only`) so that when `should_use_full_plan(c, note, s)` rejects a verdict, a plain `"chat"` verdict (`c.intent == "chat"`, `c.reply_mode == "chat"`, `!c.needs_tools`) with `c.confidence >= PICTURE_CHAT_CONFIDENCE_MIN` still takes `one_call` **if and only if** `should_use_full_plan` succeeds when only `confidence_min` is lowered to `PICTURE_CHAT_CONFIDENCE_MIN`.
   - Every other rejection keeps today's rule and runs the loop: `needs_tools`, any other intent, `"unknown"`, `looks_like_actionable` text, `intent_router == false`, and non-`picture_only` shares.

2. **Share prompt ordering and focus sentence (`crates/lucina-server/src/chat/share_turn.rs`)**:
   - Added `QUESTION_ABOUT_SHARED`:
     `"The question is about the shared content, and the earlier conversation is background only."`
   - Kept `CONTENT_IS_MATERIAL` unchanged and included both `CONTENT_IS_MATERIAL` and `QUESTION_ABOUT_SHARED` in the system text of both `one_call` and `run`.
   - Added `prompt_message(message)` to place `<Shared content>...</Shared content>` before the note header (`Owner's question or note: ...` / `Note with the file: ...`, with any quick-action line), so both share prompts now end with:
     1. **system text** (`messages[0]`, including `CONTENT_IS_MATERIAL` and `QUESTION_ABOUT_SHARED`)
     2. **memory** and **recent conversation** (`messages[1]`, `Memory context:`)
     3. *(optional `TURN_REPLY`)*
     4. **Shared content** (`<Shared content>...</Shared content>`)
     5. **his note** (`Owner's question or note: "..."`)

## 3. Checks and Test Results

All cargo/rustfmt checks were run through `bq` with `TMPDIR=$HOME/scratch/tmp` on crate `lucina-server` only.

| Check | Command (via `bq`) | Result |
|---|---|---|
| Format check | `rustfmt --edition 2021 --check crates/lucina-server/src/chat/share_turn.rs crates/lucina-server/tests/share.rs` | **PASS** (exit 0) |
| Clippy | `cargo clippy -p lucina-server --no-deps --all-targets -- -D warnings` | **PASS** (exit 0, 0 warnings) |
| Lib unit tests | `cargo test -p lucina-server --lib` | **PASS** (1288 passed, 0 failed, 3 ignored) |
| Share integration tests | `cargo test -p lucina-server --test share` | **PASS** (36 passed, 0 failed) |

Note on `clippy` without `--no-deps`: running `cargo clippy -p lucina-server --all-targets -- -D warnings` without `--no-deps` lints workspace dependencies outside `lucina-server` and fails on pre-existing lints in `crates/lucina-agents/src/turn_watch.rs:83` (`clippy::question-mark`) and `crates/secretary-server/src/health_page.rs:504,572` (`clippy::write-with-newline`). With `--no-deps` (crate `lucina-server` only), `lucina-server` passes with `-D warnings`.

### New Tests Added (all PASS)

- `chat::share_turn::tests::picture_chat_verdict_takes_one_call_down_to_floor_and_keeps_other_guards` (`crates/lucina-server/src/chat/share_turn.rs`) — **ok**
- `chat::share_turn::tests::prompt_message_places_shared_content_before_note_and_keeps_material_guard` (`crates/lucina-server/src/chat/share_turn.rs`) — **ok**
- `picture_chat_at_071_uses_one_call_while_055_tools_actionable_and_mixed_run_loop` (`crates/lucina-server/tests/share.rs`) — **ok**
- `share_prompts_place_picture_and_note_after_earlier_conversation_on_both_paths` (`crates/lucina-server/tests/share.rs`) — **ok**

### Existing Share Unit & Integration Tests Verified (all PASS)

In `crates/lucina-server/src/chat/share_turn.rs` (lib suite):
- `chat::share_turn::tests::a_bare_file_keeps_the_focused_set_and_secrets_stay_out` — **ok**
- `chat::share_turn::tests::a_request_with_an_image_gets_her_full_tools` — **ok**
- `chat::share_turn::tests::a_share_turn_gets_no_juno_tool` — **ok**
- `chat::share_turn::tests::a_verdict_that_needs_tools_runs_the_loop_in_every_mode` — **ok**
- `chat::share_turn::tests::an_asking_note_is_seen_and_a_mentioning_note_is_not` — **ok**
- `chat::share_turn::tests::an_asking_note_still_gets_no_secret_tool` — **ok**
- `chat::share_turn::tests::the_busy_share_says_the_card_and_that_the_note_did_not_run` — **ok**
- `chat::share_turn::tests::the_secret_sentence_is_one_plain_line_in_the_reply_language` — **ok**
- `chat::share_turn::tests::the_share_reply_begins_with_the_secret_sentence_once` — **ok**
- `chat::share_turn::tests::the_verdict_alone_says_whether_words_answer_the_share` — **ok**

In `crates/lucina-server/tests/share.rs` (all 36 tests passed, including all 34 pre-existing tests and the 2 new tests above):
- `a_chat_reply_to_an_image_share_quotes_what_was_read` — **ok**
- `a_failed_append_still_processes_the_share` — **ok**
- `a_file_shared_while_the_library_is_down_gets_its_media_id_when_it_is_back` — **ok**
- `a_picture_share_that_wants_no_tool_never_runs_the_loop` — **ok**
- `a_picture_share_with_a_tool_note_runs_the_loop_and_only_plain_questions_take_one_call` — **ok**
- `a_quiet_voice_note_is_lifted_before_whisper_and_the_original_stays` — **ok**
- `a_request_with_an_image_has_her_full_tools` — **ok**
- `a_share_can_reply_to_an_earlier_message` — **ok**
- `a_shared_location_counts_toward_the_part_limit` — **ok**
- `a_silent_recording_with_an_on_device_transcript_is_logged_silent_but_the_reply_is_unchanged` — **ok**
- `a_silent_voice_note_gets_the_silent_reply_not_i_couldnt_hear_you` — **ok**
- `a_voice_note_shows_only_the_voice_note_never_its_file_name` — **ok**
- `a_voice_share_creates_no_memo` — **ok**
- `an_ambiguous_word_in_a_voice_note_goes_to_jev_and_fails_open` — **ok**
- `an_on_device_transcript_still_replies_and_its_level_is_recorded_off_the_critical_path` — **ok**
- `an_on_device_voice_note_gets_the_vocabulary_and_its_meanings` — **ok**
- `auth_validation_limits_and_library_without_llm` — **ok**
- `captioned_and_mixed_voice_notes_keep_the_share_turn` — **ok**
- `failed_or_empty_voice_transcription_asks_to_repeat_without_model` — **ok**
- `later_chat_turns_recall_earlier_attachments` — **ok**
- `long_voice_transcripts_skip_summary_and_reach_planner_without_timeline_caps` — **ok**
- `loud_voice_notes_are_not_touched` — **ok**
- `multipart_share_reads_everything_and_deduplicates_across_restart` — **ok**
- `other_files_keep_their_label_and_a_voice_part_never_adds_its_name` — **ok**
- `picture_chat_at_071_uses_one_call_while_055_tools_actionable_and_mixed_run_loop` — **ok**
- `recovery_finds_a_reply_far_behind_newer_items` — **ok**
- `redirects_recheck_addresses_and_media_outage_keeps_original` — **ok**
- `share_prompts_place_picture_and_note_after_earlier_conversation_on_both_paths` — **ok**
- `shared_text_about_secrets_is_not_the_owner_asking` — **ok**
- `shares_carry_who_asked_and_test_shares_stay_out_of_his_chat` — **ok**
- `slow_vision_costs_only_vision` — **ok**
- `the_device_locale_never_sets_the_reply_language` — **ok**
- `the_repeat_request_follows_the_language_of_his_caption` — **ok**
- `the_silent_reply_follows_the_language_of_his_caption_danish` — **ok**
- `voice_notes_use_typed_planner_and_preserve_one_pair_of_items` — **ok**
- `whisper_voice_audio_is_capped_at_ten_minutes` — **ok**

## 4. Known Failing Tests

None in `lucina-server --lib` or `lucina-server --test share` (0 failed).

Three pre-existing manual/external tests in `lucina-server --lib` remain marked `#[ignore]` and were not run:
- `video::fetch::tests::real_short`
- `video::visual::tests::manual_end_to_end`
- `video::zcode::tests::real_run`
