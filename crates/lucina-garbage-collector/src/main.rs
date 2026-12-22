//! `lucinagarbagecollector`: the disk and artifact sweep for the Lucina host.
//!
//!   lucinagarbagecollector scan                 # what it would take, and why
//!   lucinagarbagecollector clean                # the same, as a plan (nothing is removed)
//!   lucinagarbagecollector clean --apply        # do it
//!   lucinagarbagecollector status               # pressure, tier, last run
//!   lucinagarbagecollector init-config          # write the default config
//!
//! `scan` is the whole tool: `clean` is `scan` plus the will to act, and without `--apply` it acts
//! as a dry run, because a sweep you cannot read first is a sweep you will eventually regret.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use lucina_garbage_collector::history;
use lucina_garbage_collector::pressure::human_bytes;
use lucina_garbage_collector::shield::ActiveShield;
use lucina_garbage_collector::{
    clean_with_shield_recheck, scan, status, Category, CleanReport, Config, ScanOutcome,
    ShieldDecision, StatusReport,
};

#[derive(Parser)]
#[command(
    name = "lucinagarbagecollector",
    about = "Lucina disk & artifact garbage collector: stale cargo targets, worktree artifacts, build caches, /tmp pressure",
    version
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Report what the sweep would reclaim. Never removes anything.
    Scan {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Sweep the caches completely and take tagged images older than a week.
        #[arg(long)]
        aggressive: bool,
        /// One area only: standalone-targets, worktree-artifacts, build-caches, agent-debris,
        /// docker, tmpfs, system-maintenance.
        #[arg(long)]
        only: Option<String>,
    },
    /// Reclaim it. Without --apply this is a dry run.
    Clean {
        /// Actually remove and run: the default is a dry run on purpose.
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        aggressive: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        only: Option<String>,
    },
    /// Disk pressure, the tier it selected, and the previous run.
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Write the default config to ~/.config/lucina-garbage-collector/config.toml.
    InitConfig {
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Scan {
            json,
            config,
            aggressive,
            only,
        } => {
            let (cfg, path) = load_config(config.as_deref())?;
            let only = parse_only(only.as_deref())?;
            let outcome = run_scan(&cfg, aggressive, only)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&scan_json("scan", &outcome, None))
                        .context("serialising the scan")?
                );
            } else {
                print_scan(&outcome, &path);
            }
            Ok(())
        }
        Cmd::Clean {
            apply,
            aggressive,
            json,
            config,
            only,
        } => {
            let (cfg, path) = load_config(config.as_deref())?;
            let only = parse_only(only.as_deref())?;
            let outcome = run_scan(&cfg, aggressive, only)?;
            // Applying re-reads the shield from `/proc` before each destructive item and re-checks that
            // the object is still a plain path it has not been modified since the scan: a build that
            // started while the plan sat on screen must not have its tree deleted underneath it.
            let report = if apply {
                let recheck = |item_path: &std::path::Path| -> ShieldDecision {
                    ActiveShield::from_proc()
                        .with_protected(&cfg.protected_paths)
                        .check_path(item_path)
                };
                clean_with_shield_recheck(&outcome, &cfg, true, Some(&recheck))
            } else {
                clean_with_shield_recheck(&outcome, &cfg, false, None)
            };
            record_run(&cfg, &outcome, &report);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&scan_json("clean", &outcome, Some(&report)))
                        .context("serialising the clean")?
                );
            } else {
                print_scan(&outcome, &path);
                print_clean(&report);
            }
            if !apply {
                eprintln!("dry run: nothing was removed. Re-run with --apply.");
            }
            Ok(())
        }
        Cmd::Status { json, config } => {
            let (cfg, path) = load_config(config.as_deref())?;
            let shield = build_shield(&cfg);
            let report = status(&cfg, &shield, false, std::time::SystemTime::now(), &path)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).context("serialising the status")?
                );
            } else {
                print_status(&report);
            }
            Ok(())
        }
        Cmd::InitConfig { force, config } => {
            let home = home()?;
            let path = config.unwrap_or_else(|| Config::default_path(&home));
            let cfg = Config::default_for_home(&home);
            if cfg.write_to(&path, force)? {
                println!("wrote {}", path.display());
            } else {
                println!(
                    "{} already exists: left alone (use --force to overwrite)",
                    path.display()
                );
            }
            Ok(())
        }
    }
}

