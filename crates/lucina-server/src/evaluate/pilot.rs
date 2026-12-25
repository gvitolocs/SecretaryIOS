//! Whether a claim may be put to a **pilot run**, and what to do about it.
//!
//! A pilot run is one fenced, pinned clone of a stranger's repository (§3-f): it
//! is a clean clone at a fixed commit under [`lucina_delegate::config::Isolation::Locked`]
//! — no network, capped memory/disk/PIDs — that runs only what the author ships as
//! a test and writes `report.md`. The decision here is pure and total: given what
//! the claim needs and what this house can run, it says either "start the pinned
//! run" or "blocked, and this is what would unblock it". The model never gets to
//! decide that alone (§3-f, missing point (3)).
//!
//! The `House` facts are owned by piece P1 (`deploy/facts/lucina-house.json` +
//! `crates/lucina-server/src/facts.rs`). This module does **not** depend on that
//! crate module; it declares [`PilotHouse`], the narrow view of the house that
//! `safe_to_pilot` actually reads, so the two can be built in parallel. The lead
//! joins them with a `From<&House> for PilotHouse` (see the note on [`PilotHouse`]).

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
    /// Clone at a pinned commit, never the moving default branch.
    pub pinned_clone: bool,
    /// Network egress during the run. Always `false`: the honest target of a
    /// pilot is no network at all (§3-f). `safe_to_pilot` never sets it `true`.
    pub network: bool,
    /// The artifact the run must write in its scratch dir.
    pub report: &'static str,
}

/// Why a pilot run is not allowed, and the single thing that would unblock it.
/// `Blocked::unblock` is the sentence the reply and the decision card show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// A GPU run this house cannot serve yet.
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
    /// What would let this run go ahead: an available weight, or the owner's
    /// approval. Never a way to route around the fence.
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

/// The one plan a pilot run is ever allowed under: pinned clone, no network,
/// `report.md` as the artifact. Isolation is never loosened by a decision here.
fn plan() -> PilotPlan {
    PilotPlan {
        pinned_clone: true,
        network: false,
        report: "report.md",
    }
}

/// Decide whether the claim may be tested with a fenced pilot run.
///
/// `DownloadOnly` is always allowed (clone, read, run the author's own test with
/// no network). `Gpu` is allowed only when this house can already serve the
/// model; otherwise it is blocked naming what would unblock it. `HostInstall`,
/// `PaidAccount`, `PublicPost` and `Credentials` are the owner's boundaries
/// (§3-e, §3-h): they are never decided here, only surfaced as blocked.
///
/// Study signature was `safe_to_pilot(claim, house, needs)`; `claim` is dropped
/// because the claim's whole effect on the decision is the `Needs` the caller
/// derives from it plus the one house fact — keeping `claim` would tempt this
/// pure function to re-read text it has no business judging. See the report.
pub fn safe_to_pilot(needs: &Needs, house: &PilotHouse) -> Result<PilotPlan, Blocked> {
    match needs {
        // A clone and a read is safe on its own: it is exactly what the fence is for.
        Needs::DownloadOnly => Ok(plan()),
        Needs::Gpu => {
            if house.gpu_can_run_model {
                Ok(plan())
            } else {
                Err(Blocked::Gpu {
                    unblock: "a weight this house can run (e.g. a GGUF that fits its GPU)",
                })
            }
        }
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
    fn download_only_is_always_allowed_and_never_network() {
        for house in [amd_no_gguf(), gpu_ready()] {
            let p = safe_to_pilot(&Needs::DownloadOnly, &house).unwrap();
            assert!(p.pinned_clone);
            assert!(!p.network, "a pilot run never opens the network");
            assert_eq!(p.report, "report.md");
        }
    }

    #[test]
    fn gpu_is_allowed_only_when_the_house_can_serve_it() {
        // The subject turn: blocked until a GGUF exists.
        let b = safe_to_pilot(&Needs::Gpu, &amd_no_gguf()).unwrap_err();
        assert!(matches!(b, Blocked::Gpu { .. }));
        assert!(
            b.unblock().contains("weight this house can run"),
            "names what unblocks it: {}",
            b.unblock()
        );
        // Once a serving weight exists, it is the same fence, still offline.
        let p = safe_to_pilot(&Needs::Gpu, &gpu_ready()).unwrap();
        assert!(!p.network && p.pinned_clone);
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
    /// and every blocked cell states an unblock.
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
                let allowed = matches!(need, Needs::DownloadOnly)
                    || (matches!(need, Needs::Gpu) && house.gpu_can_run_model);
                let r = safe_to_pilot(&need, &house);
                assert_eq!(
                    r.is_ok(),
                    allowed,
                    "{need:?} / gpu_can_run={}",
                    house.gpu_can_run_model
                );
                match r {
                    Ok(p) => assert!(!p.network, "{need:?} allowed with network on"),
                    Err(b) => assert!(!b.unblock().is_empty(), "{need:?} blocked with no unblock"),
                }
            }
        }
    }
}
