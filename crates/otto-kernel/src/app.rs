//! What an app gives the kernel (plan v3, Phase 4).
//!
//! The kernel (state, wake, poke, progress, notify, ...) knows apps only through this trait and
//! the app registry. It iterates every registered app at these places, each after its
//! own fixed behaviour, so an app whose hooks are all empty changes nothing:
//! - which harness modules a wake is given (`wake::select::select_modules`);
//! - what goes into a run's progress mark (`progress::mark`);
//! - what must finish before a claim of done holds (`state::commands::set_status`);
//! - what to notify the person about (`notify::pass`);
//! - what to do when a wake completes (the `Complete` arm in `wake`);
//! - what to do on each of poke's passes (`poke::poke_pass`);
//! - which directories a wake's sandbox is granted beyond the run's own (`wake::launcher`);
//! - what a gate's `--about` names, and what to do when such a gate is answered
//!   (`state::ops::resolve_about`, `state::ops::gate_answered`).
//!
//! Every hook has an empty default. Kernel functions that iterate the registry have a `_with`
//! form taking the apps explicitly; tests pass `&[]` to run the kernel with no apps at all.

use crate::clock::Timestamp;
use crate::error::OttoError;
use crate::fnv::Fnv;
use crate::state::Gate;
use crate::notify::Notice;
use crate::state::RunState;
use crate::wake::select::Seen;
use std::path::Path;

pub trait App: Sync {
    /// The app's name, for logs and tests.
    #[allow(dead_code)] // read by tests only, so far
    fn name(&self) -> &'static str;

    /// Harness modules this app asks for, given the run's state and what its journal has seen.
    fn modules(&self, _state: &RunState, _seen: &Seen) -> Vec<&'static str> {
        Vec::new()
    }

    /// Adds what the app owns in the run directory to the progress mark. Nothing by default, so
    /// the mark of every existing run is unchanged.
    fn progress(&self, _run_dir: &Path, _state: &RunState, _hash: &mut Fnv) {}

    /// What must finish before a claim of done holds, appended to the claim's `left_open`.
    fn done_blockers(&self, _run_dir: &Path, _state: &RunState) -> Vec<String> {
        Vec::new()
    }

    /// Notices about this run that the app wants sent; `notify::pass` sends each new one once.
    fn notices(&self, _run_dir: &Path, _state: &RunState) -> Vec<Notice> {
        Vec::new()
    }

    /// Called once when wake `n` of run `id` met the contract, inside the run's state transaction,
    /// after the kernel's own work and before the kernel records `wake-complete`. Returns lines the
    /// kernel prints under its "wake complete" line; the app prints nothing itself.
    fn wake_completed(&self, _id: &str, _run_dir: &Path, _state: &mut RunState, _n: u32) -> Vec<String> {
        Vec::new()
    }

    /// What a gate's `--about` names, resolved to what is kept on the gate: `None` when it is not
    /// this app's. The kernel asks each app in turn and takes the first that claims it.
    fn resolve_about(&self, _run_dir: &Path, _about: &str) -> Option<Result<String, OttoError>> {
        None
    }

    /// Called when `gate`, which was about something (`gate.about`), is answered with `answer` at
    /// `at`, inside the run's state transaction. Best effort: nothing here can stop the answer.
    fn gate_answered(&self, _run_dir: &Path, _gate: &Gate, _answer: &str, _at: Timestamp) {}

    /// Called on each of poke's passes that isn't a dry run, holding poke's lock, before the runs
    /// are read, so a run it wakes is seen by the same pass. Returns lines for poke's report; the
    /// kernel prefixes each with `otto poke: `.
    fn poke_pass(&self) -> Vec<String> {
        Vec::new()
    }

    /// Called after wake handling of run `run_id` has finished and been recorded, on the way out
    /// of the wake. What goes wrong in it is the app's own: it can't fail the wake.
    fn after_wake(&self, _run_id: &str) {}

    /// Called first on each of poke's passes that isn't a dry run, before the runs directory is
    /// checked or poke's lock taken. Returns lines for poke's report, or an error line; the
    /// kernel prefixes either with `otto poke: `.
    fn before_poke(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    /// Called when run `run_id` claims done, after the claim is printed and before what is left
    /// open is; an error stops the command.
    fn at_done(&self, _run_id: &str) -> Result<(), OttoError> {
        Ok(())
    }

    /// Directories a wake of this run is granted besides the run's own, its working directory and
    /// its repos.
    fn grants(&self, _state: &RunState) -> Vec<String> {
        Vec::new()
    }
}

static REGISTRY: std::sync::OnceLock<&'static [&'static dyn App]> = std::sync::OnceLock::new();

/// Registers the apps this binary is built with. The first registration wins; later ones are
/// ignored, so registering the same apps again is harmless.
pub fn register(apps: &'static [&'static dyn App]) {
    let _ = REGISTRY.set(apps);
}

/// The registered apps, in registration order: none until `register` is called.
pub fn registered() -> &'static [&'static dyn App] {
    REGISTRY.get().copied().unwrap_or(&[])
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused_imports, dead_code))]
pub mod tests {
    use super::*;

    /// An app with one effect per hook, so a test can tell whether a call site iterates the
    /// registry: each test that uses it fails if its call site is unwired.
    pub struct Stub;

    impl App for Stub {
        fn name(&self) -> &'static str {
            "stub"
        }
        fn modules(&self, _state: &RunState, _seen: &Seen) -> Vec<&'static str> {
            vec!["stub-module"]
        }
        fn progress(&self, _run_dir: &Path, _state: &RunState, hash: &mut Fnv) {
            hash.field(b"stub");
        }
        fn done_blockers(&self, _run_dir: &Path, _state: &RunState) -> Vec<String> {
            vec!["the stub's work".to_string()]
        }
        fn notices(&self, _run_dir: &Path, _state: &RunState) -> Vec<Notice> {
            vec![Notice {
                key: "stub".to_string(),
                message: "from the stub".to_string(),
            }]
        }
        fn wake_completed(&self, _id: &str, _run_dir: &Path, state: &mut RunState, _n: u32) -> Vec<String> {
            state.facts.insert(
                "stub-saw-completion".to_string(),
                serde_json::Value::Bool(true),
            );
            Vec::new()
        }
        fn resolve_about(&self, _run_dir: &Path, about: &str) -> Option<Result<String, OttoError>> {
            about.starts_with("stub:").then(|| Ok(format!("{about}@stub")))
        }
        fn gate_answered(&self, run_dir: &Path, _gate: &Gate, answer: &str, _at: Timestamp) {
            let _ = std::fs::write(run_dir.join("stub-answer"), answer);
        }
        fn poke_pass(&self) -> Vec<String> {
            vec!["the stub's pass".to_string()]
        }
        fn grants(&self, _state: &RunState) -> Vec<String> {
            vec!["/stub/grant".to_string()]
        }
    }
}
