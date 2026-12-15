//! Which harness modules a wake is given (plan v3, Phase 3: "Selection can't rely on guessing").
//!
//! `policy.harness = all` (or absent): every module, the pinned `prompt::HARNESS`. `auto`: the core
//! plus the modules the run has actually used, chosen by `select_modules` — a pure function of the
//! run's state and journal, so it can be tested and shown (`otto wake <id> --dry-run`) without
//! launching anything.

use crate::state::{HarnessPolicy, RunState, WrapKind};
use serde_json::Value;
use std::collections::BTreeSet;

/// What `select_modules` reads besides `run.json`: the journal's events and whether
/// `artifacts/todo.md` exists (a file, not state, so it is handed in to keep the choice pure).
pub struct Seen<'a> {
    pub journal: &'a [Value],
    pub todo: bool,
}

fn event(v: &Value) -> &str {
    v.get("event").and_then(Value::as_str).unwrap_or_default()
}

/// Every module name, in harness order, once.
pub fn all_modules() -> BTreeSet<&'static str> {
    super::prompt::MODULES.iter().map(|m| m.0).collect()
}

/// The modules an `auto` wake is given. Core always (it isn't a module). Then:
/// - first wake (no `wake-started` in the journal yet): every module;
/// - a done claim waiting (`run.json` `doneClaim`): `checking-done`;
/// - wraps a skill: `skill-files`;
/// - a check now (`run.json` `check`), or ever `check-set` — which `arm-timer --check` journals
///   too (by `wake`), so it also covers "armed a timer with one": `check-scripts`;
/// - `artifacts/todo.md` exists: `todo`;
/// - any module whose `guide-read` events name two or more distinct wakes;
/// - whatever each registered app asks for (`App::modules`), e.g. the changes app's `changes`
///   (`launcher.repos` non-empty, or ever `change-submitted` / `lock-acquired`), the outputs app's
///   `outputs` and the messages app's `messages`.
pub fn select_modules(state: &RunState, seen: &Seen) -> BTreeSet<&'static str> {
    select_modules_with(crate::app::registered(), state, seen)
}

/// `select_modules`, with the apps whose modules are added given rather than the registry's.
pub fn select_modules_with(apps: &[&dyn crate::app::App], state: &RunState, seen: &Seen) -> BTreeSet<&'static str> {
    if !seen.journal.iter().any(|v| event(v) == "wake-started") {
        return all_modules();
    }
    let ever = |names: &[&str]| seen.journal.iter().any(|v| names.contains(&event(v)));
    let mut out = BTreeSet::new();
    if state.done_claim.is_some() {
        out.insert("checking-done");
    }
    if state.wraps.kind == WrapKind::Skill {
        out.insert("skill-files");
    }
    if state.check.is_some() || ever(&["check-set"]) {
        out.insert("check-scripts");
    }
    if seen.todo {
        out.insert("todo");
    }
    for module in all_modules() {
        let wakes: BTreeSet<String> = seen
            .journal
            .iter()
            .filter(|v| event(v) == "guide-read" && v.get("topic").and_then(Value::as_str) == Some(module))
            .map(|v| v.get("wake").map(Value::to_string).unwrap_or_default())
            .collect();
        if wakes.len() >= 2 {
            out.insert(module);
        }
    }
    for app in apps {
        out.extend(app.modules(state, seen));
    }
    out
}

