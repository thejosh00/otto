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
