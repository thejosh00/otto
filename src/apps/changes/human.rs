//! `otto changes`: the person's page of changes, in the terminal — the list, one change, and what
//! they decide about them (`crate::apps::changes::decide`).

use crate::error::OttoError;
use crate::human::{clip, parse_duration, read_answer, stdin_is_terminal, terminal_width};

#[derive(clap::Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ChangesArgs {
    #[command(subcommand)]
    pub command: Option<ChangesCommand>,
    /// Every change, not only those open or finished this week
    #[arg(long)]
    pub all: bool,
    /// What waits on the lander, as JSON — `[]` when nothing does. For a check script
    #[arg(long)]
    pub due: bool,
    /// Every open pull request with news for the babysitter, as JSON — `[]` when none has. For a check script
    #[arg(long, conflicts_with = "due")]
    pub watch: bool,
    /// Print it as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum ChangesCommand {
    /// One change: what its author said, its files, what happened to it — and with --patch, the patch
    Show(ChangesShowArgs),
    /// Approve changes to land as their repository's process says, and wake the lander to land them
    Approve(ChangesApproveArgs),
    /// Send a change back to its author, saying what to change, and wake it to do it
    Revise(ChangesReviseArgs),
    /// Drop a change: it won't land, its author is told, and the lander cleans up after it
    Drop(ChangesDropArgs),
    /// Merge a change's pull request, now it is approved and passing — the lander does it
    Merge(ChangesRefArgs),
    /// Post the replies to reviewers a change's author drafted — the lander does it
    Post(ChangesPostArgs),
    /// Don't post the replies to reviewers a change's author drafted, and tell its author
    Discard(ChangesDiscardArgs),
    /// Answer what a change's author asked you about it
    Answer(ChangesAnswerArgs),
    /// What the babysitter may change on a change's pull request without you, in words it judges by —
    /// "trivial", "small", "anything but security" — or "none"
    Allow(ChangesAllowArgs),
    /// The run whose reports on changes are shown with them, as the witness's: name it, or with no
    /// run, see which it is. A report decides nothing: approving is yours as before. Naming and
    /// clearing are a person's to do: refused from a wake
    Witness(ChangesWitnessArgs),
}

#[derive(clap::Args, Debug)]
pub struct ChangesWitnessArgs {
    /// The run: its number or name
    pub run: Option<String>,
    /// Name none: no report is shown
    #[arg(long, conflicts_with = "run")]
    pub clear: bool,
}

#[derive(clap::Args, Debug)]
pub struct ChangesRefArgs {
    /// The change: <run>/<number>
    pub change: String,
}