/// The run's journal, as values; lines that don't parse are skipped. Empty when there is none.
fn read_journal(run_dir: &std::path::Path) -> Vec<Value> {
    crate::state::links::read_to_string(run_dir.join("journal.jsonl"))
        .map(|text| text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

/// The modules wake `n` was given, as its `wake-started` line records them: `None` when the
/// journal has no such line or it predates the record (plan v3 item 3.3).
pub fn modules_given(run_dir: &std::path::Path, n: u32) -> Option<Vec<String>> {
    read_journal(run_dir)
        .iter()
        .rev()
        .find(|v| event(v) == "wake-started" && v.get("wake").and_then(Value::as_u64) == Some(u64::from(n)))?
        .get("modules")?
        .as_array()?
        .iter()
        .map(|m| m.as_str().map(str::to_string))
        .collect()
}

/// The modules the run's next wake would be given, read from disk: every one under `all`.
pub fn modules_for(state: &RunState) -> BTreeSet<&'static str> {
    match state.policy.harness {
        HarnessPolicy::All => all_modules(),
        HarnessPolicy::Auto => {
            let dir = crate::paths::runs_dir().join(&state.id);
            let journal = read_journal(&dir);
            let todo = dir.join("artifacts/todo.md").exists();
            select_modules(state, &Seen { journal: &journal, todo })
        }
    }
}

/// What `otto wake <id> --dry-run` says of the harness, ahead of the command line.
pub fn dry_run_line(policy: HarnessPolicy, modules: &BTreeSet<&str>) -> String {
    let list = if modules.is_empty() { "none (the core only)".to_string() } else { modules.iter().copied().collect::<Vec<_>>().join(", ") };
    format!("harness: {} — modules: {list}", policy.as_str())
}

/// The harness text the run's next wake is given: exactly `HARNESS` under `all`.
pub fn harness_for(state: &RunState) -> String {
    match state.policy.harness {
        HarnessPolicy::All => super::prompt::HARNESS.to_string(),
        HarnessPolicy::Auto => super::prompt::compose_selected(&modules_for(state)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state() -> RunState {
        crate::state::test_run_state("sel")
    }

    fn pick(state: &RunState, journal: &[Value], todo: bool) -> Vec<&'static str> {
        select_modules(state, &Seen { journal, todo }).into_iter().collect()
    }

    fn woke() -> Vec<Value> {
        vec![json!({"event": "wake-started", "wake": 1})]
    }

    fn with(event: Value) -> Vec<Value> {
        let mut j = woke();
        j.push(event);
        j
    }

    /// With no apps registered, a run with history gets the kernel's own modules; the registry's
    /// apps (the changes app's `changes`, the outputs app's `outputs`, the messages app's `messages`) and any other app's
    /// modules are added to them.
    #[test]
    fn no_apps_choose_the_kernels_modules_and_an_app_adds_its_own() {
        crate::apps::register_for_tests();
        let mut state = state();
        state.launcher.repos = vec!["repo".into()];
        let mut journal = with(json!({"event": "message-sent"}));
        journal.push(json!({"event": "output-published"}));
        let seen = Seen { journal: &journal, todo: true };
        let none = select_modules_with(&[], &state, &seen);
        assert_eq!(none.iter().copied().collect::<Vec<_>>(), ["todo"]);
        let registry = select_modules(&state, &seen);
        assert_eq!(registry.iter().copied().collect::<Vec<_>>(), ["changes", "messages", "outputs", "todo"]);
        let stub = select_modules_with(&[&crate::app::tests::Stub], &state, &seen);
        assert!(stub.contains("stub-module") && stub.is_superset(&none), "{stub:?}");
    }

    #[test]
    fn the_dry_run_line_names_the_policy_and_the_modules() {
        let set: BTreeSet<&str> = ["messages", "todo"].into_iter().collect();
        assert_eq!(dry_run_line(HarnessPolicy::Auto, &set), "harness: auto — modules: messages, todo");
        assert_eq!(dry_run_line(HarnessPolicy::Auto, &BTreeSet::new()), "harness: auto — modules: none (the core only)");
        assert!(dry_run_line(HarnessPolicy::All, &all_modules()).starts_with("harness: all — modules: changes, check-scripts"));
    }

    #[test]
    fn a_first_wake_gets_every_module() {
        assert_eq!(pick(&state(), &[], false).len(), all_modules().len());
        assert_eq!(pick(&state(), &[json!({"event": "run-created"})], false).len(), all_modules().len());
    }

    #[test]
    fn a_later_wake_with_nothing_used_gets_only_the_core() {
        assert!(pick(&state(), &woke(), false).is_empty());
    }

    #[test]
    fn a_checking_wake_gets_checking_done() {
        let mut s = state();
        s.done_claim = Some(crate::state::DoneClaim { by_wake: 1, at: crate::clock::Timestamp::now(), reason: None, left_open: vec![] });
        assert_eq!(pick(&s, &woke(), false), vec!["checking-done"]);
    }

    #[test]
    fn a_skill_run_gets_skill_files() {
        let mut s = state();
        s.wraps.kind = WrapKind::Skill;
        assert_eq!(pick(&s, &woke(), false), vec!["skill-files"]);
    }

    #[test]
    fn repos_a_submitted_change_or_a_lock_give_changes() {
        crate::apps::register_for_tests();
        let mut s = state();
        s.launcher.repos = vec!["/r".into()];
        assert_eq!(pick(&s, &woke(), false), vec!["changes"]);
        assert_eq!(pick(&state(), &with(json!({"event": "change-submitted", "change": 1})), false), vec!["changes"]);
        assert_eq!(pick(&state(), &with(json!({"event": "lock-acquired", "repo": "/r"})), false), vec!["changes"]);
    }

    #[test]
    fn a_check_now_or_ever_set_gives_check_scripts() {
        let mut s = state();
        s.check = serde_json::from_value(json!({"script": "check.sh", "wakeAfter": 1})).ok();
        assert!(s.check.is_some(), "a check parses");
        assert_eq!(pick(&s, &woke(), false), vec!["check-scripts"]);
        assert_eq!(pick(&state(), &with(json!({"event": "check-set", "by": "wake"})), false), vec!["check-scripts"]);
    }

    #[test]
    fn a_status_alone_gives_outputs() {
        crate::apps::register_for_tests();
        let published = json!({"event": "output-published", "output": crate::apps::outputs::STATUS_KEY});
        assert_eq!(pick(&state(), &with(published), false), vec!["outputs"]);
    }

    #[test]
    fn an_output_or_stages_give_outputs() {
        crate::apps::register_for_tests();
        assert_eq!(pick(&state(), &with(json!({"event": "output-published"})), false), vec!["outputs"]);
        assert_eq!(pick(&state(), &with(json!({"event": "stages-set"})), false), vec!["outputs"]);
    }

    #[test]
    fn a_message_sent_gives_messages() {
        crate::apps::register_for_tests();
        assert_eq!(pick(&state(), &with(json!({"event": "message-sent"})), false), vec!["messages"]);
    }

    /// `messages` is the messages app's to ask for: the kernel alone never picks it.
    #[test]
    fn the_kernel_alone_never_picks_messages() {
        let journal = with(json!({"event": "message-sent"}));
        let seen = Seen { journal: &journal, todo: false };
        assert!(select_modules_with(&[], &state(), &seen).is_empty());
        assert_eq!(select_modules_with(&[&crate::apps::messages::Messages], &state(), &seen).into_iter().collect::<Vec<_>>(), ["messages"]);
    }

    #[test]
    fn a_todo_file_gives_todo() {
        assert_eq!(pick(&state(), &woke(), true), vec!["todo"]);
    }

    #[test]
    fn a_topic_read_in_two_wakes_is_given_but_not_one_read_twice_in_one() {
        let mut j = woke();
        j.push(json!({"event": "guide-read", "topic": "messages", "wake": 1}));
        j.push(json!({"event": "guide-read", "topic": "messages", "wake": 1}));
        assert!(pick(&state(), &j, false).is_empty(), "one wake reading twice isn't a habit");
        j.push(json!({"event": "guide-read", "topic": "messages", "wake": 2}));
        assert_eq!(pick(&state(), &j, false), vec!["messages"]);
    }
}
