//! The commands a person uses in a terminal. `otto state` remains the machine surface a wake
//! writes through; what each command *does* lives in `core`, shared with the web server, and
//! everything here is how it reads in a terminal: formatting, and the one interactive prompt.
//!
//! This is where v2 differs most visibly from v1. A run used to be driven from *inside* a Claude
//! Code session: you typed `/otto start`, and answering a gate meant attaching to tmux and
//! replying to an `AskUserQuestion` dialog — which is why v1 required every gate to end a turn
//! inside that tool, and why a session manager had to classify a pane to notice a run needed you.
//!
//! Here a gate is a row in `otto ls` and a question `otto show` prints. Nothing reads a terminal
//! to find out a run is waiting, and `otto answer` works from a script, over ssh, or from a phone.
//! tmux becomes somewhere to *look* rather than the interface.

use crate::core::{Caller, DataChoice, LogQuery};
use crate::error::OttoError;
use crate::event::WakeCause;
use crate::liveness::{Liveness, LockLiveness};
use crate::state::commands::InitArgs;
use crate::state::{read_run, CheckResult, Detach};
use std::io::{IsTerminal, Write as _};

#[cfg(test)]
use crate::core::{
    blocked_explanation, blocking, humanise, implied_run, logs_header, parse_line, parse_since, Filter, Line, Renderer,
    DECISION_EVENTS,
};
#[cfg(test)]
use crate::state::{BlockedCause, Status};

pub(crate) use crate::core::detach_of;

// ---------------------------------------------------------------------------
// otto run
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct RunArgs {
    #[command(flatten)]
    pub init: InitArgs,
    /// Watch every wake in this terminal instead of detaching it (persists for the run)
    #[arg(long, help_heading = "Where it runs")]
    pub watch: bool,
    /// Print the id the run would get and the command its first wake would run, and create nothing
    #[arg(long)]
    pub dry_run: bool,
}

pub fn run(mut args: RunArgs) -> Result<(), OttoError> {
    if args.watch {
        // Persisted through `init`, so every later wake is foreground too — otherwise `--watch`
        // would quietly mean "watch the first one and detach the rest".
        args.init.detach = Detach::None;
    }
    let detach = args.init.detach;
    ensure_default_workdir(&args.init)?;
    if args.dry_run {
        let planned = crate::core::plan_run(&args.init)?;
        println!("{}", crate::paths::label(&planned.id, &planned.name));
        println!("{}", planned.first_wake);
        return Ok(());
    }
    let id = crate::core::create_run(args.init)?;
    println!("{}", crate::paths::label_of(&id));
    start_wake(&id, detach, None, WakeCause::Person)
}

/// A run needs somewhere to run. With no `--workdir` and no default in `config.json`, ask once —
/// on a terminal — and keep the answer as the default, so the question is never asked again.
/// Without a terminal there is nobody to ask, so say how to set it instead.
fn ensure_default_workdir(init: &InitArgs) -> Result<(), OttoError> {
    if init.workdir.is_some() || crate::config::load()?.workdir.is_some() {
        return Ok(());
    }
    if !stdin_is_terminal() {
        return Err(OttoError::usage(
            "no working directory for this run's wakes: pass --workdir <dir>, or set a default once \
             with `otto config workdir <dir>` (e.g. ~/work)",
        ));
    }
    println!("otto has no default working directory yet — where every wake runs unless a run says otherwise.");
    loop {
        print!("default working directory (e.g. ~/work): ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            return Err(OttoError::usage("no working directory given"));
        }
        match crate::config::save_workdir(&line) {
            Ok(dir) => {
                println!(
                    "saved to {} — change it with `otto config workdir <dir>`",
                    crate::config::config_path().display()
                );
                println!("  wakes will run in {}", dir.display());
                return Ok(());
            }
            Err(e) => println!("{e}"),
        }
    }
}

// ---------------------------------------------------------------------------
// otto feedback
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct FeedbackArgs {
    #[command(subcommand)]
    pub command: Option<FeedbackCommand>,
    /// Include the reports already handled
    #[arg(long)]
    pub all: bool,
    /// Mark these reports handled — read, and fixed or set aside. It closes them (verifies one whose change landed); an item a driver assigned or a person filed is refused until it lands
    #[arg(long, value_name = "N", num_args = 1..)]
    pub done: Vec<u32>,
    /// Print the reports as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum FeedbackCommand {
    /// File something you want built in otto. A wake reports with `otto state feedback` instead
    Add {
        /// What should change, and how you'd know it had
        text: String,
    },
    /// Show the one run that may file work here with `otto state assign`, or name or clear it.
    /// Naming and clearing are a person's to do: refused from a wake
    Driver {
        /// The run to name. With neither this nor --clear, shows which is named
        run: Option<String>,
        /// Name none: no run can assign
        #[arg(long, conflicts_with = "run")]
        clear: bool,
    },
    /// What to build now: nothing while something is being built, else whatever was reopened, else
    /// the oldest
    Next {
        /// Print it as JSON, or `null` when there's nothing to build
        #[arg(long)]
        json: bool,
    },
    /// Whether a run building from this should wake, and why: what its check script asks
    Due,
    /// Its change is out: `otto feedback building 12 --change 7/7`
    Building {
        /// The report's number
        id: u32,
        /// The change: <run>/<number>
        #[arg(long)]
        change: String,
    },
    /// Its change landed
    Landed {
        /// The report's number
        id: u32,
    },
    /// It is shown to have fixed what it was about
    Verified {
        /// The report's number
        id: u32,
    },
    /// It didn't hold, or shouldn't have closed: back to the front of the queue
    Reopen {
        /// The report's number
        id: u32,
        /// Why it's back
        #[arg(long)]
        why: String,
    },
    /// It won't be built, and why
    Close {
        /// The report's number
        id: u32,
        /// Why it won't be built
        #[arg(long)]
        why: String,
        /// The report this repeats
        #[arg(long, value_name = "N")]
        duplicate_of: Option<u32>,
    },
    /// Too big for one change: build these instead, each landing on its own, in this order
    Split {
        /// The report's number
        id: u32,
        /// What one part builds (repeatable)
        #[arg(long = "part", value_name = "TEXT", required = true)]
        parts: Vec<String>,
    },
}

/// What wakes have said about otto itself, and what you've asked of it (`crate::apps::feedback`).
fn feedback_command(command: FeedbackCommand) -> Result<(), OttoError> {
    use crate::apps::feedback as f;
    let moved = |report: f::Report| println!("report {} is {}", report.id, report.status.as_str());
    match command {
        FeedbackCommand::Add { text } => {
            if std::env::var_os("OTTO_RUN_ID").is_some() {
                return Err(OttoError::usage("this is how a person files; a wake says what got in its way with `otto state feedback`"));
            }
            println!("filed as report {}", f::add(&text)?.id);
        }
        FeedbackCommand::Driver { run, clear } => {
            let changing = run.is_some() || clear;
            if changing && (std::env::var_os("OTTO_RUN_ID").is_some() || std::env::var_os(crate::chat::CHAT_ENV).is_some()) {
                return Err(OttoError::usage(
                    "which run may assign work is a person's to say, so naming or clearing one is refused from a wake or a chat; `otto feedback driver` alone shows who is named",
                ));
            }
            let label = crate::paths::label_of;
            match (run, clear) {
                (Some(run), _) => println!("{} may now assign work with `otto state assign`", label(&f::set_driver(&run)?)),
                (None, true) => println!("{}", if f::clear_driver()? { "no run may assign work now" } else { "no run was named" }),
                (None, false) => match f::driver() {
                    Some(id) => println!("{} may assign work with `otto state assign`", label(&id)),
                    None => println!("no run may assign work — `otto feedback driver <run>` names one"),
                },
            }
        }
        FeedbackCommand::Next { json } => {
            let next = f::next();
            if json {
                println!("{}", serde_json::to_string_pretty(&next)?);
            } else if let Some(report) = next {
                print_report(&report);
            } else {
                println!("nothing to build now");
            }
        }
        FeedbackCommand::Due => println!("{}", f::due().unwrap_or_else(|| "nothing due".to_string())),
        FeedbackCommand::Building { id, change } => moved(f::building(id, &change)?),
        FeedbackCommand::Landed { id } => moved(f::landed(id)?),
        FeedbackCommand::Verified { id } => moved(f::verified(id)?),
        FeedbackCommand::Reopen { id, why } => moved(f::reopen(id, &why)?),
        FeedbackCommand::Close { id, why, duplicate_of } => moved(f::close(id, &why, duplicate_of)?),
        FeedbackCommand::Split { id, parts } => {
            let ids: Vec<String> = f::split(id, &parts)?.iter().map(|p| p.id.to_string()).collect();
            println!("report {id} is split into {}", ids.join(", "));
        }
    }
    Ok(())
}

fn print_report(report: &crate::apps::feedback::Report) {
    print!("{}", render_report(report));
}

/// A report as `otto feedback` lists it: one line saying who and what state, then its text, the
/// modules a wake's report was given, and why it was closed or reopened.
fn render_report(report: &crate::apps::feedback::Report) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let harness = crate::wake::prompt::harness_id();
    let who = match (&report.assigned_by, report.source) {
        (Some(run), _) => format!("from {}", crate::paths::label_of(run)),
        (None, crate::apps::feedback::Source::Person) => "you".to_string(),
        (None, crate::apps::feedback::Source::Wake) => {
            let wake = report.wake.map(|n| format!(", wake {n}")).unwrap_or_default();
            format!("{}{wake}", crate::paths::label_of(&report.run))
        }
    };
    // What the wake was running, and on which harness, says how to read a report of friction. A
    // driver's item is work passed along.
    let a_wake_s_report = report.source == crate::apps::feedback::Source::Wake && report.assigned_by.is_none();
    let mut about = vec![report.status.as_str().to_string()];
    if a_wake_s_report && !report.wraps.is_empty() {
        about.push(report.wraps.clone());
    }
    if let Some(parent) = report.parent {
        about.push(format!("part of {parent}"));
    }
    if let Some(change) = &report.change {
        about.push(format!("change {change}"));
    }
    if a_wake_s_report && report.harness != harness {
        about.push("an older harness".to_string());
    }
    if let Some(at) = report.handled_at {
        about.push(format!("handled {}", crate::clock::local_clock(at)));
    }
    if let Some(of) = report.duplicate_of {
        about.push(format!("repeats {of}"));
    }
    let _ = writeln!(out, "{:>3}  {}  {who} · {}", report.id, crate::clock::local_clock(report.at), about.join(" · "));
    for line in report.text.lines() {
        let _ = writeln!(out, "     {line}");
    }
    if let (true, Some(modules)) = (a_wake_s_report, &report.modules) {
        let list = if modules.is_empty() { "none (the core only)".to_string() } else { modules.join(", ") };
        let _ = writeln!(out, "     modules the wake was given: {list}");
    }
    if let Some(why) = &report.why {
        let _ = writeln!(out, "     why: {why}");
    }
    out
}

