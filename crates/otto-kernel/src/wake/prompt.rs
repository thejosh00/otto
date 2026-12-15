//! The two halves of what a wake is told: a fixed operating procedure, and the little that is
//! specific to this wake.
//!
//! **A correction worth recording, because the opposite was believed first.** Two separate
//! `claude -p` invocations of identical *trivial* text (`--tools ""`, so the prompt was
//! essentially all prefix) did show cross-process cache reuse: the second read 49,480 tokens
//! from cache, created none, and cost $0.012 against $0.200. That looked like an argument that
//! prefix stability was worth 16× and therefore a correctness property.
//!
//! It is not. Measured on real wakes — including two wakes of the *same* run, whose prompt is
//! byte-identical — `cache_creation_input_tokens` is ~12,000 **every time** and cross-wake
//! reuse never appears. With tools enabled the request carries per-invocation content, so the
//! cacheable prefix is rewritten per wake regardless. The very large `cache_read` figures a
//! real wake reports (500k–800k tokens) are *within*-wake reuse across its own turns, which
//! happens no matter what otto does.
//!
//! So the honest cost model is: every wake pays a cold start of roughly 12k cache-creation
//! tokens, and what dominates after that is how many turns of real work it does. Trivial wakes
//! measured $0.18–$0.25. Keeping the harness byte-stable is still the right shape — embedding
//! it is simpler than resolving a path, and it cannot drift from the code that depends on it —
//! but it buys nothing measurable and must not be defended as though it did.
//!
//! The split, then, is for clarity rather than economy:
//!
//! - **`HARNESS`** is the operating procedure, `include_str!`d so there is no path to resolve
//!   and no file to go missing. It is written as a core (`harness/wake/core.md`) and modules
//!   (`harness/wake/<module>.md`), each put back where the core marks it, so the text a wake is
//!   given is the same whole it always was (plan v3, Phase 3).
//! - **`user_prompt`** is what differs per wake. It stays small because the wake reads the rest
//!   off disk itself, which is cheaper than being told it.
//!
//! `wake::mod` journals `cacheRead`/`cacheCreation` per wake so this stays measured rather than
//! assumed — that accounting is what caught the mistake above.

/// The core of the operating procedure. A line `<!-- harness: <file> -->` marks where a module's
/// text goes.
const CORE: &str = include_str!("../../../../harness/wake/core.md");

/// The harness's modules: (module, file stem, text). A module may be more than one file when its
/// text sits in more than one place in the core (`changes` and its repo locks).
pub const MODULES: &[(&str, &str, &str)] = &[
    ("checking-done", "checking-done", include_str!("../../../../harness/wake/checking-done.md")),
    ("todo", "todo", include_str!("../../../../harness/wake/todo.md")),
    ("skill-files", "skill-files", include_str!("../../../../harness/wake/skill-files.md")),
    ("outputs", "outputs", include_str!("../../../../harness/wake/outputs.md")),
    ("messages", "messages", include_str!("../../../../harness/wake/messages.md")),
    ("changes", "changes", include_str!("../../../../harness/wake/changes.md")),
    ("check-scripts", "check-scripts", include_str!("../../../../harness/wake/check-scripts.md")),
    ("changes", "changes-repo-locks", include_str!("../../../../harness/wake/changes-repo-locks.md")),
];

/// The topics a wake can read again with `otto state guide <topic>`: one per module, in harness
/// order, with what each covers. The one source for both the core's index and the command's
/// listing.
pub const TOPICS: &[(&str, &str)] = &[
    ("checking-done", "claiming done, and checking a done claim as the wake that didn't do the work"),
    ("todo", "the todo: artifacts/todo.md, the plan of record when the work comes in pieces"),
    ("skill-files", "a wrapped skill that keeps its own files on disk"),
    ("outputs", "outputs: publishing what the person would want to find again, and its versions"),
    ("messages", "messages: delivering a report, a draft or news to the person's inbox"),
    ("changes", "changes to code: submitting a branch for review and landing, and repo locks"),
    ("check-scripts", "check scripts: a cheap script that decides whether a wake is worth starting"),
];

