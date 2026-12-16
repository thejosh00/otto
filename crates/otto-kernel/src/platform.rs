//! What otto asks of the machine it runs on (plan v3, Phase 5, item 5.1): keep it awake for the
//! length of a wake, post a notification, and run `launchctl` for the reviver and web service.
//!
//! A trait plus a registration, like `app::register`, rather than a struct of functions or an
//! argument threaded through: two of the three users (`notify`, `wake::launcher`) are kernel code,
//! and the kernel can't name the binary, so the binary registers `MacOs` on the first lines of
//! `main` and the kernel asks `current()` for it. Tests swap in `tests::FakePlatform`, which
//! records what was asked and never runs `launchctl`. Nothing runs without one: `current()` panics
//! when nothing was registered.
//!
//! `MacOs` is the only real implementation, and the only place outside tests that names the
//! commands it runs.

use std::process::Output;

pub trait Platform: Send + Sync {
    /// The argv prefix that keeps the machine awake for as long as the command it wraps runs.
    /// Empty where there is no such thing.
    fn sleep_guard(&self) -> Vec<String>;

    /// The argv that posts one notification with `title` and `message`. The caller runs it
    /// through its own `Exec`, so its deadline and its fakes apply.
    fn notify_argv(&self, title: &str, message: &str) -> Vec<String>;

    /// Runs `launchctl` with `args` and waits for it.
    fn launchctl(&self, args: &[&str]) -> std::io::Result<Output>;
}

/// macOS: `caffeinate`, `osascript` and `launchctl`.
pub struct MacOs;

impl Platform for MacOs {
    /// `-i` is idle sleep, `-s` is system sleep while on AC power. Not macOS: no guard.
    fn sleep_guard(&self) -> Vec<String> {
        if cfg!(target_os = "macos") {
            vec!["caffeinate".to_string(), "-i".to_string(), "-s".to_string()]
        } else {
            Vec::new()
        }
    }

    /// Title and message go in as `argv`, never spliced into the script, so nothing in them needs
    /// escaping.
    fn notify_argv(&self, title: &str, message: &str) -> Vec<String> {
        [
            "osascript",
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            title,
            message,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn launchctl(&self, args: &[&str]) -> std::io::Result<Output> {
        std::process::Command::new("launchctl").args(args).output()
    }
}

static PLATFORM: std::sync::OnceLock<&'static dyn Platform> = std::sync::OnceLock::new();

/// Registers the platform this binary runs on. The first registration wins; later ones are
/// ignored.
pub fn register(platform: Box<dyn Platform>) {
    let _ = PLATFORM.get_or_init(|| Box::leak(platform));
}

/// The registered platform. Panics if none was registered: the binary registers one first thing
/// in `main`, and tests through `tests::register_for_tests` (which `TempHome` calls). The kernel's
/// own unit tests get the fake without asking.
pub fn current() -> &'static dyn Platform {
    #[cfg(test)]
    tests::register_for_tests();
    match PLATFORM.get() {
        Some(platform) => *platform,
        None => panic!("otto: no platform registered (call otto_kernel::platform::register first)"),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code))]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records each call, answers argv as `MacOs` would, and never runs `launchctl`: a test that
    /// gets that far is told it could not run it, so no test loads or unloads a real agent.
    #[derive(Default)]
    pub struct FakePlatform {
        pub calls: Mutex<Vec<Vec<String>>>,
    }

    impl FakePlatform {
        fn record(&self, call: Vec<String>) {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).push(call);
        }

        pub fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl Platform for FakePlatform {
        fn sleep_guard(&self) -> Vec<String> {
            self.record(vec!["sleep_guard".to_string()]);
            MacOs.sleep_guard()
        }

        fn notify_argv(&self, title: &str, message: &str) -> Vec<String> {
            self.record(vec!["notify".to_string(), title.to_string(), message.to_string()]);
            MacOs.notify_argv(title, message)
        }

        fn launchctl(&self, args: &[&str]) -> std::io::Result<Output> {
            let mut call = vec!["launchctl".to_string()];
            call.extend(args.iter().map(|a| a.to_string()));
            self.record(call);
            Err(std::io::Error::other("the fake platform runs nothing"))
        }
    }

    static FAKE: std::sync::OnceLock<FakePlatform> = std::sync::OnceLock::new();

    /// Registers the shared `FakePlatform` unless a platform is already registered. Idempotent.
    pub fn register_for_tests() {
        PLATFORM.get_or_init(|| FAKE.get_or_init(FakePlatform::default));
    }

    /// The shared fake, registered if nothing else was. Its calls are every test's in this
    /// process, so a test looks for its own among them rather than counting.
    pub fn fake() -> &'static FakePlatform {
        register_for_tests();
        FAKE.get().expect("a platform other than the fake is registered")
    }

    /// Notify and the launcher's sleep guard reach the machine only through the platform, and
    /// what they ask of it is exactly the argv otto has always run on macOS.
    #[test]
    fn notify_and_the_sleep_guard_ask_the_platform_for_the_macos_argv() {
        use crate::exec::fake::FakeExec;
        let fake = fake();

        let state = crate::wake::launcher::tests::state();
        let launcher = crate::wake::launcher::tests::all()[0].clone();
        let argv = crate::wake::launcher::argv(&state, &launcher, "wake platform-run", "sid-platform");
        assert!(fake.calls().contains(&vec!["sleep_guard".to_string()]));
        if cfg!(target_os = "macos") {
            assert_eq!(&argv[..3], ["caffeinate", "-i", "-s"]);
        } else {
            assert_ne!(argv[0], "caffeinate");
        }

        let mut exec = FakeExec::new();
        crate::notify::send(&mut exec, "platform title", "platform message").unwrap();
        assert!(fake.calls().contains(&vec!["notify".to_string(), "platform title".to_string(), "platform message".to_string()]));
        assert_eq!(
            exec.last_call(),
            [
                "osascript",
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                "platform title",
                "platform message",
            ]
        );
    }

    /// The fake never runs launchctl, so no test can load or unload a real agent.
    #[test]
    fn the_fake_runs_no_launchctl() {
        let fake = fake();
        assert!(fake.launchctl(&["print", "gui/0/platform-test"]).is_err());
        assert!(fake.calls().contains(&vec!["launchctl".to_string(), "print".to_string(), "gui/0/platform-test".to_string()]));
    }
}
