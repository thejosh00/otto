//! Kernel tests that need an app or a surface (`core`, `story`) to set the scene: the kernel's own
//! test modules name no app, so these live here, in the binary, beside what they drive.

mod notes {
    use crate::notes::{for_wake, read_text};
    use crate::paths::test_support::TempHome;
    use crate::state::commands::test_init;
    use crate::state::read_run;

    /// Plan v3, 2.2: a plain `otto note` says neither who it is from nor what it is about — run.json
    /// is written exactly as before.
    #[test]
    fn a_plain_note_has_no_from_and_no_about() {
        let _h = TempHome::new();
        test_init("n-plain", "a goal").unwrap();
        let (text, origin) = crate::core::note_about_origin("n-plain", None, "Skip the e2e suite.").unwrap();
        crate::core::add_note("n-plain", &text, false, origin).unwrap();
        let state = read_run("n-plain").unwrap();
        let note = &state.notes[0];
        assert_eq!((note.from, note.about.as_ref()), (None, None));
        let json = serde_json::to_value(note).unwrap();
        let keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["id", "file", "standing", "addedAt"], "{json}");
        let raw = std::fs::read_to_string(crate::paths::run_dir("n-plain").unwrap().join("run.json")).unwrap();
        assert!(!raw.contains("\"from\""), "{raw}");
        assert_eq!(read_text(&crate::paths::run_dir("n-plain").unwrap(), note), "Skip the e2e suite.\n");
    }

    /// Plan v3, 2.2: `otto note --about <output>` is the person's, about that output's version.
    #[test]
    fn a_note_about_an_output_names_it() {
        let _h = TempHome::new();
        test_init("n-out", "a goal").unwrap();
        let p = crate::apps::outputs::Publish { key: "PROJ-4412", title: "Add rate_tier", link: Some("https://jira.example/browse/PROJ-4412"), ..Default::default() };
        crate::apps::outputs::publish("n-out", &p).unwrap();
        let (text, origin) = crate::core::note_about_origin("n-out", Some("proj-4412"), "  wrong component  ").unwrap();
        assert_eq!(text, "wrong component", "plan v3 2.6: the person's words, with no \"About output\" opener");
        crate::core::add_note("n-out", &text, false, origin).unwrap();
        let note = read_run("n-out").unwrap().notes[0].clone();
        assert_eq!(read_text(&crate::paths::run_dir("n-out").unwrap(), &note).trim_end(), text);
        let json = serde_json::to_value(&note).unwrap();
        assert_eq!(
            (&json["from"], &json["about"]),
            (&serde_json::json!("person"), &serde_json::json!({ "kind": "output", "ref": "proj-4412", "version": 1, "title": "Add rate_tier" }))
        );
        let state = read_run("n-out").unwrap();
        let block = for_wake(&crate::paths::run_dir("n-out").unwrap(), &state).unwrap().block;
        assert!(block.contains("), about output proj-4412@v1, \"Add rate_tier\" ---\nwrong component\n---"), "{block}");
        // Read back by a person, it still says what it is about.
        let views = crate::core::note_views(&crate::paths::run_dir("n-out").unwrap(), &state);
        assert_eq!(views[0].about.as_deref(), Some("output proj-4412@v1, \"Add rate_tier\""));
    }
}

mod state_commands {
    use crate::paths::test_support::TempHome;
    use crate::state::commands::{set_check, test_init, SetCheckArgs};
    use crate::state::read_run;