/// A topic's text, exactly as the harness has it: its module's files, in harness order.
pub fn guide(topic: &str) -> Option<String> {
    let text: String = MODULES.iter().filter(|m| m.0 == topic).map(|m| m.2).collect();
    (!text.is_empty()).then_some(text)
}

/// The core's index of topics, one line each.
pub fn index() -> String {
    TOPICS.iter().map(|(name, covers)| format!("- `{name}` — {covers}\n")).collect()
}

/// The marker in the core where the index of topics goes.
const INDEX: &str = "index";

/// The operating procedure every wake is given: the core with every module in its place.
/// Embedded, not read from disk — see above. What an `all` run gets, byte for byte.
pub static HARNESS: std::sync::LazyLock<String> = std::sync::LazyLock::new(compose);

/// The harness's identity, as a report is stamped with it and compared against: the whole module
/// set as this otto has it (the core with every module in place, the `all` composition), hashed.
/// Never one run's text: a run on `auto` is given less, and hashing that would make every one of
/// its reports read as "an older harness". So it equals `fnv(HARNESS)`, the value reports carried
/// before modules existed, and moves only when the core or a module changes.
pub fn harness_id() -> String {
    crate::fnv::hex(HARNESS.as_bytes())
}

/// The core, each marker line replaced by its module file's text, in the core's order.
fn compose() -> String {
    compose_from(None)
}

/// The harness for a run on `policy.harness = auto`: the core with only `modules` in their places.
/// A left-out module's marker line vanishes; the index still lists every topic, and one line under
/// it says which are given in full and that the rest are an `otto state guide` away.
pub fn compose_selected(modules: &std::collections::BTreeSet<&str>) -> String {
    compose_from(Some(modules))
}

/// The line under the index that an `auto` wake is given, saying what it has and what it lacks.
pub fn selected_line(modules: &std::collections::BTreeSet<&str>) -> String {
    let given: Vec<String> = TOPICS.iter().filter(|t| modules.contains(t.0)).map(|t| format!("`{}`", t.0)).collect();
    let all = TOPICS.iter().all(|t| modules.contains(t.0));
    match (given.is_empty(), all) {
        (_, true) => "\nThis wake is given every topic in full below.\n".to_string(),
        (true, _) => "\nThis wake is given none of these topics in full below: each is an `otto state guide <topic>` away.\n".to_string(),
        _ => format!(
            "\nThis wake is given {} in full below; the rest are an `otto state guide <topic>` away.\n",
            given.join(", ")
        ),
    }
}

fn compose_from(only: Option<&std::collections::BTreeSet<&str>>) -> String {
    let mut out = String::with_capacity(CORE.len() + MODULES.iter().map(|m| m.2.len()).sum::<usize>());
    for line in CORE.split_inclusive('\n') {
        match marker(line) {
            Some(INDEX) => {
                out.push_str(&index());
                if let Some(modules) = only {
                    out.push_str(&selected_line(modules));
                }
            }
            Some(file) => {
                let module = MODULES
                    .iter()
                    .find(|m| m.1 == file)
                    .unwrap_or_else(|| panic!("harness/wake/core.md marks {file:?}, which isn't a module"));
                if only.is_none_or(|set| set.contains(module.0)) {
                    out.push_str(module.2);
                }
            }
            None => out.push_str(line),
        }
    }
    out
}

/// Whether an argument is a composed wake harness, all or a selection — for showing it as a length.
pub fn is_harness(arg: &str) -> bool {
    let head = CORE.split_inclusive('\n').next().unwrap_or(CORE);
    arg.len() > head.len() && arg.starts_with(head) && arg.contains("## Guides\n")
}

fn marker(line: &str) -> Option<&str> {
    line.strip_prefix("<!-- harness: ")?.strip_suffix(" -->\n")
}

