//! tests/realdiff_env.rs — what realdiff's children are given of otto's environment, through the
//! real binary: a stand-in `bun` on PATH writes down the environment it really got. No model, no
//! network.

mod support;

use std::path::Path;
use std::process::{Command, Output};

const MARKER: &str = "R58_MARKER=invented";

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(repo).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// The names of the variables in an `env` listing.
fn names(env: &str) -> Vec<&str> {
    env.lines().filter_map(|l| l.split_once('=')).map(|(name, _)| name).collect()
}

/// An unreviewed change's `bunfig.toml` or `.npmrc` can have bun send any variable it can see to a
/// registry the change names, so neither install sees otto's; base's reviewed script still does.
#[test]
fn an_install_sees_none_of_ottos_environment_and_bases_script_sees_all_of_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (repo, bin, seen) = (root.join("repo"), root.join("bin"), root.join("seen"));
    for d in [&repo, &bin, &seen, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    // The stand-in: `install` and `run` each write their environment to a file of their own.
    let bun = format!(
        "#!/bin/sh\n/usr/bin/env > '{seen}'/\"$1-$(/usr/bin/basename \"$PWD\")\"\nif [ \"$1\" = run ]; then echo 'reads: 1 compared, 0 differ' > \"$5/summary.txt\"; fi\n",
        seen = seen.display()
    );
    std::fs::write(bin.join("bun"), bun).unwrap();
    std::fs::set_permissions(bin.join("bun"), std::fs::Permissions::from_mode(0o755)).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("package.json"), r#"{"scripts":{"realdiff":"x"}}"#).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["checkout", "-qb", "fix"]);
    std::fs::write(repo.join("f"), "x").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "head"]);
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(root.join("summary.md"), "What it does.\n").unwrap();

    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let (marker, value) = MARKER.split_once('=').unwrap();
    let otto = |args: &[&str]| -> Output {
        let out = support::otto_command()
            .args(args)
            .current_dir(&root)
            .env("OTTO_HOME", root.join("home"))
            .env("PATH", &path)
            .env("BUN_INSTALL_CACHE_DIR", root.join("cache"))
            .env_remove("BUN_INSTALL")
            .env(marker, value)
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .env_remove("OTTO_STATE")
            .env_remove("OTTO_CHAT")
            .output()
            .unwrap();
        assert!(out.status.success(), "otto {args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        out
    };
    let at = repo.to_str().unwrap();
    otto(&["state", "init", "--name", "author", "--perpetual", "--period", "1h", "--goal", "g", "--repo", at, "--workdir", at]);
    otto(&["config", "project", at, "--realdiff", "on"]);
    otto(&["state", "change", "submit", "author", "--repo", at, "--branch", "fix", "--title", "t", "--summary-file", "summary.md", "--no-evidence", "fixture"]);
    let ran = support::stdout(&otto(&["state", "change", "realdiff", "author"]));
    assert!(ran.contains("reads: 1 compared, 0 differ"), "the comparison ran: {ran}");

    let got = |name: &str| std::fs::read_to_string(seen.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    // Names only in what a failure says: the values are the real environment's.
    // `sh` sets these itself.
    let shells_own = ["PWD", "OLDPWD", "SHLVL", "_"];
    let kept = ["HOME", "PATH", "TMPDIR", "USER", "LOGNAME", "BUN_INSTALL", "BUN_INSTALL_CACHE_DIR"];
    for install in ["install-base", "install-head"] {
        let env = got(install);
        assert!(!env.contains(MARKER), "otto's environment reached {install}: {MARKER}, among {} variables", names(&env).len());
        let extra: Vec<_> = names(&env).into_iter().filter(|n| !kept.contains(n) && !shells_own.contains(n) && !n.starts_with("__CF")).collect();
        assert!(extra.is_empty(), "{install} was given {extra:?}");
        for name in ["HOME", "PATH", "BUN_INSTALL_CACHE_DIR"] {
            assert!(names(&env).contains(&name), "{install} needs {name}, and was given {:?}", names(&env));
        }
        assert!(!names(&env).contains(&"BUN_INSTALL"), "unset stays unset, not empty");
    }
    assert!(got("run-base").contains(MARKER), "base's script keeps otto's environment");
}