    fn write_script(id: &str, name: &str) {
        let path = crate::paths::run_dir(id).unwrap().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn set_check_args(id: &str, script: Option<&str>) -> SetCheckArgs {
        SetCheckArgs { id: id.into(), script: script.map(Into::into), wake_after: 24, off: script.is_none() }
    }

    /// A person's check wins: a wake can neither replace nor remove it.
    #[test]
    fn a_wake_cannot_replace_a_person_s_check() {
        let _home = TempHome::new();
        test_init("run-sc2", "g").unwrap();
        crate::core::set_check("run-sc2", "#!/bin/sh\nexit 0\n", 24).unwrap();
        write_script("run-sc2", "artifacts/mine.sh");
        let err = set_check(set_check_args("run-sc2", Some("artifacts/mine.sh"))).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(err.to_string().contains("a person set"));
        assert!(set_check(set_check_args("run-sc2", None)).is_err());
        assert!(!read_run("run-sc2").unwrap().check.unwrap().set_by_wake);
    }

    /// A person setting a check replaces the one the run set itself.
    #[test]
    fn a_person_s_check_replaces_the_run_s_own() {
        let _home = TempHome::new();
        test_init("run-sc3", "g").unwrap();
        write_script("run-sc3", "artifacts/pr.sh");
        set_check(set_check_args("run-sc3", Some("artifacts/pr.sh"))).unwrap();
        crate::core::set_check("run-sc3", "#!/bin/sh\nexit 0\n", 24).unwrap();
        let check = read_run("run-sc3").unwrap().check.unwrap();
        assert!(!check.set_by_wake);
        assert_eq!(check.script, crate::core::CHECK_FILE);
    }
}

mod poke {
    use crate::poke::tests::{a_check, init_with_check};