#[derive(clap::Args, Debug)]
pub struct ChangesPostArgs {
    /// The change: <run>/<number>
    pub change: String,
    /// Only the reply to this comment. Omitted, every reply drafted for it
    #[arg(long)]
    pub comment: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ChangesDiscardArgs {
    /// The change: <run>/<number>
    pub change: String,
    /// Only the reply to this comment. Omitted, every reply not yet posted
    #[arg(long)]
    pub comment: Option<String>,
    /// Why, for its author
    #[arg(long)]
    pub text: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ChangesAllowArgs {
    /// The change: <run>/<number>
    pub change: String,
    /// What may change without you; "none" for nothing
    pub words: String,
}

#[derive(clap::Args, Debug)]
pub struct ChangesAnswerArgs {
    /// The change: <run>/<number>
    pub change: String,
    /// Your answer: one of its options, or what you'd tell it in your own words
    #[arg(long, required = true)]
    pub text: String,
}

#[derive(clap::Args, Debug)]
pub struct ChangesShowArgs {
    /// The change: <run>/<number>, as `otto changes` lists it
    pub change: String,
    /// Which version of it. Omitted, the latest
    #[arg(long, value_name = "N")]
    pub version: Option<u32>,
    /// The whole of what its author said, when it has a summary. Omitted, the summary
    #[arg(long)]
    pub full: bool,
    /// Print the patch too
    #[arg(long)]
    pub patch: bool,
    /// Print what changed since this earlier version, without what its base did, instead of the patch
    #[arg(long, value_name = "N", conflicts_with_all = ["patch", "json"])]
    pub since: Option<u32>,
    /// Print it as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args, Debug)]
pub struct ChangesApproveArgs {
    /// The changes and the version of each you looked at: <run>/<number>@v<k>, one or more. A
    /// newer version than the one you name is refused (exit 2): look at it, then approve that
    #[arg(required = true, num_args = 1..)]
    pub changes: Vec<String>,
    /// For the lander and the record, in a sentence
    #[arg(long)]
    pub note: Option<String>,
    /// As a pull request, whatever its process says: the lander opens it and keeps it moving, and
    /// what reviewers ask goes to its author
    #[arg(long, conflicts_with = "push")]
    pub pr: bool,
    /// Pushed to its base branch, whatever its process says
    #[arg(long)]
    pub push: bool,
    /// As a pull request merged once it is approved and passing, without asking you again
    #[arg(long, conflicts_with = "push")]
    pub merge_when_ready: bool,
    /// Record it, and don't wake the lander yet
    #[arg(long)]
    pub no_wake: bool,
}

#[derive(clap::Args, Debug)]
pub struct ChangesReviseArgs {
    /// The change: <run>/<number>
    pub change: String,
    /// What to change, for its author: it reads your words
    #[arg(long, required = true)]
    pub text: String,
    /// Record it, and don't wake the author yet
    #[arg(long)]
    pub no_wake: bool,
}

#[derive(clap::Args, Debug)]
pub struct ChangesDropArgs {
    /// The change: <run>/<number>
    pub change: String,
    /// Why, for its author
    #[arg(long)]
    pub text: Option<String>,
}

pub fn changes(args: ChangesArgs) -> Result<(), OttoError> {
    match args.command {
        Some(ChangesCommand::Show(a)) => return changes_show(a),
        Some(ChangesCommand::Approve(a)) => {
            let how = approve_how(a.pr, a.push, a.merge_when_ready);
            let out = crate::apps::changes::decide::approve_changes(&a.changes, how, a.note.as_deref(), a.no_wake)?;
            for d in &out.decided {
                println!("{} approved {}: \"{}\"", d.reference, d.how.as_deref().unwrap_or(""), d.title);
            }
            print_woke(&out, "the lander lands them when it next wakes");
            return Ok(());
        }
        Some(ChangesCommand::Revise(a)) => {
            let out = crate::apps::changes::decide::revise_change(&a.change, &a.text, a.no_wake)?;
            println!("{} is back with its author, with your words", out.decided[0].reference);
            print_woke(&out, "its author reads them at its next wake");
            return Ok(());
        }
        Some(ChangesCommand::Drop(a)) => {
            let out = crate::apps::changes::decide::drop_change(&a.change, a.text.as_deref(), false)?;
            println!("{} dropped: it won't land", out.decided[0].reference);
            print_woke(&out, "");
            return Ok(());
        }
        Some(ChangesCommand::Merge(a)) => {
            let out = crate::apps::changes::decide::merge_change(&a.change, false)?;
            println!("{}: its pull request is yours to merge, and you said merge it", out.decided[0].reference);
            print_woke(&out, "the lander merges it when it next wakes");
            return Ok(());
        }
        Some(ChangesCommand::Allow(a)) => {
            let d = crate::apps::changes::allow(&crate::apps::changes::ChangeRef::parse(&a.change)?, Some(&a.words))?;
            let allowed = crate::config::allowed_changes(Some(a.words.clone()));
            println!(
                "{}: the babysitter changes {} on its pull request without you",
                d.reference,
                allowed.map(|w| format!("what is {w}")).unwrap_or_else(|| "nothing".to_string())
            );
            return Ok(());
        }
        Some(ChangesCommand::Post(a)) => {
            let out = crate::apps::changes::decide::post_replies(&a.change, a.comment.as_deref(), false)?;
            println!("{}: the lander posts what its agent drafted", out.decided[0].reference);
            print_woke(&out, "the lander posts it when it next wakes");
            return Ok(());
        }
        Some(ChangesCommand::Discard(a)) => {
            let out = crate::apps::changes::decide::discard_replies(&a.change, a.comment.as_deref(), a.text.as_deref())?;
            println!("{}: nothing is posted, and its agent hears at its next wake", out.decided[0].reference);
            return Ok(());
        }
        Some(ChangesCommand::Answer(a)) => {
            let out = crate::apps::changes::decide::answer_change(&a.change, &a.text, false)?;
            println!("{}: its agent has your answer", out.decided[0].reference);
            print_woke(&out, "its agent reads it at its next wake");
            return Ok(());
        }
        Some(ChangesCommand::Witness(a)) => return changes_witness(a),
        None => {}
    }
    if args.due {
        println!("{}", serde_json::to_string_pretty(&crate::apps::changes::due()?)?);
        return Ok(());
    }
    if args.watch {
        println!("{}", serde_json::to_string_pretty(&crate::apps::changes::watch()?)?);
        return Ok(());
    }
    let view = crate::apps::changes::list(args.all)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }
    if view.changes.is_empty() {
        println!("no changes{}", if args.all { "" } else { " open, or finished this week (--all shows every one)" });
        return Ok(());
    }
    use crate::apps::changes::Move;
    let title_width = terminal_width().saturating_sub(48).clamp(30, 70);
    let groups: [(&str, fn(Move) -> bool); 3] = [
        ("waiting on you", |m| m == Move::You),
        ("in hand", |m| matches!(m, Move::Author | Move::Lander)),
        ("done", |m| m == Move::Nobody),
    ];
    for (heading, belongs) in groups {
        let rows: Vec<&crate::apps::changes::Line> = view.changes.iter().filter(|l| belongs(l.whose)).collect();
        if rows.is_empty() {
            continue;
        }
        println!("{heading} ({})\n", rows.len());
        for l in rows {
            let flags = change_flags(l);
            println!(
                "  {:<8} {:<title_width$}  {:>+6} −{:<5} {:>8}  {}",
                l.reference,
                clip(&l.title, title_width),
                l.add as i64,
                l.del,
                crate::clock::relative(l.since),
                change_state_words(l)
            );
            println!("           {} · {}{}", l.name, l.repo, if flags.is_empty() { String::new() } else { format!(" · {flags}") });
        }
        println!();
    }
    println!("otto changes show <change> for one in full: what its author said, its patch, and what to do about it");
    if view.yours > 0 && view.lander.is_none() {
        println!("No lander is set up, so an approved change has nothing to land it — see the README's \"Landing changes\".");
    }
    Ok(())
}

/// How the person said changes land, when they said: `None` leaves each to its process.
pub fn approve_how(pr: bool, push: bool, merge_when_ready: bool) -> Option<crate::apps::changes::How> {
    use crate::apps::changes::{How, LandMode};
    match (pr || merge_when_ready, push) {
        (true, _) => Some(How { mode: LandMode::Pr, merge_when_ready }),
        (false, true) => Some(How { mode: LandMode::Push, merge_when_ready: false }),
        (false, false) => None,
    }
}

fn print_woke(out: &crate::apps::changes::decide::ChangeOutcome, otherwise: &str) {
    match (&out.woke, &out.not_woken) {
        (Some(who), _) => println!("woke {who} to act on it"),
        (None, Some(why)) => println!("not woken ({why}); {}", if otherwise.is_empty() { "it acts at its next wake" } else { otherwise }),
        (None, None) if !otherwise.is_empty() => println!("{otherwise}"),
        _ => {}
    }
}

/// Where a change is, in a few plain words.
fn change_state_words(l: &crate::apps::changes::Line) -> String {
    use crate::apps::changes::ChangeState::*;
    let short = |s: &str| s[..s.len().min(7)].to_string();
    match l.state {
        Review => "waiting for your review".into(),
        Revising if l.author_gone => "sent back, but its run is over".into(),
        Revising => "its author is revising it".into(),
        // Its run says approved, and there is no approval of yours on record (`changes::line`): nothing lands it.
        Approved | Landing if l.whose == crate::apps::changes::Move::You => "its run says approved, with no approval of yours on record: yours to approve again".into(),
        Approved => "approved; waiting for the lander".into(),
        Landing if l.installing => "landed; otto is installing it".into(),
        Landing => "the lander is landing it".into(),
        Landed => match (&l.landed_sha, l.whose) {
            (Some(sha), crate::apps::changes::Move::Lander) => format!("landed at {}; cleaning up", short(sha)),
            (Some(sha), _) => format!("landed at {}", short(sha)),
            (None, _) => "landed".into(),
        },
        Dropped if l.whose == crate::apps::changes::Move::Lander => "dropped; cleaning up".into(),
        Dropped => "dropped".into(),
        NeedsYou => format!("its agent asks: {}", l.asking.as_deref().unwrap_or("(see the change)")),
        ReadyToMerge => format!("{} is approved and passing: yours to merge", pr_name(l)),
        PrOpen if l.replies > 0 => format!("{}: {} repl{} drafted for you to post", pr_name(l), l.replies, if l.replies == 1 { "y" } else { "ies" }),
        PrOpen => match l.whose {
            crate::apps::changes::Move::Ci => format!("{}: waiting on CI", pr_name(l)),
            crate::apps::changes::Move::Lander => format!("{}: the lander is on it", pr_name(l)),
            _ => format!("{}: waiting on review", pr_name(l)),
        },
        Merged => match (&l.landed_sha, l.whose) {
            (Some(sha), crate::apps::changes::Move::Lander) => format!("{} merged at {}; cleaning up", pr_name(l), short(sha)),
            (Some(sha), _) => format!("{} merged at {}", pr_name(l), short(sha)),
            (None, _) => "merged".into(),
        },
        Closed => format!("{} closed without merging", pr_name(l)),
    }
}

fn pr_name(l: &crate::apps::changes::Line) -> String {
    match l.pr.as_ref().and_then(|p| p.number) {
        Some(n) => format!("PR #{n}"),
        None => "its pull request".into(),
    }
}

fn change_flags(l: &crate::apps::changes::Line) -> String {
    let mut flags = Vec::new();
    if l.large {
        flags.push(format!("large ({} lines)", l.add + l.del));
    }
    if !l.overlaps.is_empty() {
        flags.push(format!("touches what {} does", l.overlaps.join(", ")));
    }
    if l.version > 1 {
        flags.push(format!("v{}", l.version));
    }
    if let Some(why) = &l.stuck {
        flags.push(format!("stuck: {why}"));
    }
    flags.join(" · ")
}

fn changes_witness(a: ChangesWitnessArgs) -> Result<(), OttoError> {
    use crate::apps::changes::witness;
    let changing = a.run.is_some() || a.clear;
    if changing && (std::env::var_os("OTTO_RUN_ID").is_some() || std::env::var_os(crate::chat::CHAT_ENV).is_some()) {
        return Err(OttoError::usage(
            "whose reports are shown with a change is a person's to say, so naming or clearing a witness is refused from a wake or a chat; `otto changes witness` alone shows who is named",
        ));
    }
    let label = crate::paths::label_of;
    match (a.run, a.clear) {
        (Some(run), _) => println!("{}'s reports now show with the changes they are about", label(&witness::name(&run)?)),
        (None, true) => println!("{}", if witness::clear()? { "no run's reports show now" } else { "no run was named" }),
        (None, false) => match witness::named() {
            Some(id) => println!("{} is the witness: its reports show with the changes they are about", label(&id)),
            None => println!("no run is the witness — `otto changes witness <run>` names one"),
        },
    }
    Ok(())
}

/// The witness's report, fenced off from everything its author said.
fn print_witness(w: &crate::apps::changes::witness::Witnessed, shown: u32) {
    let on = if w.version < shown { format!("v{}, an earlier version than this one", w.version) } else { format!("v{}", w.version) };
    println!("\n─── from the witness, {} — not the author; on {on} ───\n", crate::paths::label_of(&w.by.id));
    if !w.report.is_empty() {
        println!("{}\n", w.report.trim_end());
    }
    if let Some(problem) = &w.problem {
        println!("not all of it can be shown: {problem}");
    }
    if !w.evidence.is_empty() {
        println!("the witness's files ({}):", w.evidence.len());
        for e in &w.evidence {
            println!("  {}", crate::apps::changes::home_relative(&e.file));
        }
    }
    println!("─── end of the witness's report ───\n");
}

fn changes_show(a: ChangesShowArgs) -> Result<(), OttoError> {
    let r = crate::apps::changes::ChangeRef::parse(&a.change)?;
    let d = crate::apps::changes::read(&r, a.version)?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&d)?);
        return Ok(());
    }
    let l = &d.line;
    let v = &d.version;
    println!("{}  {}", l.reference, d.change.title);
    println!(
        "{} · {} → {} in {} · v{}{} · {}",
        l.name,
        d.change.branch,
        d.change.base,
        l.repo,
        v.k,
        if d.change.versions.len() > 1 { format!(" of {}", d.change.versions.len()) } else { String::new() },
        change_state_words(l)
    );
    let flags = change_flags(l);
    if !flags.is_empty() {
        println!("{flags}");
    }
    if let Some(pr) = &d.change.pr {
        println!(
            "pull request: {}{}",
            pr.url,
            [pr.ci.as_deref().map(|c| format!("CI {c}")), pr.review.as_deref().map(|r| format!("review {r}"))]
                .into_iter()
                .flatten()
                .map(|x| format!(" · {x}"))
                .collect::<String>()
        );
    }
    if let (Some(ask), crate::apps::changes::ChangeState::NeedsYou) = (&d.change.ask, d.change.state) {
        println!("\nits agent asks:\n\n{}\n\notto changes answer {} --text \"…\"", ask.question.trim_end(), l.reference);
    }
    for r in d.change.replies.iter().filter(|r| r.state == crate::apps::changes::ReplyState::Draft) {
        println!("\na reply drafted to {}:\n{}\n  otto changes post {} --comment {}", r.comment, r.text, l.reference, r.comment);
    }
    match &d.text {
        Some(text) if a.full => println!("\n{}\n", text.trim_end()),
        Some(_) => println!(
            "\n{}\n\n─── its summary — the whole of it is {} words: `otto changes show {}{} --full` ───\n",
            d.summary.trim_end(),
            v.words.unwrap_or_default(),
            l.reference,
            if v.k < d.change.latest().k { format!(" --version {}", v.k) } else { String::new() }
        ),
        None => println!("\n{}\n", d.summary.trim_end()),
    }
    if let Some(tests) = &v.tests {
        println!("tests: {tests}");
    }
    if !d.evidence.is_empty() {
        println!("evidence ({}; pictures show on the web page):", d.evidence.len());
        for e in &d.evidence {
            println!("  {}", crate::apps::changes::home_relative(&e.file));
        }
    } else if let Some(why) = &v.no_evidence {
        println!("no evidence: {why}");
    }
    if let Some(r) = &v.realdiff {
        println!("{}", r.line());
        if let Some(detail) = &r.detail {
            println!("  detail, on this machine only: {}", crate::apps::changes::home_relative(detail));
        }
    }
    if let Some(w) = &d.witness {
        print_witness(w, v.k);
    }
    println!(
        "{} commit{}, {} file{}, +{} −{}",
        v.commits,
        if v.commits == 1 { "" } else { "s" },
        v.stat.files.len(),
        if v.stat.files.len() == 1 { "" } else { "s" },
        v.stat.add,
        v.stat.del
    );
    for f in &v.stat.files {
        match (f.add, f.del) {
            (Some(add), Some(del)) => println!("  {:>+5} −{:<4} {}", add as i64, del, f.path),
            _ => println!("  {:>11} {}", "binary", f.path),
        }
    }
    println!("\nwhat happened");
    for m in &d.change.timeline {
        println!("  {:>8}  {:<6} {}", crate::clock::relative(m.at), m.by, m.what);
    }
    if let Some(since) = a.since {
        let delta = crate::apps::changes::delta(&crate::apps::changes::ChangeRef::parse(&a.change)?, a.version, since)?;
        match (&delta.patch, &delta.unavailable) {
            (Some(p), _) if p.is_empty() && delta.rebased => println!("\nsince v{since}: nothing of its author's, only moved onto newer code on {}", d.change.base),
            (Some(p), _) if p.is_empty() => println!("\nsince v{since}: no difference"),
            (Some(p), _) => println!("\nsince v{since}{}:\n\n{p}", if delta.rebased { format!(", leaving out what {} did", d.change.base) } else { String::new() }),
            (None, why) => println!("\nsince v{since}: {}", why.as_deref().unwrap_or("it can't be said")),
        }
    } else if a.patch {
        match &d.patch {
            Some(p) => println!("\n{p}"),
            None => println!("\nIts patch was too big to keep: {}", d.commands[0]),
        }
    } else {
        println!("\nthe patch: otto changes show {} --patch   (or {})", l.reference, d.commands[0]);
        if v.k > 1 {
            println!("what changed since v{p}: otto changes show {}{} --since {p}", l.reference, if v.k < d.change.latest().k { format!(" --version {}", v.k) } else { String::new() }, p = v.k - 1);
        }
    }
    if l.whose == crate::apps::changes::Move::You && d.change.state == crate::apps::changes::ChangeState::ReadyToMerge {
        println!("\notto changes merge {}      merge its pull request", l.reference);
    } else if l.whose == crate::apps::changes::Move::You && d.change.state == crate::apps::changes::ChangeState::Review {
        if let Some(pr) = &d.change.pr {
            println!(
                "\nIt is on its pull request, {}.\notto changes approve {r}@v{k}   update its pull request\notto changes revise {r} --text \"…\"\notto changes drop {r}",
                pr.url,
                r = l.reference,
                k = d.change.latest().k
            );
            return Ok(());
        }
        let (as_said, other, other_words) = match d.process.mode {
            crate::apps::changes::LandMode::Push => (format!("land it on {}", d.change.base), "--pr  ", "as a pull request instead".to_string()),
            crate::apps::changes::LandMode::Pr => (
                format!("open it as a pull request{}", if d.process.merge_when_ready { ", merged when ready" } else { "" }),
                "--push",
                format!("land it on {} instead", d.change.base),
            ),
        };
        println!(
            "\n{} follows the {} process.\notto changes approve {r}@v{k}         {as_said}\notto changes approve {r}@v{k} {other}  {other_words}\notto changes revise {r} --text \"…\"\notto changes drop {r}",
            l.repo,
            d.process.name,
            r = l.reference,
            k = d.change.latest().k
        );
        if d.lander.is_none() {
            println!("No lander is set up; to land it yourself: {}", d.commands.get(1).map(String::as_str).unwrap_or(""));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto config lander, process, project
// ---------------------------------------------------------------------------

pub fn config_lander(run: Option<String>, off: bool) -> Result<(), OttoError> {
    if off {
        crate::config::save_lander(None)?;
        println!("no lander: approving a change is refused until there is one");
        return Ok(());
    }
    match run {
        Some(run) => {
            let id = crate::config::save_lander(Some(&run))?.expect("a run was named");
            println!("lander: {} — it alone lands approved changes, and approving one wakes it", crate::paths::label_of(&id));
        }
        None => match crate::apps::changes::lander_ref() {
            Some(l) if l.alive => println!("{}", crate::paths::label(&l.short, &l.name)),
            Some(l) => println!("{} — it is stopped or done, so nothing lands; resume it or name another", crate::paths::label(&l.short, &l.name)),
            None => println!("not set — otto makes a lander on its next pass (`otto poke`); `otto config lander <run>` names another"),
        },
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct ConfigProcessArgs {
    /// The process to show, make or change. Omit to list every process and who follows it
    pub name: Option<String>,
    /// What approving a change does: push it to its base, or open a pull request. Needed to make one
    #[arg(long, value_enum)]
    pub mode: Option<crate::apps::changes::LandMode>,
    /// With --mode pr: merge it once it is approved and passing, without asking again (or `false`)
    #[arg(long, value_name = "BOOL", num_args = 0..=1, default_missing_value = "true")]
    pub merge_when_ready: Option<bool>,
    /// How a change begins, in words, for the run that makes it: a branch or a worktree, a ticket first
    #[arg(long)]
    pub start: Option<String>,
    /// How an approved change lands, in words, for the lander: a merge method, what to test first
    #[arg(long)]
    pub land: Option<String>,
    /// With --mode pr: what the babysitter may change on a pull request without you, in words it judges by —
    /// "trivial", "small", "anything but security" — or "none"
    #[arg(long, value_name = "WORDS")]
    pub allow_changes: Option<String>,
    /// Remove it. One a repository follows is refused
    #[arg(long, conflicts_with_all = ["mode", "merge_when_ready", "start", "land", "allow_changes"])]
    pub delete: bool,
    /// Print it as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args, Debug)]
pub struct ConfigProjectArgs {
    /// The repository: any checkout of it, or a directory inside one. Omit to list the repositories
    /// given a process
    pub repo: Option<String>,
    /// Have it follow this process; `standard` is the one every repository follows until told otherwise
    #[arg(long, requires = "repo")]
    pub process: Option<String>,
    /// `on`: run the repository's `bun run realdiff` on each new version of its changes, on copies of
    /// your data, and show what came out different on the change; `off` stops it. Off until turned on.
    /// The script that runs is the one on the repository's base branch, never the change's own, so a
    /// change stacked on a branch that hasn't landed isn't compared until it sits on the base branch
    #[arg(long, requires = "repo", value_parser = ["on", "off"])]
    pub realdiff: Option<String>,
    /// Print it as JSON
    #[arg(long)]
    pub json: bool,
}

fn print_process(p: &crate::config::Process, followers: &[String]) {
    println!("{} — approving a change: {}", p.name, p.mode_words());
    if let Some(start) = &p.start {
        println!("  starting one: {start}");
    }
    if let Some(land) = &p.land {
        println!("  landing one:  {land}");
    }
    if p.mode == crate::apps::changes::LandMode::Pr {
        println!("  on its pull request, changed without you: {}", p.allow_changes.as_deref().unwrap_or("nothing"));
    }
    if !followers.is_empty() {
        println!("  followed by:  {}", followers.iter().map(|r| crate::apps::changes::home_relative(r)).collect::<Vec<_>>().join(", "));
    }
}

pub fn config_process(a: ConfigProcessArgs) -> Result<(), OttoError> {
    let config = crate::config::load()?;
    let Some(name) = a.name else {
        let all = config.processes();
        if a.json {
            println!("{}", serde_json::to_string_pretty(&all)?);
            return Ok(());
        }
        for (i, p) in all.iter().enumerate() {
            if i > 0 {
                println!();
            }
            let followers = if p.name.eq_ignore_ascii_case(crate::config::STANDARD_PROCESS) { vec!["every repository not given another".to_string()] } else { config.projects_of(&p.name) };
            print_process(p, &followers);
        }
        return Ok(());
    };
    if a.delete {
        crate::apps::changes::delete_process(&name)?;
        println!("removed process \"{}\"", name.trim());
        return Ok(());
    }
    let changing = a.mode.is_some() || a.merge_when_ready.is_some() || a.start.is_some() || a.land.is_some() || a.allow_changes.is_some();
    if !changing {
        let p = config.process(&name)?;
        if a.json {
            println!("{}", serde_json::to_string_pretty(&p)?);
        } else {
            print_process(&p, &config.projects_of(&p.name));
        }
        return Ok(());
    }
    let existing = config.process(&name).ok();
    let mode = a.mode.or(existing.as_ref().map(|p| p.mode)).ok_or_else(|| {
        OttoError::usage(format!("there is no process \"{}\" yet: say what approving does with --mode push or --mode pr", name.trim()))
    })?;
    // A process switched to push stops merging when ready, rather than refusing to save.
    let merge_when_ready = match (a.merge_when_ready, mode) {
        (Some(m), _) => m,
        (None, crate::apps::changes::LandMode::Push) => false,
        (None, crate::apps::changes::LandMode::Pr) => existing.as_ref().is_some_and(|p| p.merge_when_ready),
    };
    let saved = crate::config::save_process(crate::config::Process {
        name: existing.as_ref().map(|p| p.name.clone()).unwrap_or(name),
        mode,
        merge_when_ready,
        start: a.start.or(existing.as_ref().and_then(|p| p.start.clone())),
        land: a.land.or(existing.as_ref().and_then(|p| p.land.clone())),
        allow_changes: a.allow_changes.or(existing.as_ref().and_then(|p| p.allow_changes.clone())),
    })?;
    println!("{} process \"{}\"", if existing.is_some() { "changed" } else { "made" }, saved.name);
    print_process(&saved, &crate::config::load()?.projects_of(&saved.name));
    Ok(())
}

pub fn config_project(a: ConfigProjectArgs) -> Result<(), OttoError> {
    let Some(repo) = a.repo else {
        let config = crate::config::load()?;
        if a.json {
            println!("{}", serde_json::to_string_pretty(&config.projects)?);
        } else if config.projects.is_empty() {
            println!("every repository follows \"standard\" — `otto config project <repo> --process <name>` gives one another");
        } else {
            for (repo, process) in &config.projects {
                println!("{}  {process}", crate::apps::changes::home_relative(repo));
            }
            println!("every other repository follows \"standard\"");
        }
        return Ok(());
    };
    if let Some(on) = &a.realdiff {
        let repo = crate::apps::changes::realdiff::save(&repo, on == "on")?;
        if !a.json {
            println!(
                "{}: realdiff {}",
                crate::apps::changes::home_relative(&repo),
                if on == "on" { "on — each new version of its changes runs `bun run realdiff` after its wake" } else { "off" }
            );
            if on == "on" && !crate::apps::changes::realdiff::has_script(std::path::Path::new(&repo)) {
                println!("  its package.json has no realdiff script yet, so nothing runs until it has one");
            }
        }
        if a.process.is_none() {
            return Ok(());
        }
    }
    let (repo, process) = match &a.process {
        Some(name) => crate::apps::changes::save_project(&repo, Some(name))?,
        None => {
            let repo = crate::apps::changes::resolve_project(&repo)?;
            let process = crate::config::process_for(std::path::Path::new(&repo));
            (repo, process)
        }
    };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "repo": repo, "process": process }))?);
        return Ok(());
    }
    if a.process.is_some() {
        println!("{} follows \"{}\" now: changes already approved land as they were approved", crate::apps::changes::home_relative(&repo), process.name);
    } else {
        println!("{}", crate::apps::changes::home_relative(&repo));
    }
    print_process(&process, &[]);
    Ok(())
}

