//! The live side of [`crate::router`]: what the daemon knows about each agent right now, and the
//! places that ask for a decision — `provider: auto`, the hand-off of a run that hit its limit, the
//! provider watch's "work goes on with …", `GET /routing`.
//!
//! Everything read here is already in memory or on disk: the breaker, the provider watch (a lane that
//! `lane` itself found out of quota counts, which the breaker alone never saw), the usage polls of the
//! Antigravity accounts, and the limits Claude reports in every run ([`claude::limits`]). No provider
//! is asked anything to make a decision.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::breaker::{is_executing, AUTH_REASON, SUBSCRIPTION_REASON};
use super::{CreateRequest, Manager, ManagerError};
use crate::providers::antigravity::{self, PickError};
use crate::providers::claude;
use crate::router::{self, Account, Entry, Facts, Kind, Out, Ranked, Settings, Window};

/// On a run the router placed: what sort of work it is ([`Kind`]); its continuations keep it.
pub const KIND_LABEL: &str = "lucina.kind";

fn time(s: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn out(why: impl Into<String>, until: Option<DateTime<Utc>>) -> Option<Out> {
    Some(Out {
        why: why.into(),
        until,
    })
}

impl Manager {
    fn antigravity_accounts(&self, settings: &Settings, now: DateTime<Utc>) -> Facts {
        let Some(pool) = self
            .inner
            .providers
            .get(antigravity::ID)
            .and_then(|p| p.antigravity())
            .map(|a| a.pool())
        else {
            // Not the real provider (a stand-in under its name): nothing to read.
            return Facts::default();
        };
        let view = match self.antigravity_accounts_view() {
            Ok(v) => v,
            Err(e) => {
                return Facts {
                    out: out(format!("its accounts cannot be read: {e}"), None),
                    ..Facts::default()
                }
            }
        };
        let signed_in: Vec<_> = view.accounts.iter().filter(|a| a.entry.signed_in).collect();
        if signed_in.is_empty() {
            return Facts {
                out: out("no account is signed in", None),
                ..Facts::default()
            };
        }
        let accounts = signed_in
            .into_iter()
            .map(|a| Account {
                label: Some(a.entry.label.clone()),
                out: antigravity::is_held(a, now)
                    .then(|| out("out of quota", time(a.exhausted_until.as_deref())))
                    .flatten(),
                own: a.is_host_profile,
                reserve: if a.is_host_profile {
                    settings.owner_account_reserve
                } else {
                    0.0
                },
                windows: a
                    .usage
                    .as_ref()
                    .map(|u| {
                        [("gemini-weekly", 168), ("gemini-5h", 5)]
                            .into_iter()
                            .filter_map(|(id, hours)| {
                                let b = antigravity::find_usage_bucket(u, id)?;
                                Some(Window {
                                    name: id.into(),
                                    left: if b.disabled {
                                        0.0
                                    } else {
                                        b.remaining_fraction
                                    },
                                    renews_at: time(b.reset_time.as_deref()),
                                    hours,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect();
        Facts {
            out: match pool.check_availability(None) {
                Err(e @ PickError::AllFull { .. }) => out(e.to_string(), None),
                _ => None,
            },
            accounts,
            running: 0,
        }
    }

    fn facts_of(
        &self,
        e: &Entry,
        settings: &Settings,
        lanes: &BTreeMap<String, Value>,
        holds: &BTreeMap<String, super::Cooldown>,
        now: DateTime<Utc>,
    ) -> Facts {
        if !self.inner.providers.contains_key(&e.provider) {
            return Facts {
                out: out("not installed", None),
                ..Facts::default()
            };
        }
        if settings.is_paused(&e.provider) {
            return Facts {
                out: out("paused by the owner", None),
                ..Facts::default()
            };
        }
        let mut f = match e.provider.as_str() {
            antigravity::ID => self.antigravity_accounts(settings, now),
            claude::ID => Facts {
                accounts: vec![Account {
                    windows: claude::limits(),
                    ..Account::default()
                }],
                ..Facts::default()
            },
            _ => Facts::default(),
        };
        f.running = self
            .lock()
            .values()
            .filter(|a| is_executing(a) && a.record.provider == e.provider)
            .count();
        if let Some(t) = self.inner.breaker.holds(&e.provider, now) {
            f.out = match t.reason.as_str() {
                AUTH_REASON => out("needs a sign-in", None),
                SUBSCRIPTION_REASON => out(
                    "its subscription cannot be used (plan ended or payment due)",
                    None,
                ),
                _ => out("out of quota", time(t.until.as_deref())),
            };
        } else if f.out.is_none() {
            // `lane` starts the same agents outside this service: what it found out is out here too, and
            // so is what somebody put on hold there.
            let hold = e.lane.as_ref().and_then(|l| holds.get(l));
            if let Some(h) = hold.filter(|h| h.cooling) {
                let until = time(h.until.as_deref());
                if until.is_none_or(|t| t > now) {
                    f.out = out("on hold in lane", until);
                    return f;
                }
            }
            if let Some(w) = e.lane.as_ref().and_then(|l| lanes.get(l)) {
                f.out = if w["deadLogin"] == true {
                    out("needs a sign-in", None)
                } else {
                    out(
                        "out of quota (seen by lane)",
                        time(w["expectedBack"].as_str()),
                    )
                };
            }
        }
        f
    }

    /// The agents for `kind` of work in `cwd`, best first ([`router::rank`]).
    pub fn route(&self, kind: Kind, cwd: &str) -> Vec<Ranked> {
        let now = Utc::now();
        let settings = Settings::load();
        let lanes = self.lane_watch();
        let holds = self.lane_cooldowns_cached();
        let facts = settings
            .agents
            .iter()
            .map(|e| {
                (
                    e.name.clone(),
                    self.facts_of(e, &settings, &lanes, &holds, now),
                )
            })
            .collect();
        let repo =
            crate::workspaces::lucina_repo_name(&self.inner.options.workspaces, Path::new(cwd));
        // A barred repository is known by its path as well: name the part that says so.
        let barred = cwd
            .split('/')
            .find(|part| settings.is_local_only(Some(part)))
            .map(str::to_string);
        router::rank(&settings, kind, barred.or(repo).as_deref(), &facts, now)
    }

    /// `GET /routing`: who would get the work now, and why not the others.
    pub fn routing_view(&self, kind: Kind, cwd: &str) -> Value {
        let list = self.route(kind, cwd);
        json!({
            "kind": kind.name(),
            "pick": list.iter().find(|r| r.open()).map(|r| r.entry.name.clone()),
            "agents": list.iter().map(Ranked::json).collect::<Vec<_>>(),
        })
    }

    /// The directory a create names, or its workspace's.
    fn cwd_of(&self, req: &CreateRequest) -> String {
        if !req.cwd.trim().is_empty() {
            return req.cwd.clone();
        }
        req.workspace_id
            .as_deref()
            .and_then(|id| self.inner.workspaces.get(id))
            .filter(|w| w.archived_at.is_none())
            .map(|w| w.cwd.clone())
            .unwrap_or_default()
    }

    /// Put `auto` work on the best open agent, and say on the run why it is there.
    pub(super) fn route_request(&self, req: &mut CreateRequest) -> Result<(), ManagerError> {
        let kind = Kind::parse(req.kind.as_deref().unwrap_or_default()).ok_or_else(|| {
            ManagerError::Invalid(format!(
                "unknown kind of work \"{}\" ({})",
                req.kind.as_deref().unwrap_or_default(),
                Kind::NAMES
            ))
        })?;
        let list = self.route(kind, &self.cwd_of(req));
        let mut open = list.iter().filter(|r| r.open());
        let Some(best) = open.next() else {
            return Err(ManagerError::ProviderUnavailable(router::nobody(&list)));
        };
        req.provider = best.entry.provider.clone();
        if req.model.is_none() {
            req.model = best.model.clone();
            if req.thinking_option_id.is_none() {
                req.thinking_option_id = best.entry.thinking.clone();
            }
        }
        let mut label = |k: &str, v: String| {
            req.labels.insert(k.into(), v);
        };
        label("lucina.routing", "auto".into());
        label(KIND_LABEL, kind.name().into());
        label("lucina.routing-reason", best.why());
        if let Some(next) = open.next() {
            label("lucina.fallback-provider", next.entry.provider.clone());
        }
        // The one that would have had it: said under the names secretary-mcp displays.
        if let Some(missed) = list.iter().find(|r| !r.open() && r.before(best)) {
            label("lucina.fallback-from", missed.entry.provider.clone());
            label("lucina.fallback-reason", missed.why());
        }
        Ok(())
    }

    /// A repository no cloud agent may see (LANE-139, only the owner lifts it) takes the local model only,
    /// also when another is named.
    pub(super) fn check_barred(&self, provider: &str, cwd: &str) -> Result<(), ManagerError> {
        let settings = Settings::load();
        let repo =
            crate::workspaces::lucina_repo_name(&self.inner.options.workspaces, Path::new(cwd));
        let local = settings
            .agents
            .iter()
            .any(|e| e.provider == provider && e.tier == router::Tier::Local);
        if local || !settings.is_local_only_dir(repo.as_deref(), cwd) {
            return Ok(());
        }
        Err(ManagerError::Forbidden(format!(
            "{provider} may not see this repository: it is barred from cloud agents (only the owner lifts it). Leave the provider out and the local model takes it."
        )))
    }

    /// A provider the owner has paused starts nothing and answers nothing (VS-C153): not by name, not in
    /// a chain, not as a takeover, not as another turn of an agent that is already there.
    pub(super) fn check_paused(&self, provider: &str) -> Result<(), ManagerError> {
        if !Settings::load().is_paused(provider) {
            return Ok(());
        }
        Err(ManagerError::ProviderUnavailable(format!(
            "{provider} is paused by the owner until he restores it. Leave the provider out and a free agent takes the work (`lagent route` says which)."
        )))
    }

    /// The mode of a routed run that names none, for an agent that has no mode of its own.
    pub(super) fn routed_mode(&self, provider: &str) -> Option<String> {
        Settings::load()
            .agents
            .into_iter()
            .find(|e| e.provider == provider)
            .and_then(|e| e.mode)
    }
}
