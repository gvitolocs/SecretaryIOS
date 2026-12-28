//! Whether a claim may be put to a **pilot run**, and what to do about it.
//!
//! A pilot run is one fenced, pinned clone of a stranger's repository (§3-f): it
//! is a clean clone at a fixed commit under [`lucina_delegate::config::Isolation::Locked`]
//! — a filesystem built for the run (nothing of the owner's mounted in, so the only host paths
//! inside it are the empty ancestors of the job directory; no host mount or system-information
//! tree, and no server environment apart from PATH/LANG/HOME), no network, group
//! memory/PID/CPU **and wall-clock** caps on its systemd scope, a per-file and a total byte
//! cap — that is instructed to run the author's own test command. The commit is what the
//! clone fetched; whether the fenced run reached it is only known from what the run itself
//! writes into `report.md`, which this piece does not collect (§3-f, missing point (3)). The
//! decision here is pure and total: given what the claim needs and what this house can run,
//! it says either "start the pinned run" or "blocked, and this is what would unblock it".
//! The model never gets to decide that alone.
//!
//! What a pilot can prove is bounded by that fence, and the table below is written
//! against the fence as it is actually built in `crates/lucina-delegate/src/sandbox.rs`:
//! a claim about GPU behaviour cannot be tested here at all, because the locked run
//! binds `--dev /dev` (no `/dev/dri`, no `/dev/kfd`, no `/dev/nvidia*`) and has no
//! network to reach a served weight.
//!
//! The `House` facts are owned by piece P1 (`deploy/facts/lucina-house.json` +
//! `crates/lucina-server/src/facts.rs`). This module does **not** depend on that
//! crate module; it declares [`PilotHouse`], the narrow view of the house that
//! `safe_to_pilot` actually reads, so the two can be built in parallel. The lead
//! joins them with a `From<&House> for PilotHouse` (see the note on [`PilotHouse`]).

use lucina_delegate::config::Isolation;

/// What a pilot run would have to touch to check the claim. The caller picks this
/// from the resolved source and the claim; `safe_to_pilot` never inspects the
/// claim text itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    /// Clone it and read it; run nothing that reaches out or computes hard.
    DownloadOnly,
    /// Actually run the thing on a GPU (the measured-results claim).
    Gpu,
    /// Install something on the host to proceed.
    HostInstall,
    /// Pay for an account or an API to proceed.
    PaidAccount,
    /// Put anything public out (a post, a published repo) to proceed.
    PublicPost,
    /// A credential or a password to proceed.
    Credentials,
}

/// The narrow view of the house facts that [`safe_to_pilot`] reads.
///
/// **This is P6's own minimal input type, not P1's `House`.** P1 (§3-e) owns
/// `deploy/facts/lucina-house.json` and the `House` struct in
/// `crates/lucina-server/src/facts.rs`. `safe_to_pilot` needs only whether a GPU
/// here can serve *this* model today, so this is a one-field view rather than a
/// dependency on a module built in another worktree. The lead joins the two with
/// a `From<&facts::House> for PilotHouse` that fills `gpu_can_run_model` from the
/// machines/runtimes the real `House` carries (a weight exists in a runtime this
/// house's GPU can host). Until then a fixture `PilotHouse` drives the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PilotHouse {
    /// A runtime already in this house can serve this model on its GPU — e.g. a
    /// GGUF quantization that fits llama.cpp/Vulkan on the available card. `false`
    /// when the measured result came from hardware or a format we do not have.
    pub gpu_can_run_model: bool,
}

/// A pilot run that is allowed to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PilotPlan {
    /// The isolation the run must start under. This is not a choice to make:
    /// `Locked` is the only kind a decision here can authorise, and it carries the
    /// pinning, the network and the caps with it (`sandbox::prepare_pinned`,
    /// `sandbox::pilot_command`). It replaces the old `pinned_clone`/`network`
    /// booleans, which were `true`/`false` on every path and read like options.
    pub isolation: Isolation,
    /// The name the run's artifact must have in its job directory. Nothing reads it
    /// back yet: the fenced `run` hands back stdout and stderr only, so this is the
    /// agreed path P5 has to write and P7 has to parse, not a promise that a report
    /// was collected.
    pub report: &'static str,
}