/// What this wake is told about itself. Deliberately small: paths, not contents. The wake
/// reads `run.json` and `handoff.md` with its own tools, which keeps this string — the part
/// that differs per wake and therefore cannot be cached — as short as possible.
pub fn user_prompt(run_id: &str, run_dir: &std::path::Path) -> String {
    format!(
        "Wake run `{run_id}`.\n\n\
         Its directory is `{dir}`, holding `run.json` (machine truth), `handoff.md` (the last \
         wake's account), `journal.jsonl`, `gates/` and `artifacts/`.\n\n\
         Orient from those, then do the next stretch of work and stop in a legal stopping \
         state, exactly as your instructions describe.",
        dir = run_dir.display(),
    )
}

/// A wake whose job is to check a done claim, not to do the work. Its own prompt, because nothing
/// in its orientation would otherwise make it anything but one more wake carrying on — and one
/// more wake carrying on is exactly the eye the claim was made by.
pub fn verify_prompt(run_id: &str, run_dir: &std::path::Path, claim: &crate::state::DoneClaim) -> String {
    let said = claim.reason.as_deref().map(|r| format!(", saying: {}", r.trim())).unwrap_or_default();
    format!(
        "Wake run `{run_id}` — to check a claim, not to do the work.\n\n\
         Its directory is `{dir}`. Wake {by} said the run is done{said}. It is not done until a wake that \
         did not do the work has checked: you. Follow \"Checking a done claim\" in your instructions, and \
         end with `otto state verify {run_id} --confirm` or `--reopen`.",
        dir = run_dir.display(),
        by = claim.by_wake,
    )
}

/// The wake after a check sent the run back: what was missing comes first, in the checker's words.
fn reopened_prompt(base: String, verdict: &crate::state::Verdict) -> String {
    format!(
        "{base}\n\nThe run said it was done, and a fresh check found it isn't. What it found, verbatim:\n\n\
         ---\n{}\n---\n\n\
         Fix that first, then claim done again.",
        verdict.reason.trim_end()
    )
}

/// What this wake is told about itself, given where the run stands: a checker when a done claim
/// is waiting, the fix first when the last wake was a check that reopened it, otherwise the plain
/// prompt.
pub fn for_wake(run_id: &str, run_dir: &std::path::Path, state: &crate::state::RunState) -> String {
    if let Some(claim) = &state.done_claim {
        return with_skill(verify_prompt(run_id, run_dir, claim), state);
    }
    let base = with_skill(user_prompt(run_id, run_dir), state);
    let last_wake = state.wake.as_ref().map(|w| w.n);
    match &state.last_verdict {
        Some(verdict) if !verdict.confirmed && Some(verdict.wake) == last_wake => reopened_prompt(base, verdict),
        _ => base,
    }
}

/// A wrapped skill's file, or that there isn't one: invoking a skill by name is the first thing a
/// wake does, and when it fails the wake is left to hunt for the skill's SKILL.md by itself — one
/// did, the first wake of a run whose skill had never been installed. Looked for every wake, since
/// a skill can be uninstalled under a run that was created with it. Nothing for a plugin's skill,
/// which otto doesn't look for (`paths::skill_places`).
fn with_skill(prompt: String, state: &crate::state::RunState) -> String {
    let (crate::state::WrapKind::Skill, Some(name)) = (state.wraps.kind, &state.wraps.reference) else {
        return prompt;
    };
    let workdir = crate::config::workdir_for(state);
    let places = crate::paths::skill_places(name, workdir.as_deref());
    if places.is_empty() {
        return prompt;
    }
    match places.iter().find(|p| p.is_file()) {
        Some(file) => format!("{prompt}\n\nIt wraps the skill `{name}`, whose file is `{}`.", file.display()),
        None => format!(
            "{prompt}\n\nIt wraps the skill `{name}`, which isn't installed: there is no `{}`, so invoking it by \
             name will fail.",
            places[0].display()
        ),
    }
}

