//! What a call did is asked of the tool, once, for every tool (TC-C045 fix 9, decisions 1 and 8).
//!
//! One table per tool that is not `SideEffect::None`, over every answer its own `call` builds —
//! the reads included, so a read is never counted as a change. `ok == false` is never asked: the
//! loop skips a failed call before this method runs, so no row here is a tool's error.
//! `meshy`'s table is in its own file, where building the tool needs its mock service.

use lucina_tools::tools::{
    about_me::{AboutMeTool, AboutMemory},
    avatar::AvatarOutfitTool,
    browser::BrowserTool,
    calendar::CalendarTool,
    computer::ComputerTool,
    delegate::{
        AskChatgptTool, AskClaudeTool, AskGrokTool, DelegateTool, DelegationCancelTool,
        DelegationJobsTool,
    },
    drive::DriveTool,
    flaw::FlawTool,
    juno::{
        JunoBashTool, JunoBrowserTool, JunoCallTool, JunoEventsTool, JunoScreenshotTool,
        JunoToolsTool,
    },
    mail::MailTool,
    media::MediaTool,
    memos::MemosTool,
    notes::NotesTool,
    notify::NotifyTool,
    ops::OpsTool,
    parcels::ParcelTool,
    plugins::{
        InstagramNewTool, InstagramProfileTool, InstagramSaveLatestTool, InstagramStoriesTool,
        InstagramUnwatchTool, InstagramWatchTool, InstagramWatchlistTool, PixivRankingTool,
        PixivSearchTool, SaveToGalleryTool,
    },
    reach::{
        LucinaAgentsTool, MessageClaudeTool, MessageGrokTool, MessageMistralTool, ReachThreadsTool,
    },
    reminders::RemindersTool,
    root_exec::RootExecTool,
    secret_keep::{SecretKeepTool, SecretKeeper, SecretProjectTool, SecretScanTool},
    secret_request::{SecretAsker, SecretRequestTool},
    secret_tile::{SecretCardOpener, SecretCardTool},
    shopping::ShoppingTool,
    tasks::TasksTool,
    telegram::TelegramTool,
    whatsapp::WhatsAppTool,
};
use lucina_tools::{CallOutcome, Tool};
use serde_json::{json, Value};

/// One tool, every answer kind its `call` builds.
macro_rules! table {
    ($tool:expr, $($what:literal => ($args:expr, $out:expr) = $want:expr),* $(,)?) => {
        $(
            {
                let (a, o): (Value, Value) = ($args, $out);
                assert_eq!($tool.outcome(&a, &o), $want, concat!("row: ", $what));
            }
        )*
    };
}

fn changed() -> CallOutcome {
    CallOutcome::Changed
}
fn nothing() -> CallOutcome {
    CallOutcome::Nothing
}
fn unconfirmed() -> CallOutcome {
    CallOutcome::Unconfirmed
}

// The fakes only ever answer: `outcome` reads the tool's own arguments and output, never the backend.
struct Silent;