/// Why a pilot run is not allowed, and the single thing that would unblock it.
/// `Blocked::unblock` is the sentence the reply and the decision card show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// A claim about GPU behaviour: no fence this piece ships can run it, so this is
    /// never allowed, only explained. `unblock` says what the pilot would need.
    Gpu { unblock: &'static str },
    /// Needs a host install — the owner's call, never Lucina's.
    HostInstall,
    /// Needs money — the owner's call.
    PaidAccount,
    /// Needs something public — the owner's call.
    PublicPost,
    /// Needs a credential — the owner's call.
    Credentials,
}

impl Blocked {
    /// What would let this run go ahead: a fence that can hold the claim's subject,
    /// or the owner's approval. Never a way to route around the fence.
    pub fn unblock(&self) -> &str {
        match self {
            Blocked::Gpu { unblock } => unblock,
            Blocked::HostInstall => "the owner's approval to install it on this host",
            Blocked::PaidAccount => "the owner's approval to spend money on it",
            Blocked::PublicPost => "the owner's approval to make anything public",
            Blocked::Credentials => "the owner's approval to use his credentials",
        }
    }
}

/// The one plan a pilot run is ever allowed under: the locked fence, `report.md` as
/// the artifact. Isolation is never loosened by a decision here.
fn plan() -> PilotPlan {
    PilotPlan {
        isolation: Isolation::Locked,
        report: "report.md",
    }
}