pub fn feedback(args: FeedbackArgs) -> Result<(), OttoError> {
    if let Some(command) = args.command {
        return feedback_command(command);
    }
    if !args.done.is_empty() {
        let marked = crate::apps::feedback::mark_handled(&args.done)?;
        let list = |ids: &[u32]| ids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        match marked.len() {
            0 => println!("already handled"),
            _ => println!("handled: {}", list(&marked)),
        }
        return Ok(());
    }
    let mut reports: Vec<crate::apps::feedback::Report> =
        crate::apps::feedback::all().into_iter().filter(|r| args.all || r.handled_at.is_none()).collect();
    reports.reverse();
    if args.json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    if reports.is_empty() {
        println!(
            "{} — `otto feedback add` files something, and wakes send it with `otto state feedback` when otto gets in their way",
            if args.all { "no feedback yet" } else { "no feedback waiting" }
        );
        return Ok(());
    }
    for (i, report) in reports.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print_report(report);
    }
    if !args.all {
        println!("\n`otto feedback --done <n>…` closes a wake's report once read; an item someone wants built goes `building`, then `landed`, or `close --why`");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto usage
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct UsageArgs {
    /// From when: an age (`24h`, `30d`), a date (`2026-09-01`) or a timestamp [default: 7d]
    #[arg(long, conflicts_with = "all")]
    pub since: Option<String>,
    /// Every wake ever, not just the last week
    #[arg(long)]
    pub all: bool,
    /// One row per run, or per day
    #[arg(long, value_enum, default_value = "run")]
    pub by: crate::core::UsageBy,
    /// Print the report as JSON, with exact counts
    #[arg(long)]
    pub json: bool,
}

/// `otto usage` — what wakes, and chats about their runs, have used, in tokens, across every run.
pub fn usage(args: UsageArgs) -> Result<(), OttoError> {
    let since = match (&args.since, args.all) {
        (_, true) => None,
        (Some(since), false) => Some(since.as_str()),
        (None, false) => Some("7d"),
    };
    let offset = crate::clock::local_offset();
    let report = crate::core::usage(since, args.by, offset)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    let window = match report.since {
        Some(at) => format!("since {}", crate::clock::local_clock(at)),
        None => "all time".to_string(),
    };
    if report.rows.is_empty() {
        println!("no wakes {window}");
        return Ok(());
    }
    let h = crate::core::humanise;
    let first = match args.by {
        crate::core::UsageBy::Run => "RUN",
        crate::core::UsageBy::Day => "DAY",
    };
    let width = report.rows.iter().map(|r| r.label.chars().count()).max().unwrap_or(0).max(first.len()).max(5);
    let line = |label: &str, t: &crate::core::TokenTotals| {
        let wakes = if t.unmeasured > 0 { format!("{}*", t.wakes) } else { t.wakes.to_string() };
        println!(
            "{label:<width$}  {wakes:>6}  {:>7}  {:>7}  {:>7}  {:>11}  {:>10}",
            h(t.total()),
            h(t.input_tokens),
            h(t.output_tokens),
            h(t.cache_creation),
            h(t.cache_read),
        );
    };
    println!("tokens {window}\n");
    println!(
        "{first:<width$}  {:>6}  {:>7}  {:>7}  {:>7}  {:>11}  {:>10}",
        "WAKES", "TOTAL", "INPUT", "OUTPUT", "CACHE WRITE", "CACHE READ"
    );
    for row in &report.rows {
        line(&row.label, &row.totals);
    }
    println!();
    line("TOTAL", &report.totals);
    if report.totals.chats > 0 {
        println!("\nincludes {} chat(s) — `otto chat` — beside the wakes", report.totals.chats);
    }
    if report.totals.unmeasured > 0 {
        println!(
            "\n* includes {} wake(s) or chat(s) whose usage couldn't be read (usually a sandbox that hides ~/.claude) — counted, tokens unknown",
            report.totals.unmeasured
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto config
// ---------------------------------------------------------------------------

/// `otto config workdir [DIR]` — see or set the default working directory.
pub fn config_workdir(dir: Option<String>) -> Result<(), OttoError> {
    match dir {
        Some(dir) => {
            let resolved = crate::config::save_workdir(&dir)?;
            println!("default working directory: {}", resolved.display());
            println!("  new runs' wakes run there; existing runs keep the directory they were created with");
        }
        None => match crate::config::load()?.workdir {
            Some(dir) => println!("{dir}"),
            None => println!("not set — `otto config workdir <dir>` to set it (otto run will also ask)"),
        },
    }
    Ok(())
}

/// `otto wake <id>` — force one wake now, backgrounded however the run asks for.
///
/// Same detach behaviour as `otto run` and `otto answer`, and for the same reason: where a run's
/// wakes go is a property of the run, so every way of starting one should agree. A bare
/// `otto wake` therefore honours the run's recorded `detach` and returns, `--watch` keeps it in
/// this terminal, and `--detach` overrides the run's setting for this wake only — deliberately
/// without persisting it, unlike `otto run --watch`, because forcing one wake somewhere is not a
/// statement about the next twenty.
pub fn wake_command(mut args: crate::wake::WakeArgs) -> Result<(), OttoError> {
    // Resolve a prefix/slug to the real id first, and use that from here on — `spawner::start`
    // and `LockLiveness` name a tmux session directly from whatever string they're handed, never
    // through `paths::run_dir`, so an unresolved abbreviation would silently name the wrong
    // session.
    args.id = crate::paths::resolve_run_id(&args.id)?;
    // Without one, nothing internal started this: a person typed it.
    let cause = *args.cause.get_or_insert(WakeCause::Person);
    // Read the run before deciding, so an unknown id says so straight away rather than starting a
    // tmux session whose child dies and reporting it fifteen seconds later as a timeout.
    let state = read_run(&args.id)?;
    match wake_destination(&args, &state) {
        // Pass the original args through rather than going via `start_wake`, which builds fresh
        // ones — `--dry-run` and `--answer` both have to survive.
        Detach::None => crate::wake::wake(args),
        Detach::Tmux => {
            crate::core::refuse_if_busy(&args.id)?;
            start_wake(&args.id, Detach::Tmux, args.answer, cause)
        }
    }
}

/// Where an `otto wake` invocation should put the wake. Pure, because the precedence is the part
/// worth testing and everything around it is process plumbing.
///
/// `Detach::None` means "in this process". Four things force it:
///
/// - `--foreground`, because the caller is already the container (see `WakeArgs`);
/// - `--watch`, because a person asked to watch it;
/// - `--dry-run`, which prints a command and changes nothing;
/// - a terminal run, which prints "nothing to do" and changes nothing.
///
/// The last two are the same point: a wake that is never going to happen should explain itself to
/// the person who asked, not to a tmux session that exits before they can attach — and
/// `spawner::wait_for_hold` would report that silence as a timeout, which is a worse answer than
/// the real one.
fn wake_destination(args: &crate::wake::WakeArgs, state: &crate::state::RunState) -> Detach {
    if args.foreground || args.watch || args.dry_run || state.status.is_terminal() {
        return Detach::None;
    }
    // A per-wake override beats the run's standing preference, and does not overwrite it: forcing
    // one wake somewhere is not a statement about the next twenty.
    args.detach.unwrap_or(state.launcher.detach)
}

/// Start a wake, in the foreground or detached. The only difference is where it runs; the run
/// cannot tell which was used. `Detach::None` from a human command means *watch it here* —
/// `spawner::Strategy::Foreground` — never the detached-background strategy poke uses for the
/// same preference; see `spawner`'s module doc for why those used to be conflated.
fn start_wake(id: &str, detach: Detach, answer: Option<String>, cause: WakeCause) -> Result<(), OttoError> {
    let started = crate::core::start_wake(id, Caller::Terminal.strategy(detach), answer.as_deref(), cause)?;
    if let Some(note) = started.note {
        println!("{note}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto ls
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct LsArgs {
    /// Include runs that have finished
    #[arg(long)]
    pub all: bool,
}

pub fn ls(args: LsArgs) -> Result<(), OttoError> {
    let view = crate::core::list_runs(args.all)?;
    // otto's own agents are listed apart, under the person's runs.
    let (agents, rows): (Vec<&crate::core::LsRow>, Vec<&crate::core::LsRow>) = view.rows.iter().partition(|r| r.role.is_some());
    let agents_line = (!agents.is_empty()).then(|| {
        let each: Vec<String> = agents
            .iter()
            .map(|r| format!("{} ({})", r.name, if r.not_started { "not started — `otto resume ".to_string() + &r.short + "`" } else { r.status.clone() }))
            .collect();
        format!("system agents: {}", each.join(", "))
    });
    if rows.is_empty() {
        println!("no runs{}", if args.all { "" } else { " (--all includes finished ones)" });
        if let Some(line) = &agents_line {
            println!("\n{line}");
        }
        return Ok(());
    }
    // ID is what to type back: every command otto prints uses it, and every `<id>` accepts it —
    // as does the NAME, or enough of it to be unique.
    let width = rows.iter().map(|r| r.short.len()).max().unwrap_or(2).max(2);
    let name_width = rows.iter().map(|r| r.name.len()).max().unwrap_or(4).max("NAME".len());
    let status_width = rows.iter().map(|r| r.status.len()).max().unwrap_or(6).max("awaiting_human".len());
    let waiting = rows.iter().map(|r| r.blocking.len()).max().unwrap_or(10).max("WAITING ON".len());
    let next_width = rows.iter().map(|r| r.next_wake.chars().count()).max().unwrap_or(9).max("NEXT WAKE".len());
    println!(
        "{:<width$}  {:<name_width$}  {:<status_width$}  {:<waiting$}  {:<next_width$}  PERIOD",
        "ID", "NAME", "STATUS", "WAITING ON", "NEXT WAKE"
    );
    // The run's own line under its row, cut to the terminal's width — what it is doing, in words.
    let line_width = terminal_width().saturating_sub(width + 4).max(40);
    for row in &rows {
        // `—` is one column wide but three bytes, and `{:<n}` pads by chars, so this lines up.
        println!(
            "{:<width$}  {:<name_width$}  {:<status_width$}  {:<waiting$}  {:<next_width$}  {}",
            row.short, row.name, row.status, row.blocking, row.next_wake, row.period
        );
        if !row.line.is_empty() {
            println!("{:<width$}  {}", "", clip(&row.line, line_width));
        }
    }
    if let Some(line) = &agents_line {
        println!("\n{line}");
    }
    let waiting_messages: usize = view.rows.iter().map(|r| r.messages).sum();
    if waiting_messages > 0 {
        let noun = if waiting_messages == 1 { "message" } else { "messages" };
        println!("\n{waiting_messages} {noun} waiting for you — `otto inbox`");
    }
    if let Some(sleeping_count) = view.stranded_sleepers {
        println!(
            "\nwarning: {sleeping_count} run(s) are sleeping on a timer, but the reviver is \
             not registered — `otto agent start` to fix, or they will never wake on their own"
        );
    }
    if !view.needs_you.is_empty() {
        println!("\nneeds you:");
        for needs in &view.needs_you {
            let (id, label) = (&needs.short, format!("{} · {}", needs.name, needs.label));
            match needs.options.as_slice() {
                [] => println!("  otto answer {id} --choice <option>   # {label} — `otto show {id}` for the question"),
                [only] => println!("  otto answer {id} --choice \"{only}\"   # {label}"),
                [first, rest @ ..] => {
                    let alts: Vec<String> = rest.iter().map(|o| format!("\"{o}\"")).collect();
                    println!("  otto answer {id} --choice \"{first}\"   # {label} (or {})", alts.join(" / "));
                }
            }
        }
    }
    Ok(())
}

/// The terminal's width, from `$COLUMNS`, else a conventional 100.
fn terminal_width() -> usize {
    std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()).unwrap_or(100)
}

/// `text` cut to `max` characters, with an ellipsis when it was cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max.saturating_sub(1)).collect::<String>().trim_end())
    }
}

// ---------------------------------------------------------------------------
// otto changes
// ---------------------------------------------------------------------------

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
        crate::config::delete_process(&name)?;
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
    let (repo, process) = match &a.process {
        Some(name) => crate::config::save_project(&repo, Some(name))?,
        None => {
            let repo = crate::config::resolve_project(&repo)?;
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
// otto inbox
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct InboxArgs {
    #[command(subcommand)]
    pub command: Option<InboxCommand>,
    /// Include questions already answered and messages already done, newest first
    #[arg(long)]
    pub all: bool,
    /// Print the inbox as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum InboxCommand {
    /// Print one message in full: what the run sent, any draft to send on, what it attached
    Read(InboxReadArgs),
    /// Mark a message done — with a reply, the run reads your words on its next wake
    Done(InboxDoneArgs),
}

#[derive(clap::Args, Debug)]
pub struct InboxReadArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The message's number. Omitted, the run's newest open one
    pub message: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct InboxDoneArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The message's number. Omitted, the run's only open one
    pub message: Option<String>,
    /// Your reply, handed to the run as a note: "dig into the grader next", "looks right"
    #[arg(long)]
    pub reply: Option<String>,
    /// With --reply: wake the run now to read it, rather than at its next wake
    #[arg(long, requires = "reply")]
    pub now: bool,
}

/// `otto inbox` — what every run has put in front of you: questions to answer and messages to read.
pub fn inbox(args: InboxArgs) -> Result<(), OttoError> {
    match args.command {
        Some(InboxCommand::Read(read)) => return inbox_read(read),
        Some(InboxCommand::Done(done)) => return inbox_done(done),
        None => {}
    }
    let inbox = crate::apps::inbox::inbox(if args.all { crate::apps::inbox::Finished::All } else { crate::apps::inbox::Finished::None })?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&inbox)?);
        return Ok(());
    }
    let changes_line = match inbox.changes {
        0 => None,
        1 => Some("1 change waiting for your review: otto changes".to_string()),
        n => Some(format!("{n} changes waiting for your review: otto changes")),
    };
    if inbox.items.is_empty() {
        println!("nothing in your inbox{}", if args.all { "" } else { " (--all shows what you've answered and read)" });
        if let Some(line) = changes_line {
            println!("{line}");
        }
        return Ok(());
    }
    if let Some(line) = changes_line {
        println!("{line}\n");
    }
    let from_width = inbox.items.iter().map(|i| crate::paths::label(&i.short, &i.name).len()).max().unwrap_or(4);
    let title_width = terminal_width().saturating_sub(from_width + 30).clamp(30, 80);
    for (open, heading) in [(true, format!("waiting for you ({})", inbox.open)), (false, "answered and read".to_string())] {
        let items: Vec<&crate::apps::inbox::Item> = inbox.items.iter().filter(|i| i.open == open).collect();
        if items.is_empty() {
            continue;
        }
        println!("{heading}\n");
        for item in items {
            let from = crate::paths::label(&item.short, &item.name);
            let how = match (item.kind.as_str(), open) {
                ("question", true) => format!("otto answer {}", item.short),
                (_, true) => format!("otto inbox read {} {}", item.short, item.id.trim_start_matches('0')),
                ("question", false) => format!("answered: {}", clip(item.answer.as_deref().unwrap_or(""), 40)),
                (_, false) => match &item.answer {
                    Some(reply) => format!("you replied: {}", clip(reply, 40)),
                    None => "done".to_string(),
                },
            };
            println!(
                "  {:<9} {:<from_width$}  {:<title_width$}  {:>8}   {how}",
                item.kind,
                from,
                clip(&item.title, title_width),
                crate::clock::relative(item.at),
            );
        }
        println!();
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct OutputsArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// One output's key: print it in full. Omitted, list them all
    pub key: Option<String>,
    /// Which version of it. Omitted, the latest
    #[arg(long, value_name = "N", requires = "key")]
    pub version: Option<u32>,
    /// The whole of it, when it has a summary. Omitted, the summary
    #[arg(long, requires = "key")]
    pub full: bool,
    /// Mark it done (you sent its draft, you acted on it), waiting again, or dropped
    #[arg(long, value_enum, requires = "key", conflicts_with = "version")]
    pub mark: Option<crate::apps::outputs::OutputState>,
    /// Print as JSON
    #[arg(long)]
    pub json: bool,
}

/// What a run has made, listed newest first — or one output in full, with its draft.
pub fn outputs(args: OutputsArgs) -> Result<(), OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    let state = read_run(&id)?;
    if let (Some(key), Some(mark)) = (&args.key, args.mark) {
        let out = crate::apps::outputs::set_state(&id, key, mark, None, "person")?;
        println!("{} — {}", out.title, mark.as_str());
        return Ok(());
    }
    let dir = crate::paths::run_dir(&id)?;
    if let Some(key) = &args.key {
        let v = crate::apps::outputs::read(&id, key, args.version)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&v)?);
            return Ok(());
        }
        let of = v.output.latest().n;
        println!(
            "{} · {} · version {}{} · {}",
            state.label(),
            v.output.key,
            v.version.n,
            if of > 1 { format!(" of {of}") } else { String::new() },
            crate::clock::relative(v.version.at)
        );
        println!("{}
", v.output.title);
        if let Some(about) = &v.output.about {
            println!("about: {about}
");
        }
        match (&v.text, &v.version.link) {
            (Some(_), _) if !args.full && v.summary.is_some() => {
                println!("{}", v.summary.as_deref().unwrap_or_default().trim_end());
                println!(
                    "\n─── its summary — the whole of it is {} words: `otto outputs {} {}{} --full` ───",
                    v.version.words.unwrap_or_default(),
                    crate::paths::short_id(&id),
                    v.output.key,
                    if v.version.n < of { format!(" --version {}", v.version.n) } else { String::new() }
                );
            }
            (Some(text), _) => println!("{}", text.trim_end()),
            (None, Some(link)) => println!("{link}"),
            (None, None) => println!("(its file {} is missing)", v.version.file.as_deref().unwrap_or("?")),
        }
        if let Some(draft) = &v.version.draft {
            println!("\n─── draft to send — otto never sends it for you ───\n{}", draft.trim_end());
        }
        for review in &v.version.reviews {
            println!("\n─── your review, {} ───\n{}", crate::clock::relative(review.at), review.answer.trim_end());
        }
        return Ok(());
    }
    let view = crate::apps::outputs::view(&dir, &state);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }
    if view.outputs.is_empty() && view.status.is_none() {
        println!("{} has published nothing yet", state.label());
        return Ok(());
    }
    if let Some(line) = &view.status {
        let n = line.output.latest().n;
        println!("status  {}  ({}, v{n})\n", line.output.title, crate::clock::relative(line.latest_at));
    }
    if !view.stages.is_empty() {
        let track: Vec<String> = view
            .stages
            .iter()
            .map(|s| match s.status {
                "done" => format!("✓ {}", s.name),
                "current" => format!("▸ {}", s.name),
                "stopped" => format!("■ {}", s.name),
                _ => s.name.clone(),
            })
            .collect();
        println!("{}\n", track.join("  →  "));
    }
    let key_width = view.outputs.iter().map(|o| o.output.key.len()).max().unwrap_or(3).min(40);
    for line in &view.outputs {
        let o = &line.output;
        let n = o.latest().n;
        let mut tail = Vec::new();
        if n > 1 {
            tail.push(format!("v{n}"));
        }
        if let Some(stage) = &o.stage {
            tail.push(stage.clone());
        }
        if let Some(st) = o.state {
            tail.push(st.as_str().to_string());
        }
        if line.asking {
            tail.push("asking you".to_string());
        }
        println!(
            "  {:>8}  {:<key_width$}  {}{}",
            crate::clock::relative(line.latest_at),
            clip(&o.key, key_width),
            o.title,
            if tail.is_empty() { String::new() } else { format!("  ({})", tail.join(", ")) }
        );
    }
    println!("\n`otto outputs {} <key>` prints one in full", crate::paths::short_id(&id));
    Ok(())
}