    /// `otto check` goes through the same step poke does.
    #[test]
    fn otto_check_refuses_a_linked_script() {
        let _h = crate::paths::test_support::TempHome::new();
        init_with_check("p-check-link-once", a_check(24));
        let elsewhere = tempfile::tempdir().unwrap();
        let marker = elsewhere.path().join("ran");
        std::fs::write(elsewhere.path().join("theirs.sh"), format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(elsewhere.path().join("theirs.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let dir = crate::paths::run_dir("p-check-link-once").unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("theirs.sh"), dir.join("artifacts/check.sh")).unwrap();
        let refused = crate::core::try_check("p-check-link-once").map(|run| run.code).unwrap_err();
        assert!(refused.to_string().contains("a link was found in the run directory"), "{refused}");
        assert!(!marker.exists(), "nothing ran");
    }
}

mod wake_launcher {
    use crate::wake::launcher::argv;
    use crate::wake::launcher::tests::{claude, system_prompt, SID};

    #[test]
    fn an_auto_run_is_given_its_selection_and_an_all_run_the_whole_harness() {
        crate::apps::register_for_tests();
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("hsel", "a goal").unwrap();
        let dir = crate::paths::run_dir("hsel").unwrap();
        crate::state::journal(&dir, "wake-started", serde_json::json!({"wake": 1})).unwrap();
        crate::state::journal(&dir, "message-sent", serde_json::json!({"message": "m1"})).unwrap();
        let mut state = crate::state::read_run("hsel").unwrap();

        let all = system_prompt(&argv(&state, &claude(), "go", SID));
        assert_eq!(all, crate::wake::prompt::HARNESS.as_str(), "all is the pinned harness");

        state.policy.harness = crate::state::HarnessPolicy::Auto;
        let auto = system_prompt(&argv(&state, &claude(), "go", SID));
        let expected = crate::wake::select::select_modules(
            &state,
            &crate::wake::select::Seen { journal: &[serde_json::json!({"event": "wake-started"}), serde_json::json!({"event": "message-sent"})], todo: false },
        );
        assert_eq!(expected.iter().copied().collect::<Vec<_>>(), vec!["messages"]);
        assert_eq!(auto, crate::wake::prompt::compose_selected(&expected));
        assert!(auto.len() < all.len());
    }
}

mod wake_select {
    use crate::wake::select::tests::{pick, state, with, woke};
    use crate::wake::select::{select_modules, select_modules_with, Seen};
    use serde_json::json;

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
    fn repos_a_submitted_change_or_a_lock_give_changes() {
        crate::apps::register_for_tests();
        let mut s = state();
        s.launcher.repos = vec!["/r".into()];
        assert_eq!(pick(&s, &woke(), false), vec!["changes"]);
        assert_eq!(pick(&state(), &with(json!({"event": "change-submitted", "change": 1})), false), vec!["changes"]);
        assert_eq!(pick(&state(), &with(json!({"event": "lock-acquired", "repo": "/r"})), false), vec!["changes"]);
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

}

mod notify {
    use crate::clock::Timestamp;
    use crate::exec::fake::FakeExec;
    use crate::notify::pass_with;
    use crate::notify::tests::{keys, now};
    use crate::paths::test_support::TempHome;
    use crate::state::Status;

    /// An open message is notified through the registry (the messages app), a finished run's too,
    /// and not by the kernel alone.
    #[test]
    fn an_open_message_is_notified_through_the_registry_even_when_the_run_is_done() {
        crate::apps::register_for_tests();
        let _home = TempHome::new();
        crate::state::commands::test_init("n-msg", "a goal").unwrap();
        crate::state::transaction("n-msg", |_p, s| {
            s.status = Status::Done;
            s.messages.push(crate::state::OpenMessage {
                id: "001".to_string(),
                kind: crate::state::MessageKind::Report,
                title: "Why eval 7 fails".to_string(),
                file: "messages/001-why.json".to_string(),
                sent_at: Timestamp::at(now()),
            });
            Ok(())
        })
        .unwrap();
        let runs = crate::state::read_all_runs().unwrap();
        let mut exec = FakeExec::new();
        assert!(keys(&crate::state::read_run("n-msg").unwrap()).is_empty(), "the kernel's own rules say nothing of messages");
        assert!(pass_with(&[], &runs, now(), &mut exec, true, true).is_empty());
        let lines = pass_with(crate::app::registered(), &runs, now(), &mut exec, true, true);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].ends_with("Report: Why eval 7 fails. otto inbox"), "{}", lines[0]);
        pass_with(crate::app::registered(), &runs, now(), &mut exec, false, true);
        assert!(crate::state::read_run("n-msg").unwrap().notified.contains_key("message:001"));
    }

}

mod wake {
    use crate::clock::Timestamp;
    use crate::exec::fake::FakeExec;
    use crate::exec::Output;
    use crate::liveness::{Liveness, LockLiveness};
    use crate::paths::test_support::TempHome;
    use crate::state::commands::test_init;
    use crate::state::{read_run, transaction, Status, WakeOutcome};
    use crate::wake::tests::*;
    use crate::wake::*;
    use serde_json::{json, Value};

    /// The person answering, as `otto answer` does: the gate's own pending view, then the record.
    fn answer_gate(id: &str, answer: &str) {
        let pending = crate::core::pending_gate(Some(id)).unwrap();
        crate::core::record_answer(&pending, answer).unwrap();
    }

    #[test]
    fn a_note_left_for_a_run_mid_wake_comes_past_its_check() {
        let _h = TempHome::new();
        test_init("w-told", "a goal").unwrap();
        let (mut exec, _) = script("w-told", |_| {
            assert!(LockLiveness.probe("w-told").is_busy());
            crate::core::wake_to_act("w-told", crate::state::Look::Regardless, crate::event::WakeCause::Note);
        });
        run_wake(&args("w-told"), &mut exec).unwrap();

        let state = read_run("w-told").unwrap();
        assert!(state.next_wake_at.unwrap().is_past());
        assert!(state.wake_armed_timer(), "a check can't know about a note, so it doesn't get a say");
    }

    /// The sign-in would run out mid-wake and claude won't renew it yet: no wake, and the run sleeps until
    /// four minutes before it runs out, where poke brings it, past a standing check, and not as a crash.
    #[test]
    fn a_sandboxed_wake_waits_for_a_sign_in_that_would_run_out_under_it() {
        let _h = TempHome::new();
        sandboxed("w-wait");
        crate::state::ops::open_gate("w-wait", "theirs", "Which?", None).unwrap();
        crate::state::ops::answer_gate("w-wait", "the left one", Status::Sleeping).unwrap();
        transaction("w-wait", |_p, state| {
            state.spawn_attempts = 2;
            state.check = Some(crate::state::Check { pinned: true, ..serde_json::from_value(json!({"script": "artifacts/check.sh"})).unwrap() });
            Ok(())
        })
        .unwrap();
        let wakes_before = read_run("w-wait").unwrap().wake.map(|w| w.n);

        let mut exec = FakeExec::new();
        exec.queue(keychain_says(30, 20));
        run_wake(&args("w-wait"), &mut exec).expect("waiting is not a failure");

        let calls = exec.calls.borrow();
        assert_eq!(calls.len(), 1, "only the Keychain was read: {calls:?}");
        assert!(is_keychain_read(&calls[0]));
        let state = read_run("w-wait").unwrap();
        assert_eq!(state.wake.as_ref().map(|w| w.n), wakes_before, "no wake was recorded");
        assert_eq!(state.status, Status::Sleeping);
        let minutes = minutes_until(state.next_wake_at.expect("it is brought back"));
        assert!((25..=26).contains(&minutes), "four minutes before it runs out, got {minutes}");
        assert_eq!(state.spawn_attempts, 0, "not a spawn that failed");
        assert_eq!((state.incomplete_wakes, state.start_failures), (0, 0), "not a crash");
        assert!(state.check.is_some() && !state.check_gates_wake(), "the standing check doesn't stand in front of this wake");
        assert!(state.unheard_answer.as_ref().is_some_and(|a| a.given_to_wake.is_none()), "the answer is still to be given");
        let journal = journal_of("w-wait");
        assert!(journal.contains("\"event\":\"sign-in-waiting\"") && !journal.contains("wake-started"), "{journal}");
        assert!(!journal.contains("SECRET"));
        // Poke, before then, leaves it asleep.
        let entry = crate::state::RunEntry::Readable(state.clone());
        let poke = |at: time::OffsetDateTime| crate::poke::decide(&entry, at, &LockLiveness, 2, 5, 5).reason;
        assert!(poke(crate::clock::now()).contains("due at"), "{}", poke(crate::clock::now()));
        // And then starts it as a wake that came due, not as one that died, and not behind the check.
        let then = poke(state.next_wake_at.unwrap().dt() + time::Duration::minutes(10));
        assert!(then.contains("missed its wake"), "{then}");
    }

    #[test]
    fn a_wake_asking_again_over_an_answer_it_never_heard_is_refused_and_told_to_stop() {
        let _h = TempHome::new();
        test_init("w-again", "a goal").unwrap();
        let (mut exec, wakes) = script("w-again", |n| {
            if n == 1 {
                ask("w-again", "ship").unwrap();
                answer_gate("w-again", "Ship it.");
                // Not noticing, the wake asks something else before it stops.
                let err = ask("w-again", "docs").expect_err("asking over an unheard answer is refused");
                assert_eq!(err.code, 2);
                assert!(err.message.contains("answered gate 001 (ship)"), "{}", err.message);
                assert!(err.message.contains("don't act on it or ask again"));
            } else {
                behave_well("w-again");
            }
        });
        run_wake(&args("w-again"), &mut exec).unwrap();
        assert_eq!(wakes.get(), 2);
        assert!(exec.last_call().join(" ").contains("Ship it."), "the next wake is the one given it");
    }

    /// A pause whose time has passed is cleared by the next wake; one still holding stays, since a
    /// wake a person starts by hand does not lift it.
    #[test]
    fn a_wake_clears_a_pause_that_has_run_out_and_keeps_one_that_has_not() {
        let _h = TempHome::new();
        test_init("w-pause", "a goal").unwrap();
        crate::core::pause_run("w-pause", Some(Timestamp::in_minutes(60)), None).unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-pause"));
        run_wake(&args("w-pause"), &mut exec).unwrap();
        assert!(read_run("w-pause").unwrap().is_paused(), "a wake by hand leaves the pause in place");

        transaction("w-pause", |_p, s| {
            s.paused.as_mut().unwrap().until = Some(Timestamp::in_minutes(-1));
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-pause"));
        run_wake(&args("w-pause"), &mut exec).unwrap();
        assert!(read_run("w-pause").unwrap().paused.is_none());
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-pause").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"unpaused","by":"time""#), "got: {journal}");
    }

    #[test]
    fn a_wake_given_the_answer_may_ask_again_and_a_newer_answer_outlives_it() {
        let _h = TempHome::new();
        test_init("w-next-q", "a goal").unwrap();
        ask("w-next-q", "ship").unwrap();
        answer_gate("w-next-q", "Ship it.");
        let (mut exec, wakes) = script("w-next-q", |n| {
            if n == 1 {
                // Given the answer, it acts on it and has a new question — which is allowed.
                ask("w-next-q", "announce").expect("the wake given the answer asks as normal");
                // And that one is answered before it exits.
                answer_gate("w-next-q", "Announce it on Monday.");
            } else {
                behave_well("w-next-q");
            }
        });
        run_wake(&args("w-next-q"), &mut exec).unwrap();

        assert_eq!(wakes.get(), 2, "wake 1 completing did not count as hearing the newer answer");
        let calls = exec.calls.borrow();
        assert!(calls[0].join(" ").contains("Ship it."));
        let second = calls[1].join(" ");
        assert!(second.contains("Announce it on Monday."));
        assert!(!second.contains("Ship it."), "the first answer was heard by wake 1");
    }

    /// The safety net counts "nothing new" results since the run was last actually looked at, so
    /// a real wake starts the count again.
    #[test]
    fn a_wake_restarts_the_safety_net_s_count() {
        let _h = TempHome::new();
        test_init("w-check", "a goal").unwrap();
        crate::core::set_check("w-check", "#!/bin/sh\nexit 0\n", 24).unwrap();
        for _ in 0..3 {
            crate::state::commands::record_check("w-check", crate::state::CheckResult::NoChange, None, 0, false, Default::default(), true, crate::clock::Timestamp::now()).unwrap();
        }
        assert_eq!(read_run("w-check").unwrap().check.unwrap().consecutive_no_change, 3);
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-check"));
        run_wake(&args("w-check"), &mut exec).unwrap();
        let check = read_run("w-check").unwrap().check.unwrap();
        assert_eq!(check.consecutive_no_change, 0);
        assert_eq!(check.no_change_total, 3, "the total is history, not a count to reset");
    }

    /// The live `dev-flow` run that hit the five-hour limit spent its five retries in an hour and was
    /// blocked eighty minutes before the limit lifted. A limit is waited out, not retried.
    #[test]
    fn a_wake_stopped_by_the_usage_limit_sleeps_until_it_resets_and_is_not_counted() {
        let _h = TempHome::new();
        test_init("w-limit", "a goal").unwrap();
        age_handoff("w-limit");
        let resets_at = Timestamp::in_minutes(90);
        let mut exec = FakeExec::new();
        exec.queue(limited_exit());
        exec.on_exec(move || leave_limit_transcript("w-limit", resets_at));
        run_wake(&args("w-limit"), &mut exec).unwrap();

        let state = read_run("w-limit").unwrap();
        assert_eq!(state.incomplete_wakes, 0, "the limit is not the run's failure");
        assert_eq!(state.wake.as_ref().unwrap().outcome, Some(WakeOutcome::Incomplete), "but the wake did not finish");
        assert_eq!(state.status, Status::Sleeping);
        assert_eq!(state.next_wake_at.unwrap().dt(), resets_at.dt() + time::Duration::minutes(1), "a minute past the reset");
        assert!(state.usage_limited());
        assert_eq!(crate::core::blocking(&state, false), "usage limit");
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-limit").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"usage-limited","limit":"five_hour""#), "got: {journal}");
        assert!(!journal.contains("wake-incomplete"));
        assert!(journal.contains(r#""outputTokens":500"#), "the work it did before the limit is still accounted");
    }

    #[test]
    fn a_wake_that_never_got_going_retries_without_ever_blocking() {
        let _h = TempHome::new();
        test_init("w-auth", "a goal").unwrap();
        age_handoff("w-auth");
        for n in 1..=7u32 {
            let mut exec = FakeExec::new();
            couldnt_authenticate("w-auth", &mut exec);
            run_wake(&args("w-auth"), &mut exec).unwrap();
            let state = read_run("w-auth").unwrap();
            assert_eq!(state.start_failures, n);
            assert_eq!(state.incomplete_wakes, 0, "nothing about the run failed");
            assert_eq!(state.status, Status::Sleeping, "never blocked, never a question: attempt {n}");
            assert!(state.gate.is_none());
            assert!(minutes_until(state.next_wake_at.unwrap()) <= crate::poke::backoff_minutes(n));
        }
        let state = read_run("w-auth").unwrap();
        assert_eq!(
            state.start_failure.as_deref(),
            Some("Failed to authenticate: OAuth session expired and could not be refreshed"),
            "what claude said is what tells a person what to fix"
        );
        assert!(!state.check_gates_wake(), "the retry is a real wake, not a check's opinion");
        let glance = crate::story::glance(&state, false, None, None, None);
        assert!(glance.line.contains("Log in again"), "{}", glance.line);
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-auth").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"start-failed""#));
        assert!(!journal.contains("wake-incomplete"));

        // The login is fixed: the next wake gets going, and the streak is over.
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-auth"));
        run_wake(&args("w-auth"), &mut exec).unwrap();
        let state = read_run("w-auth").unwrap();
        assert_eq!((state.start_failures, state.start_failure.as_deref()), (0, None));
    }

    /// A status a wake left behind after saying something new is flagged, not refused; a tick
    /// that said nothing, or a wake that republished it, leaves it current.
    #[test]
    fn a_wake_that_says_something_new_and_leaves_the_status_is_flagged() {
        crate::apps::register_for_tests();
        let _h = TempHome::new();
        test_init("w-status", "a goal").unwrap();
        let publish = |key: &'static str, text: &'static str| {
            let p = crate::apps::outputs::Publish { key, title: "t", text: Some((text, "md")), ..Default::default() };
            crate::apps::outputs::publish("w-status", &p).unwrap();
        };
        let (mut exec, _) = script("w-status", move |n| match n {
            1 => publish(crate::apps::outputs::STATUS_KEY, "Where it stands."),
            3 => publish("2026-11-30-report", "No regression."),
            4 => {
                publish("2026-12-01-report", "Still none.");
                publish(crate::apps::outputs::STATUS_KEY, "Where it stands now.");
            }
            _ => {}
        });
        let stale = || {
            let dir = crate::paths::run_dir("w-status").unwrap();
            crate::apps::outputs::view(&dir, &read_run("w-status").unwrap()).status_stale
        };
        let flags = || {
            std::fs::read_to_string(crate::paths::run_dir("w-status").unwrap().join("journal.jsonl"))
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .filter(|l| l["event"] == "status-not-updated")
                .collect::<Vec<_>>()
        };

        run_wake(&args("w-status"), &mut exec).unwrap();
        run_wake(&args("w-status"), &mut exec).unwrap();
        assert!(flags().is_empty() && !stale(), "a tick that said nothing leaves it current");

        run_wake(&args("w-status"), &mut exec).unwrap();
        assert_eq!(read_run("w-status").unwrap().wake.unwrap().outcome, Some(WakeOutcome::Complete), "flagged, not refused");
        let flagged = flags();
        assert_eq!(flagged.len(), 1);
        assert_eq!((flagged[0]["wake"].as_u64(), flagged[0]["since"].as_u64()), (Some(3), Some(1)));
        assert_eq!(flagged[0]["said"], serde_json::json!(["an output"]));
        assert!(stale());

        run_wake(&args("w-status"), &mut exec).unwrap();
        assert_eq!(flags().len(), 1, "republished with the report, so nothing new to flag");
        assert!(!stale());
    }

    #[test]
    fn an_answer_a_wake_crashed_on_is_given_again_to_the_retry() {
        let _h = TempHome::new();
        test_init("w-retry", "a goal").unwrap();
        crate::state::ops::open_gate("w-retry", "ship", "Ship it?", None).unwrap();
        answer_gate("w-retry", "Ship it.");

        let mut exec = FakeExec::new();
        // Exits non-zero having written nothing: incomplete.
        exec.queue(Output { code: 1, ..Default::default() });
        run_wake(&args("w-retry"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Ship it."));
        let unheard = read_run("w-retry").unwrap().unheard_answer.expect("a crash is not hearing it");
        assert_eq!(unheard.given_to_wake, Some(1));

        exec.on_exec(|| behave_well("w-retry"));
        run_wake(&args("w-retry"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Ship it."), "the retry is given it again");
        assert!(read_run("w-retry").unwrap().unheard_answer.is_none());
    }

    #[test]
    fn an_answer_recorded_with_no_wake_is_given_to_the_next_wake_and_only_that_one() {
        let _h = TempHome::new();
        test_init("w-later", "a goal").unwrap();
        crate::state::ops::open_gate("w-later", "ship", "Ship it?", None).unwrap();
        // `otto answer --no-wake`: recorded, and nothing started.
        answer_gate("w-later", "Hold off until Monday.");

        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-later"));
        run_wake(&args("w-later"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Hold off until Monday."));
        assert!(read_run("w-later").unwrap().unheard_answer.is_none());

        run_wake(&args("w-later"), &mut exec).unwrap();
        assert!(!exec.last_call().join(" ").contains("Hold off until Monday."), "heard once is enough");
    }

    #[test]
    fn an_answer_that_lands_mid_wake_brings_a_wake_given_it_straight_away() {
        let _h = TempHome::new();
        test_init("w-mid", "a goal").unwrap();
        let (mut exec, wakes) = script("w-mid", |n| {
            if n == 1 {
                // The wake asks, and the person answers before it has exited.
                crate::state::ops::open_gate("w-mid", "ship", "Ship it?", None).unwrap();
                answer_gate("w-mid", "Ship it, but tag it first.");
            } else {
                behave_well("w-mid");
            }
        });
        run_wake(&args("w-mid"), &mut exec).unwrap();

        assert_eq!(wakes.get(), 2, "the follow-on runs now, not a period later");
        let calls = exec.calls.borrow();
        assert!(!calls[0].join(" ").contains("Ship it, but tag it first."));
        let second = calls[1].join(" ");
        assert!(second.contains("Ship it, but tag it first."), "the follow-on is given the answer verbatim");
        assert!(second.contains("already recorded"), "and told there is no gate left to close");
        assert!(read_run("w-mid").unwrap().unheard_answer.is_none(), "heard by the wake that carried it");
        // Due now, so poke would have started it had this process ended first.
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-mid").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("gate 001 answered mid-wake"));
    }

    #[test]
    fn an_answer_the_answerer_handed_over_is_not_given_again() {
        let _h = TempHome::new();
        test_init("w-handed", "a goal").unwrap();
        crate::state::ops::open_gate("w-handed", "ship", "Ship it?", None).unwrap();
        answer_gate("w-handed", "Ship it.");

        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-handed"));
        // What `otto answer` starts, with the answer in hand — read from a file, trailing newline.
        run_wake(&WakeArgs { answer: Some("Ship it.\n".into()), ..args("w-handed") }, &mut exec).unwrap();
        assert_eq!(exec.calls.borrow().len(), 1, "no follow-on: this wake was given it");
        assert!(read_run("w-handed").unwrap().unheard_answer.is_none());

        run_wake(&args("w-handed"), &mut exec).unwrap();
        assert!(!exec.last_call().join(" ").contains("Ship it."));
    }

    #[test]
    fn an_answer_too_late_for_its_wake_brings_a_follow_on_called_that() {
        let _h = TempHome::new();
        test_init("w-late-answer", "a goal").unwrap();
        let (mut exec, _) = script("w-late-answer", |n| {
            if n == 1 {
                crate::state::ops::open_gate("w-late-answer", "ship", "Ship it?", None).unwrap();
                answer_gate("w-late-answer", "Ship it.");
            } else {
                behave_well("w-late-answer");
            }
        });
        run_wake(&WakeArgs { cause: Some(crate::event::WakeCause::Person), ..args("w-late-answer") }, &mut exec).unwrap();
        let said: Vec<_> = causes("w-late-answer").into_iter().map(Option::unwrap).collect();
        assert_eq!(said, ["person", "follow-on-answer"]);
    }

    #[test]
    fn something_asked_of_a_run_mid_wake_makes_it_due_when_that_wake_completes() {
        let _h = TempHome::new();
        test_init("w-asked", "a goal").unwrap();
        let (mut exec, wakes) = script("w-asked", |_| {
            // Starting another here would be a real wake, so the lock must already say no.
            assert!(LockLiveness.probe("w-asked").is_busy());
            let (woke, not_woken) = crate::core::wake_to_act("w-asked", crate::state::Look::IfItsCheckAgrees, crate::event::WakeCause::ChangeApproved);
            assert!(woke.is_none());
            assert!(not_woken.unwrap().contains("when that one finishes"), "and the person is told so");
        });
        run_wake(&args("w-asked"), &mut exec).unwrap();

        assert_eq!(wakes.get(), 1, "poke starts it, so its check can say there is nothing to do");
        let state = read_run("w-asked").unwrap();
        assert_eq!(state.status, Status::Sleeping);
        assert!(state.next_wake_at.unwrap().is_past(), "due now, not a period on");
        assert!(!state.wake_armed_timer(), "the check still stands in front of it");
        assert!(state.wake_again.is_none(), "asked once, and that is it answered");
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-asked").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("asked for mid-wake"));
    }

    /// What each wake was given goes on its `wake-started` line, for `all` too; a dry run writes nothing.
    #[test]
    fn wake_started_records_the_harness_policy_and_its_modules() {
        let _h = TempHome::new();
        test_init("w-harn", "a goal").unwrap();
        let (mut exec, _) = script("w-harn", |_| {});
        let journal_len = || journal_of("w-harn").len();
        let before = journal_len();
        run_wake(&WakeArgs { dry_run: true, ..args("w-harn") }, &mut exec).unwrap();
        assert_eq!(journal_len(), before, "a dry run writes nothing");
        run_wake(&args("w-harn"), &mut exec).unwrap();
        crate::core::set_policy("w-harn", &["harness=auto".into()]).unwrap();
        crate::state::transaction("w-harn", |_, state| {
            state.status = Status::Sleeping;
            Ok(())
        })
        .unwrap();
        run_wake(&args("w-harn"), &mut exec).unwrap();
        let started: Vec<Value> = journal_of("w-harn")
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|l| l["event"] == "wake-started")
            .collect();
        assert_eq!(started.len(), 2);
        assert_eq!(started[0]["harness"], "all");
        assert_eq!(started[0]["modules"].as_array().unwrap().len(), crate::wake::select::all_modules().len());
        assert_eq!(started[1]["harness"], "auto");
        assert_eq!(started[1]["modules"], serde_json::json!([]), "a second wake that used nothing gets the core");
    }

}