/// The config, or the defaults for this home when there is no file yet. A partial file is merged onto
/// this home's defaults, so editing one key never resets the owner's roots or protected paths.
fn load_config(override_path: Option<&std::path::Path>) -> Result<(Config, PathBuf)> {
    let home = home()?;
    let path = match override_path {
        Some(p) => p.to_path_buf(),
        None => Config::default_path(&home),
    };
    let cfg = match Config::load_for_home(&path, &home)? {
        Some(cfg) => cfg,
        None => Config::default_for_home(&home),
    };
    Ok((cfg, path))
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set: pass --config, or set HOME")
}

fn parse_only(only: Option<&str>) -> Result<Option<Category>> {
    let Some(name) = only else { return Ok(None) };
    match Category::parse(name) {
        Some(c) => Ok(Some(c)),
        None => bail!(
            "unknown category {name:?}; choose one of: {}",
            Category::ALL
                .iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn build_shield(cfg: &Config) -> ActiveShield {
    // `from_proc` already separates what a process holds from what it only names; rebuilding it from
    // `active_paths` would collapse that distinction and freeze whole directories on an argv mention.
    ActiveShield::from_proc().with_protected(&cfg.protected_paths)
}

fn run_scan(cfg: &Config, aggressive: bool, only: Option<Category>) -> Result<ScanOutcome> {
    let shield = build_shield(cfg);
    scan(cfg, &shield, aggressive, only, std::time::SystemTime::now())
}

fn record_run(cfg: &Config, outcome: &ScanOutcome, report: &CleanReport) {
    let record = history::RunRecord {
        run_at: history::RunRecord::now(),
        tier: outcome.tier.as_str().to_string(),
        use_pct: outcome.use_pct,
        aggressive: outcome.policy.aggressive,
        applied: report.applied,
        items: report.actions,
        bytes_reclaimed: report.bytes_reclaimed,
        bytes_by_category: report
            .by_category
            .iter()
            .map(|(k, (n, bytes))| (format!("{k}:{n}"), *bytes))
            .collect(),
        errors: report.errors.clone(),
    };
    if let Err(e) = history::append_record(&cfg.state_dir, &record) {
        // The sweep already happened: a log that cannot be written is worth a line on stderr and
        // nothing more.
        eprintln!("warning: could not write the run history: {e:#}");
    }
}

fn scan_json(mode: &str, outcome: &ScanOutcome, report: Option<&CleanReport>) -> serde_json::Value {
    let items: Vec<serde_json::Value> = outcome
        .items
        .iter()
        .map(|i| serde_json::to_value(i).unwrap_or(serde_json::Value::Null))
        .collect();
    let mut out = serde_json::json!({
        "mode": mode,
        "tier": outcome.tier.as_str(),
        "use_pct": outcome.use_pct,
        "filesystem": outcome.worst_filesystem.to_string_lossy(),
        "aggressive": outcome.policy.aggressive,
        "items_total": outcome.items.len(),
        "items_protected": outcome.protected_count(),
        "reclaimable_bytes": outcome.reclaimable_bytes(),
        "reclaimable": human_bytes(outcome.reclaimable_bytes()),
        "by_category": outcome.by_category(),
        "policy": outcome.policy,
        "items": items,
    });
    if let Some(report) = report {
        out["applied"] = serde_json::json!(report.applied);
        out["actions"] = serde_json::json!(report.actions);
        out["bytes_reclaimed"] = serde_json::json!(report.bytes_reclaimed);
        out["commands"] = serde_json::json!(report.commands);
        out["errors"] = serde_json::json!(report.errors);
        out["seconds"] = serde_json::json!(report.seconds);
    }
    out
}

fn print_scan(outcome: &ScanOutcome, config_path: &std::path::Path) {
    println!(
        "disk {} at {}% -> {} tier (config {})",
        outcome.worst_filesystem.display(),
        outcome.use_pct,
        outcome.tier.as_str(),
        config_path.display()
    );
    println!(
        "thresholds: targets idle {}h, worktree artifacts {}h, sccache {}d/{} GiB, agent logs {}d, /tmp idle {}h/{} MiB large, aggressive {}",
        outcome.policy.stale_target_hours,
        outcome.policy.worktree_artifact_hours,
        outcome.policy.sccache_max_age_days,
        outcome.policy.sccache_max_gb,
        outcome.policy.agent_log_days,
        outcome.policy.tmp_idle_hours,
        outcome.policy.tmp_large_file_mb,
        outcome.policy.aggressive,
    );
    if outcome.items.is_empty() {
        println!("nothing to reclaim.");
        return;
    }
    // A display copy grouped by category: the stored order is biggest-win-first (so JSON and the audit
    // keep the ranking that matters), but printing that interleaves categories and repeats every header.
    let mut shown: Vec<&lucina_garbage_collector::GcItem> = outcome.items.iter().collect();
    shown.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| b.reclaimable_bytes().cmp(&a.reclaimable_bytes()))
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut last = Category::StandaloneTargets;
    let mut first = true;
    for item in shown {
        if item.category != last || first {
            if !first {
                println!();
            }
            println!("{}:", item.category.as_str());
            last = item.category;
            first = false;
        }
        let taken = if item.actionable() {
            item.bytes.to_string()
        } else {
            "0".to_string()
        };
        println!(
            "  {:>10} taken {taken:>12}  {}  {}",
            human_bytes(item.bytes),
            item.action.as_str(),
            item.path.display()
        );
        println!("      {}", item.reason);
        if let Some(protected) = &item.protected_reason {
            println!("      HELD: {protected}");
        }
    }
    println!(
        "\n{} item(s), {} reclaimable ({} held by the shield)",
        outcome.items.len(),
        human_bytes(outcome.reclaimable_bytes()),
        outcome.protected_count()
    );
}

fn print_clean(report: &CleanReport) {
    let verb = if report.applied {
        "reclaimed"
    } else {
        "would reclaim"
    };
    println!(
        "\n{} {} in {} action(s) over {}s",
        verb,
        human_bytes(report.bytes_reclaimed),
        report.actions,
        report.seconds
    );
    for (category, (count, bytes)) in &report.by_category {
        println!("  {category}: {count} item(s), {}", human_bytes(*bytes));
    }
    for command in &report.commands {
        println!("  $ {command}");
    }
    for error in &report.errors {
        println!("  ERROR: {error}");
    }
}

fn print_status(report: &StatusReport) {
    println!(
        "{} at {}% ({} of {} free) -> {} tier",
        report.filesystem.display(),
        report.use_pct,
        human_bytes(report.avail_bytes),
        human_bytes(report.total_bytes),
        report.tier.as_str(),
    );
    println!(
        "now: {} item(s), {} reclaimable, {} held by the shield (targets idle >= {}h)",
        report.items,
        human_bytes(report.reclaimable_bytes),
        report.protected_items,
        report.stale_target_hours,
    );
    for (category, (count, bytes)) in &report.by_category {
        println!("  {category}: {count} item(s), {}", human_bytes(*bytes));
    }
    match &report.last_run {
        Some(run) => println!(
            "last run: {} {} ({}), {} item(s), {}",
            run.run_at,
            if run.applied { "applied" } else { "dry run" },
            run.tier,
            run.items,
            human_bytes(run.bytes_reclaimed)
        ),
        None => println!("last run: none recorded in the history log"),
    }
    println!("config: {}", report.config_path.display());
}