/// A human answering a gate. Their words are passed through verbatim and clearly marked as
/// theirs, because they must be recorded character-for-character before anything acts on them —
/// paraphrasing a decision and then acting on the paraphrase two days later is how a run
/// drifts from what was actually approved. `otto answer` records them itself before the wake
/// starts, and then the gate is closed and there is nothing to close: telling the wake to
/// `close-gate` anyway sent it into "no gate is open", an exit 2 the harness says means stop —
/// three wakes reported it the day feedback landed. Only a wake started by hand with `--answer`
/// still has the gate open.
pub fn answer_prompt(base: &str, answer: &str, gate_open: bool) -> String {
    let record = if gate_open {
        "Record it with `otto state close-gate` before acting on it."
    } else {
        "otto has already recorded it, verbatim, and closed the gate (`gates/`): there is nothing to \
         close. Act on it."
    };
    format!(
        "{base}\n\nA person has answered the open gate. Their answer, verbatim:\n\n\
         ---\n{answer}\n---\n\n\
         {record}",
        answer = answer.trim_end(),
    )
}

/// A wake's prompt when the run's wait has run out (`state::Wait`): told first, since what it was
/// waiting on is the first thing it would otherwise check, and sleep on again.
pub fn with_overdue_wait(prompt: &str, wait: &crate::state::Wait) -> String {
    format!("{prompt}\n\nBefore anything else: {}.", crate::state::commands::overdue_wait(wait))
}

/// What an enforced-sandbox wake is told up front: credentials are closed for good while it is
/// sandboxed, so a step needing one (a push, `gh`) is left to the person, not retried.
pub const SANDBOXED: &str = include_str!("../../../../harness/sandboxed.md");

/// A wake's prompt when its run's sandbox is enforced (`sandbox::enforced`). Before the notes, which stay last.
pub fn with_sandboxed(prompt: &str) -> String {
    format!("{prompt}\n\n{}", SANDBOXED.trim_end())
}