#[async_trait::async_trait]
impl AboutMemory for Silent {
    async fn act(&self, _: &str, _: &str, _: Value) -> Result<Value, String> {
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl SecretKeeper for Silent {
    async fn keep(&self, _: &str, _: Value) -> Result<Value, String> {
        Ok(json!({}))
    }
    async fn status(&self, _: &str) -> Result<Value, String> {
        Ok(json!({}))
    }
    async fn scan(&self, _: &str) -> Result<Value, String> {
        Ok(json!({}))
    }
    async fn project(&self, _: &str, _: Value) -> Result<Value, String> {
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl SecretCardOpener for Silent {
    async fn open(&self, _: &str, _: Value) -> Result<Value, String> {
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl SecretAsker for Silent {
    async fn ask(&self, _: &str, _: Value) -> Result<Value, String> {
        Ok(json!({}))
    }
}

#[test]
fn about_me_outcome_table() {
    let t = AboutMeTool {
        memory: std::sync::Arc::new(Silent),
    };
    table! { t,
        // about_me(action="lookup") answers with the facts that hold: a read (about_me.rs).
        "lookup" => (json!({"action": "lookup", "query": "bike"}), json!({"facts": [{"id": 1, "text": "has a bike"}]})) = nothing(),
        "add" => (json!({"action": "add", "text": "has a bike"}), json!({"id": 1, "ok": true})) = changed(),
        "update" => (json!({"action": "update", "id": 1, "text": "two bikes"}), json!({"id": 1, "ok": true})) = changed(),
        "confirm" => (json!({"action": "confirm", "id": 1}), json!({"id": 1, "ok": true})) = changed(),
        "end" => (json!({"action": "end", "id": 1}), json!({"id": 1, "ok": true})) = changed(),
        "retract" => (json!({"action": "retract", "id": 1}), json!({"id": 1, "ok": true})) = changed(),
    }
}

#[test]
fn avatar_outcome_table() {
    table! { AvatarOutfitTool,
        // The read: the outfit list, no `ok` at all (avatar.rs:184).
        "outfits" => (json!({"action": "outfits"}), json!({"outfits": ["coat"]})) = nothing(),
        // Wearing something, named in the arguments the call was built with (avatar.rs:241).
        "outfit" => (json!({"outfit": "coat"}), json!({"ok": true, "outfit": "coat", "settings": {}})) = changed(),
        "hair" => (json!({"hair": "short"}), json!({"ok": true, "hair": "short", "settings": {}})) = changed(),
        // A preview with nothing chosen changes nothing.
        "nothing worn" => (json!({}), json!({"ok": true, "settings": {}})) = nothing(),
    }
}

#[test]
fn browser_outcome_table() {
    table! { BrowserTool,
        "status" => (json!({"action": "status"}), json!({"action": "status", "running": true})) = nothing(),
        "tree" => (json!({"action": "tree"}), json!({"action": "tree", "nodes": []})) = nothing(),
        "find" => (json!({"action": "find", "text": "carve"}), json!({"action": "find", "hits": []})) = nothing(),
        "tabs" => (json!({"action": "tabs"}), json!({"action": "tabs_list", "tabs": []})) = nothing(),
        "screenshot" => (json!({"action": "screenshot"}), json!({"action": "screenshot", "path": "shots/x.png"})) = nothing(),
        "console" => (json!({"action": "console"}), json!({"action": "console", "lines": []})) = nothing(),
        "inspect" => (json!({"action": "inspect"}), json!({"action": "inspect", "html": ""})) = nothing(),
        // `wait` waits: decision 2 puts it with the reads.
        "wait" => (json!({"action": "wait", "ms": 500}), json!({"action": "wait"})) = nothing(),
        "navigate" => (json!({"action": "goto", "url": "https://example.com"}), json!({"action": "goto", "url": "https://example.com"})) = changed(),
        "click" => (json!({"action": "click", "ref": "e3"}), json!({"action": "click"})) = changed(),
        "type" => (json!({"action": "type", "text": "hi"}), json!({"action": "type"})) = changed(),
    }
}

#[test]
fn calendar_outcome_table() {
    table! { CalendarTool,
        "list" => (json!({"action": "list"}), json!({"events": [{"id": "e1"}], "sources": {}})) = nothing(),
        // create that made the event (calendar.rs:481).
        "created" => (json!({"action": "create"}), json!({"created": true, "event": {"id": "e1"}})) = changed(),
        // create that did not make it: the clash answer (calendar.rs:588).
        "created false" => (json!({"action": "create"}), json!({"created": false, "clash": {"id": "e2"}})) = nothing(),
        // review 9, finding 5: not created, filed as a proposal he confirms in Secretary → Links
        // (calendar.rs:590). The event is not in his calendar, so the call is not one that ran.
        "proposed" => (json!({"action": "create"}), json!({"created": false, "proposed": true, "proposalId": "p1", "instruction": "Not created: …"})) = nothing(),
        "moved" => (json!({"action": "move"}), json!({"moved": true, "event": {"id": "e1"}})) = changed(),
        "deleted" => (json!({"action": "delete"}), json!({"deleted": true, "id": "e1", "undone": {}})) = changed(),
    }
}

#[test]
fn computer_outcome_table() {
    table! { ComputerTool,
        // A screenshot is a look, whatever the answer carries (computer.rs:239).
        "screenshot" => (json!({"action": "screenshot"}), json!({"sandbox": "x", "image": "…"})) = nothing(),
        "tools" => (json!({"action": "tools"}), json!({"sandbox": "x", "tools": "list"})) = nothing(),
        // The forwarded driver tools: the answer carries the driver's text, so the name comes from
        // the arguments (computer.rs:219).
        "look tool" => (json!({"action": "tool", "tool": "list_windows", "args": {}}), json!({"sandbox": "x", "output": "2 windows"})) = nothing(),
        "acting tool" => (json!({"action": "tool", "tool": "click", "args": {}}), json!({"sandbox": "x", "output": "clicked"})) = changed(),
        "sandbox command" => (json!({"action": "run", "cmd": "ls"}), json!({"sandbox": "x", "output": "src"})) = changed(),
    }
}

#[test]
fn ask_claude_outcome_table() {
    handed_over_table(&AskClaudeTool);
}

#[test]
fn ask_grok_outcome_table() {
    handed_over_table(&AskGrokTool);
}

#[test]
fn ask_chatgpt_outcome_table() {
    handed_over_table(&AskChatgptTool);
}

#[test]
fn delegate_outcome_table() {
    handed_over_table(&DelegateTool);
}

/// The delegation answers (`delegate.rs:222`, `:227` and the engine's `JobStatus` as `chat_result`
/// writes it): a job an agent was really given changed something; a refusal, an error, a hand-over the
/// self-review skipped and an answer that names no job did not (review 9, finding 4).
fn handed_over_table(t: &dyn Tool) {
    table! { t,
        "started" => (json!({"task": "dig"}), json!({"status": "running", "job_id": "j1"})) = changed(),
        "done" => (json!({"task": "dig"}), json!({"status": "done", "answer": "here"})) = changed(),
        "refused" => (json!({"task": "dig"}), json!({"status": "refused", "why": "too big"})) = nothing(),
        "error" => (json!({"task": "dig"}), json!({"status": "error", "error": "agentd down"})) = nothing(),
        // engine.rs:658: the self-review stored a job and asked no one.
        "skipped" => (json!({"task": "dig"}), json!({"status": "skipped", "jobId": "j1", "why": "you can answer it"})) = nothing(),
        // An answer that says nothing about a job is not evidence that one started.
        "no status" => (json!({"task": "dig"}), json!({"answer": "here"})) = nothing(),
    }
}

#[test]
fn delegation_jobs_outcome_table() {
    table! { DelegationJobsTool,
        // The jobs list is a read (delegate.rs:477).
        "jobs" => (json!({}), json!({"jobs": [{"id": "j1", "status": "running"}]})) = nothing(),
        "none" => (json!({}), json!({"jobs": []})) = nothing(),
    }
}

#[test]
fn delegation_cancel_outcome_table() {
    table! { DelegationCancelTool,
        "cancelled" => (json!({"job_id": "j1"}), json!({"status": "cancelled", "job_id": "j1"})) = changed(),
        // It answered, but the job was already past the point of cancelling (delegate.rs:531).
        "not cancelled" => (json!({"job_id": "j1"}), json!({"status": "not_cancelled", "why": "done"})) = nothing(),
    }
}

#[test]
fn drive_outcome_table() {
    table! { DriveTool,
        // The reads carry the file or the folder, never a `done` (drive.rs:281, 300, 317).
        "account" => (json!({"action": "list"}), json!({"account": "g", "files": []})) = nothing(),
        "file" => (json!({"action": "read", "id": "f1"}), json!({"file": {"name": "x.pdf"}, "text": "hi"})) = nothing(),
        // A change answers with the verb of what happened (drive.rs:426).
        "trashed" => (json!({"action": "trash", "id": "f1"}), json!({"ok": true, "done": "trashed", "file": {}})) = changed(),
        "moved" => (json!({"action": "move", "id": "f1"}), json!({"ok": true, "done": "moved", "file": {}})) = changed(),
        // An upload answers with `created` (drive.rs:372), the verb of the file that is now in his
        // Drive: `drive` is `SideEffect::Local`, so a gate that read the class would never ask it.
        "uploaded" => (json!({"action": "upload", "name": "notes.md"}), json!({"ok": true, "done": "created", "file": {"id": "f2"}})) = changed(),
        // A `done` that says nothing is not a change.
        "empty verb" => (json!({"action": "move", "id": "f1"}), json!({"ok": true, "done": "", "file": {}})) = nothing(),
    }
}

#[test]
fn flaw_outcome_table() {
    table! { FlawTool,
        "search" => (json!({"action": "search", "query": "gate"}), json!({"flaws": []})) = nothing(),
        "status" => (json!({"action": "status", "id": "f1"}), json!({"id": "f1", "state": "open"})) = nothing(),
        "matrix" => (json!({"action": "matrix"}), json!({"rows": []})) = nothing(),
        "filed" => (json!({"action": "file", "title": "gate"}), json!({"id": "f2", "state": "open"})) = changed(),
        "closed" => (json!({"action": "close", "id": "f2"}), json!({"id": "f2", "state": "closed"})) = changed(),
    }
}

#[test]
fn juno_tools_outcome_table() {
    table! { JunoToolsTool,
        "tools" => (json!({}), json!({"tools": ["list_windows"], "text": "…"})) = nothing(),
    }
}

#[test]
fn juno_screenshot_outcome_table() {
    table! { JunoScreenshotTool,
        "screen" => (json!({}), json!({"tool": "screenshot", "text": "Gallery is open", "image": true})) = nothing(),
    }
}

#[test]
fn juno_events_outcome_table() {
    table! { JunoEventsTool,
        "events" => (json!({"since": "2026-12-01"}), json!({"tool": "events", "events": [], "lost": 0})) = nothing(),
    }
}

#[test]
fn juno_call_outcome_table() {
    table! { JunoCallTool,
        // A plain device tool is a read (juno.rs:717 `answer`).
        "plain tool" => (json!({"tool": "list_windows", "arguments": {}}), json!({"tool": "list_windows", "text": "2 windows"})) = nothing(),
        "dir listing" => (json!({"tool": "list_dir", "arguments": {"path": "~"}}), json!({"tool": "list_dir", "text": "src"})) = nothing(),
        // A risky one changes something (juno.rs:403 `risky`).
        "risky tool" => (json!({"tool": "reboot", "arguments": {}}), json!({"tool": "reboot", "text": "rebooting"})) = changed(),
        // Off limits is decided before risky, and a call that ran is never the read it looks like
        // (juno.rs:245 `off_limits`: the boot disks).
        "off limits" => (json!({"tool": "delete_file", "arguments": {"path": "/dev/ufs0lun1"}}), json!({"tool": "delete_file", "text": "gone"})) = changed(),
        // An `intent` runs a driver method the wrapper's class hides: the answer never says whether it
        // changed anything, so the effect is not taken as absent — `Unconfirmed`, not `Nothing`. Only a
        // name in `KNOWN_READ_TOOLS` (juno.rs) is read as the look its own arguments show (→ `nothing`).
        "intent" => (json!({"tool": "intent", "arguments": {"name": "notes.create"}}), json!({"tool": "intent", "text": "Created the note."})) = unconfirmed(),
        "read intent" => (json!({"tool": "intent", "arguments": {"name": "list_apps"}}), json!({"tool": "intent", "text": "3 apps"})) = nothing(),
        // A call parked on a decision sent nothing (juno.rs:754).
        "awaiting decision" => (json!({"tool": "reboot", "arguments": {}}), json!({"decision_id": "d1", "text": "asked him"})) = nothing(),
        "no tool named" => (json!({"tool": "reboot", "arguments": {}}), json!({"text": "no echo of the tool"})) = nothing(),
    }
}

#[test]
fn juno_bash_outcome_table() {
    table! { JunoBashTool,
        // A command of only look programs is a read (juno.rs:340 `looks_only_command`).
        "ls" => (json!({"command": "ls -la ~/"}), json!({"tool": "bash", "text": "src"})) = nothing(),
        "pipeline of looks" => (json!({"command": "cat x.txt | wc -l"}), json!({"tool": "bash", "text": "12"})) = nothing(),
        "git push" => (json!({"command": "git push"}), json!({"tool": "bash", "text": "ok"})) = changed(),
        "rm outside home" => (json!({"command": "rm -rf /data/tmp/x"}), json!({"tool": "bash", "text": ""})) = changed(),
        "awaiting decision" => (json!({"command": "git push"}), json!({"decision_id": "d1", "text": "asked him"})) = nothing(),
    }
}

#[test]
fn juno_browser_outcome_table() {
    table! { JunoBrowserTool,
        // The ops that only ask the page (juno.rs:1972 `BrowserOp`), answered with the driver tool
        // that ran.
        "read" => (json!({"op": "read"}), json!({"tool": "ui_tree", "text": "the page", "version": "v42"})) = nothing(),
        "find" => (json!({"op": "find", "query": "carve"}), json!({"tool": "ui_find", "text": "2 hits"})) = nothing(),
        "wait" => (json!({"op": "wait", "for": "load"}), json!({"tool": "browser_wait", "text": "settled"})) = nothing(),
        // A page loaded and a control used moved what is on the laptop's screen.
        "open" => (json!({"op": "open", "url": "https://example.com"}), json!({"tool": "browser_open", "text": "loaded"})) = changed(),
        "click" => (json!({"op": "click", "id": "n3"}), json!({"tool": "ui_act", "text": "done", "action": "act_1"})) = changed(),
        "type" => (json!({"op": "type", "id": "n4", "value": "hi"}), json!({"tool": "ui_act", "text": "done"})) = changed(),
        // A password field is refused in the answer, which names this tool instead of the driver
        // tool it would have called (juno.rs:2173 `secret`).
        "secret refused" => (json!({"op": "type", "id": "n5", "value": "x"}), json!({"tool": "juno_browser", "text": "…"})) = nothing(),
        "awaiting decision" => (json!({"op": "click", "id": "n3"}), json!({"decision_id": "d1", "text": "waiting on decision d1"})) = nothing(),
    }
}

#[test]
fn mail_outcome_table() {
    table! { MailTool,
        // The reads (mail.rs:308, 331, 346, 351, 357, 366).
        "list" => (json!({"action": "list"}), json!({"account": "g", "messages": []})) = nothing(),
        "read" => (json!({"action": "read", "id": "m1"}), json!({"account": "g", "id": "m1", "text": "hi"})) = nothing(),
        "attachment" => (json!({"action": "attachment"}), json!({"account": "g", "id": "m1", "text": "bytes"})) = nothing(),
        "folders" => (json!({"action": "folders"}), json!({"account": "g", "text": "INBOX"})) = nothing(),
        // The send (mail.rs:374).
        "sent" => (json!({"action": "send", "to": "a@b.c"}), json!({"sent": true, "account": "g", "to": "a@b.c"})) = changed(),
        // A send that says it did not go is not asked (ok == false), but the answer kind is pinned.
        "not sent" => (json!({"action": "send"}), json!({"sent": false})) = nothing(),
    }
}

#[test]
fn media_outcome_table() {
    let t = MediaTool::new();
    table! { t,
        // The reads: a search, one item, the album list (media.rs:904, 1116, 1161).
        "search" => (json!({"action": "search"}), json!({"items": [{"id": "i1", "album": "Rome"}], "total": 1})) = nothing(),
        "read" => (json!({"action": "read", "item_id": "i1"}), json!({"item": {"id": "i1"}, "source": "picture", "content": "a beach"})) = nothing(),
        "albums" => (json!({"action": "albums"}), json!({"albums": [{"id": "a1", "title": "Rome"}]})) = nothing(),
        // A new album, answered with the album object it made (media.rs:1189).
        "create_album" => (json!({"action": "create_album"}), json!({"album": {"id": "a2", "title": "Picks", "count": 0}})) = changed(),
        // Items put into an album (media.rs:1244); none put in is not a change.
        "add_to_album" => (json!({"action": "add_to_album"}), json!({"album_id": "a2", "added": 4})) = changed(),
        "add_none" => (json!({"action": "add_to_album"}), json!({"album_id": "a2", "added": 0})) = nothing(),
        "no album" => (json!({"action": "add_to_album"}), json!({"album_id": null, "added": 0})) = nothing(),
    }
}

#[test]
fn memos_outcome_table() {
    table! { MemosTool,
        // The reads (memos.rs:229, 289).
        "list" => (json!({"action": "list"}), json!({"memos": [{"id": "m1"}], "timeZone": "Europe/Rome"})) = nothing(),
        "get" => (json!({"action": "get"}), json!({"memo": {"id": "m1", "content": "x"}})) = nothing(),
        // A memo written on his phone (memos.rs:310).
        "queued" => (json!({"action": "create"}), json!({"queued": true, "memo": {"id": "m2"}})) = changed(),
        "not queued" => (json!({"action": "create"}), json!({"queued": false})) = nothing(),
    }
}

#[test]
fn notes_outcome_table() {
    table! { NotesTool,
        // The reads.
        "list" => (json!({"action": "list"}), json!({"notes": [{"slug": "n1"}]})) = nothing(),
        "read" => (json!({"action": "read"}), json!({"title": "n1", "content": "text"})) = nothing(),
        // A note made (notes.rs:967, 1497) and a note changed (notes.rs:1352).
        "saved" => (json!({"action": "create"}), json!({"saved": true, "title": "T", "slug": "n2", "chars": 10})) = changed(),
        "updated" => (json!({"action": "update"}), json!({"updated": true, "title": "T", "slug": "n1", "changes": 1})) = changed(),
        // notes.rs's own nothing-changed answer.
        "not saved" => (json!({"action": "create"}), json!({"saved": false, "note": "already there"})) = nothing(),
    }
}

#[test]
fn notify_outcome_table() {
    table! { NotifyTool,
        // The push was made (notify.rs:192) or was already sitting there.
        "created" => (json!({"title": "Done"}), json!({"ok": true, "status": "created", "pushed": 2})) = changed(),
        "present" => (json!({"title": "Done"}), json!({"ok": true, "status": "present"})) = changed(),
        // Pushing is off, or nothing was left to do.
        "off" => (json!({"title": "Done"}), json!({"ok": true, "status": "disabled"})) = nothing(),
    }
}

#[test]
fn ops_outcome_table() {
    table! { OpsTool,
        // The reads (ops.rs:322, 337).
        "list" => (json!({"action": "list"}), json!({"count": 2, "records": []})) = nothing(),
        "get" => (json!({"action": "get"}), json!({"id": "r1", "state": "open"})) = nothing(),
        // A record filed, with the page it wrote (ops.rs:273).
        "filed" => (json!({"action": "file"}), json!({"id": "r2", "duplicate": false, "pages": {"project": "Lucina/x.md"}})) = changed(),
        // The same event twice: the record that was already there came back.
        "duplicate" => (json!({"action": "file"}), json!({"id": "r1", "duplicate": true, "pages": {"project": "Lucina/x.md"}})) = nothing(),
    }
}

#[test]
fn parcel_outcome_table() {
    table! { ParcelTool,
        // The reads (parcels.rs:193, 201).
        "list" => (json!({"action": "list"}), json!({"parcels": [{"id": "pc-1"}]})) = nothing(),
        "status" => (json!({"action": "status", "id": "pc-1"}), json!({"id": "pc-1", "status": "on the way"})) = nothing(),
        // A parcel tracked (parcels.rs:174) and one taken away (parcels.rs:222).
        "add" => (json!({"action": "add", "code": "X1"}), json!({"id": "pc-2", "already_tracked": false})) = changed(),
        "add known" => (json!({"action": "add", "code": "X1"}), json!({"id": "pc-1", "already_tracked": true})) = nothing(),
        // Nothing was stored: the answer carries the id of the draft.
        "add unsaved" => (json!({"action": "add", "code": "X1"}), json!({"id": "pc-unsaved", "note": "not stored"})) = nothing(),
        "remove" => (json!({"action": "remove", "id": "pc-1"}), json!({"removed": "shoes"})) = changed(),
    }
}

#[test]
fn instagram_watch_outcome_table() {
    table! { InstagramWatchTool,
        // A name put on the watch list (plugins.rs:635).
        "watching" => (json!({"username": "x"}), json!({"watching": true, "result": {}})) = changed(),
    }
}

#[test]
fn instagram_unwatch_outcome_table() {
    table! { InstagramUnwatchTool,
        // A name taken off it: the watch list changed (plugins.rs:681).
        "unwatched" => (json!({"username": "x"}), json!({"watching": false})) = changed(),
    }
}

#[test]
fn instagram_reads_outcome_table() {
    // The four tools that only look at Instagram answer with pages of other people's posts.
    table! { InstagramProfileTool,
        "profile" => (json!({"username": "x"}), json!({"user": {"username": "x"}, "posts": []})) = nothing(),
    }
    table! { InstagramStoriesTool,
        "stories" => (json!({"username": "x"}), json!({"stories": []})) = nothing(),
    }
    table! { InstagramWatchlistTool,
        "watchlist" => (json!({}), json!({"watching": ["x"]})) = nothing(),
    }
    table! { InstagramNewTool,
        "new" => (json!({}), json!({"items": []})) = nothing(),
    }
}

#[test]
fn pixiv_reads_outcome_table() {
    table! { PixivSearchTool,
        "search" => (json!({"query": "cat"}), json!({"works": []})) = nothing(),
    }
    table! { PixivRankingTool,
        "ranking" => (json!({"mode": "day"}), json!({"works": []})) = nothing(),
    }
}

#[test]
fn instagram_save_latest_outcome_table() {
    table! { InstagramSaveLatestTool,
        // Something landed in the Gallery (plugins.rs:762 gallery_saved, answer at 1226).
        "saved" => (json!({"username": "x"}), json!({"saved": 3, "duplicates": 1})) = changed(),
        // Nothing new to save is not a change.
        "none saved" => (json!({"username": "x"}), json!({"saved": 0})) = nothing(),
    }
}

#[test]
fn save_to_gallery_outcome_table() {
    table! { SaveToGalleryTool,
        "saved" => (json!({"source": "https://x/y.jpg"}), json!({"saved": 1, "album": "Downloads"})) = changed(),
        "already there" => (json!({"source": "https://x/y.jpg"}), json!({"saved": 0, "duplicate": true})) = nothing(),
    }
}

#[test]
fn message_claude_outcome_table() {
    reached_table(&MessageClaudeTool);
}

#[test]
fn message_mistral_outcome_table() {
    reached_table(&MessageMistralTool);
}

#[test]
fn message_grok_outcome_table() {
    reached_table(&MessageGrokTool);
}

/// The send answers of `reach.rs`: `sent`/`answered` reached the other agent, `queued` was accepted
/// with delivery unknown, anything else says the message did not go.
fn reached_table(t: &dyn Tool) {
    table! { t,
        "sent" => (json!({"message": "hi"}), json!({"status": "sent", "to": "claude"})) = changed(),
        "answered" => (json!({"message": "hi"}), json!({"status": "answered", "reply": "ok"})) = changed(),
        "queued" => (json!({"message": "hi"}), json!({"status": "queued", "when": "later"})) = unconfirmed(),
        "failed" => (json!({"message": "hi"}), json!({"status": "failed", "error": "no route"})) = nothing(),
        // A tool answer that is not this file's object proves no delivery either way.
        "bare text" => (json!({"message": "hi"}), Value::String("桥接器没有回答".into())) = unconfirmed(),
    }
}

#[test]
fn lucina_agents_outcome_table() {
    table! { LucinaAgentsTool,
        // `list` and `read` look at runs that already happened (reach.rs:2798).
        "agents" => (json!({"action": "list"}), json!({"agents": [{"id": "a1"}]})) = nothing(),
        "one run" => (json!({"action": "read"}), json!({"run": {"id": "a1", "text": "did it"}})) = nothing(),
        // A run or a message that agentd named (reach.rs:2923).
        "sent" => (json!({"action": "send"}), json!({"status": "sent", "thread": "t1", "agent": "a1"})) = changed(),
        // agentd answered 2xx without an id: the launch can be neither reported nor ruled out
        // (reach.rs:2899) — decision 2's word for it.
        "unconfirmed" => (json!({"action": "run"}), json!({"status": "unconfirmed", "thread": "t1", "confirmed": false})) = unconfirmed(),
        "failed" => (json!({"action": "run"}), json!({"status": "failed", "thread": "t1", "error": "agentd down"})) = nothing(),
    }
}

#[test]
fn reach_threads_outcome_table() {
    // `reach_threads` is `SideEffect::None`: it only reads the threads the tools above opened.
    table! { ReachThreadsTool,
        "threads" => (json!({}), json!({"threads": [{"id": "t1"}], "instruction": "…"})) = nothing(),
        "one thread" => (json!({"thread": "t1"}), json!({"thread": {"id": "t1"}, "instruction": "…"})) = nothing(),
    }
}

#[test]
fn reminders_outcome_table() {
    table! { RemindersTool,
        // The reads (reminders.rs:164).
        "list" => (json!({"action": "list"}), json!({"timeZone": "Europe/Rome", "reminders": []})) = nothing(),
        "created" => (json!({"action": "create"}), json!({"created": true, "reminder": {"id": "r1"}})) = changed(),
        "cancelled" => (json!({"action": "cancel"}), json!({"cancelled": true, "reminder": {"id": "r1"}})) = changed(),
        "nothing to cancel" => (json!({"action": "cancel"}), json!({"cancelled": false, "reminder": {"id": "r1"}})) = nothing(),
    }
}

#[test]
fn root_exec_outcome_table() {
    // `root_exec` does not run anything in this call: its answer is only that the exact commands now
    // wait for Giuseppe's approval (`awaiting_owner_approval`, or `already_waiting_for_approval`), and
    // the command itself runs later, outside the call. Nothing in the answer says whether it changed
    // anything, so an effect is never taken as absent here: `Unconfirmed`, not `Nothing`, for every kind.
    table! { RootExecTool,
        "awaiting" => (json!({"reason": "restart", "commands": [["systemctl", "restart", "lucina"]]}), json!({"status": "awaiting_owner_approval", "approvalId": "a1"})) = unconfirmed(),
        "already waiting" => (json!({"reason": "restart", "commands": [["true"]]}), json!({"status": "already_waiting_for_approval", "approvalId": "a2"})) = unconfirmed(),
    }
}

#[test]
fn secret_keep_outcome_table() {
    let t = SecretKeepTool {
        keeper: std::sync::Arc::new(Silent),
    };
    table! { t,
        // A move queued with the local keeper: the secret left the note (secret_keep.rs:300).
        "queued" => (json!({"source": "note:n1", "name": "GLM_API_KEY"}), json!({"state": "queued", "job": "k1"})) = changed(),
        // A poll of a job already counted when it was asked for.
        "status poll" => (json!({"job": "k1"}), json!({"state": "done", "job": "k1"})) = nothing(),
        "failed" => (json!({"source": "note:n1", "name": "GLM_API_KEY"}), json!({"state": "failed", "why": "no Infisical"})) = nothing(),
        // It asked Giuseppe first: nothing moved yet.
        "decision" => (json!({"source": "file:.env", "name": "KEY"}), json!({"decision": "asked", "state": "asking"})) = nothing(),
    }
}

#[test]
fn secret_project_outcome_table() {
    let t = SecretProjectTool {
        keeper: std::sync::Arc::new(Silent),
    };
    table! { t,
        // The project's missing secrets are on their way (secret_keep.rs:356).
        "jobs" => (json!({"project": "lucinaos"}), json!({"jobs": [{"id": "k1"}], "missing": ["MAPS_KEY"]})) = changed(),
        "no jobs" => (json!({"project": "lucinaos"}), json!({"jobs": [], "missing": []})) = nothing(),
        "no list" => (json!({"project": "lucinaos"}), json!({"note": "nothing to move"})) = nothing(),
    }
}

#[test]
fn secret_scan_outcome_table() {
    let t = SecretScanTool {
        keeper: std::sync::Arc::new(Silent),
    };
    table! { t,
        "found" => (json!({}), json!({"hits": [{"source": "note:n1", "names": ["KEY"]}]})) = nothing(),
        "nothing" => (json!({}), json!({"hits": []})) = nothing(),
    }
}

#[test]
fn secret_request_outcome_table() {
    let t = SecretRequestTool {
        asker: std::sync::Arc::new(Silent),
    };
    table! { t,
        // He was asked for it (secret_request.rs:249).
        "asked" => (json!({"name": "MAPS_KEY"}), json!({"status": "asked"})) = changed(),
        // His card for it is queued behind the one he has open (secret_request.rs:218).
        "queued" => (json!({"name": "MAPS_KEY"}), json!({"status": "queued", "projectKnown": false})) = changed(),
        "not asked" => (json!({"name": "MAPS_KEY"}), json!({"status": "refused", "note": "already open"})) = nothing(),
    }
}

#[test]
fn secret_tile_outcome_table() {
    let t = SecretCardTool {
        opener: std::sync::Arc::new(Silent),
    };
    table! { t,
        // A successful call put the Add secret card at the bottom of his chat (secret_tile.rs:105).
        "opened" => (json!({"name": "MAPS_KEY"}), json!({"ok": true, "name": "MAPS_KEY"})) = changed(),
        "opened quiet" => (json!({"name": "MAPS_KEY"}), json!({})) = changed(),
    }
}

#[test]
fn shopping_outcome_table() {
    table! { ShoppingTool,
        // The read (shopping.rs:24) and a call that found no list to write on (shopping.rs:316).
        "list" => (json!({"action": "list"}), json!({"list": {"id": "l1"}, "items": []})) = nothing(),
        "no list in answer" => (json!({"action": "add", "items": ["milk"]}), json!({"added": [], "note": "no list"})) = nothing(),
        // Items put on his list (shopping.rs:370).
        "added" => (json!({"action": "add", "items": ["milk"]}), json!({"list": {"id": "l1", "name": "Spis"}, "revision": 7, "items": []})) = changed(),
        "remove" => (json!({"action": "remove", "items": ["milk"]}), json!({"list": {"id": "l1"}, "revision": 8})) = changed(),
    }
}

#[test]
fn tasks_outcome_table() {
    table! { TasksTool,
        // The read (tasks.rs:406).
        "list" => (json!({"action": "list"}), json!({"today": "2026-12-28", "view": "today", "groups": []})) = nothing(),
        "added" => (json!({"action": "add", "text": "call Marco"}), json!({"added": true, "id": "t9", "content": "call Marco"})) = changed(),
        "completed" => (json!({"action": "complete"}), json!({"completed": true, "id": "t9"})) = changed(),
        "rescheduled" => (json!({"action": "reschedule"}), json!({"rescheduled": true, "id": "t9", "date": "tomorrow"})) = changed(),
        // The sweep of everything overdue answers with words, not a flag (tasks.rs:497).
        "rescheduled all" => (json!({"action": "reschedule"}), json!({"rescheduled": "all overdue", "date": "today", "overdue_left": 0})) = changed(),
        "deleted" => (json!({"action": "delete"}), json!({"deleted": true, "id": "t9", "undo": "in the app"})) = changed(),
        // A task that was already done says so with no flag at all.
        "nothing done" => (json!({"action": "complete"}), json!({"id": "t9", "note": "already done"})) = nothing(),
    }
}

#[test]
fn telegram_outcome_table() {
    table! { TelegramTool,
        // The reads (telegram.rs:319, 334).
        "status" => (json!({"action": "status"}), json!({"action": "status", "telegram": {"connected": true}})) = nothing(),
        "recent" => (json!({"action": "recent"}), json!({"action": "recent", "count": 3, "items": []})) = nothing(),
        // A message that went out (telegram.rs:357).
        "send" => (json!({"action": "send", "text": "hi"}), json!({"action": "send", "sent": true, "chat_id": "c", "message_ids": [1], "chunks": 1})) = changed(),
        // The typing indicator: the bridge answered that it was sent (telegram.rs:388).
        "typing" => (json!({"action": "typing"}), json!({"action": "typing", "sent": true, "chat_id": "c"})) = changed(),
        "delete" => (json!({"action": "delete"}), json!({"action": "delete", "deleted": true, "chat_id": "c", "message_id": 1})) = changed(),
    }
}

#[test]
fn whatsapp_outcome_table() {
    table! { WhatsAppTool,
        // The reads (whatsapp.rs:247, 254, 269).
        "status" => (json!({"action": "status"}), json!({"action": "status", "whatsapp": {"connected": true}})) = nothing(),
        "contacts" => (json!({"action": "contacts"}), json!({"action": "contacts", "count": 2, "contacts": []})) = nothing(),
        "recent" => (json!({"action": "recent"}), json!({"action": "recent", "count": 0, "items": []})) = nothing(),
        // A message that went out (whatsapp.rs:291).
        "send" => (json!({"action": "send", "to": "+45", "text": "hej"}), json!({"action": "send", "sent": true, "to": "+45", "backend": "bridge"})) = changed(),
    }
}

/// One `impl Tool for X` of this crate, read out of its source.
struct ToolImpl {
    file: String,
    ty: String,
    /// The variant its `side_effect` returns, as written.
    side_effect: String,
    /// Its own `outcome` body, or `None` when the impl leaves the trait's default in place.
    outcome: Option<String>,
}

/// Every tool this crate ships, read from `src/tools/*.rs`. The read is line-shaped on purpose: the
/// files are rustfmt-clean, so a method's body ends at the first line indented by exactly four spaces
/// and a `}` at column 0 ends the impl. A file that stops looking like that fails the count below
/// rather than being skipped.
fn tool_impls() -> Vec<ToolImpl> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools");
    let mut out = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .expect("src/tools is there")
        .map(|e| e.unwrap().path())
        .collect();
    paths.sort();
    for path in paths {
        if path.extension().and_then(|x| x.to_str()) != Some("rs") {
            continue;
        }
        let file = path.file_name().unwrap().to_str().unwrap().to_owned();
        let lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim_end();
            // Only an impl of the trait itself: `impl Default for ResolveSourceTool` opens with the
            // same shape and holds no answer to ask.
            let opens = line.starts_with("impl ")
                && line.contains(" for ")
                && line.ends_with(" {")
                && line["impl ".len()..line.find(" for ").unwrap_or(0)]
                    .trim_end()
                    .ends_with("Tool");
            if !opens {
                i += 1;
                continue;
            }
            let ty = line
                .split(" for ")
                .last()
                .unwrap_or_default()
                .trim_end_matches(" {")
                .trim()
                .to_owned();
            let start = i;
            let mut end = i + 1;
            while end < lines.len() && lines[end] != "}" {
                end += 1;
            }
            assert!(
                end < lines.len(),
                "{file}: the `impl Tool for {ty}` at line {} never closes",
                start + 1
            );
            let body = &lines[start + 1..end];
            let side_effect = body
                .iter()
                .position(|l| l.trim_start().starts_with("fn side_effect("))
                .and_then(|at| {
                    body[at..]
                        .iter()
                        .find_map(|l| l.split("SideEffect::").nth(1).map(|x| x.trim().to_owned()))
                })
                .unwrap_or_else(|| panic!("{file}: `impl Tool for {ty}` declares no side effect"));
            let outcome = body
                .iter()
                .position(|l| l.trim_start().starts_with("fn outcome("))
                .map(|at| {
                    let mut close = at;
                    while close < body.len() && body[close] != "    }" {
                        close += 1;
                    }
                    assert!(close < body.len(), "{file}: {ty}'s outcome never closes");
                    body[at..=close].join("\n")
                });
            out.push(ToolImpl {
                file: file.clone(),
                ty,
                side_effect,
                outcome,
            });
            i = end + 1;
        }
    }
    out
}

/// Review 9, finding 4, as the gate: what a call did is asked of every tool, so a tool cannot be
/// exempted by the class it declares. Three rules, read off the sources of this crate:
/// - every `impl Tool` writes its own `outcome`. The trait declares it with no default body, so a tool
///   that stopped answering would not compile; what this rule catches is the other way it goes silent,
///   which is a tool that is in no table at all (`drive`, `reach`, `presence` and the plugin watch tools
///   were the ones fix 8 left out);
/// - no `outcome` body is `unimplemented!` or `todo!`;
/// - the mirror for the tools that are excused from a table: a tool whose class is `SideEffect::None`
///   answers `Nothing`, always. A tool of that class whose answer could say otherwise is a tool whose
///   class lies, and it belongs in a table of its own.
///
/// Which tools have a table is checked against the lines of these test files, which says *this tool is
/// asked* and not *every answer kind of it is listed*: the latter is what the rows above are for. The
/// name has to sit on a line that builds the tool, so a list of exemptions cannot cover a tool by
/// naming it.
#[test]
fn the_question_is_asked_of_every_tool() {
    let impls = tool_impls();
    assert!(
        impls.len() >= 45,
        "only {} tools were read out of src/tools — the reader stopped short",
        impls.len()
    );
    let table_lines: Vec<String> =
        std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"))
            .unwrap()
            .flat_map(|e| {
                let p = e.unwrap().path();
                std::fs::read_to_string(&p)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
    // A tool whose class can change something and whose answer names no change, because there is none
    // to read. Review 9, finding 4 put `root_exec` here; it is gone now. An effect is never hidden:
    // a root command that ran leaves this call's answer saying only that it waits for approval, so
    // its outcome is `Unconfirmed`, and it is asked in a table of its own like every other class.
    let no_claim: &[(&str, &str)] = &[];
    // A tool whose rows are written where the tool can be built: `MeshyTool` needs its mock service, so
    // its table is the unit test inside its own file. That file is read below, so its rows are checked
    // and not assumed.
    let elsewhere: &[(&str, &str)] = &[("MeshyTool", "src/tools/meshy.rs")];
    let mut with_table = 0;
    for t in &impls {
        let why = t.outcome.as_deref().unwrap_or_else(|| {
            panic!(
                "{}: `impl Tool for {}` does not answer what a call of it did",
                t.file, t.ty
            )
        });
        assert!(
            !why.contains("unimplemented!") && !why.contains("todo!"),
            "{}: {}'s outcome is a placeholder",
            t.file,
            t.ty
        );
        if t.side_effect.starts_with("None") {
            // The mirror of the table's exemption, read where it is decided: a tool that declares no
            // effect answers `Nothing` without looking at anything, so no call of it can be reported as
            // a change and it is safe to leave out of the table. A branch in there is a tool that knows
            // its calls do change something, and it belongs in a table with its real class.
            let said = why
                .lines()
                .skip(1)
                .filter(|l| !l.trim().is_empty() && l.trim() != "}")
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            assert!(
                said == "CallOutcome::Nothing" || said == "lucina_tools::CallOutcome::Nothing",
                "{}: {} declares `SideEffect::None` and its outcome decides something ({said}), so the \
                 class does not speak for it — it needs a table of its own (decision 8)",
                t.file,
                t.ty
            );
            continue;
        }
        if no_claim.iter().any(|(n, _)| *n == t.ty) {
            continue;
        }
        // A tool whose rows are written where the tool can be built: `MeshyTool` needs its mock service,
        // which lives with the server's meshy turn. That file is read here, so its rows are checked and
        // not assumed.
        if let Some((_, path)) = elsewhere.iter().find(|(n, _)| *n == t.ty) {
            let text = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path),
            )
            .unwrap_or_else(|e| panic!("{}: {path} is where its rows are said to be: {e}", t.file));
            assert!(
                text.contains(&format!("{}::new", t.ty)) && text.contains(".outcome("),
                "{}: {} is said to be tabled in {path}, which does not build it and ask it",
                t.file,
                t.ty
            );
            with_table += 1;
            continue;
        }
        // Asked as a row, not merely named: the name has to sit on a line that builds the tool or opens
        // a table, so a list written in this file cannot cover the tool it exempts.
        let row = table_lines.iter().any(|l| {
            l.contains(&t.ty)
                && (l.contains("table! {")
                    || l.contains("let t = ")
                    || l.contains("::new(")
                    || l.contains("_table(&"))
        });
        assert!(
            row,
            "{}: {} is not `SideEffect::None` and no table of these files asks it (decision 8)",
            t.file, t.ty
        );
        with_table += 1;
    }
    for (name, _) in no_claim.iter().chain(elsewhere.iter()) {
        assert!(
            impls.iter().any(|t| t.ty == *name),
            "a tool that was excused is gone: {name}"
        );
    }
    assert!(
        with_table >= 30,
        "only {with_table} tools with a class are in a table"
    );
}
