//! lucina-agentd: Lucina's agent supervisor, the Rust rebuild of Paseo's daemon
//! (design: `docs/design/agents.md`; parity: `docs/design/agents-parity.md`).
//!
//! - [`store`]: agents in SQLite, one append-only JSONL timeline per agent.
//! - [`provider`]: the `Provider` / `Session` traits every agent backend
//!   implements; [`mock`] is the port of Paseo's `mock` test provider.
//! - [`manager`]: agents, turns, permissions and the event bus. Every state change
//!   goes through `lucina_agents::lifecycle::step`.
//! - [`api`]: the JSON API on a unix socket (and optionally loopback TCP).
//! - [`client`] and [`cli`]: `lagent`, whose commands and `--json` output mirror
//!   Paseo's CLI so the two can be compared directly.
//!
//! - [`workspaces`]: projects, workspaces and worktrees (through `wt`), `paseo.json`
//!   setup, diffs, the file explorer and checkout operations.
//! - [`journal`]: the numbered event bus behind the resumable `/stream`;
//!   [`external`]: agents another host runs (Secretary Code sessions) and the
//!   commands queued for their owner device.
//! - [`peer`]: who is calling (owner, MCP, or a process an agent started), for
//!   permission answers; [`notify`]: pushes through secretary-server.
//! - [`approvals_bridge`]: files permission requests as owner approvals and answers them from
//!   verified grants.
//! - [`providers`]: Claude (stream-json), Codex (app-server), the ACP agents
//!   (Cursor, OpenCode, Copilot, custom), Pi (rpc) and ZCode, launched through
//!   [`process`] and [`jsonrpc`]; defaults come from the owner's [`lane`] config.
//! - [`terminals`]: PTY terminals, workspace scripts and services (phase 5).
//! - Phase 6: [`schedules`] (cron and run bookkeeping; the scheduler is in
//!   [`manager`]), and [`mcp`]: `lagent mcp`, the tools agents use to start subagents,
//!   message them, set heartbeats and search.
//! - [`pipeline`]: tasks, the merge and deploy queue, and device leases (every coding
//!   session's way to main, production and the owner's devices).
//! - [`trunks`]: which branch is a repo's trunk, and the table that overrides it where the
//!   remote does not carry it.
//! - [`guidelines`]: the one shared text every agent is given on its first turn, read off the
//!   trunk of its repo and never off the working tree.

#![forbid(unsafe_code)]

pub mod api;
pub mod approvals_bridge;
/// `lagent browser-mcp`: the read-only browser research tools (LucinaNet on tetris) an agent
/// with `lucina.browser=true` gets attached.
pub mod browser_mcp;
/// What the daemon can do right now: which providers are installed and reachable, their breakers,
/// lanes, hosts and limits (`GET /capabilities`).
pub mod capabilities;
pub mod cli;
pub mod client;
pub mod config;
pub mod devices;
/// The built environment ([`env`]) every gate command, deploy step, agent and terminal
/// starts with, instead of whatever the daemon's own environment holds.
pub mod env;
pub mod external;
pub mod guidelines;
pub mod hosts;
pub mod journal;
pub mod jsonrpc;
pub mod juno_mcp;
pub mod lane;
pub mod ledger;
pub mod manager;
pub mod mcp;
pub mod mock;
pub mod notify;
pub mod peer;
pub mod pipeline;
pub mod process;
pub mod project_memory;
pub mod provider;
pub mod providers;
pub mod router;
pub mod schedules;
pub mod store;
/// What runs now: `lane` runs and agent sessions counted together, for the Home card
/// (`GET /agents/summary`).
pub mod summary;
/// `lagent system-mcp`: Lucina's own tools (computer, mail, notes, calendar,
/// reminders, phone) for agents she started.
pub mod system_mcp;
pub mod terminals;
pub mod trunks;
pub mod workspaces;

/// Tests that write a file they go on to execute; see the module for why that needs care.
/// Compiled into the unit tests here and, through `tests/common/mod.rs`, into the integration
/// tests; never part of the library.
#[cfg(test)]
mod testutil;

/// RFC 3339 with milliseconds and `Z`, as JavaScript's `Date.toISOString()`.
pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