// ---------------------------------------------------------------------------
// otto cleanup
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct CleanupArgs {
    /// Only what nothing has used for at least this long: `12h`, `30d`
    #[arg(long, value_name = "AGE")]
    pub older_than: Option<String>,
    /// Delete everything listed, without asking
    #[arg(long, short)]
    pub yes: bool,
}

pub fn cleanup(args: CleanupArgs) -> Result<(), OttoError> {
    let older_than = args.older_than.as_deref().map(|t| parse_duration("--older-than", t)).transpose()?;
    let mut found = crate::apps::changes::cleanup::find();
    if let Some(age) = older_than {
        let cutoff = crate::clock::Timestamp::at(crate::clock::now() - age);
        found.retain(|u| u.last_used.is_some_and(|at| at <= cutoff));
    }
    let home = crate::paths::otto_home();
    if found.is_empty() {
        let lately = if older_than.is_some() { " for that long" } else { "" };
        println!("nothing in {} goes unused by an agent{lately}", home.display());
        return Ok(());
    }
    let total: u64 = found.iter().map(|u| u.bytes).sum();
    let items = if found.len() == 1 { "1 item".to_string() } else { format!("{} items", found.len()) };
    println!("Used by no agent, in {} — {items}, {}:\n", home.display(), crate::apps::changes::cleanup::size(total));
    let width = found.iter().map(|u| u.path.len()).max().unwrap_or(0);
    for (n, u) in found.iter().enumerate() {
        let last = u.last_used.map_or("never used".to_string(), |at| format!("last used {}", crate::clock::relative(at)));
        println!("  {:>2}  {:<width$}  {:>7}  {last:<18}  {}", n + 1, u.path, crate::apps::changes::cleanup::size(u.bytes), u.what);
    }
    let chosen: Vec<String> = if args.yes {
        found.iter().map(|u| u.path.clone()).collect()
    } else if !stdin_is_terminal() {
        println!("\n`otto cleanup --yes` deletes them all");
        return Ok(());
    } else {
        pick(&read_answer("\nDelete which? Numbers (1 3), \"all\", or Enter for none: ")?, &found)?
    };
    if chosen.is_empty() {
        println!("nothing deleted");
        return Ok(());
    }
    let removed = crate::apps::changes::cleanup::remove(&chosen)?;
    let freed: u64 = removed.iter().map(|u| u.bytes).sum();
    println!("deleted {} — {} freed", removed.iter().map(|u| u.path.as_str()).collect::<Vec<_>>().join(", "), crate::apps::changes::cleanup::size(freed));
    Ok(())
}