/// A wake's prompt with the run's notes appended — the person's, then what happened to its work
/// (see `notes::for_wake`). Last, so that an answer's "record it before acting" instruction is not
/// buried under them.
pub fn with_notes(prompt: &str, notes: &str) -> String {
    format!("{prompt}\n\n{notes}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Plan v3 item 3.4: the harness's identity is the whole module set, today's `all` text hashed,
    /// so the reports already on disk keep reading as this harness. Never one selection's text.
    #[test]
    fn the_harness_id_is_the_whole_module_set_and_did_not_move() {
        assert_eq!(harness_id(), crate::fnv::hex(HARNESS.as_bytes()));
        assert_eq!(harness_id(), "fa4996b81f84832e");
        let all: std::collections::BTreeSet<&str> = crate::wake::select::all_modules();
        // An auto wake given every module still has a line saying so: its text isn't the id either.
        assert_ne!(crate::fnv::hex(compose_selected(&all).as_bytes()), harness_id());
        for module in &all {
            let fewer: std::collections::BTreeSet<&str> = all.iter().copied().filter(|m| m != module).collect();
            assert_ne!(crate::fnv::hex(compose_selected(&fewer).as_bytes()), harness_id());
        }
    }

    #[test]
    fn a_sandboxed_wake_is_told_after_its_prompt() {
        let told = with_sandboxed("the prompt");
        assert!(told.starts_with("the prompt\n\n"), "{told}");
        assert!(told.ends_with(SANDBOXED.trim_end()));
        assert!(SANDBOXED.contains("enforced sandbox") && SANDBOXED.contains("`Needs`") && SANDBOXED.contains("don't retry"));
        // Notes still come last when both are given.
        let both = with_notes(&with_sandboxed("p"), "NOTES");
        assert!(both.ends_with("NOTES") && both.contains("enforced sandbox"));
    }

    /// The composition is pinned: what every wake is given changes only on purpose.
    #[test]
    fn the_composed_harness_is_pinned() {
        assert_eq!(HARNESS.len(), 50149);
        assert_eq!(crate::fnv::hex(HARNESS.as_bytes()), "fa4996b81f84832e");
    }

    /// The core's index lists every topic, once, in the words `otto state guide` lists them in;
    /// every module is a topic, and every topic a module.
    #[test]
    fn the_index_lists_every_topic() {
        let mut modules: Vec<&str> = MODULES.iter().map(|m| m.0).collect();
        modules.dedup_by(|a, b| a == b);
        modules.sort();
        modules.dedup();
        let mut topics: Vec<&str> = TOPICS.iter().map(|t| t.0).collect();
        topics.sort();
        assert_eq!(topics, modules);
        assert_eq!(TOPICS.len(), 7);
        let guides = &HARNESS[HARNESS.find("## Guides\n").unwrap()..HARNESS.find("## Stopping\n").unwrap()];
        for (name, covers) in TOPICS {
            assert_eq!(guides.matches(&format!("- `{name}` — {covers}\n")).count(), 1, "{name} in the index");
        }
        assert!(guides.contains("otto state guide <topic>"));
    }

    /// A topic is its module's text exactly, its files in harness order; nothing else is one.
    #[test]
    fn a_guide_is_its_modules_text() {
        assert_eq!(guide("outputs").unwrap(), include_str!("../../../../harness/wake/outputs.md"));
        assert_eq!(
            guide("changes").unwrap(),
            [include_str!("../../../../harness/wake/changes.md"), include_str!("../../../../harness/wake/changes-repo-locks.md")].concat()
        );
        assert_eq!(guide("index"), None);
        assert_eq!(guide("nope"), None);
    }

    /// Every module file is put in exactly once, the core marks nothing that isn't one, and no
    /// marker reaches a wake.
    #[test]
    fn every_module_goes_in_once_and_no_marker_is_left() {
        let marks: Vec<&str> = CORE.split_inclusive('\n').filter_map(marker).collect();
        for (_, file, _) in MODULES {
            assert_eq!(marks.iter().filter(|m| *m == file).count(), 1, "{file} must be marked once in core.md");
        }
        assert_eq!(marks.iter().filter(|m| **m == INDEX).count(), 1, "the index must be marked once in core.md");
        assert_eq!(marks.len(), MODULES.len() + 1, "core.md marks {marks:?}");
        assert!(!HARNESS.contains("<!-- harness:"));
    }

    /// The files on disk are the ones compiled in: no other copy of the harness a person could
    /// edit apart from them.
    #[test]
    fn the_modules_are_the_only_copy_of_the_harness() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../harness/wake");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        on_disk.sort();
        let mut compiled: Vec<String> = MODULES.iter().map(|m| format!("{}.md", m.1)).collect();
        compiled.push("core.md".into());
        compiled.sort();
        assert_eq!(on_disk, compiled);
        assert!(!Path::new(env!("CARGO_MANIFEST_DIR")).join("../../harness/wake.md").exists());
    }

    /// Hygiene, not economy — see the module note. Kept because a harness that varied per run
    /// would be a sign something run-specific had leaked into the shared procedure.
    #[test]
    fn a_composition_is_stable_and_every_subset_composes_cleanly() {
        let one = HARNESS.as_str();
        let two = compose();
        assert_eq!(one.as_bytes(), two.as_bytes());
        let names: Vec<&str> = TOPICS.iter().map(|t| t.0).collect();
        for mask in 0u32..(1 << names.len()) {
            let set: std::collections::BTreeSet<&str> =
                names.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, n)| *n).collect();
            let text = compose_selected(&set);
            assert_eq!(text.as_bytes(), compose_selected(&set).as_bytes(), "same set, same bytes");
            assert!(!text.contains("<!-- harness:"), "a marker left in {set:?}");
            assert!(text.contains(&index()), "the index lists every topic for {set:?}");
            assert_eq!(text.matches(selected_line(&set).as_str()).count(), 1, "one line says what {set:?} is given");
            for (module, _, body) in MODULES {
                let count = text.matches(*body).count();
                if set.contains(module) {
                    assert_eq!(count, 1, "{module} once in {set:?}");
                } else {
                    assert_eq!(count, 0, "{module} absent from {set:?}");
                }
            }
        }
        assert!(!HARNESS.contains("This wake is given"), "an all run's harness has no such line");
        assert!(
            !HARNESS.contains("{}") && !HARNESS.contains("{run"),
            "the harness must not be a format template — the operating procedure is shared by \
             every run, so anything run-specific belongs in the user prompt"
        );
    }

    /// A run id in the shared procedure would mean one run's instructions leaking into
    /// another's, so assert the harness names no concrete run.
    #[test]
    fn the_harness_names_no_particular_run() {
        for probe in ["2026-", "run-", "/Users/"] {
            assert!(
                !HARNESS.contains(probe),
                "harness must carry nothing run-specific, found {probe:?}"
            );
        }
    }

    #[test]
    fn the_harness_carries_the_stopping_contract() {
        for required in ["awaiting_human", "sleeping", "handoff.md", "arm-timer", "open-gate"] {
            assert!(HARNESS.contains(required), "harness must cover {required}");
        }
    }

    /// A wrapped skill that names its own way of handing code back — its app's submit, a message
    /// saying the branch is ready to merge — left the wake to choose between it and a change, and
    /// to work out which from an earlier wake's precedent. "Changes to code" settles it where a wake
    /// handing code back reads: the code still goes back as a change, the skill's own part still
    /// happens beside it, and the skill's way of landing it does not.
    #[test]
    fn a_wrapped_way_back_still_goes_back_as_a_change() {
        let changes = HARNESS
            .split("\n## Changes to code\n")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .expect("the harness has a Changes to code section")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for said in ["its own way back", "still goes back as a change", "alongside the change", "not its way of landing"] {
            assert!(changes.contains(said), "Changes to code must say {said:?}");
        }
    }

    /// The harness told every wake to run `check-authorized` before a push, every time, and the
    /// lander's instructions told it to confirm an approved change with `change check`:
    /// `check-authorized` refuses an approved change and says to open a gate, which the lander is
    /// never to do about a landing. Where a wake reads how an outward action is checked, it must
    /// read that an approved change is checked on the change.
    #[test]
    fn an_approved_change_is_checked_on_the_change() {
        let undone = HARNESS
            .split("\n## Things that cannot be undone\n")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .expect("the harness has a Things that cannot be undone section")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for said in ["otto state change check <id> <change> --head <sha>", "is not run for landing an approved change", "no gate is opened"] {
            assert!(undone.contains(said), "Things that cannot be undone must say {said:?}");
        }
    }

    /// "Staying cheap" told a wake to delegate to subagents, and only shell jobs were said to die
    /// with the wake. Subagents run in the background by default, so a wake delegated four jobs,
    /// exited cleanly, and the next wake redid all of it (feedback from lectio-teach, wake 16). Where
    /// a wake reads to delegate, it must also read that it waits for them before it stops.
    #[test]
    fn a_wake_waits_for_its_subagents_before_it_stops() {
        let cheap = HARNESS
            .split("\n## Staying cheap\n")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .expect("the harness has a Staying cheap section")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for said in ["Wait for every subagent before you stop", "dies with this wake", "in the foreground"] {
            assert!(cheap.contains(said), "Staying cheap must say {said:?}");
        }
        let waiting = HARNESS.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            waiting.contains("a background subagent or a watcher can die when this wake ends"),
            "A background job is not a way back must name subagents"
        );
    }

    #[test]
    fn a_note_asking_for_what_the_wrapped_instructions_forbid_is_answered_not_gated() {
        let notes = HARNESS
            .split("\n## Notes\n")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .expect("the harness has a Notes section")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for said in [
            "A note asking for what your instructions forbid outright",
            "no answer could let you",
            "Don't gate it",
            "`--kind update`",
            "whose step it is instead",
        ] {
            assert!(notes.contains(said), "Notes must say {said:?}");
        }
    }

    #[test]
    fn the_user_prompt_is_small_and_run_specific() {
        let prompt = user_prompt("2026-09-12-thing", Path::new("/tmp/otto/runs/2026-09-12-thing"));
        assert!(prompt.contains("2026-09-12-thing"));
        assert!(prompt.contains("/tmp/otto/runs/2026-09-12-thing"));
        assert!(
            prompt.len() < 600,
            "the per-wake half stays small because the wake reads state off disk itself; was {} bytes",
            prompt.len()
        );
    }

    #[test]
    fn an_answer_is_passed_through_verbatim() {
        let answer = "Approve, but rename the flag to --dry-run first.";
        let prompt = answer_prompt(&user_prompt("r1", Path::new("/tmp/r1")), answer, true);
        assert!(prompt.contains(answer), "the person's words must survive intact");
        assert!(prompt.contains("close-gate"));
        let recorded = answer_prompt(&user_prompt("r1", Path::new("/tmp/r1")), answer, false);
        assert!(recorded.contains(answer));
        assert!(!recorded.contains("otto state close-gate"), "a closed gate is not the wake's to close");
    }

    /// A wake of a skill's run is told where the skill's file is, so a failed invocation isn't
    /// followed by a hunt for it — and told plainly when it has been uninstalled since. A checker
    /// is told too: it reads the skill for what finished means.
    #[test]
    fn a_wrapped_skill_is_named_with_its_file() {
        let home = crate::paths::test_support::TempHome::new();
        let mut state = crate::state::test_run_state("r1");
        state.wraps = crate::state::Wraps { kind: crate::state::WrapKind::Skill, reference: Some("curate".into()), extra: Default::default() };
        state.launcher.workdir = Some(home.path().display().to_string());
        let skill = home.path().join(".claude/skills/curate/SKILL.md");

        let missing = for_wake("r1", Path::new("/tmp/r1"), &state);
        assert!(missing.starts_with(&user_prompt("r1", Path::new("/tmp/r1"))), "{missing}");
        assert!(missing.contains("`curate`, which isn't installed"), "{missing}");
        assert!(missing.contains(&skill.display().to_string()), "says where it isn't: {missing}");

        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::fs::write(&skill, "---\nname: curate\n---\nbody").unwrap();
        let found = for_wake("r1", Path::new("/tmp/r1"), &state);
        assert!(found.contains(&format!("whose file is `{}`", skill.display())), "{found}");

        state.done_claim = Some(crate::state::DoneClaim {
            by_wake: 2,
            at: crate::clock::Timestamp::now(),
            reason: None,
            left_open: Vec::new(),
        });
        assert!(for_wake("r1", Path::new("/tmp/r1"), &state).contains(&skill.display().to_string()));

        state.done_claim = None;
        state.wraps.reference = Some("some-plugin:curate".into());
        assert_eq!(for_wake("r1", Path::new("/tmp/r1"), &state), user_prompt("r1", Path::new("/tmp/r1")));
    }

    /// A claim makes the next wake a checker, and it has to be told — nothing else it reads first
    /// would stop it carrying on as one more doer.
    #[test]
    fn a_waiting_claim_makes_the_wake_a_checker() {
        let mut state = crate::state::test_run_state("r1");
        state.wake = Some(crate::state::Wake {
            n: 3,
            started_at: crate::clock::Timestamp::now(),
            deadline_at: crate::clock::Timestamp::now(),
            launcher: "claude".into(),
            pid: None,
            session: None,
            outcome: None,
        });
        assert_eq!(for_wake("r1", Path::new("/tmp/r1"), &state), user_prompt("r1", Path::new("/tmp/r1")));

        state.done_claim = Some(crate::state::DoneClaim {
            by_wake: 3,
            at: crate::clock::Timestamp::now(),
            reason: Some("merged and cleaned up".into()),
            left_open: vec![],
        });
        let prompt = for_wake("r1", Path::new("/tmp/r1"), &state);
        assert!(prompt.contains("Wake 3 said the run is done, saying: merged and cleaned up"));
        assert!(prompt.contains("Checking a done claim"), "it is pointed at the procedure");
        assert!(prompt.contains("otto state verify r1 --confirm"));

        // The check reopened it (wake 4): the wake after is told what was missing, first.
        state.done_claim = None;
        state.wake.as_mut().unwrap().n = 4;
        state.last_verdict = Some(crate::state::Verdict {
            confirmed: false,
            reason: "the worktree at /w/x is still there".into(),
            wake: 4,
            at: crate::clock::Timestamp::now(),
        });
        let prompt = for_wake("r1", Path::new("/tmp/r1"), &state);
        assert!(prompt.contains("the worktree at /w/x is still there"));
        // Once a wake has been told, the next one is not told again.
        state.wake.as_mut().unwrap().n = 5;
        assert_eq!(for_wake("r1", Path::new("/tmp/r1"), &state), user_prompt("r1", Path::new("/tmp/r1")));
    }
}