fn inbox_read(args: InboxReadArgs) -> Result<(), OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    let state = read_run(&id)?;
    let short = crate::paths::short_id(&id);
    let message = crate::apps::messages::read(&id, args.message.as_deref())?;
    let meta = &message.meta;
    println!(
        "{} · {} · {} · message {}",
        state.label(),
        meta.kind.label(),
        crate::clock::relative(meta.sent_at),
        meta.id
    );
    println!("{}\n", meta.title);
    println!("{}", message.text.trim_end());
    if let Some(draft) = &meta.draft {
        println!("\n─── draft to send — otto never sends it for you ───\n{}", draft.trim_end());
    }
    if let Some(output) = &message.output_ref {
        println!(
            "\n─── about {} (version {}) — `otto outputs {short} {}` ───",
            output.title, output.version, output.key
        );
        if let (None, Some(draft)) = (&meta.draft, &output.draft) {
            println!("draft to send — otto never sends it for you:\n{}", draft.trim_end());
        }
    }
    if !message.attached.is_empty() {
        println!("\n─── attached ───");
        for attachment in &message.attached {
            println!("  {}", crate::paths::run_dir(&id)?.join(&attachment.path).display());
        }
    }
    let n = meta.id.trim_start_matches('0');
    if message.open {
        println!("\nWhen you're done with it:  otto inbox done {short} {n}   (add --reply \"…\" to tell the run something)");
    } else if let Some(reply) = &meta.reply {
        println!("\nDone — you replied: {reply}");
    } else {
        println!("\nDone.");
    }
    Ok(())
}