/// The cleanup prompt's answer as the paths it picks: `all`, or the numbers shown.
fn pick(answer: &str, found: &[crate::apps::changes::cleanup::Unused]) -> Result<Vec<String>, OttoError> {
    if matches!(answer, "a" | "all") {
        return Ok(found.iter().map(|u| u.path.clone()).collect());
    }
    answer
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(|w| match w.parse::<usize>() {
            Ok(n) if (1..=found.len()).contains(&n) => Ok(found[n - 1].path.clone()),
            _ => Err(OttoError::usage(format!("\"{w}\" isn't one of the numbers shown — nothing deleted"))),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cleanup_prompt_picks_by_number_or_all_and_refuses_anything_else() {
        let found: Vec<crate::apps::changes::cleanup::Unused> = ["archive/1", "archive/2", "runs/9"]
            .iter()
            .map(|p| crate::apps::changes::cleanup::Unused {
                path: p.to_string(),
                kind: crate::apps::changes::cleanup::Kind::Kept,
                what: String::new(),
                bytes: 0,
                last_used: None,
            })
            .collect();
        assert_eq!(pick("", &found).unwrap(), Vec::<String>::new());
        assert_eq!(pick("all", &found).unwrap().len(), 3);
        assert_eq!(pick("1 3", &found).unwrap(), vec!["archive/1", "runs/9"]);
        assert_eq!(pick("2,3", &found).unwrap(), vec!["archive/2", "runs/9"]);
        assert_eq!(pick("1 4", &found).expect_err("no 4").code, 1);
        assert_eq!(pick("archive/1", &found).expect_err("numbers only").code, 1);
    }
}
