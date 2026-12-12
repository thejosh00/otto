//! What an app gives the kernel (plan v3, Phase 4).
//!
//! The kernel (state, wake, poke, progress, notify, ...) knows apps only through this trait and
//! the registry in `crate::apps`. It iterates every registered app at five places, each after its
//! own fixed behaviour, so an app whose hooks are all empty changes nothing:
//! - which harness modules a wake is given (`wake::select::select_modules`);
//! - what goes into a run's progress mark (`progress::mark`);
//! - what must finish before a claim of done holds (`state::commands::set_status`);
//! - what to notify the person about (`notify::pass`);
//! - what to do when a wake completes (the `Complete` arm in `wake`).
//!
//! Every hook has an empty default. Kernel functions that iterate the registry have a `_with`
//! form taking the apps explicitly; tests pass `&[]` to run the kernel with no apps at all.

use crate::fnv::Fnv;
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
    /// after the kernel's own work.
    fn wake_completed(&self, _id: &str, _run_dir: &Path, _state: &mut RunState, _n: u32) {}
}

#[cfg(test)]
pub(crate) mod tests {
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
            vec![Notice { key: "stub".to_string(), message: "from the stub".to_string() }]
        }
        fn wake_completed(&self, _id: &str, _run_dir: &Path, state: &mut RunState, _n: u32) {
            state.facts.insert("stub-saw-completion".to_string(), serde_json::Value::Bool(true));
        }
    }

    #[test]
    fn the_registry_names_its_apps_once() {
        let names: Vec<&str> = crate::apps::APPS.iter().map(|a| a.name()).collect();
        let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(names.len(), unique.len(), "{names:?}");
    }
}