fn inbox_done(args: InboxDoneArgs) -> Result<(), OttoError> {
    let outcome = crate::core::message_done(&args.id, args.message.as_deref(), args.reply.as_deref(), false)?;
    let meta = &outcome.done.message;
    let label = crate::paths::label_of(&outcome.id);
    match (&outcome.done.note, outcome.done.already_done) {
        (Some(note), _) => println!(
            "\"{}\" is done; your reply is note {} — {}",
            meta.title,
            note.id,
            outcome.delivery.as_deref().unwrap_or("the next wake reads it")
        ),
        (None, true) => println!("\"{}\" was already done", meta.title),
        (None, false) => println!("\"{}\" is done", meta.title),
    }
    if args.now {
        let state = read_run(&outcome.id)?;
        match crate::core::why_not_wake_for_note(&state, LockLiveness.probe(&outcome.id).is_busy()) {
            Some(why) => println!("not waking {label}: {why}"),
            None => return start_wake(&outcome.id, state.launcher.detach, None, WakeCause::Note),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto pause
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct PauseArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// For this long: `2h`, `3d`
    #[arg(long = "for", value_name = "AGE", conflicts_with = "until")]
    pub for_: Option<String>,
    /// Until then: a time today or tomorrow (`09:00`), a date (`2026-10-19`, that morning at 09:00),
    /// or a full timestamp. Omitted with --for too: until you `otto resume` it
    #[arg(long, value_name = "WHEN")]
    pub until: Option<String>,
    /// Why, recorded in the journal
    #[arg(long)]
    pub reason: Option<String>,
}

/// `otto pause` — hold back a run's scheduled wakes, for a while or until resumed.
pub fn pause(args: PauseArgs) -> Result<(), OttoError> {
    let offset = crate::clock::local_offset();
    let until = match (&args.for_, &args.until) {
        (Some(age), _) => Some(crate::clock::Timestamp::at(crate::clock::now() + parse_duration("--for", age)?)),
        (None, Some(when)) => Some(parse_until(when, offset)?),
        (None, None) => None,
    };
    let outcome = crate::core::pause_run(&args.id, until, args.reason)?;
    let label = crate::paths::label_of(&outcome.id);
    let short = crate::paths::short_id(&outcome.id);
    match outcome.until {
        Some(until) => println!("{label} is paused until {} — `otto resume {short}` to lift it sooner", crate::clock::local_clock(until)),
        None => println!("{label} is paused until you `otto resume {short}`"),
    }
    if outcome.running {
        println!("the wake running now will finish; nothing scheduled starts after it");
    }
    Ok(())
}

/// `--until`: `HH:MM` (the next time the clock reads that), a date (that day at 09:00, local), or
/// a timestamp.
pub fn parse_until(text: &str, offset: time::UtcOffset) -> Result<crate::clock::Timestamp, OttoError> {
    let text = text.trim();
    if let Ok(dt) = crate::clock::parse_iso(text) {
        return Ok(crate::clock::Timestamp::at(dt));
    }
    let now = crate::clock::now().to_offset(offset);
    let hm = time::macros::format_description!("[hour]:[minute]");
    if let Ok(t) = time::Time::parse(text, &hm) {
        let today = now.date().with_time(t).assume_offset(offset);
        let at = if today > now { today } else { today + time::Duration::days(1) };
        return Ok(crate::clock::Timestamp::at(at));
    }
    let day = time::macros::format_description!("[year]-[month]-[day]");
    if let Ok(date) = time::Date::parse(text, &day) {
        return Ok(crate::clock::Timestamp::at(date.with_time(time::macros::time!(9:00)).assume_offset(offset)));
    }
    Err(OttoError::usage(format!(
        "--until takes a time (09:00), a date (2026-10-19) or a timestamp, not {text:?}"
    )))
}

// ---------------------------------------------------------------------------
// otto show
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct ShowArgs {
    /// The run: its number or name (a unique prefix of the name will do). Omitted, the one run waiting on you — or the
    /// only live run, if there is just one
    pub id: Option<String>,
}

/// Everything needed to answer a gate cold, in one screen: where the run stands, what it last
/// did, and the question in full.
pub fn show(args: ShowArgs) -> Result<(), OttoError> {
    let detail = crate::core::run_detail(args.id.as_deref())?;
    let state = &detail.state;
    // `#7 name` leads the screen; the commands below it use the short form `otto ls` shows.
    let short = &detail.short;

    println!("{}  ({:?})", crate::paths::label(&state.id, &detail.name), state.status);
    println!("  now       {}", detail.glance.line);
    println!("  goal      {}", state.goal);
    match &state.done_condition {
        Some(done) => println!("  done when {done}"),
        None if state.policy.perpetual => {
            println!("  done when never — perpetual; retire it with `otto stop {short}`")
        }
        None => println!("  done when (not yet decided — the next wake proposes one and asks)"),
    }
    println!("  wraps     {} {}", detail.wraps_kind, state.wraps.reference.as_deref().unwrap_or(""));
    if !detail.chat_edits.is_empty() {
        println!("  chats edit {}", detail.chat_edits.join(", "));
    }
    println!("  phase     {}", state.phase);
    if let Some(todo) = &detail.todo {
        let c = &todo.counts;
        println!("  todo      {}/{} — {} ({})", c.total - c.left(), c.total, c.summary(), crate::todo::TODO_FILE);
    }
    if let Some(last) = &detail.last_run {
        let mut outcome = crate::exec::truncate(&last.outcome, 100);
        if outcome.len() < last.outcome.len() {
            outcome.push('…');
        }
        println!("  last run  {} — {outcome}", crate::clock::relative(last.at));
    }
    if let Some(wake) = &state.wake {
        println!(
            "  wake      {} — {}{}",
            wake.n,
            if detail.running { "running now" } else { "finished" },
            wake.outcome
                .map(|o| format!(", {}", format!("{o:?}").to_lowercase()))
                .unwrap_or_default()
        );
    }
    if let Some(wait) = &state.wait {
        let limit = match wait.give_up_at {
            Some(at) if at.is_past() => format!("; its limit passed {}", crate::clock::local_clock(at)),
            Some(at) => format!("; gives up {}", crate::clock::local_clock(at)),
            None => String::new(),
        };
        println!("  waiting   for {} since {}{limit}", wait.what, crate::clock::local_clock(wait.since));
    }
    // No dollar figure: nothing measures one without `-p`. Per-wake tokens are journaled, so
    // `otto logs` is where a question about what a wake used gets answered.
    print!("  used      {} wake(s)", state.budget.spent_wakes);
    if state.budget.wakes > 0 {
        print!(" of {}", state.budget.wakes);
    }
    if state.budget.spent_tokens > 0 || state.budget.tokens > 0 {
        print!(", {} tokens", crate::core::humanise(state.budget.spent_tokens));
        if state.budget.tokens > 0 {
            print!(" of {}", crate::core::humanise(state.budget.tokens));
        }
    }
    if state.budget.hours > 0 {
        print!(", {}h budget", state.budget.hours);
    }
    println!();
    if state.incomplete_wakes > 0 {
        println!("  failed    {} wake(s) in a row did not finish", state.incomplete_wakes);
    }
    if !state.status.is_terminal() {
        match state.next_wake_at {
            Some(at) if !detail.running => println!(
                "  next wake {} ({}){}",
                crate::clock::due(at),
                crate::clock::local_clock(at),
                if state.usage_limited() { " — when the usage limit resets" } else { "" }
            ),
            _ if detail.running => println!("  next wake set when this wake finishes"),
            _ if state.gate.is_some() => println!("  next wake after the gate is answered"),
            _ => println!("  next wake nothing scheduled"),
        }
        let p = &state.policy;
        println!("  period    {}", every(p.period_minutes, p.period_at, p.period_days, p.period_hours));
    }
    if detail.usage.wakes > 0 {
        println!("  tokens    {}", detail.usage.summary());
    }
    match &detail.workdir {
        Some(crate::core::WorkdirView::Own { path }) => println!("  workdir   {path} (not the default)"),
        Some(crate::core::WorkdirView::Unset) => {
            println!("  workdir   none — set a default with `otto config workdir <dir>`")
        }
        None => {}
    }
    if !state.status.is_terminal() {
        print_check_summary(&detail);
    }
    if state.is_paused() {
        println!("  paused    {} — `otto resume {short}` to lift it", crate::story::paused_line(state).trim_start_matches("Paused").trim());
    }
    if let Some(claim) = state.done_claim.as_ref().filter(|_| !state.status.is_terminal()) {
        println!("  done?     wake {} says it's finished; the next wake checks that cold before it is", claim.by_wake);
    }
    match &state.last_verdict {
        Some(v) if v.confirmed && state.status == crate::state::Status::Done => println!("  checked   {}", v.reason),
        Some(v) if !v.confirmed && state.done_claim.is_none() && !state.status.is_terminal() => {
            println!("  reopened  said it was finished, but a fresh look found: {}", v.reason)
        }
        _ => {}
    }
    if let Some(status) = &detail.outputs.status {
        let latest = status.output.latest();
        let stale = match (detail.outputs.status_stale, latest.wake) {
            (true, Some(w)) => format!(" — not updated since wake {w}"),
            (true, None) => " — a later wake left it as it was".to_string(),
            (false, _) => String::new(),
        };
        println!("  status    {} — as of {}{stale} · `otto outputs {short} status`", status.output.title, crate::clock::relative(latest.at));
    }
    if let Some(newest) = detail.outputs.outputs.first() {
        let n = detail.outputs.outputs.len();
        println!(
            "  made      {} — newest “{}”, {} · `otto outputs {short}`",
            if n == 1 { "1 thing".to_string() } else { format!("{n} things") },
            newest.output.title,
            crate::clock::relative(newest.latest_at)
        );
    }
    let open: Vec<&crate::core::MessageLine> = detail.messages.iter().filter(|m| m.open).collect();
    if !open.is_empty() {
        println!("\nwaiting in your inbox:");
        for m in open {
            println!("  {:<13} {}   otto inbox read {short} {}", m.meta.kind.label(), m.meta.title, m.meta.id.trim_start_matches('0'));
        }
    }
    if let Some(explanation) = &detail.blocked_explanation {
        println!("\n{explanation}");
    }
    if let Some(todo) = detail.todo.as_ref().filter(|_| detail.todo_left_open) {
        println!("\nmarked done with these still open in its todo — nothing says whether they happened:");
        for item in todo.open_items() {
            println!("  - {item}");
        }
    }
    if !detail.notes.is_empty() {
        println!();
        print_notes(&detail.notes);
    }

    if let Some(gate) = &detail.gate {
        println!("\n─── open gate {} — {} ───\n", gate.id, gate.slug);
        match &gate.text {
            Some(text) => println!("{}", text.trim_end()),
            None => println!("(gate file {} is missing)", gate.file),
        }
        println!("\nAnswer it with:");
        if gate.options.is_empty() {
            println!("  otto answer {short} --choice <option>");
        } else {
            for option in &gate.options {
                let mark = if gate.default.as_deref() == Some(option) { "   # default" } else { "" };
                println!("  otto answer {short} --choice \"{option}\"{mark}");
            }
        }
        println!("  otto answer {short} --text \"…\"");
    } else {
        match &detail.handoff {
            Some(text) => println!("\n─── handoff ───\n{}", text.trim_end()),
            None => println!("\n(no handoff yet)"),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto answer
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct AnswerArgs {
    /// The run: its number or name (a unique prefix of the name will do). Omitted, the one run waiting on you
    pub id: Option<String>,
    /// The option you are choosing, by name — checked against the gate's own options when it
    /// lists any, and rejected (naming the valid ones) if it matches none
    #[arg(long, conflicts_with_all = ["text", "file"])]
    pub choice: Option<String>,
    /// Prose, when the decision needs more than an option name
    #[arg(long, conflicts_with = "file")]
    pub text: Option<String>,
    /// Read the answer from a file
    #[arg(long)]
    pub file: Option<String>,
    /// Record the answer but don't wake the run yet
    #[arg(long = "no-wake")]
    pub no_wake: bool,
}

/// Print the question and, when the gate lists options, a numbered menu; read one line from
/// stdin and resolve it with `resolve_typed`. Only reached on a TTY (see `answer`); otherwise
/// there is nobody to read a menu.
fn interactive_prompt(question: &str, options: &[String], default: Option<&str>) -> Result<String, OttoError> {
    println!("{}\n", question.trim());
    if options.is_empty() {
        print!("your answer: ");
    } else {
        for (i, option) in options.iter().enumerate() {
            let mark = if default == Some(option.as_str()) { "  (default)" } else { "" };
            println!("  {}) {option}{mark}", i + 1);
        }
        match default {
            Some(name) => print!("choose 1-{}, Enter for {name}, or type an answer: ", options.len()),
            None => print!("choose 1-{}, or type an answer: ", options.len()),
        }
    }
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    resolve_typed(line.trim(), options, default)
}

/// What one typed line at the prompt means. A number picks that option, text matching an
/// option's name picks it too (both case-insensitively), an empty line takes the default when the
/// gate names one, and anything else is taken as free text — so someone who wants to write more
/// than an option name still can.
fn resolve_typed(line: &str, options: &[String], default: Option<&str>) -> Result<String, OttoError> {
    if line.is_empty() {
        return match default {
            Some(name) => Ok(name.to_string()),
            None => Err(OttoError::usage("no answer given")),
        };
    }
    if let Ok(n) = line.parse::<usize>() {
        if n >= 1 && n <= options.len() {
            return Ok(options[n - 1].clone());
        }
    }
    if let Some(matched) = options.iter().find(|o| o.eq_ignore_ascii_case(line)) {
        return Ok(matched.clone());
    }
    Ok(line.to_string())
}

/// `stdin().is_terminal()` reflects the *real* process's TTY, which a test binary inherits from
/// whatever shell ran `cargo test` — so under test this is always false, or an interactive
/// terminal makes `answer` block on `interactive_prompt` reading input nothing is typing.
fn stdin_is_terminal() -> bool {
    !cfg!(test) && std::io::stdin().is_terminal()
}

pub fn answer(args: AnswerArgs) -> Result<(), OttoError> {
    let pending = crate::core::pending_gate(args.id.as_deref())?;
    let (id, short) = (&pending.id, &pending.short);
    let options = &pending.options;

    // Resolve the answer once, whichever way it arrived, so there is exactly one reading of it:
    // what gets recorded verbatim and what the wake sees are the same string.
    let answer = match (&args.choice, &args.text, &args.file) {
        (Some(choice), _, _) => crate::core::resolve_choice(choice, options)?,
        (_, Some(text), _) => text.clone(),
        (_, _, Some(path)) => {
            std::fs::read_to_string(path).map_err(|e| OttoError::usage(format!("cannot read {path}: {e}")))?
        }
        (None, None, None) => {
            if stdin_is_terminal() {
                let default = crate::gate::parse_default(&pending.question, options);
                interactive_prompt(&pending.question, options, default.as_deref())?
            } else if options.is_empty() {
                return Err(OttoError::usage(
                    "give the answer: --choice <option>, --text \"…\", or --file <path>".to_string(),
                ));
            } else {
                return Err(OttoError::usage(format!(
                    "give the answer: --choice <option> ({}), --text \"…\", or --file <path>",
                    options.join(", ")
                )));
            }
        }
    };

    crate::core::record_answer(&pending, &answer)?;
    println!("recorded against gate {} ({})", pending.gate_id, pending.slug);

    if args.no_wake {
        println!("not waking it — the next wake is given your answer; `otto wake {short}` when you want it to continue");
        return Ok(());
    }
    if LockLiveness.probe(id).is_busy() {
        println!("a wake is still finishing — waiting for it before continuing the run");
    }
    // The answer is already on disk, and kept for whichever wake starts next, so if a wake is
    // still running after the wait, saying so is better than failing: the wake after it is given it.
    if !crate::core::wait_for_wake_to_finish(id) {
        println!("{}", crate::core::still_running_note(id));
        return Ok(());
    }
    if crate::core::answer_heard(id, &pending.gate_id) {
        println!("the wake that followed the last one has already acted on your answer");
        return Ok(());
    }
    // Hand the answer to the wake as well as recording it: the wake must see the person's own
    // words, not a summary of them.
    match start_wake(id, detach_of(id), Some(answer), WakeCause::GateAnswered) {
        Err(e) if crate::core::lost_to_follow_on(id, &e) => {
            println!("the wake after the last one has started, given your answer — `otto ls` to watch");
            Ok(())
        }
        other => other,
    }
}

// ---------------------------------------------------------------------------
// otto note
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct NoteArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// What to tell it, verbatim. Guidance on how to do the work — not an answer to a gate
    #[arg(conflicts_with = "file")]
    pub text: Option<String>,
    /// Read the note from a file
    #[arg(long)]
    pub file: Option<String>,
    /// Give it to every wake until dropped, not just the next one to complete
    #[arg(long)]
    pub standing: bool,
    /// Wake the run now to read it, rather than waiting for its next wake
    #[arg(long)]
    pub now: bool,
    /// The output the note is about — its key, or key@version — so the run knows which one you mean
    #[arg(long, value_name = "KEY")]
    pub about: Option<String>,
    /// Show the run's standing notes and the ones not yet delivered
    #[arg(long, conflicts_with_all = ["text", "file", "standing", "now", "drop", "about"])]
    pub list: bool,
    /// Withdraw an undelivered note, or retire a standing one, by number
    #[arg(long, value_name = "NOTE", conflicts_with_all = ["text", "file", "standing", "now"])]
    pub drop: Option<String>,
}

pub fn note(args: NoteArgs) -> Result<(), OttoError> {
    if let Some(which) = &args.drop {
        let dropped = crate::core::drop_note(&args.id, which)?;
        let kind = if dropped.standing { "standing note" } else { "note" };
        println!("dropped {kind} {} — no wake will be given it again", dropped.id);
        return Ok(());
    }
    if args.list {
        let detail = crate::core::run_detail(Some(&args.id))?;
        if detail.notes.is_empty() {
            println!("no standing or undelivered notes — `otto logs {} --event note-added` for past ones", detail.short);
        }
        print_notes(&detail.notes);
        return Ok(());
    }
    let text = match (&args.text, &args.file) {
        (Some(text), _) => text.clone(),
        (_, Some(path)) => std::fs::read_to_string(path).map_err(|e| OttoError::usage(format!("cannot read {path}: {e}")))?,
        (None, None) => return Err(OttoError::usage("give the note: `otto note <run> \"…\"`, or --file <path>")),
    };
    let (text, origin) = crate::core::note_about_origin(&args.id, args.about.as_deref(), &text)?;
    let outcome = crate::core::add_note(&args.id, &text, args.standing, origin)?;
    println!("note {} recorded — {}", outcome.note.id, outcome.delivery);
    if !args.now {
        return Ok(());
    }
    let state = read_run(&outcome.id)?;
    match crate::core::why_not_wake_for_note(&state, LockLiveness.probe(&outcome.id).is_busy()) {
        Some(why) => {
            println!("not waking it: {why}");
            Ok(())
        }
        None => start_wake(&outcome.id, state.launcher.detach, None, WakeCause::Note),
    }
}

/// The notes section `otto show` and `otto note --list` share.
fn print_notes(notes: &[crate::core::NoteView]) {
    for (i, note) in notes.iter().enumerate() {
        if i > 0 {
            println!();
        }
        let kind = if note.standing {
            "standing".to_string()
        } else {
            match note.given_to_wake {
                Some(n) => format!("given to wake {n}, not yet delivered"),
                None => "not yet read".to_string(),
            }
        };
        let about = note.about.as_ref().map(|a| format!(" · about {a}")).unwrap_or_default();
        println!("── note {} · {kind} · added {}{about} ──", note.id, crate::clock::relative(note.added_at));
        println!("{}", note.text.trim_end());
    }
}

// ---------------------------------------------------------------------------
// otto check
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct CheckArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// A script poke runs directly, no model involved, whenever the run's period comes due:
    /// exit 0 = nothing new (no wake is spent; it sleeps another period), 1 = changed (a wake),
    /// anything else = a wake too. It starts with a #! line, and runs under launchd's PATH — use
    /// absolute paths for anything outside /usr/bin and Homebrew
    #[arg(long, value_name = "FILE")]
    pub script: Option<String>,
    /// The safety net: wake anyway after this many "nothing new" results in a row, in case the
    /// script is wrong without failing. 0 turns it off
    #[arg(long = "wake-after", requires = "script", value_name = "N", default_value_t = crate::state::DEFAULT_CHECK_WAKE_AFTER)]
    pub wake_after: u32,
    /// Remove the run's check script; every wake is a full one again
    #[arg(long, conflicts_with = "script")]
    pub off: bool,
}

pub fn check(args: CheckArgs) -> Result<(), OttoError> {
    if args.off {
        let script = crate::core::clear_check(&args.id)?;
        println!("removed the check script ({script} is left on disk) — every wake is a full one again");
        return Ok(());
    }
    let Some(path) = &args.script else {
        let detail = crate::core::run_detail(Some(&args.id))?;
        print_check_summary(&detail);
        if let Some(text) = detail.check.as_ref().and_then(|c| c.text.as_ref()) {
            println!("\n{}", text.trim_end());
        }
        return Ok(());
    };
    let script = std::fs::read_to_string(path).map_err(|e| OttoError::usage(format!("cannot read {path}: {e}")))?;
    let outcome = crate::core::set_check(&args.id, &script, args.wake_after)?;
    let period = crate::clock::format_minutes(outcome.period_minutes);
    println!("check set: every {period}, poke runs {} before waking the run", outcome.check.script);
    match outcome.check.wake_after {
        0 => println!("no safety net: only a change or an error wakes it"),
        n => println!("safety net: after {n} \"nothing new\" results in a row it wakes anyway"),
    }
    // Once now, so a broken script shows here rather than when the run is next due.
    let tried = crate::core::try_check(&outcome.id)?;
    let said = tried.note.as_deref().map(|n| format!(" — {n}")).unwrap_or_default();
    match tried.result {
        CheckResult::NoChange => println!("tried it now: exit 0, nothing new{said}"),
        CheckResult::Changed => println!("tried it now: exit 1, changed{said} (not acted on — the run wakes when it is due)"),
        CheckResult::Error => println!(
            "tried it now: it FAILED (exit {}{}){said} — poke would wake the run every time; fix the script",
            tried.code,
            if tried.timed_out { ", timed out" } else { "" }
        ),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto rename / otto renumber
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct RenameArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Its new name — letters, digits and hyphens, not just a number, and not another run's
    pub name: String,
}

pub fn rename(args: RenameArgs) -> Result<(), OttoError> {
    let renamed = crate::core::rename_run(&args.id, &args.name)?;
    if renamed.from == renamed.to {
        println!("{} is already called that", crate::paths::label(&renamed.id, &renamed.to));
    } else {
        println!("{} (was {})", crate::paths::label(&renamed.id, &renamed.to), renamed.from);
    }
    Ok(())
}

pub fn renumber() -> Result<(), OttoError> {
    let report = crate::core::renumber_runs()?;
    if report.renumbered.is_empty() && report.skipped.is_empty() {
        println!("every run already has a number");
    }
    for run in &report.renumbered {
        println!("{} → {}", run.from, crate::paths::label(&run.id, &run.name));
    }
    for (id, why) in &report.skipped {
        println!("skipped {id}: {why} — run `otto renumber` again once it is idle");
    }
    if !report.renumbered.is_empty() {
        println!("\nthe old ids still work; `otto rename <number> <name>` to pick better names");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// otto period
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct PeriodArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// How often it wakes when a wake doesn't ask for something else: `30m`, `4h`, `1d`. Measured
    /// from the start of one wake to the start of the next. Omit it, --at and --on, to see the current period
    #[arg(value_name = "DURATION")]
    pub period: Option<String>,
    /// With a period of whole days, the local time its wakes are due: `3:00`, `22:30`, `3am` — for
    /// heavy work you want done while you aren't using the machine
    #[arg(long, value_name = "TIME")]
    pub at: Option<String>,
    /// Drop the time of day: it wakes whenever the period comes round
    #[arg(long, conflicts_with = "at")]
    pub any_time: bool,
    /// With a period of a day or less, the days of the week it wakes on, on your clock: `mon-fri`,
    /// `mon,wed,fri`, `weekends`. A wake due on any other day waits for the next of these
    #[arg(long, value_name = "DAYS")]
    pub on: Option<String>,
    /// Drop the days of the week: it wakes every day
    #[arg(long, conflicts_with = "on")]
    pub any_day: bool,
    /// With a period shorter than a day, the hours of the day it wakes in, on your clock: `9-18`,
    /// `8:30-17:30`, `9am-6pm`. A wake due outside them waits for the next opening
    #[arg(long, value_name = "FROM-TO")]
    pub hours: Option<String>,
    /// Drop the hours: it wakes round the clock
    #[arg(long, conflicts_with = "hours")]
    pub any_hour: bool,
}

/// `every 1d at 03:00 on mon-fri`, or `every 4h`: how often a run wakes, as `otto show` and
/// `otto period` say it.
pub(crate) fn every(minutes: u64, at: Option<crate::clock::TimeOfDay>, days: Option<crate::clock::Weekdays>, hours: Option<crate::clock::Hours>) -> String {
    let mut every = format!("every {}", crate::clock::format_minutes(minutes));
    if let Some(at) = at {
        every += &format!(" at {at}");
    }
    if let Some(days) = days {
        every += &format!(" on {days}");
    }
    if let Some(hours) = hours {
        every += &format!(" from {} to {}", hours.from, hours.to);
    }
    every
}

pub fn period(args: PeriodArgs) -> Result<(), OttoError> {
    let at = match (&args.at, args.any_time) {
        (Some(text), _) => crate::core::PeriodAt::Set(crate::clock::TimeOfDay::parse(text).ok_or_else(|| {
            OttoError::usage(format!("--at takes a time of day like 3:00, 22:30 or 3am, not \"{text}\""))
        })?),
        (None, true) => crate::core::PeriodAt::Clear,
        (None, false) => crate::core::PeriodAt::Keep,
    };
    let days = match (&args.on, args.any_day) {
        (Some(text), _) => crate::core::PeriodDays::Set(crate::clock::Weekdays::parse(text).ok_or_else(|| {
            OttoError::usage(format!("--on takes days of the week like mon-fri, mon,wed,fri or weekends, not \"{text}\""))
        })?),
        (None, true) => crate::core::PeriodDays::Clear,
        (None, false) => crate::core::PeriodDays::Keep,
    };
    let hours = match (&args.hours, args.any_hour) {
        (Some(text), _) => crate::core::PeriodHours::Set(crate::clock::Hours::parse(text).ok_or_else(|| {
            OttoError::usage(format!("--hours takes hours of the day, from before to, like 9-18, 8:30-17:30 or 9am-6pm, not \"{text}\""))
        })?),
        (None, true) => crate::core::PeriodHours::Clear,
        (None, false) => crate::core::PeriodHours::Keep,
    };
    if args.period.is_none()
        && at == crate::core::PeriodAt::Keep
        && days == crate::core::PeriodDays::Keep
        && hours == crate::core::PeriodHours::Keep
    {
        let state = crate::state::read_run(&args.id)?;
        let p = &state.policy;
        println!("{} wakes {}", state.label(), every(p.period_minutes, p.period_at, p.period_days, p.period_hours));
        return Ok(());
    }
    let minutes = match &args.period {
        Some(text) => {
            let minutes = parse_duration("the period", text)?.whole_minutes();
            if minutes < 1 {
                return Err(OttoError::usage("the period must be at least 1m"));
            }
            Some(minutes as u64)
        }
        None => None,
    };
    let outcome = crate::core::set_schedule(&args.id, minutes, at, days, hours)?;
    println!(
        "{} now wakes {} (was {})",
        crate::paths::label_of(&outcome.id),
        every(outcome.period_minutes, outcome.period_at, outcome.period_days, outcome.period_hours),
        every(outcome.previous_minutes, outcome.previous_at, outcome.previous_days, outcome.previous_hours)
    );
    if let (Some(was), None, crate::core::PeriodAt::Keep) = (outcome.previous_at, outcome.period_at, at) {
        println!("it no longer waits for {was} — a time of day needs a period of whole days");
    }
    if let (Some(was), None, crate::core::PeriodDays::Keep) = (outcome.previous_days, outcome.period_days, days) {
        println!("it no longer keeps to {was} — days of the week need a period of a day or less");
    }
    if let (Some(was), None, crate::core::PeriodHours::Keep) = (outcome.previous_hours, outcome.period_hours, hours) {
        println!("it no longer keeps to {was} — hours of the day need a period shorter than a day");
    }
    match (outcome.rescheduled, outcome.next_wake_at) {
        (true, Some(at)) if at.is_past() => println!("its period has already passed — the next poke wakes it"),
        (true, Some(at)) => println!("the next wake moved to {} ({})", crate::clock::due(at), crate::clock::local_clock(at)),
        (false, Some(at)) => println!(
            "the next wake stays {} ({}) — a wake armed that timer itself; the new period starts after it",
            crate::clock::due(at),
            crate::clock::local_clock(at)
        ),
        _ => println!("it applies from the end of the next wake"),
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct PolicyArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// What to set, as at `otto run --policy`: maxWakeMinutes=240, maxIncompleteWakes=5. Omit it to
    /// see the run's policy. The period is `otto period`'s
    #[arg(value_name = "KEY=VALUE")]
    pub set: Vec<String>,
}

pub fn policy(args: PolicyArgs) -> Result<(), OttoError> {
    if args.set.is_empty() {
        let state = crate::state::read_run(&args.id)?;
        println!("{}", state.label());
        if let serde_json::Value::Object(map) = serde_json::to_value(&state.policy)? {
            for (key, value) in map {
                println!("  {key}={value}");
            }
        }
        return Ok(());
    }
    let outcome = crate::core::set_policy(&args.id, &args.set)?;
    let label = crate::paths::label_of(&outcome.id);
    for (key, value) in &outcome.set {
        match outcome.previous.get(key) {
            Some(was) if !was.is_null() => println!("{label} {key}={value} (was {was})"),
            _ => println!("{label} {key}={value}"),
        }
    }
    if outcome.wake_running {
        println!("the wake running now keeps the limits it started with; this applies from the next one");
    }
    Ok(())
}

fn parse_duration(flag: &str, text: &str) -> Result<time::Duration, OttoError> {
    crate::clock::parse_age(text)
        .ok_or_else(|| OttoError::usage(format!("{flag} takes a duration like 15m, 1h or 1d, not \"{text}\"")))
}

/// The check line `otto show` and `otto check` share. With no check it says so, and what that is
/// costing: every wake a full model session, when a script could answer most of them.
fn print_check_summary(detail: &crate::core::RunDetail) {
    let cost = detail.wake_cost.as_ref().map(|c| {
        format!(
            "~{} turns, {} cache-creation tokens a wake over the last {}",
            c.avg_turns,
            crate::core::humanise(c.avg_cache_creation),
            c.wakes
        )
    });
    let Some(check) = &detail.check else {
        println!(
            "  check     none — every wake is a full model session{}",
            cost.map(|c| format!(" ({c})")).unwrap_or_default()
        );
        println!(
            "            a script poke runs before each wake, spending one only when something changed:\n            \
             `otto check {0} --script <file>`",
            detail.short
        );
        return;
    };
    let last = match (check.last_result, check.last_at) {
        (Some(result), Some(at)) => {
            let what = match result {
                CheckResult::NoChange => "no change",
                CheckResult::Changed => "changed",
                CheckResult::Error => "errored",
            };
            let said = check.last_note.as_deref().map(|n| format!(" — {n}")).unwrap_or_default();
            let when = match crate::clock::relative(at) {
                now if now == "now" => "just now".to_string(),
                ago => ago,
            };
            format!("{what} {when}{said}")
        }
        (Some(CheckResult::NoChange), None) => "no change".to_string(),
        (Some(CheckResult::Changed), None) => "changed".to_string(),
        (Some(CheckResult::Error), None) => "errored".to_string(),
        (None, _) => "not run yet".to_string(),
    };
    println!(
        "  check     {} before each wake{} — last: {last}",
        check.script,
        match (check.pinned, check.set_by_wake) {
            (true, false) => ", set by you",
            (true, true) => ", set by the run (`otto check --script` to replace it with your own)",
            (false, _) => ", set by a wake for this sleep",
        },
    );
    println!(
        "            {} check(s) found nothing, each a wake not spent{}",
        check.no_change_total,
        cost.map(|c| format!(" ({c})")).unwrap_or_default()
    );
    match check.wake_after {
        0 => println!("            no safety net"),
        n => println!(
            "            safety net: wakes anyway after {n} in a row ({} so far)",
            check.consecutive_no_change
        ),
    }
}

// ---------------------------------------------------------------------------
// otto logs
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct LogsArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Trailing lines to show, like `tail -n` [default: 40, or everything with --since]
    #[arg(long, short = 'n')]
    pub lines: Option<usize>,
    /// Only lines from this long ago (`45m`, `2h`, `3d`) or since a date/time (`2026-09-15`,
    /// `2026-09-15T07:00Z`)
    #[arg(long, value_name = "AGE|WHEN")]
    pub since: Option<String>,
    /// Only these events, comma-separated (`gate-opened,gate-closed`)
    #[arg(long, value_name = "NAMES", value_delimiter = ',')]
    pub event: Vec<String>,
    /// Only the turning points: gates, status and phase changes, budgets, wakes that failed
    #[arg(long)]
    pub decisions: bool,
    /// Keep printing as the run writes more, like `tail -f`
    #[arg(long, short)]
    pub follow: bool,
}

pub fn logs(args: LogsArgs) -> Result<(), OttoError> {
    // First, before anything could start a thread: see `clock::local_offset`.
    let offset = crate::clock::local_offset();
    let query = LogQuery { lines: args.lines, since: args.since, events: args.event, decisions: args.decisions };
    let mut page = crate::core::read_logs(&args.id, &query, offset)?;
    println!("{}", page.header);
    for line in &page.lines {
        println!("{}", line.text);
    }
    if !args.follow {
        return Ok(());
    }
    // Poll rather than notify: a journal is append-only and a run writes to it a few times a
    // minute at most, so this costs nothing and needs no platform-specific watching.
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        for line in page.cursor.poll() {
            println!("{}", line.text);
        }
    }
}

// ---------------------------------------------------------------------------
// otto stop / resume / attach
// ---------------------------------------------------------------------------

#[derive(clap::Args, Debug)]
pub struct StopArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Why, recorded in the journal
    #[arg(long)]
    pub reason: Option<String>,
    /// The run ended because it could not do its job, rather than simply no longer being wanted
    #[arg(long)]
    pub failed: bool,
}

pub fn stop(args: StopArgs) -> Result<(), OttoError> {
    let mut exec = crate::exec::RealExec;
    stop_with(args, &mut exec)
}

/// The body, with the killer's `Exec` injected so the kill path is testable without shelling out.
fn stop_with(args: StopArgs, exec: &mut dyn crate::exec::Exec) -> Result<(), OttoError> {
    let outcome = crate::core::stop_run(&args.id, args.reason, args.failed, exec)?;
    if outcome.killed_wake {
        println!("killed the live wake for {}", crate::paths::label_of(&outcome.id));
    }
    println!("{} is {:?} — {}", crate::paths::label_of(&outcome.id), outcome.status, outcome.reason);
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct DeleteArgs {
    /// The runs: each its number or name (a unique prefix of the name will do)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// Their data in $OTTO_HOME — the journal, questions and answers, notes, messages, outputs:
    /// kept in archive/ until `otto cleanup`, or deleted now. Asked when not given; kept with --yes
    #[arg(long, value_enum)]
    pub data: Option<DataChoice>,
    /// Don't ask first. With no terminal there is nobody to ask, so it is needed there
    #[arg(long, short)]
    pub yes: bool,
}

pub fn delete(args: DeleteArgs) -> Result<(), OttoError> {
    let mut exec = crate::exec::RealExec;
    delete_with(args, &mut exec)
}

/// Every id is resolved before anything is deleted, so a typo in the third deletes none of them.
fn delete_with(args: DeleteArgs, exec: &mut dyn crate::exec::Exec) -> Result<(), OttoError> {
    let mut ids: Vec<String> = Vec::new();
    for input in &args.ids {
        let id = crate::paths::resolve_run_id(input)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut data = args.data;
    if !args.yes {
        if !stdin_is_terminal() {
            return Err(OttoError::usage(
                "otto delete asks before it deletes, and there is no terminal to ask on — pass --yes",
            ));
        }
        for id in &ids {
            println!("{}", deleting_line(id));
        }
        let (them, they, their) = if ids.len() == 1 { ("it", "It's", "Its") } else { ("them", "They're", "Their") };
        println!(
            "\nDelete {them}? {they} stopped first if still going, and gone from otto for good. Working \
             directories, and anything done in them, stay as they are."
        );
        if !matches!(read_answer("[y/N] ")?.as_str(), "y" | "yes") {
            println!("nothing deleted");
            return Ok(());
        }
        if data.is_none() {
            let bytes: u64 = ids.iter().filter_map(|id| crate::paths::run_dir(id).ok()).map(|d| crate::apps::changes::cleanup::walk(&d).0).sum();
            println!(
                "\n{their} data ({}) — the journal, questions and answers, notes, messages, outputs — can be kept in \
                 {} until `otto cleanup`, or deleted now, for good.",
                crate::apps::changes::cleanup::size(bytes),
                crate::paths::otto_home().join("archive").display()
            );
            let delete = matches!(read_answer("[K]eep it / [d]elete it: ")?.as_str(), "d" | "delete");
            data = Some(if delete { DataChoice::Delete } else { DataChoice::Keep });
        }
    }
    let data = data.unwrap_or_default();
    for id in &ids {
        let deleted = crate::core::delete_run(id, data, exec)?;
        if deleted.killed_wake {
            println!("killed the live wake for {}", deleted.label);
        }
        match &deleted.kept {
            Some(kept) => println!(
                "deleted {} (it was {}) — its data is in {} until `otto cleanup`",
                deleted.label,
                deleted.was,
                crate::paths::otto_home().join(kept).display()
            ),
            None => println!("deleted {} and its data (it was {})", deleted.label, deleted.was),
        }
    }
    Ok(())
}

/// One line from the terminal, trimmed and lowercased.
fn read_answer(prompt: &str) -> Result<String, OttoError> {
    print!("{prompt}");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_lowercase())
}

/// One run as the delete prompt shows it: enough to be sure it is the right one.
fn deleting_line(id: &str) -> String {
    let Ok(state) = crate::state::read_run(id) else {
        return format!("  {} — its run.json can't be read", crate::paths::label_of(id));
    };
    let wakes = state.wake.as_ref().map_or(0, |w| w.n);
    let mut line = format!(
        "  {} — {}, {wakes} wake{}: {}",
        state.label(),
        crate::state::commands::status_str(state.status),
        if wakes == 1 { "" } else { "s" },
        state.goal
    );
    if LockLiveness.probe(id).is_busy() {
        line.push_str("\n    a wake is running now — it will be killed");
    }
    line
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

#[derive(clap::Args, Debug)]
pub struct ResumeArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Why, recorded in the journal
    #[arg(long)]
    pub reason: Option<String>,
    /// Put it back on its schedule without waking it now
    #[arg(long)]
    pub no_wake: bool,
}

/// Undo `otto stop`. The wake goes wherever the run's wakes go — `otto attach` to watch it.
pub fn resume(args: ResumeArgs) -> Result<(), OttoError> {
    let outcome = crate::core::resume_run(&args.id, args.reason, args.no_wake)?;
    println!("{} is {:?} — {}", crate::paths::label_of(&outcome.id), outcome.status, outcome.reason);
    match (&outcome.wake, &outcome.note) {
        (Some(wake), _) => println!("{}", wake.note.as_deref().unwrap_or("wake started")),
        (None, Some(note)) => println!("{note}"),
        (None, None) => {}
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct AttachArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
}

/// `otto attach` — follow what the running wake is saying and doing, from its transcript, until
/// it ends. The wake's tmux pane shows nothing (its output goes to a pipe), so this is the view
/// that actually shows the work; the pane is the fallback only when the transcript can't be read.
pub fn attach(args: AttachArgs) -> Result<(), OttoError> {
    use crate::wake::transcript::ActivityKind;
    let id = crate::paths::resolve_run_id(&args.id)?;
    let Some(first) = crate::core::live_activity(&id) else {
        // No readable transcript: a sandbox hiding ~/.claude, or no wake at all — tmux says which.
        return crate::detach::attach(&id);
    };
    let short = crate::paths::short_id(&id);
    println!("following {short}'s wake — Ctrl-C to stop watching (the wake carries on)\n");
    let offset = crate::clock::local_offset();
    let time = time::macros::format_description!("[hour]:[minute]:[second]");
    let mut shown = 0;
    let mut activity = first;
    loop {
        for entry in &activity[shown.min(activity.len())..] {
            let at = entry
                .at
                .as_deref()
                .and_then(|t| crate::clock::parse_iso(t).ok())
                .and_then(|t| t.to_offset(offset).format(&time).ok())
                .unwrap_or_else(|| "        ".to_string());
            let mark = match entry.kind {
                ActivityKind::Said => "●",
                ActivityKind::Tool => "▸",
                ActivityKind::Result => " ",
                ActivityKind::Error => "✗",
            };
            let mut lines = entry.text.lines();
            println!("{at} {mark} {}", lines.next().unwrap_or_default());
            for more in lines {
                println!("           {more}");
            }
        }
        shown = activity.len();
        std::io::stdout().flush().ok();
        std::thread::sleep(std::time::Duration::from_secs(1));
        match crate::core::live_activity(&id) {
            Some(next) => activity = next,
            None => {
                println!("\nthe wake has ended — `otto show {short}` for where it stands");
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::test_support::TempHome;
    use crate::state::commands::{open_gate, test_init, OpenGateArgs};
    use crate::state::transaction;

    fn a_wake_s_report(harness: &str, modules: Option<Vec<String>>) -> crate::apps::feedback::Report {
        serde_json::from_value(serde_json::json!({
            "id": 5, "at": "2026-11-29T10:00:00Z", "source": "wake", "status": "open", "run": "3", "wake": 2,
            "wraps": "goal-only", "harness": harness, "text": "nothing told me how to publish", "modules": modules,
        }))
        .unwrap()
    }

    /// Plan v3 item 3.4: a report stamped with this harness's id isn't "older", whatever modules its
    /// wake had; one stamped with another is; and the modules a wake had are shown.
    #[test]
    fn a_report_reads_against_the_module_set_and_shows_the_modules_its_wake_had() {
        let _h = TempHome::new();
        let auto = render_report(&a_wake_s_report(&crate::wake::prompt::harness_id(), Some(vec!["todo".into()])));
        assert!(!auto.contains("an older harness"), "{auto}");
        assert!(auto.contains("modules the wake was given: todo"), "{auto}");
        let core = render_report(&a_wake_s_report(&crate::wake::prompt::harness_id(), Some(vec![])));
        assert!(core.contains("modules the wake was given: none (the core only)"), "{core}");
        let old = render_report(&a_wake_s_report("0123456789abcdef", None));
        assert!(old.contains("an older harness"), "{old}");
        assert!(!old.contains("modules"), "no modules recorded, none shown: {old}");
    }

    fn gate_open(id: &str, slug: &str) {
        open_gate(OpenGateArgs {
            id: id.to_string(),
            slug: slug.to_string(),
            question: Some("Approve the plan?\n\n- Approve\n- Revise".to_string()),
            question_file: None,
            stdin: false,
            expires_at: None,
            expires_in: None,
            about: None,
        })
        .unwrap();
    }

    fn wake_args(id: &str) -> crate::wake::WakeArgs {
        crate::wake::WakeArgs {
            id: id.to_string(),
            answer: None,
            dry_run: false,
            watch: false,
            detach: None,
            foreground: false,
            cause: None,
        }
    }

    /// The point of the change: every way of starting a wake agrees on where it goes, so a bare
    /// `otto wake` lands wherever `otto run` and `otto answer` would have put it.
    #[test]
    fn a_bare_wake_goes_where_the_run_asks() {
        let _h = TempHome::new();
        test_init("w-dest", "a goal").unwrap();
        let mut state = read_run("w-dest").unwrap();

        state.launcher.detach = Detach::Tmux;
        assert_eq!(wake_destination(&wake_args("w-dest"), &state), Detach::Tmux);
        state.launcher.detach = Detach::None;
        assert_eq!(wake_destination(&wake_args("w-dest"), &state), Detach::None);
    }

    #[test]
    fn an_explicit_detach_beats_the_runs_preference() {
        let _h = TempHome::new();
        test_init("w-over", "a goal").unwrap();
        let mut state = read_run("w-over").unwrap();
        state.launcher.detach = Detach::None;

        let mut args = wake_args("w-over");
        args.detach = Some(Detach::Tmux);
        assert_eq!(wake_destination(&args, &state), Detach::Tmux);

        state.launcher.detach = Detach::Tmux;
        args.detach = Some(Detach::None);
        assert_eq!(wake_destination(&args, &state), Detach::None);
    }

    /// Each of these would otherwise print something a person needs into a tmux session that exits
    /// before they can attach — or, for `--foreground`, spawn a container inside a container.
    #[test]
    fn anything_that_must_be_seen_stays_in_this_process() {
        let _h = TempHome::new();
        test_init("w-here", "a goal").unwrap();
        let mut state = read_run("w-here").unwrap();
        state.launcher.detach = Detach::Tmux;

        for (what, mutate) in [
            ("--watch", (|a: &mut crate::wake::WakeArgs| a.watch = true) as fn(&mut crate::wake::WakeArgs)),
            ("--dry-run", |a| a.dry_run = true),
            ("--foreground", |a| a.foreground = true),
        ] {
            let mut args = wake_args("w-here");
            mutate(&mut args);
            assert_eq!(wake_destination(&args, &state), Detach::None, "{what} must run here");
        }

        // A finished run explains itself instead of waking, and that explanation is for the person
        // who just typed the command.
        state.status = Status::Done;
        assert_eq!(wake_destination(&wake_args("w-here"), &state), Detach::None);
    }

    #[test]
    fn answering_records_the_choice_verbatim_and_clears_the_gate() {
        let _h = TempHome::new();
        test_init("h-answer", "a goal").unwrap();
        gate_open("h-answer", "plan-review");
        answer(AnswerArgs {
            id: Some("h-answer".into()),
            choice: Some("Approve".into()),
            text: None,
            file: None,
            no_wake: true,
        })
        .unwrap();
        let state = read_run("h-answer").unwrap();
        assert!(state.gate.is_none(), "an answered gate must be closed");
        let journal = std::fs::read_to_string(crate::paths::run_dir("h-answer").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("gate-closed"));
        assert!(journal.contains("Approve"));
        let gate_file =
            std::fs::read_to_string(crate::paths::run_dir("h-answer").unwrap().join("gates/001-plan-review.md")).unwrap();
        assert!(gate_file.contains("Approve"), "the gate file keeps the answer verbatim");
    }

    /// The whole point of parsing a gate's options: a typo should not burn a wake before anyone
    /// finds out it was not what was meant.
    #[test]
    fn a_choice_that_matches_no_option_is_rejected_naming_the_real_ones() {
        let _h = TempHome::new();
        test_init("h-typo", "a goal").unwrap();
        gate_open("h-typo", "plan-review");
        let err = answer(AnswerArgs {
            id: Some("h-typo".into()),
            choice: Some("aprove".into()),
            text: None,
            file: None,
            no_wake: true,
        })
        .expect_err("must refuse");
        assert_eq!(err.code, 1);
        assert!(err.to_string().contains("Approve"), "got: {err}");
        assert!(err.to_string().contains("Revise"), "got: {err}");
        // The gate must survive a rejected choice, same as a malformed answer.
        assert!(read_run("h-typo").unwrap().gate.is_some());
    }

    /// `--choice approve` should work even though the gate names it `Approve` — and the journal
    /// should show the gate's own casing, not whatever a person typed.
    #[test]
    fn a_choice_matches_case_insensitively_and_records_the_gates_own_casing() {
        let _h = TempHome::new();
        test_init("h-case", "a goal").unwrap();
        gate_open("h-case", "plan-review");
        answer(AnswerArgs {
            id: Some("h-case".into()),
            choice: Some("approve".into()),
            text: None,
            file: None,
            no_wake: true,
        })
        .unwrap();
        let gate_file =
            std::fs::read_to_string(crate::paths::run_dir("h-case").unwrap().join("gates/001-plan-review.md")).unwrap();
        assert!(gate_file.contains("(verbatim)\n\nApprove"), "got: {gate_file}");
    }

    /// A gate whose question is free prose with no parseable option list must still accept any
    /// choice — most gates, from an arbitrary wrapped skill, look like this.
    #[test]
    fn a_gate_with_no_parseable_options_accepts_any_choice() {
        let _h = TempHome::new();
        test_init("h-prose", "a goal").unwrap();
        crate::state::ops::open_gate("h-prose", "review", "Does this look right? Say yes or no.", None).unwrap();
        answer(AnswerArgs {
            id: Some("h-prose".into()),
            choice: Some("yes".into()),
            text: None,
            file: None,
            no_wake: true,
        })
        .unwrap();
        assert!(read_run("h-prose").unwrap().gate.is_none());
    }

    /// Improvement 1's concrete failure mode: a short id must resolve to the *real* run before
    /// anything that names a tmux session directly from the string it's given (never through
    /// `paths::run_dir`) gets to see it — otherwise it goes looking for a session that was never
    /// named that.
    #[test]
    fn stopping_a_run_by_a_short_prefix_kills_the_real_sessions_name() {
        let _h = TempHome::new();
        test_init("2026-09-11-verify-1789130664", "a goal").unwrap();
        let mut exec = crate::exec::fake::FakeExec::new();
        exec.queue(crate::exec::Output { code: 1, ..Default::default() }); // has-session: no
        stop_with(StopArgs { id: "verify".into(), reason: None, failed: false }, &mut exec).unwrap();
        assert_eq!(read_run("2026-09-11-verify-1789130664").unwrap().status, Status::Stopped);
        let calls: Vec<String> = exec.calls.borrow().iter().map(|c| c.join(" ")).collect();
        assert!(
            calls.iter().any(|c| c.contains("otto-2026-09-11-verify-1789130664")),
            "must probe the real session name, not one named after the prefix: {calls:?}"
        );
    }

    #[test]
    fn a_delete_with_nobody_to_ask_needs_yes_and_one_bad_id_deletes_nothing() {
        let _h = TempHome::new();
        test_init("2026-10-19-keep", "a goal").unwrap();
        let mut exec = crate::exec::fake::FakeExec::new();
        let err = delete_with(DeleteArgs { ids: vec!["keep".into()], data: None, yes: false }, &mut exec).expect_err("nobody to ask");
        assert_eq!(err.code, 1);
        assert!(err.message.contains("--yes"), "got: {}", err.message);
        let err = delete_with(DeleteArgs { ids: vec!["keep".into(), "nothing-like-it".into()], data: None, yes: true }, &mut exec)
            .expect_err("no such run");
        assert_eq!(err.code, 3);
        assert!(read_run("2026-10-19-keep").is_ok(), "nothing is deleted until every id is known");

        delete_with(DeleteArgs { ids: vec!["keep".into(), "2026-10-19-keep".into()], data: None, yes: true }, &mut exec).unwrap();
        assert!(read_run("2026-10-19-keep").is_err());
        assert!(crate::paths::otto_home().join("archive/2026-10-19-keep").is_dir(), "--yes alone keeps the data");
    }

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

    #[test]
    fn answering_with_no_gate_open_is_refused() {
        let _h = TempHome::new();
        test_init("h-nogate", "a goal").unwrap();
        let err = answer(AnswerArgs {
            id: Some("h-nogate".into()),
            choice: Some("Approve".into()),
            text: None,
            file: None,
            no_wake: true,
        })
        .expect_err("must refuse");
        assert_eq!(err.code, 2);
        assert!(err.to_string().contains("no gate open"));
    }

    /// The bug this fixes: answering a question a stopped run still had open flipped it back to
    /// `running` and started a wake, with nothing in the journal to say it had come back. The
    /// wake found run.json saying running and the journal saying stopped, and had to guess which
    /// to believe. `otto resume` is the way back, and it leaves the question open to answer.
    #[test]
    fn answering_a_stopped_run_is_refused_until_it_is_resumed() {
        let _h = TempHome::new();
        test_init("h-stopped-gate", "a goal").unwrap();
        gate_open("h-stopped-gate", "review");
        stop(StopArgs { id: "h-stopped-gate".into(), reason: Some("finished with it".into()), failed: false }).unwrap();
        let answer_it = || {
            answer(AnswerArgs {
                id: Some("h-stopped-gate".into()),
                choice: Some("Approve".into()),
                text: None,
                file: None,
                no_wake: true,
            })
        };

        let err = answer_it().expect_err("a stopped run's question is not answerable");
        assert_eq!(err.code, 2);
        assert!(err.to_string().contains("otto resume"), "says the way back: {err}");
        let state = read_run("h-stopped-gate").unwrap();
        assert_eq!(state.status, Status::Stopped, "still stopped");
        assert!(state.gate.is_some(), "the question is kept for when it is resumed");
        let journal = std::fs::read_to_string(crate::paths::run_dir("h-stopped-gate").unwrap().join("journal.jsonl")).unwrap();
        assert!(!journal.contains("\"gate-closed\""), "nothing was answered");
        assert!(crate::core::run_detail(Some("h-stopped-gate")).unwrap().gate.is_none(), "nor offered to answer");

        resume(ResumeArgs { id: "h-stopped-gate".into(), reason: None, no_wake: true }).unwrap();
        assert_eq!(read_run("h-stopped-gate").unwrap().status, Status::AwaitingHuman);
        answer_it().unwrap();
        assert_eq!(read_run("h-stopped-gate").unwrap().status, Status::Running);
    }

    #[test]
    fn answering_with_nothing_to_say_is_a_usage_error() {
        let _h = TempHome::new();
        test_init("h-empty", "a goal").unwrap();
        gate_open("h-empty", "review");
        let err = answer(AnswerArgs {
            id: Some("h-empty".into()),
            choice: None,
            text: None,
            file: None,
            no_wake: true,
        })
        .expect_err("must refuse");
        assert_eq!(err.code, 1);
        // The gate must survive a malformed answer, or the question is lost.
        assert!(read_run("h-empty").unwrap().gate.is_some());
    }

    /// Regression: `--detach` used to be handed to the first wake and never stored, so the
    /// second wake — from `otto answer` or from poke — silently fell back to the foreground.
    #[test]
    fn the_detach_preference_survives_the_first_wake() {
        let _h = TempHome::new();
        test_init("h-detach", "a goal").unwrap();
        // `test_init` asks for tmux, and every later wake must still see that.
        assert_eq!(read_run("h-detach").unwrap().launcher.detach, Detach::Tmux);
        assert_eq!(detach_of("h-detach"), Detach::Tmux);
        // Recording a wake must not change it — that circularity was the bug.
        transaction("h-detach", |_p, state| {
            state.wake = Some(crate::state::Wake {
                n: 1,
                started_at: crate::clock::Timestamp::now(),
                deadline_at: crate::clock::Timestamp::now(),
                launcher: "claude".into(),
                pid: None,
                session: None,
                outcome: None,
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(detach_of("h-detach"), Detach::Tmux);
    }

    /// A run with no done-condition yet must still answer the question when asked, rather than
    /// erroring as though the field did not exist.
    #[test]
    fn an_undecided_done_condition_reads_as_null_not_missing() {
        let _h = TempHome::new();
        test_init("h-dc", "a goal").unwrap();
        let value = serde_json::to_value(read_run("h-dc").unwrap()).unwrap();
        assert!(value.get("doneCondition").is_some(), "the field must be present");
        assert!(value["doneCondition"].is_null(), "and null until something decides it");
    }

    #[test]
    fn stopping_a_run_is_stopped_not_failed() {
        let _h = TempHome::new();
        test_init("h-stop", "a goal").unwrap();
        stop(StopArgs {
            id: "h-stop".into(),
            reason: Some("changed my mind".into()),
            failed: false,
        })
        .unwrap();
        assert_eq!(read_run("h-stop").unwrap().status, Status::Stopped);
    }

    /// The bug this fixes: `otto stop` used to know only how to kill a tmux session. A run
    /// created with `--detach none` whose wake was backgrounded by poke (`spawner::Strategy::
    /// Detached`, not tmux) kept running — unsupervised, for up to `maxWakeMinutes` — after
    /// being retired, because nothing ever looked for its pid.
    #[test]
    fn stopping_a_run_kills_a_detached_wake_by_pid_not_just_a_tmux_session() {
        let _h = TempHome::new();
        test_init("h-stop-detached", "a goal").unwrap();
        transaction("h-stop-detached", |_p, state| {
            state.wake = Some(crate::state::Wake {
                n: 1,
                started_at: crate::clock::Timestamp::now(),
                deadline_at: crate::clock::Timestamp::in_minutes(30),
                launcher: "claude".into(),
                pid: Some(313131),
                session: None,
                outcome: None,
            });
            Ok(())
        })
        .unwrap();
        let mut exec = crate::exec::fake::FakeExec::new();
        exec.queue(crate::exec::Output { code: 0, ..Default::default() }); // the `kill -TERM` call
        exec.queue(crate::exec::Output { code: 1, ..Default::default() }); // has-session: no tmux at all
        stop_with(
            StopArgs { id: "h-stop-detached".into(), reason: None, failed: false },
            &mut exec,
        )
        .unwrap();
        assert_eq!(read_run("h-stop-detached").unwrap().status, Status::Stopped);
        let calls: Vec<String> = exec.calls.borrow().iter().map(|c| c.join(" ")).collect();
        assert!(calls.iter().any(|c| c.contains("kill -TERM -313131")), "got {calls:?}");
    }

    /// Stopping a sleeping run is the everyday way to reach a finished wake's pid.
    #[test]
    fn stopping_a_sleeping_run_sends_no_signal_to_its_finished_wakes_pid() {
        let _h = TempHome::new();
        test_init("h-stop-sleeping", "a goal").unwrap();
        transaction("h-stop-sleeping", |_p, state| {
            state.status = Status::Sleeping;
            state.wake = Some(crate::state::Wake {
                n: 1,
                started_at: crate::clock::Timestamp::now(),
                deadline_at: crate::clock::Timestamp::in_minutes(30),
                launcher: "claude".into(),
                pid: Some(313131),
                session: None,
                outcome: Some(crate::state::WakeOutcome::Complete),
            });
            Ok(())
        })
        .unwrap();
        let mut exec = crate::exec::fake::FakeExec::new();
        exec.queue(crate::exec::Output { code: 1, ..Default::default() }); // has-session: no tmux at all
        stop_with(StopArgs { id: "h-stop-sleeping".into(), reason: None, failed: false }, &mut exec).unwrap();
        assert_eq!(read_run("h-stop-sleeping").unwrap().status, Status::Stopped);
        let calls: Vec<String> = exec.calls.borrow().iter().map(|c| c.join(" ")).collect();
        assert!(!calls.iter().any(|c| c.starts_with("kill ")), "got {calls:?}");
    }

    #[test]
    fn stopping_with_failed_says_so() {
        let _h = TempHome::new();
        test_init("h-fail", "a goal").unwrap();
        stop(StopArgs {
            id: "h-fail".into(),
            reason: None,
            failed: true,
        })
        .unwrap();
        assert_eq!(read_run("h-fail").unwrap().status, Status::Failed);
    }

    /// The column that answers "which of my runs needs me?".
    #[test]
    fn an_open_gate_names_its_question_in_the_waiting_column() {
        let _h = TempHome::new();
        test_init("h-ls", "a goal").unwrap();
        gate_open("h-ls", "plan-review");
        let state = read_run("h-ls").unwrap();
        assert_eq!(blocking(&state, false), "you: gate 001 plan-review");
    }

    /// A gate does not prove the wake that opened it has exited — a model that keeps working
    /// past its "stop there" instruction leaves the lock held, and someone watching `otto ls`
    /// needs to see that, or they'll trust a wake is idle when it could still race their answer.
    #[test]
    fn a_gate_still_says_so_when_its_wake_has_not_exited() {
        let _h = TempHome::new();
        test_init("h-ls-busy", "a goal").unwrap();
        gate_open("h-ls-busy", "plan-review");
        transaction("h-ls-busy", |_p, state| {
            state.wake = Some(crate::state::Wake {
                n: 1,
                started_at: crate::clock::Timestamp::now(),
                deadline_at: crate::clock::Timestamp::now(),
                launcher: "claude".into(),
                pid: Some(1),
                session: None,
                outcome: None,
            });
            Ok(())
        })
        .unwrap();
        let state = read_run("h-ls-busy").unwrap();
        assert_eq!(blocking(&state, true), "you: gate 001 plan-review (wake 1 still running)");
    }

    #[test]
    fn a_sleeping_run_names_its_timer_and_a_running_one_says_working() {
        let _h = TempHome::new();
        test_init("h-sleep", "a goal").unwrap();
        transaction("h-sleep", |_p, state| {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(crate::clock::Timestamp::in_minutes(24));
            Ok(())
        })
        .unwrap();
        let state = read_run("h-sleep").unwrap();
        assert_eq!(blocking(&state, false), "timer");
        let when = crate::core::next_wake(&state, false);
        // Same one-minute tolerance as `relative_times_read_forwards_and_backwards`.
        assert!(when.starts_with("in 24m (") || when.starts_with("in 23m ("), "got {when}");
        assert_eq!(crate::core::next_wake(&state, true), "—", "a running wake has nothing due yet");
        // A live wake outranks the recorded status: the run is working, whatever it last wrote.
        assert!(blocking(&state, true).starts_with("working"));
    }

    #[test]
    fn a_run_with_nothing_pending_says_so_rather_than_looking_fine() {
        let _h = TempHome::new();
        test_init("h-strand", "a goal").unwrap();
        let state = read_run("h-strand").unwrap();
        assert_eq!(blocking(&state, false), "nothing scheduled");
    }

    /// With no terminal to ask on, a run with no working directory and no default is refused, and
    /// says how to fix it; `--workdir`, or a default, is all it takes. The run records the resolved
    /// directory, so a later change of default never moves it.
    #[test]
    fn a_run_needs_a_workdir_and_records_it() {
        let h = TempHome::new();
        let init = || InitArgs { goal: "a goal".into(), name: Some("wd".into()), ..Default::default() };
        let err = run(RunArgs { init: init(), watch: false, dry_run: true }).unwrap_err();
        assert!(err.to_string().contains("otto config workdir"), "{err}");

        let work = h.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        config_workdir(Some(work.display().to_string())).unwrap();
        let id = crate::core::create_run(init()).unwrap();
        let recorded = read_run(&id).unwrap().launcher.workdir.unwrap();
        assert_eq!(recorded, work.canonicalize().unwrap().display().to_string());

        let elsewhere = h.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        config_workdir(Some(elsewhere.display().to_string())).unwrap();
        assert_eq!(read_run(&id).unwrap().launcher.workdir.unwrap(), recorded, "existing runs stay put");
    }

    /// `otto run --dry-run` is how a flag gets checked before it costs a run: nothing may exist
    /// afterwards, and what it prints is the real first-wake command.
    #[test]
    fn a_dry_run_prints_the_first_wake_and_creates_nothing() {
        let h = TempHome::new();
        let workdir = Some(h.path().display().to_string());
        run(RunArgs {
            init: InitArgs {
                goal: "a goal".into(),
                name: Some("dry".into()),
                repos: vec!["/w/a".into()],
                workdir: workdir.clone(),
                ..Default::default()
            },
            watch: false,
            dry_run: true,
        })
        .unwrap();
        assert!(crate::paths::all_run_ids().is_empty(), "a dry run must create no run");
        // The same refusals apply: a launcher nobody has defined.
        let err = run(RunArgs {
            init: InitArgs { goal: "a goal".into(), launcher: "no-such-launcher".into(), workdir, ..Default::default() },
            watch: false,
            dry_run: true,
        })
        .expect_err("must refuse");
        assert!(err.to_string().contains("no launcher"));
        assert!(crate::paths::all_run_ids().is_empty());
    }

    /// Every flag a person sees on `otto run --help` says what it is for. Nine used to say
    /// nothing at all.
    #[test]
    fn every_visible_run_flag_has_help() {
        use clap::CommandFactory;
        let cli = crate::cli::Cli::command();
        let run = cli.find_subcommand("run").expect("otto run exists");
        for arg in run.get_arguments() {
            if arg.is_hide_set() || arg.get_id() == "help" {
                continue;
            }
            assert!(arg.get_help().is_some(), "--{} has no help text", arg.get_id());
        }
        assert!(run.get_arguments().any(|a| a.get_id() == "budget_usd" && a.is_hide_set()), "--budget-usd is hidden");
    }

    /// `otto ls` said one run needs you; `otto answer --choice X` with no id is the reply to that.
    #[test]
    fn answering_with_no_id_means_the_one_run_waiting_on_you() {
        let _h = TempHome::new();
        test_init("2026-09-13-polling", "a goal").unwrap();
        test_init("2026-09-13-other", "a goal").unwrap();
        gate_open("2026-09-13-polling", "keep-going");
        answer(AnswerArgs { id: None, choice: Some("Approve".into()), text: None, file: None, no_wake: true }).unwrap();
        assert!(read_run("2026-09-13-polling").unwrap().gate.is_none());
        assert!(read_run("2026-09-13-other").unwrap().gate.is_none(), "untouched");
    }

    /// With nothing or several waiting there is no one obvious run, so it asks — naming the short
    /// forms, which is what a person would type next.
    #[test]
    fn an_omitted_id_is_refused_unless_exactly_one_run_is_waiting() {
        let _h = TempHome::new();
        test_init("2026-09-13-polling", "a goal").unwrap();
        test_init("2026-09-13-other", "a goal").unwrap();
        let err = implied_run("answer", false).expect_err("nothing is waiting");
        assert_eq!(err.code, 2);
        assert!(err.to_string().contains("`otto answer polling`"), "got: {err}");
        assert!(err.to_string().contains("`otto answer other`"), "got: {err}");

        gate_open("2026-09-13-polling", "a");
        gate_open("2026-09-13-other", "b");
        let err = implied_run("answer", false).expect_err("two are waiting");
        assert_eq!(err.code, 1);
        assert!(err.to_string().contains("2 runs are waiting"), "got: {err}");
        assert!(err.to_string().contains("`otto answer other`"), "got: {err}");
    }

    /// `otto show` on its own is also useful when there is only one run at all, gate or not.
    #[test]
    fn show_with_no_id_falls_back_to_the_only_live_run() {
        let _h = TempHome::new();
        test_init("2026-09-13-solo", "a goal").unwrap();
        assert_eq!(implied_run("show", true).unwrap(), "2026-09-13-solo");
        // `answer` does not take that fallback: with no gate there is nothing to answer.
        assert_eq!(implied_run("answer", false).expect_err("no gate").code, 2);
        // A finished run is not live, so it is never implied.
        stop(StopArgs { id: "2026-09-13-solo".into(), reason: None, failed: false }).unwrap();
        assert!(implied_run("show", true).is_err());
    }

    /// The line under `otto show` for a blocked run must match the cause: the logs-and-retry
    /// advice is right for failures and wrong for a stall, where every wake completed.
    #[test]
    fn a_blocked_run_is_explained_by_its_cause() {
        let _h = TempHome::new();
        test_init("h-why", "a goal").unwrap();
        gate_open("h-why", "keep-going");
        let mut state = read_run("h-why").unwrap();
        state.ticks_without_progress = 24;
        state.block(BlockedCause::Stall, None);
        let stall = blocked_explanation(&state, "why");
        assert!(stall.contains("24 wakes in a row changed nothing"), "got: {stall}");
        assert!(stall.contains("nothing failed"), "got: {stall}");
        assert!(stall.contains("answer gate 001"), "got: {stall}");
        assert!(!stall.contains("otto wake"), "retrying is not the remedy for a stall: {stall}");

        state.incomplete_wakes = 5;
        state.block(BlockedCause::WakeFailures, Some("exited 1; ended still running".into()));
        let failures = blocked_explanation(&state, "why");
        assert!(failures.contains("5 wake(s) in a row did not finish (last: exited 1"), "got: {failures}");
        assert!(failures.contains("`otto logs why`") && failures.contains("`otto wake why --watch`"), "got: {failures}");

        state.block(BlockedCause::Budget, Some("wake budget spent: 35 of 35".into()));
        assert!(blocked_explanation(&state, "why").contains("wake budget spent: 35 of 35"));

        state.block(BlockedCause::Instructions, Some("gh cannot reach the PR host".into()));
        assert!(blocked_explanation(&state, "why").contains("blocked by its instructions: gh cannot reach"));

        // A run blocked before otto recorded causes gets the same inference `set-status` makes,
        // and says that it is one.
        state.blocked = None;
        let legacy = blocked_explanation(&state, "why");
        assert!(legacy.contains("24 wakes in a row changed nothing"), "got: {legacy}");
        assert!(legacy.contains("cause inferred"), "got: {legacy}");
        assert!(legacy.contains("answer gate 001"), "got: {legacy}");
    }

    /// Enter at the prompt means the gate's stated default — and nothing, when it has none.
    #[test]
    fn an_empty_line_at_the_prompt_takes_the_default_when_there_is_one() {
        let options: Vec<String> = vec!["keep-polling".into(), "stop-run".into()];
        assert_eq!(resolve_typed("", &options, Some("keep-polling")).unwrap(), "keep-polling");
        assert!(resolve_typed("", &options, None).is_err());
        // The other readings are unchanged by a default being present.
        assert_eq!(resolve_typed("2", &options, Some("keep-polling")).unwrap(), "stop-run");
        assert_eq!(resolve_typed("STOP-RUN", &options, Some("keep-polling")).unwrap(), "stop-run");
        assert_eq!(resolve_typed("something else", &options, Some("keep-polling")).unwrap(), "something else");
    }

    fn line(json: serde_json::Value) -> Line {
        parse_line(&json.to_string()).unwrap()
    }

    #[test]
    fn journal_lines_render_readably_and_long_prose_is_trimmed() {
        let mut r = Renderer::new(time::UtcOffset::UTC);
        let shown = r.render(&line(serde_json::json!({
            "ts": "2026-09-12T14:31:07Z", "event": "wake-complete", "status": "sleeping"
        })));
        assert!(shown.contains("14:31:07  wake-complete"), "got: {shown}");
        assert!(shown.contains("status=sleeping"));

        let long = line(serde_json::json!({"ts": "2026-09-12T14:31:07Z", "event": "run-created", "goal": "x".repeat(200)}));
        assert!(r.render(&long).contains('…'));
    }

    /// Forty lines span days; a bare `05:51` on each does not say which. The rule is printed
    /// once per day, and times — the line's own and any inside it — are in the reader's clock.
    #[test]
    fn a_date_rule_marks_each_new_day_and_times_are_local() {
        let two_east = time::UtcOffset::from_hms(2, 0, 0).unwrap();
        let mut r = Renderer::new(two_east);
        let first = r.render(&line(serde_json::json!({
            "ts": "2026-09-14T23:30:00Z", "event": "timer-armed", "nextWakeAt": "2026-09-15T00:30:00Z"
        })));
        // 23:30Z is 01:30 on the 15th, two hours east; so is the wake time, hence just a clock.
        assert!(first.starts_with("── Tue 2026-09-15 ──\n01:30:00  timer-armed"), "got: {first}");
        assert!(first.contains("nextWakeAt=02:30:00"), "got: {first}");

        let same_day = r.render(&line(serde_json::json!({"ts": "2026-09-15T05:00:00Z", "event": "wake-started"})));
        assert!(!same_day.contains("──"), "no second rule on the same day: {same_day}");

        let next_day = r.render(&line(serde_json::json!({
            "ts": "2026-09-16T05:00:00Z", "event": "gate-opened", "expiresAt": "2026-09-18T05:00:00Z"
        })));
        assert!(next_day.starts_with("── Wed 2026-09-16 ──"), "got: {next_day}");
        // A timestamp on another day says which day.
        assert!(next_day.contains("expiresAt=2026-09-18 07:00"), "got: {next_day}");
    }

    #[test]
    fn token_counts_are_rounded_to_what_the_eye_reads() {
        assert_eq!(humanise(392), "392");
        assert_eq!(humanise(9_999), "9999");
        assert_eq!(humanise(46_209), "46k");
        assert_eq!(humanise(358_986), "359k");
        assert_eq!(humanise(1_260_000), "1.3M");
        let mut r = Renderer::new(time::UtcOffset::UTC);
        let shown = r.render(&line(serde_json::json!({
            "ts": "2026-09-15T07:12:40Z", "event": "wake-spent", "turns": 16, "spentWakes": 35,
            "inputTokens": 392, "outputTokens": 9437, "cacheRead": 358986, "cacheCreation": 50545, "toolErrors": 0
        })));
        assert!(shown.contains("cacheRead=359k cacheCreation=51k"), "got: {shown}");
        assert!(shown.contains("turns=16 spentWakes=35"), "counters that are not tokens stay exact: {shown}");
    }

    #[test]
    fn a_wake_with_no_cause_on_record_says_so_and_one_with_a_cause_says_it() {
        let mut r = Renderer::new(time::UtcOffset::UTC);
        let old = r.render(&line(serde_json::json!({"ts": "2026-09-15T05:00:00Z", "event": "wake-started", "wake": 1})));
        assert!(old.contains("cause=not recorded"), "got: {old}");
        let new = r.render(&line(serde_json::json!({"ts": "2026-09-15T05:00:00Z", "event": "wake-started", "wake": 2, "cause": "period"})));
        assert!(new.contains("cause=period") && !new.contains("not recorded"), "got: {new}");
        let other = r.render(&line(serde_json::json!({"ts": "2026-09-15T05:00:00Z", "event": "wake-complete"})));
        assert!(!other.contains("cause"), "only a wake starting has one: {other}");
    }

    #[test]
    fn since_takes_an_age_a_date_or_a_timestamp() {
        let utc = time::UtcOffset::UTC;
        let two_hours = parse_since("2h", utc).unwrap();
        let delta = crate::clock::now() - two_hours;
        assert!((delta.whole_minutes() - 120).abs() <= 1, "got {delta}");
        assert_eq!(parse_since("2026-09-15T07:00:00Z", utc).unwrap(), crate::clock::parse_iso("2026-09-15T07:00:00Z").unwrap());
        // A bare date is local midnight.
        let east = time::UtcOffset::from_hms(2, 0, 0).unwrap();
        assert_eq!(parse_since("2026-09-15", east).unwrap(), crate::clock::parse_iso("2026-09-14T22:00:00Z").unwrap());
        assert!(parse_since("yesterday", utc).is_err());
    }

    #[test]
    fn decisions_keep_the_turning_points_and_drop_the_wake_rhythm() {
        let filter = Filter { since: None, events: DECISION_EVENTS.iter().map(|e| e.to_string()).collect() };
        let kept = |event: &str| filter.keeps(&line(serde_json::json!({"ts": "2026-09-15T07:00:00Z", "event": event})));
        for event in ["gate-opened", "gate-closed", "status-changed", "wake-incomplete", "budget-exhausted"] {
            assert!(kept(event), "{event} is a decision");
        }
        for event in ["wake-started", "wake-spent", "wake-complete", "noop-tick", "timer-armed"] {
            assert!(!kept(event), "{event} is rhythm");
        }
        // `--since` composes with it.
        let recent = Filter { since: Some(crate::clock::parse_iso("2026-09-15T08:00:00Z").unwrap()), events: vec!["gate-opened".into()] };
        assert!(!recent.keeps(&line(serde_json::json!({"ts": "2026-09-15T07:00:00Z", "event": "gate-opened"}))));
        assert!(recent.keeps(&line(serde_json::json!({"ts": "2026-09-15T09:00:00Z", "event": "gate-opened"}))));
    }

    #[test]
    fn the_header_frames_the_tail() {
        let _h = TempHome::new();
        test_init("h-logs", "a goal").unwrap();
        gate_open("h-logs", "plan-review");
        let state = read_run("h-logs").unwrap();
        let header = logs_header(&state, "logs", time::UtcOffset::UTC);
        assert!(header.starts_with("# logs · 0 wake(s) since"), "got: {header}");
        assert!(header.contains("(today) · no wake yet · awaiting_human, gate 001 plan-review open · times UTC"), "got: {header}");
    }
}