/// Decide whether the claim may be tested with a fenced pilot run.
///
/// `DownloadOnly` is the only need that can be planned: clone, read, run the
/// author's own command inside the locked fence. `Gpu` is **always blocked** — the
/// fence this piece ships has no GPU device and no network, so a planned GPU pilot
/// would fail for the wrong reason and its failure would be read as evidence about
/// the claim. `HostInstall`, `PaidAccount`, `PublicPost` and `Credentials` are the
/// owner's boundaries (§3-e, §3-h): they are never decided here, only surfaced as
/// blocked.
///
/// `house` decides nothing about *whether* a pilot may start today — the answer to a
/// GPU claim is no either way — but it changes the sentence the owner is shown: a
/// house that cannot serve the weight needs two things, a house that can needs a
/// different fence.
///
/// Study signature was `safe_to_pilot(claim, house, needs)`; `claim` is dropped
/// because the claim's whole effect on the decision is the `Needs` the caller
/// derives from it plus the one house fact — keeping `claim` would tempt this
/// pure function to re-read text it has no business judging. See the report.
pub fn safe_to_pilot(needs: &Needs, house: &PilotHouse) -> Result<PilotPlan, Blocked> {
    match needs {
        // A clone and a read is safe on its own: it is exactly what the fence is for.
        Needs::DownloadOnly => Ok(plan()),
        // Finding 8: `Isolation::Locked` binds `--dev /dev` and `--unshare-net`, so
        // there is no card to run on and no gateway to fetch a weight through. A
        // planned GPU pilot would fail on the fence and read as a verdict on the
        // claim; the claim waits for a fence that can hold it.
        Needs::Gpu => Err(Blocked::Gpu {
            unblock: if house.gpu_can_run_model {
                "a fence that binds the card: the locked pilot gets `--dev /dev` and no \
                 network, so today no pilot run can reach a GPU — the claim needs a run \
                 outside the fence, which is the owner's call"
            } else {
                "a weight this house can run (e.g. a GGUF that fits its GPU) *and* a fence \
                 that binds the card: the locked pilot has no GPU device and no network"
            },
        }),
        // The four boundaries are the owner's, never Lucina's to cross in a pilot.
        Needs::HostInstall => Err(Blocked::HostInstall),
        Needs::PaidAccount => Err(Blocked::PaidAccount),
        Needs::PublicPost => Err(Blocked::PublicPost),
        Needs::Credentials => Err(Blocked::Credentials),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The subject turn's house: 24 GB AMD, llama.cpp/Vulkan, and (until someone
    /// publishes a GGUF) no weight that serves the measured model — while the
    /// claim was measured on a 48 GB NVIDIA card.
    fn amd_no_gguf() -> PilotHouse {
        PilotHouse {
            gpu_can_run_model: false,
        }
    }

    fn gpu_ready() -> PilotHouse {
        PilotHouse {
            gpu_can_run_model: true,
        }
    }

    #[test]
    fn download_only_is_allowed_and_the_plan_is_the_locked_fence() {
        for house in [amd_no_gguf(), gpu_ready()] {
            let p = safe_to_pilot(&Needs::DownloadOnly, &house).unwrap();
            // The plan names the fence instead of restating its properties as options.
            assert_eq!(p.isolation, Isolation::Locked);
            assert_eq!(p.report, "report.md");
        }
    }

    /// Finding 8: the locked fence binds `--dev /dev` and `--unshare-net`, so it has
    /// no GPU to run on. A plan for a GPU claim would be a promise the runner cannot
    /// keep, and its failure would be read as a verdict on the owner's claim.
    #[test]
    fn gpu_is_blocked_even_where_the_house_can_serve_the_model() {
        let b = safe_to_pilot(&Needs::Gpu, &amd_no_gguf()).unwrap_err();
        assert!(matches!(b, Blocked::Gpu { .. }));
        assert!(
            b.unblock().contains("weight this house can run")
                && b.unblock().contains("fence that binds the card"),
            "names both things it needs: {}",
            b.unblock()
        );
        // A serving weight changes the sentence, never the answer.
        let b = safe_to_pilot(&Needs::Gpu, &gpu_ready()).unwrap_err();
        assert!(matches!(b, Blocked::Gpu { .. }));
        assert!(
            b.unblock().contains("no GPU device") || b.unblock().contains("`--dev /dev`"),
            "{}",
            b.unblock()
        );
        assert!(
            !b.unblock().contains("weight this house can run"),
            "this house already has one: {}",
            b.unblock()
        );
    }

    #[test]
    fn the_owner_boundaries_are_always_blocked() {
        for (need, want) in [
            (Needs::HostInstall, "install it on this host"),
            (Needs::PaidAccount, "spend money"),
            (Needs::PublicPost, "make anything public"),
            (Needs::Credentials, "use his credentials"),
        ] {
            for house in [amd_no_gguf(), gpu_ready()] {
                let b = safe_to_pilot(&need, &house).unwrap_err();
                assert!(b.unblock().contains(want), "{need:?} -> {}", b.unblock());
            }
        }
    }

    /// The full `Needs × House` matrix (§4.6). Exactly the allowed/blocked split,
    /// every blocked cell states an unblock, and every allowed cell names the one
    /// fence — nothing here can plan its way to a looser kind.
    #[test]
    fn needs_by_house_matrix() {
        let needs = [
            Needs::DownloadOnly,
            Needs::Gpu,
            Needs::HostInstall,
            Needs::PaidAccount,
            Needs::PublicPost,
            Needs::Credentials,
        ];
        for house in [amd_no_gguf(), gpu_ready()] {
            for need in needs {
                // An explicit table, not a predicate copied from the code under test:
                // a `Needs` variant added later has to be listed here or this fails.
                let allowed = match need {
                    Needs::DownloadOnly => true,
                    Needs::Gpu
                    | Needs::HostInstall
                    | Needs::PaidAccount
                    | Needs::PublicPost
                    | Needs::Credentials => false,
                };
                let r = safe_to_pilot(&need, &house);
                assert_eq!(
                    r.is_ok(),
                    allowed,
                    "{need:?} / gpu_can_run={}",
                    house.gpu_can_run_model
                );
                match r {
                    Ok(p) => assert_eq!(p.isolation, Isolation::Locked, "{need:?}"),
                    Err(b) => assert!(!b.unblock().is_empty(), "{need:?} blocked with no unblock"),
                }
            }
        }
    }
}
