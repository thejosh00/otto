//! One function per `otto state` subcommand

use super::{
    dig, emit, journal, parse_kv, read_all_runs, read_run, read_text_arg, transaction, write_atomic, BlockedCause, Budget,
    Check, CheckResult, Detach, Launcher, Permission, PermissionMode, Policy, RunLock, RunState, Status,
    WrapKind, Wraps, SCHEMA_VERSION,
};
use crate::clock::Timestamp;
use crate::error::OttoError;
use crate::event::Event;
use serde_json::{json, Map, Value};

/// Replaces v1's `brief.md`. One file, not two: a rolling human summary and a
/// next-wake handoff are the same thing written twice, and two accounts of one event mean
/// nobody can tell later which was true.
pub const HANDOFF_FILE: &str = "handoff.md";
/// DESIGN.md §6. Enforced, not advisory — see `handoff()`.
pub const HANDOFF_MAX_BYTES: usize = 8192;

/// `2000000`, `500k` or `50M` — the way `otto usage` writes tokens, read back.
pub fn parse_tokens(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let (digits, scale) = match text.chars().last() {
        Some('k' | 'K') => (&text[..text.len() - 1], 1_000.0),
        Some('m' | 'M') => (&text[..text.len() - 1], 1_000_000.0),
        _ => (text, 1.0),
    };
    match digits.trim().parse::<f64>() {
        Ok(n) if n >= 0.0 && n.is_finite() => Ok((n * scale).round() as u64),
        _ => Err(format!("`{text}` is not a token count: a number, or one like 500k or 50M")),
    }
}

pub fn kind_str(kind: WrapKind) -> &'static str {
    match kind {
        WrapKind::Skill => "skill",
        WrapKind::Instructions => "instructions",
        WrapKind::GoalOnly => "goal-only",
    }
}

/// The first handoff. Written at init so that wake 1 reads the same file wake 40 will,
/// rather than having to special-case its own first run.
fn initial_handoff(run_id: &str, args: &InitArgs, wraps_ref: &Option<String>, _created: Timestamp) -> String {
    let wraps = match wraps_ref {
        Some(reference) => reference.clone(),
        None => "nothing — the goal is the whole instruction".to_string(),
    };
    // `Needs` is shown to the person, so an instruction for the first wake goes under `Next wake
    // must`, where the wake looks for one.
    let first = if args.until.is_some() || args.perpetual {
        String::new()
    } else {
        " There is no done-condition yet: propose one and gate it before doing any work.".to_string()
    };
    format!(
        "# {run_id} · {phase} · wake 0\n\n\
         ## Goal\n{goal}\n\n\
         ## Where this is\nJust started; nothing has been done yet.\n\n\
         ## Decided\nNothing yet.\n\n\
         ## This wake did\nNothing — this is the handoff `init` wrote.\n\n\
         ## Next wake must\nRead the wrapped instructions ({wraps}) and orient.{first}\n\n\
         ## Needs\nnothing\n\n\
         ## Don't re-derive\nNothing recorded yet.\n",
        phase = args.phase,
        goal = args.goal,
    )
}

/// Everything that describes a run. Grouped in `--help` the way a person decides them: what to
/// run, when it is finished, where it runs, what it may do — and the knobs almost nobody sets.
///
/// Also what the web page's new-run form posts, as camelCase JSON: any field left out takes the
/// same default the flag does, so a run started from either place is the same run.
#[derive(clap::Args, Debug, serde::Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct InitArgs {
    /// What this run is trying to achieve. The only thing that survives every wake unaltered,
    /// and the only thing that can say when to stop
    #[arg(long, required = true, help_heading = "What to run")]
    pub goal: String,
    /// Wrap a Claude Code skill by name (`manage-pr`)
    #[arg(long, conflicts_with = "instructions", help_heading = "What to run")]
    pub skill: Option<String>,
    /// Wrap a prose file — a runbook, a workflow table, a ticket
    #[arg(long, help_heading = "What to run")]
    pub instructions: Option<String>,
    /// What the run is about — a Jira key, a PR — recorded as `facts.target` and used for the id
    #[arg(long, help_heading = "What to run")]
    pub target: Option<String>,
    /// A repository the wake may work in (repeatable). Granted to claude with `--add-dir`, and
    /// opened in the sandbox too when the launcher has a `grantFlag`
    #[arg(long = "repo", value_name = "DIR", help_heading = "What to run")]
    pub repos: Vec<String>,

    /// The done-condition, stated outright. Otherwise the first wake proposes one and gates it
    #[arg(long, conflicts_with = "perpetual", help_heading = "When it is done")]
    pub until: Option<String>,
    /// Never: the run is retired with `otto stop`, not finished
    #[arg(long, help_heading = "When it is done")]
    pub perpetual: bool,
    /// How often it wakes when a wake doesn't ask for something else: `30m`, `1h`, `1d`.
    /// Measured from the start of one wake to the start of the next [default: 1h]
    #[arg(long, value_name = "AGE", help_heading = "When it is done")]
    pub period: Option<String>,
    /// With a period of whole days, the local time its wakes are due: `3:00`, `22:30`, `3am` — for
    /// heavy work you want done while you aren't using the machine. The first wake still starts now
    #[arg(long, value_name = "TIME", requires = "period", help_heading = "When it is done")]
    pub at: Option<String>,
    /// With a period of a day or less, the days of the week it wakes on, on your clock:
    /// `mon-fri`, `mon,wed,fri`, `weekends`. A wake due on any other day waits for the next of
    /// these. The first wake still starts now
    #[arg(long, value_name = "DAYS", requires = "period", help_heading = "When it is done")]
    pub on: Option<String>,
    /// With a period shorter than a day, the hours of the day it wakes in, on your clock: `9-18`,
    /// `8:30-17:30`, `9am-6pm`. A wake due outside them waits for the next opening. The first wake
    /// still starts now
    #[arg(long, value_name = "FROM-TO", requires = "period", help_heading = "When it is done")]
    pub hours: Option<String>,
    /// Block with a gate after this many wakes (0: unlimited)
    #[arg(long = "budget-wakes", value_name = "N", default_value_t = 0, help_heading = "When it is done")]
    pub budget_wakes: u32,
    /// Block with a gate after this many hours since creation (0: unlimited)
    #[arg(long = "budget-hours", value_name = "H", default_value_t = 0, help_heading = "When it is done")]
    pub budget_hours: u32,
    /// Block with a gate once its wakes have used this many tokens, counted as `otto usage` counts
    /// them — input, output and cache: `500k`, `50M` (0: unlimited)
    #[arg(long = "budget-tokens", value_name = "N", default_value = "0", value_parser = parse_tokens, help_heading = "When it is done")]
    pub budget_tokens: u64,
    /// Refused if set: nothing can price a wake on a subscription. Kept declared so the refusal
    /// can say why (see `Budget`)
    #[arg(long = "budget-usd", default_value_t = 0.0, hide = true)]
    pub budget_usd: f64,

    /// What runs the model: plain `claude`, or a launcher named in $OTTO_HOME/config.json — a
    /// sandbox is the right choice for anything unattended. A unique prefix of the name will do
    #[arg(long, value_name = "NAME", default_value = crate::config::DEFAULT_LAUNCHER, help_heading = "Where it runs")]
    pub launcher: String,
    /// The directory every wake runs in, whoever starts it [default: `workdir` in
    /// $OTTO_HOME/config.json]
    #[arg(long, value_name = "DIR", help_heading = "Where it runs")]
    pub workdir: Option<String>,
    /// Where each wake is backgrounded: a tmux session named otto-<id>, or none (your terminal)
    #[arg(long, value_enum, default_value = "tmux", help_heading = "Where it runs")]
    pub detach: Detach,

    /// claude's permission mode for every wake. A wake is unattended, so no prompt can be
    /// answered; `bypass-permissions` is the only mode measured to work, and the real guardrail
    /// is a sandboxing `--launcher` (docs/guides/sandboxing.md)
    #[arg(long = "permission-mode", value_enum, default_value = "bypass-permissions", help_heading = "What it may do")]
    pub permission_mode: PermissionMode,
    /// Tool claude may use without asking, in claude's own syntax (`Read`, `Bash(git *)`); repeatable
    #[arg(long = "allow-tool", value_name = "TOOL", help_heading = "What it may do")]
    pub allowed_tools: Vec<String>,
    /// Tool claude may not use (`WebFetch`); repeatable
    #[arg(long = "deny-tool", value_name = "TOOL", help_heading = "What it may do")]
    pub disallowed_tools: Vec<String>,

    /// What to call the run — short, unique, and what you type to mean it (`otto show legenda`).
    /// Change it later with `otto rename` [default: the target, the wrapped skill or file, else
    /// the goal's first words]
    #[arg(long, alias = "slug", help_heading = "What to run")]
    #[serde(alias = "slug")]
    pub name: Option<String>,

    /// The run id, instead of the next run number
    #[arg(long, help_heading = "Advanced")]
    pub id: Option<String>,
    /// The phase label the run starts in — free-form, for the wrapped instructions and `otto ls`
    #[arg(long, default_value = "start", help_heading = "Advanced")]
    pub phase: String,
    /// A fact the first wake starts with (`branch=feat/x`); repeatable. Values parse as JSON
    /// when they can
    #[arg(long = "fact", value_name = "K=V", help_heading = "Advanced")]
    pub fact: Vec<String>,
    /// A policy knob (repeatable): maxWakeMinutes=45, maxIncompleteWakes=5,
    /// maxTicksWithoutProgress=24 (0 disables), gateStaleAfterHours=48, handoffMaxBytes=8192,
    /// autoMergeWhenGreen=false. Any other key is kept for the wrapped instructions to read
    #[arg(long = "policy", value_name = "K=V", help_heading = "Advanced")]
    pub policy: Vec<String>,
}

/// Mirrors every `#[arg(default_value...)]` above, so an internal caller — `test_init`, mainly —
/// can say only the fields it cares about (`InitArgs { goal: ..., id: Some(...), ..Default::default() }`)
/// instead of all twenty. `goal` has no real default (clap requires it); an empty string is a
/// deliberately obvious placeholder for a caller that forgets to set it.
impl Default for InitArgs {
    fn default() -> Self {
        Self {
            goal: String::new(),
            skill: None,
            instructions: None,
            until: None,
            perpetual: false,
            period: None,
            at: None,
            on: None,
            hours: None,
            target: None,
            id: None,
            name: None,
            phase: "start".to_string(),
            launcher: crate::config::DEFAULT_LAUNCHER.to_string(),
            workdir: None,
            repos: vec![],
            permission_mode: PermissionMode::BypassPermissions,
            allowed_tools: vec![],
            disallowed_tools: vec![],
            detach: Detach::Tmux,
            budget_wakes: 0,
            budget_hours: 0,
            budget_tokens: 0,
            budget_usd: 0.0,
            fact: vec![],
            policy: vec![],
        }
    }
}

pub fn init(args: InitArgs) -> Result<(), OttoError> {
    let run_id = init_run(args)?;
    println!("{run_id}");
    Ok(())
}

/// A run worked out but not yet written: what `init_run` would create. `otto run --dry-run`
/// stops here, which is also why every refusal (`--budget-usd`, a missing instructions file, a
/// bad `--policy`) now happens before a single directory exists — a refused run used to leave an
/// empty `gates/` and `artifacts/` behind it.
pub struct PlannedRun {
    pub state: RunState,
    pub path: std::path::PathBuf,
}

/// The run's name: `--name` as given (refused if taken), or one made up from what the run is
/// about and made unique with a `-2`. A made-up name is a fallback, not the point — the first
/// words of a goal are what made the old ids blur together.
fn run_name_for(args: &InitArgs, wraps: &Wraps) -> Result<String, OttoError> {
    if let Some(given) = &args.name {
        let name = crate::paths::valid_name(given)?;
        if let Some(other) = crate::paths::run_named(&name, None) {
            return Err(OttoError::conflict(format!(
                "a run is already called {name} ({}) — pick another --name, or `otto rename {other} <new>`",
                crate::paths::label(&other, &name)
            )));
        }
        return Ok(name);
    }
    let base = [
        args.id.as_deref().map(crate::paths::slug_of),
        args.target.as_deref(),
        wraps.reference.as_deref().map(|r| {
            let file = r.rsplit('/').next().unwrap_or(r);
            file.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(file)
        }),
        Some(args.goal.as_str()),
    ]
    .into_iter()
    .flatten()
    .find_map(crate::paths::name_from)
    .unwrap_or_else(|| "run".to_string());
    Ok(crate::paths::unique_name(&base))
}

/// Decide everything about a run — id, wraps, policy, facts — without writing any of it.
pub fn plan_run(args: &InitArgs) -> Result<PlannedRun, OttoError> {
    let wraps = match (&args.skill, &args.instructions) {
        (Some(skill), None) => Wraps {
            kind: WrapKind::Skill,
            reference: Some(skill.clone()),
            extra: Map::new(),
        },
        (None, Some(file)) => {
            // Fail now, not on the first wake: a wrapped instructions file that isn't
            // there produces a run that can never do anything, and finding that out an
            // hour later costs a wake.
            let path = std::path::Path::new(file);
            if !path.is_file() {
                return Err(OttoError::usage(format!("--instructions {file} is not a file")));
            }
            Wraps {
                kind: WrapKind::Instructions,
                reference: Some(
                    std::fs::canonicalize(path)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| file.clone()),
                ),
                extra: Map::new(),
            }
        }
        (None, None) => Wraps {
            kind: WrapKind::GoalOnly,
            reference: None,
            extra: Map::new(),
        },
        // clap's conflicts_with already rejects this; belt and braces.
        (Some(_), Some(_)) => return Err(OttoError::usage("pass --skill or --instructions, not both")),
    };

    let name = run_name_for(args, &wraps)?;
    // The number is only peeked here: `init_run` claims it, and may get the next one if another
    // run took this one in between. A dry run shows what it would most likely be.
    let run_id = match &args.id {
        Some(id) => id.clone(),
        None => crate::paths::peek_next_run_id().to_string(),
    };
    let path = crate::paths::runs_dir().join(&run_id);
    if args.id.is_some() && path.exists() {
        // An explicit --id is a deliberate choice, so this refuses rather than silently
        // picking a different one.
        return Err(OttoError::conflict(format!(
            "run already exists: {run_id} — `otto stop {run_id}` or remove {} yourself, \
             then retry, or pass a different --id",
            path.display()
        )));
    }
    let created = Timestamp::now();

    // Every field below has its default in exactly one place: `Policy::default()`. See its doc
    // for why that is the point.
    let mut policy = Policy::default();
    if args.perpetual {
        // Recorded as policy rather than a top-level field so that "no done-condition
        // because it is perpetual" is distinguishable from "none proposed yet".
        policy.perpetual = true;
    }
    for (k, v) in parse_kv(&args.policy, "--policy")? {
        policy.set(k, v);
    }
    super::refuse_bad_harness(&policy)?;
    // After `--policy`, so the dedicated flag wins over a `periodMinutes=` said the long way.
    if let Some(period) = &args.period {
        policy.period_minutes = match crate::clock::parse_age(period) {
            Some(d) if d.whole_minutes() > 0 => d.whole_minutes() as u64,
            _ => {
                return Err(OttoError::usage(format!(
                    "--period takes a length of time (30m, 1h, 1d), not {period:?}"
                )))
            }
        };
    }
    if let Some(at) = &args.at {
        policy.period_at = Some(crate::clock::TimeOfDay::parse(at).ok_or_else(|| {
            OttoError::usage(format!("--at takes a time of day (3:00, 22:30, 3am), not {at:?}"))
        })?);
    }
    if policy.period_at.is_some() && !super::whole_days(policy.period_minutes) {
        return Err(OttoError::usage(format!(
            "--at needs a period of whole days (1d, 2d), not {}",
            crate::clock::format_minutes(policy.period_minutes)
        )));
    }
    if let Some(on) = &args.on {
        policy.period_days = crate::clock::Weekdays::parse(on)
            .ok_or_else(|| OttoError::usage(format!("--on takes days of the week (mon-fri, mon,wed,fri, weekends), not {on:?}")))?
            .limiting();
    }
    if policy.period_days.is_some() && !super::days_fit(policy.period_minutes) {
        return Err(OttoError::usage(format!(
            "--on needs a period of a day or less, not {}",
            crate::clock::format_minutes(policy.period_minutes)
        )));
    }
    if let Some(hours) = &args.hours {
        policy.period_hours = Some(crate::clock::Hours::parse(hours).ok_or_else(|| {
            OttoError::usage(format!("--hours takes hours of the day, from before to (9-18, 8:30-17:30, 9am-6pm), not {hours:?}"))
        })?);
    }
    if policy.period_hours.is_some() && !super::hours_fit(policy.period_minutes) {
        return Err(OttoError::usage(format!(
            "--hours needs a period shorter than a day, not {} — a period of days takes a time of day, --at",
            crate::clock::format_minutes(policy.period_minutes)
        )));
    }

    let mut facts = Map::new();
    facts.insert(
        "target".into(),
        args.target.clone().map(Value::String).unwrap_or(Value::Null),
    );
    for (k, v) in parse_kv(&args.fact, "--fact")? {
        facts.insert(k, v);
    }

    // Refused rather than silently ignored. Nothing can price a wake since otto stopped passing
    // `-p` (print mode bills SDK credits — see `wake::launcher`), so a dollar budget would be a
    // ceiling that never fires: `spentUsd` stays at 0 and the run looks healthy right up to the
    // point the real limit was blown past. Better to say so at the only moment a person is
    // watching.
    if args.budget_usd > 0.0 {
        return Err(OttoError::usage(
            "--budget-usd cannot be enforced: measuring per-wake cost needed `claude -p`, which \
             otto no longer runs because print mode bills SDK credits rather than the \
             subscription. Use --budget-tokens, --budget-wakes or --budget-hours, or the maxWakeMinutes policy to \
             cap a single wake."
                .to_string(),
        ));
    }

    let state = RunState {
        schema_version: SCHEMA_VERSION,
        id: run_id.clone(),
        name,
        former_id: None,
        wraps,
        goal: args.goal.clone(),
        done_condition: args.until.clone(),
        status: Status::Running,
        phase: args.phase.clone(),
        gate: None,
        next_wake_at: None,
        armed_wake_at: None,
        limited_until: None,
        wake: None,
        check: None,
        incomplete_wakes: 0,
        start_failures: 0,
        start_failure: None,
        blocked: None,
        done_claim: None,
        done_reopens: 0,
        last_verdict: None,
        spawn_attempts: 0,
        last_spawned_at: None,
        budget_warned_at: None,
        ticks_without_progress: 0,
        progress_mark: None,
        said_progress: None,
        launcher: Launcher {
            // Recorded by its full name, so `--launcher nono` reads back as the launcher it found.
            kind: crate::config::launcher(&args.launcher)?.name,
            detach: args.detach,
            repos: args.repos.clone(),
            // Resolved and recorded now, so changing the default later never moves this run.
            workdir: match &args.workdir {
                Some(dir) => Some(crate::config::resolve_workdir(dir)?),
                None => crate::config::default_workdir()?,
            }
            .map(|p| p.display().to_string()),
            extra: Map::new(),
        },
        permission: Permission {
            mode: args.permission_mode,
            allowed_tools: args.allowed_tools.clone(),
            disallowed_tools: args.disallowed_tools.clone(),
            extra: Map::new(),
        },
        budget: Budget {
            wakes: args.budget_wakes,
            hours: args.budget_hours,
            usd: args.budget_usd,
            spent_wakes: 0,
            tokens: args.budget_tokens,
            spent_tokens: 0,
            spent_usd: 0.0,
            extra: Map::new(),
        },
        policy,
        facts,
        created_at: created,
        updated_at: created,
        authorizations: Map::new(),
        notified: std::collections::BTreeMap::new(),
        notes: Vec::new(),
        unheard_answer: None,
        wake_again: None,
        messages: Vec::new(),
        paused: None,
        wait: None,
        role: None,
        extra: Map::new(),
    };
    // Fail now, as for --instructions: a wrapped skill claude can't find by name makes every wake
    // start by failing to load it, and then hunt for its SKILL.md on its own. Checked here, once
    // the working directory is settled, because the project's own skills count.
    if let (WrapKind::Skill, Some(name)) = (state.wraps.kind, &state.wraps.reference) {
        let places = crate::install::skill_places(name, state.launcher.workdir.as_deref().map(std::path::Path::new));
        if !places.is_empty() && !places.iter().any(|p| p.is_file()) {
            let looked: Vec<String> = places.iter().map(|p| p.display().to_string()).collect();
            return Err(OttoError::usage(format!(
                "--skill {name} isn't installed where claude would find it — none of {} exists. \
                 Link its directory into {} first, or pass its SKILL.md as --instructions",
                looked.join(", "),
                crate::install::skills_dir().display(),
            )));
        }
    }
    Ok(PlannedRun { state, path })
}

/// Create the run and hand back its id, so `otto run` can go straight on to waking it instead
/// of parsing the id back out of stdout.
pub fn init_run(args: InitArgs) -> Result<String, OttoError> {
    let PlannedRun { mut state, mut path } = plan_run(&args)?;
    if args.id.is_some() {
        std::fs::create_dir_all(&path)?;
    } else {
        let (id, claimed) = crate::paths::claim_next_run_id()?;
        state.id = id;
        path = claimed;
    }
    let run_id = state.id.clone();
    let wraps_ref = state.wraps.reference.clone();
    let wraps_kind = state.wraps.kind;
    let created = state.created_at;
    std::fs::create_dir_all(path.join("gates"))?;
    std::fs::create_dir_all(path.join("artifacts"))?;
    let _lock = RunLock::acquire(&path)?;
    super::write_state(&path, &mut state)?;
    write_atomic(&path.join(HANDOFF_FILE), &initial_handoff(&run_id, &args, &wraps_ref, created))?;
    crate::event::record(
        &path,
        &Event::RunCreated {
            wraps: kind_str(wraps_kind).to_string(),
            reference: wraps_ref,
            goal: args.goal,
            done_condition: args.until,
            perpetual: args.perpetual,
            phase: args.phase,
            target: args.target,
            launcher: state.launcher.kind.clone(),
        },
    )?;
    Ok(run_id)
}

/// Poke's spawn bookkeeping. Its own function rather than `record_fact` because these live at
/// the top level of `run.json`, deliberately outside `facts` — see `RunState::spawn_attempts`.
pub fn record_spawn(id: &str, attempts: u32, stamp: bool) -> Result<(), OttoError> {
    transaction(id, |_path, state| {
        state.spawn_attempts = attempts;
        if stamp {
            state.last_spawned_at = Some(Timestamp::now());
        }
        Ok(())
    })
}

#[derive(clap::Args, Debug)]
pub struct GetArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// e.g. status, facts.branch, gate.file
    #[arg(long)]
    pub field: Option<String>,
}

pub fn get(args: GetArgs) -> Result<(), OttoError> {
    let state = read_run(&args.id)?;
    let value = serde_json::to_value(&state)?;
    match args.field {
        Some(field) => emit(&dig(&value, &field)?),
        None => emit(&value),
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct ListArgs {
    /// Print the runs as a JSON array instead of a table
    #[arg(long)]
    pub json: bool,
    /// Only runs in this status
    #[arg(long, value_enum)]
    pub status: Option<Status>,
}

pub fn list(args: ListArgs) -> Result<(), OttoError> {
    let mut rows = Vec::new();
    for entry in read_all_runs()? {
        if let Some(filter) = args.status {
            let matches = matches!(&entry, super::RunEntry::Readable(state) if state.status == filter);
            if !matches {
                continue;
            }
        }
        rows.push(entry);
    }
    if args.json {
        let values: Vec<Value> = rows.iter().map(super::RunEntry::to_value).collect();
        println!("{}", serde_json::to_string_pretty(&values)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("no runs");
        return Ok(());
    }
    for entry in &rows {
        let state = match entry {
            super::RunEntry::Readable(state) => state,
            super::RunEntry::Unreadable { id } => {
                println!("{id:<34} unreadable — a person needs to look");
                continue;
            }
        };
        let blocking = match &state.gate {
            // Every gate is a human gate now, so the useful thing to show is which
            // question is open, not what kind it is.
            Some(gate) => format!("{}:{}", gate.id, gate.slug),
            None => "—".to_string(),
        };
        println!(
            "{:<34} {:<12} {:<15} phase={:<12} gate={:<10} wake={}",
            state.id,
            kind_str(state.wraps.kind),
            status_str(state.status),
            state.phase,
            blocking,
            state.next_wake_at.map(|t| t.to_string()).unwrap_or_else(|| "—".to_string()),
        );
    }
    Ok(())
}

pub fn status_str(status: Status) -> &'static str {
    match status {
        Status::Running => "running",
        Status::AwaitingHuman => "awaiting_human",
        Status::Sleeping => "sleeping",
        Status::Blocked => "blocked",
        Status::Done => "done",
        Status::Failed => "failed",
        Status::Stopped => "stopped",
    }
}

#[derive(clap::Args, Debug)]
pub struct SetPhaseArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The phase label to enter — free-form, for people and the wrapped instructions
    #[arg(long, required = true)]
    pub phase: String,
    /// The status to enter with it. `running` also clears any scheduled wake. Omitted: `running`,
    /// unless a gate is open, when the status is left as it is
    #[arg(long, value_enum)]
    pub status: Option<Status>,
    /// Why, recorded in the journal
    #[arg(long)]
    pub note: Option<String>,
}

pub fn set_phase(args: SetPhaseArgs) -> Result<(), OttoError> {
    let id = args.id.clone();
    transaction(&id, |path, state| {
        let previous = state.phase.clone();
        state.phase = args.phase.clone();
        // A wake that names the phase after opening its gate — seen in a live run — used to put the
        // run back to `running` with the question still open, and had to notice and restore it.
        let status = match (args.status, &state.gate) {
            (Some(status), _) => status,
            (None, Some(_)) => state.status,
            (None, None) => Status::Running,
        };
        state.status = status;
        if matches!(status, Status::Running) {
            state.next_wake_at = None;
        }
        crate::event::record(
            path,
            &Event::PhaseChanged {
                from: previous,
                to: args.phase.clone(),
                status: status_str(status).to_string(),
                note: args.note.clone(),
            },
        )
    })
}

#[derive(clap::Args, Debug)]
pub struct SetStatusArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The status to set. A terminal one (done, failed, stopped) also clears any scheduled wake
    #[arg(long, value_enum, required = true)]
    pub status: Status,
    /// Why, recorded in the journal (and, for blocked, shown to the person)
    #[arg(long)]
    pub reason: Option<String>,
    /// With `--status blocked`: why. Omitted, otto infers `stall` when the tick counter is what
    /// tripped, else `instructions`. Ignored for any other status
    #[arg(long, value_enum)]
    pub because: Option<BlockedCause>,
}

pub fn set_status(args: SetStatusArgs) -> Result<(), OttoError> {
    set_status_with(crate::apps::APPS, args)
}

/// `set_status`, with the apps whose done blockers join a claim given rather than the registry's.
pub fn set_status_with(apps: &[&dyn crate::app::App], args: SetStatusArgs) -> Result<(), OttoError> {
    let id = args.id.clone();
    if args.status == Status::Done {
        crate::notes::refuse_if_late(&id, "done")?;
    }
    let mut claimed = false;
    let left_open = transaction(&id, |path, state| {
        if let (Some(claim), Status::Done) = (&state.done_claim, args.status) {
            return Err(OttoError::conflict(format!(
                "{id} already says it is done (wake {}), and that is waiting to be checked. A wake that \
                 claimed done stops there; a wake checking the claim answers it with `otto state verify {id} \
                 --confirm` or `--reopen`",
                claim.by_wake
            )));
        }
        // `done` is the one stop nothing comes back from, so by default a wake's `done` is a claim
        // the next wake checks cold (`DoneClaim`, `verify`). Due now, so it is checked straight away.
        if args.status == Status::Done && state.policy.verify_done {
            let mut left_open = crate::todo::read(path).map(|t| t.open_items()).unwrap_or_default();
            for app in apps {
                left_open.extend(app.done_blockers(path, state));
            }
            let wake = state.wake.as_ref().map(|w| w.n).unwrap_or(0);
            state.done_claim = Some(super::DoneClaim {
                by_wake: wake,
                at: Timestamp::now(),
                reason: args.reason.clone(),
                left_open: left_open.clone(),
            });
            state.status = Status::Sleeping;
            state.next_wake_at = Some(Timestamp::now());
            claimed = true;
            crate::event::record(
                path,
                &Event::DoneClaimed { wake, reason: args.reason.clone(), left_open: left_open.clone() },
            )?;
            return Ok(left_open);
        }
        let previous = status_str(state.status).to_string();
        let mut because = None;
        if args.status == Status::Blocked {
            let cause = args.because.unwrap_or_else(|| state.inferred_block_cause());
            because = Some(cause.label().to_string());
            state.block(cause, args.reason.clone());
        } else {
            state.status = args.status;
        }
        if args.status.is_terminal() {
            state.next_wake_at = None;
        }
        // `done` with todo items still open is allowed — nothing here can know whether they
        // happened — but journaled, and said back to the wake while it can still account for them.
        let left_open = match args.status {
            Status::Done => crate::todo::read(path).map(|t| t.open_items()).unwrap_or_default(),
            _ => Vec::new(),
        };
        crate::event::record(
            path,
            &Event::StatusChanged {
                from: previous,
                to: status_str(args.status).to_string(),
                reason: args.reason.clone(),
                because,
                left_open: left_open.clone(),
            },
        )?;
        Ok(left_open)
    })?;
    if claimed {
        println!(
            "otto: recorded as a claim. The next wake starts fresh, checks it against the done condition, \
             and only then is {id} done — or it goes back to work with what was missing. Rewrite the \
             handoff so a stranger can check the claim, and stop."
        );
    }
    if args.status == Status::Done {
        let open = crate::apps::changes::open_of(&crate::paths::run_dir(&id)?);
        if !open.is_empty() {
            let items: Vec<String> = open.iter().map(|item| format!("  - {item}")).collect();
            eprintln!(
                "otto: done, with {} change(s) this run handed back still under way:\n{}\n\
                 A change that hasn't landed or been dropped is unfinished work, and whoever checks this claim will say so. \
                 Wait for it — its note wakes you — or withdraw it (`otto state change withdraw`) and say why.",
                open.len(),
                items.join("\n")
            );
        }
    }
    if !left_open.is_empty() {
        let items: Vec<String> = left_open.iter().map(|item| format!("  - {item}")).collect();
        eprintln!(
            "otto: done, with {} item(s) in {} still open:\n{}\n\
             Each one either happened (mark it [x]) or didn't (mark it [-] and say why). Left open, it \
             reads to a person as work that silently never happened.",
            left_open.len(),
            crate::todo::TODO_FILE,
            items.join("\n")
        );
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("verdict").required(true).args(["confirm", "reopen"])))]
pub struct VerifyArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The claim holds: the run is done
    #[arg(long)]
    pub confirm: bool,
    /// The claim does not hold: the run goes back to work, starting now
    #[arg(long)]
    pub reopen: bool,
    /// With --confirm, what you checked and what showed it; with --reopen, what is missing. Recorded
    /// verbatim, and a reopen's reason is the first thing the next wake is told
    #[arg(long, required = true)]
    pub reason: String,
}

/// What a check of a done claim decided, for the message after it.
enum Verified {
    Done,
    Reopened,
    /// Reopened once too often: blocked, on this gate.
    Asked { reopens: u32, gate: String },
}

/// Answer a done claim (`DoneClaim`). Only a wake other than the one that made it may: the point
/// is a second look by something that did not do the work.
pub fn verify(args: VerifyArgs) -> Result<(), OttoError> {
    let id = args.id.clone();
    let reason = args.reason.trim().to_string();
    if reason.is_empty() {
        return Err(OttoError::usage("--reason must say what you checked, or what is missing"));
    }
    if args.confirm {
        crate::notes::refuse_if_late(&id, "confirm")?;
    }
    let mut verified = Verified::Done;
    transaction(&id, |path, state| {
        let Some(claim) = state.done_claim.clone() else {
            return Err(OttoError::conflict(format!("{id} has no done claim to check")));
        };
        let wake = state.wake.as_ref().map(|w| w.n).unwrap_or(0);
        if wake == claim.by_wake {
            return Err(OttoError::conflict(format!(
                "wake {wake} made this claim, so it cannot check it — a fresh wake does that. Rewrite the \
                 handoff and stop"
            )));
        }
        let at = Timestamp::now();
        state.last_verdict = Some(super::Verdict { confirmed: args.confirm, reason: reason.clone(), wake, at });
        if args.confirm {
            let previous = status_str(state.status).to_string();
            state.status = Status::Done;
            state.next_wake_at = None;
            state.done_reopens = 0;
            crate::event::record(path, &Event::DoneVerified { reason: reason.clone(), claimed_by: claim.by_wake })?;
            let left_open = crate::todo::read(path).map(|t| t.open_items()).unwrap_or_default();
            return crate::event::record(
                path,
                &Event::StatusChanged {
                    from: previous,
                    to: status_str(Status::Done).to_string(),
                    reason: claim.reason.clone(),
                    because: None,
                    left_open,
                },
            );
        }
        state.done_claim = None;
        state.done_reopens += 1;
        let reopens = state.done_reopens;
        crate::event::record(path, &Event::DoneReopened { reason: reason.clone(), reopens })?;
        let limit = state.policy.max_done_reopens;
        if limit > 0 && reopens > limit {
            // A fresh allowance once a person has been asked, so their "keep going" means it.
            state.done_reopens = 0;
            state.block(BlockedCause::Unverified, Some(reason.clone()));
            verified = Verified::Asked { reopens, gate: String::new() };
        } else {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(at);
            verified = Verified::Reopened;
        }
        Ok(())
    })?;
    if let Verified::Asked { reopens, gate } = &mut verified {
        *gate = open_unverified_gate(&id, *reopens, &reason)?;
    }
    match verified {
        Verified::Done => println!("confirmed — {id} is done"),
        Verified::Reopened => println!(
            "reopened — {id} goes back to work, and the next wake starts now, told: {reason}\n\
             Rewrite the handoff so its first action is the fix, and stop."
        ),
        Verified::Asked { reopens, gate } => println!(
            "that is {reopens} times it has said done when it wasn't, so {id} is blocked on gate {gate}, \
             asking the person how to go on. Rewrite the handoff and stop."
        ),
    }
    Ok(())
}

/// `blocked` needs a gate to come back from (`wake::contract`), and this is otto's own block, so
/// otto asks.
fn open_unverified_gate(id: &str, reopens: u32, reason: &str) -> Result<String, OttoError> {
    let state = read_run(id)?;
    let finished = state.done_condition.clone().unwrap_or_else(|| state.goal.clone());
    let question = format!(
        "# It keeps saying it's done when it isn't\n\n\
         I said this work was finished {reopens} times, and each time a fresh look found something still \
         missing, so I've stopped until you say.\n\n\
         What the last look found: {reason}\n\n\
         What finished means for this run: {finished}\n\n\
         ## Options\n\n\
         - **Keep going** *(default)* — carry on with what was missing; it gets {} more tries before asking \
         again.\n\
         - **Stop** — retire the run as it is. Right if it is in fact finished, or if what was missing \
         can't be done.\n\n\
         Nothing happens until you answer.",
        state.policy.max_done_reopens,
    );
    let file = super::ops::open_gate(id, "keeps-saying-done", &question, None)?;
    Ok(read_run(id)?.gate.map(|g| g.id).unwrap_or(file))
}

#[derive(clap::Args, Debug)]
pub struct RecordFactArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Facts to write into `facts` (`branch=feat/x`). Values parse as JSON when they can
    #[arg(value_name = "K=V", required = true)]
    pub pairs: Vec<String>,
}

pub fn record_fact(args: RecordFactArgs) -> Result<(), OttoError> {
    let facts = parse_kv(&args.pairs, "fact")?;
    if facts.is_empty() {
        return Err(OttoError::usage("record-fact needs at least one key=value"));
    }
    let id = args.id.clone();
    transaction(&id, |path, state| {
        for (k, v) in facts.clone() {
            state.facts.insert(k, v);
        }
        crate::event::record(path, &Event::FactsRecorded { facts: facts.clone() })
    })
}

#[derive(clap::Args, Debug)]
pub struct SetDoneConditionArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// What makes the run finished, as the person agreed it
    #[arg(long = "done-condition", value_name = "TEXT")]
    pub done_condition: String,
    /// The answered gate where the person agreed it, by id (`001`)
    #[arg(long)]
    pub gate: String,
}

/// Write `doneCondition`. A run's finish line is the person's to set (DESIGN.md §10.2), so this
/// names the answered gate that set it, and an expired gate — nobody answered — doesn't count.
pub fn set_done_condition(args: SetDoneConditionArgs) -> Result<(), OttoError> {
    let condition = args.done_condition.trim().to_string();
    if condition.is_empty() {
        return Err(OttoError::usage("--done-condition must say what makes the run finished"));
    }
    transaction(&args.id, |path, state| {
        let (answered, detail) = super::authorize::gate_is_answered(path, &args.gate)?;
        let body = crate::state::links::read_to_string(path.join("gates").join(&detail)).unwrap_or_default();
        if !answered || body.contains("recorded as unanswered by otto") {
            let why = if answered { format!("gate {} expired unanswered", args.gate) } else { detail };
            return Err(OttoError::conflict(format!(
                "cannot set the done condition from gate {}: {why}. Only a person's answer sets it",
                args.gate
            )));
        }
        let previous = state.done_condition.replace(condition.clone());
        crate::event::record(path, &Event::DoneConditionSet { done_condition: condition, previous, gate: args.gate.clone() })
    })
}

#[derive(clap::Args, Debug)]
pub struct OpenGateArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// A short name for the question, used in the gate file's name (`plan-review`)
    #[arg(long, required = true)]
    pub slug: String,
    /// The question, inline
    #[arg(long)]
    pub question: Option<String>,
    /// Read the question from this file
    #[arg(long = "question-file")]
    pub question_file: Option<String>,
    /// Read the question from stdin
    #[arg(long)]
    pub stdin: bool,
    /// ISO time after which no answer counts as none. Only use an expiry where silence has
    /// a sane meaning: "no answer, so don't do it" is sane; "no answer, so push it" is not
    #[arg(long = "expires-at")]
    pub expires_at: Option<String>,
    /// same, relative to now
    #[arg(long = "expires-in", value_name = "SECONDS")]
    pub expires_in: Option<i64>,
    /// The output the question is about — its key, or key@version — when you need it approved:
    /// the answer is kept on that version as the person's review of it
    #[arg(long, value_name = "KEY")]
    pub about: Option<String>,
}

/// A thin CLI adapter: resolve `--question`/`--question-file`/`--stdin` and `--expires-at`/
/// `--expires-in` down to plain values, then hand off to `ops::open_gate`. The engine logic
/// lives there — an internal caller with a question already in memory (`wake::open_stuck_gate`,
/// `wake::block_on_budget`) calls it directly rather than going through this CLI shape.
pub fn open_gate(args: OpenGateArgs) -> Result<(), OttoError> {
    let question = read_text_arg(args.question.as_deref(), args.question_file.as_deref(), args.stdin, "question")?;
    if args.expires_at.is_some() && args.expires_in.is_some() {
        return Err(OttoError::usage("give at most one of --expires-at or --expires-in"));
    }
    let expires: Option<Timestamp> = match (&args.expires_at, args.expires_in) {
        (Some(at), _) => Some(Timestamp::parse(at)?),
        (None, Some(seconds)) => Some(Timestamp::in_seconds(seconds)),
        (None, None) => None,
    };
    crate::notes::refuse_if_late(&args.id, "gate")?;
    let gate_file_path = super::ops::open_gate_by_wake(&args.id, &args.slug, &question, expires, args.about.as_deref())?;
    println!("{gate_file_path}");
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct CloseGateArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The answer, inline, recorded verbatim
    #[arg(long)]
    pub answer: Option<String>,
    /// Read the answer from this file
    #[arg(long = "answer-file")]
    pub answer_file: Option<String>,
    /// Read the answer from stdin
    #[arg(long)]
    pub stdin: bool,
    /// close an expired gate as unanswered, instead of with an answer
    #[arg(long)]
    pub expired: bool,
    /// The status the run continues in
    #[arg(long, value_enum, default_value = "running")]
    pub status: Status,
}

/// A thin CLI adapter: resolve `--answer`/`--answer-file`/`--stdin`/`--expired` down to a plain
/// `Option<&str>`, then hand off to `ops::close_gate`.
pub fn close_gate(args: CloseGateArgs) -> Result<(), OttoError> {
    let answer: Option<String> = if args.expired {
        if args.answer.is_some() || args.answer_file.is_some() || args.stdin {
            return Err(OttoError::usage("--expired records that nobody answered; do not also pass an answer"));
        }
        None
    } else {
        Some(read_text_arg(args.answer.as_deref(), args.answer_file.as_deref(), args.stdin, "answer")?)
    };
    super::ops::close_gate(&args.id, answer.as_deref(), args.status)
}

#[derive(clap::Args, Debug)]
pub struct ArmTimerArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// ISO-8601 wake time. Give neither this nor `--in` to sleep for the run's own period
    #[arg(long, conflicts_with = "seconds")]
    pub at: Option<String>,
    /// seconds from now — a one-off override of the run's period, for this sleep only
    #[arg(long = "in", value_name = "SECONDS")]
    pub seconds: Option<i64>,
    /// The status to sleep in
    #[arg(long, value_enum, default_value = "sleeping")]
    pub status: Status,
    /// Why, recorded in the journal
    #[arg(long)]
    pub note: Option<String>,
    /// Path, relative to the run dir, to an opt-in script poke runs directly when this sleep
    /// comes due, instead of waking the run — DESIGN.md §8.1. "Nothing new" sleeps again for the
    /// same length of time; anything else wakes the run
    #[arg(long = "check-script")]
    pub check_script: Option<String>,
    /// What this sleep waits on, in a few words: `CI on 3f2a1c0`. Re-arm the same wait with the
    /// same words — it keeps when it started, and its limit
    #[arg(long = "waiting-for", value_name = "WHAT")]
    pub waiting_for: Option<String>,
    /// How long that wait may take in all: `2h`, `1d`. Past it, otto refuses another sleep for it
    /// and the next wake must decide
    #[arg(long = "give-up-after", value_name = "AGE", requires = "waiting_for")]
    pub give_up_after: Option<String>,
}

pub fn arm_timer(args: ArmTimerArgs) -> Result<(), OttoError> {
    if args.at.is_some() && args.seconds.is_some() {
        return Err(OttoError::usage("give at most one of --at or --in"));
    }
    let limit = match &args.give_up_after {
        Some(age) => Some(crate::clock::parse_age(age).ok_or_else(|| {
            OttoError::usage(format!("--give-up-after {age}: give an age like 45m, 2h or 3d"))
        })?),
        None => None,
    };
    let waiting_for = args.waiting_for.as_deref().map(str::trim).filter(|w| !w.is_empty());
    // Only an explicit time is the wake's own; no time at all is the period's sleep.
    let explicit = args.at.is_some() || args.seconds.is_some();
    let wake = match (&args.at, args.seconds) {
        (Some(at), _) => Timestamp::parse(at)?,
        (None, Some(seconds)) => Timestamp::in_seconds(seconds),
        (None, None) => read_run(&args.id)?.period_wake_at(),
    };
    let check = match &args.check_script {
        Some(script) => {
            // A check armed with an explicit sleep asks again at that same gap; with the period's
            // sleep, at the period.
            let retry = explicit.then(|| (wake.dt() - crate::clock::now()).whole_seconds().max(60));
            Some(Check {
                script: script.clone(),
                retry_seconds: retry,
                wake_after: crate::state::DEFAULT_CHECK_WAKE_AFTER,
                consecutive_no_change: 0,
                last_result: None,
                last_at: None,
                last_note: None,
                no_change_total: 0,
                pinned: false,
                set_by_wake: true,
            })
        }
        _ => None,
    };
    let id = args.id.clone();
    let mut overdue = None;
    let kept_pinned = transaction(&id, |path, state| {
        match waiting_for {
            Some(what) => match state.wait.clone().filter(|w| w.what == what) {
                // Refused, and nothing armed: the wake that sees this decides, now.
                Some(wait) if wait.is_overdue() => {
                    let give_up_at = wait.give_up_at.unwrap_or(wait.since);
                    crate::event::record(path, &Event::WaitOverdue { what: wait.what.clone(), since: wait.since, give_up_at })?;
                    overdue = Some(wait);
                    return Ok(false);
                }
                // The same wait: its start and its limit are kept.
                Some(_) => {}
                None => {
                    let give_up_at = limit.map(|d| Timestamp::at(crate::clock::now() + d));
                    crate::event::record(path, &Event::Waiting { what: what.to_string(), give_up_at })?;
                    state.wait = Some(super::Wait { what: what.to_string(), since: Timestamp::now(), give_up_at });
                }
            },
            // A sleep for anything else: whatever the run was waiting on is over.
            None => state.wait = None,
        }
        state.next_wake_at = Some(wake);
        state.armed_wake_at = explicit.then_some(wake);
        state.status = args.status;
        // A standing check outlives any one sleep: keep it, whatever this call asked for.
        let pinned = state.check.as_ref().is_some_and(|c| c.pinned);
        if !pinned {
            state.check = check.clone();
        }
        crate::event::record(path, &Event::TimerArmed { next_wake_at: wake, note: args.note.clone(), cause: None })?;
        Ok(pinned)
    })?;
    if let Some(wait) = overdue {
        return Err(OttoError::conflict(overdue_wait(&wait)));
    }
    println!("{wake}");
    if kept_pinned && check.is_some() {
        eprintln!(
            "otto: kept this run's standing check script; --check-script ignored \
             (a wake replaces its own standing check with `otto state set-check`)"
        );
    }
    Ok(())
}

/// Said to a wake whose wait ran out — refusing its sleep, or at the start of the next wake
/// (`wake::prompt`).
pub fn overdue_wait(wait: &super::Wait) -> String {
    let limit = wait.give_up_at.map(|at| format!(", and the limit set for it passed at {at}")).unwrap_or_default();
    format!(
        "the wait for \"{}\" has run out: waiting since {}{limit}. Don't sleep for it again. Decide what \
         that means — the instructions may say; otherwise ask the person at a gate, with what you \
         waited for and what you saw. If they say to keep waiting, that starts it afresh",
        wait.what, wait.since
    )
}

#[derive(clap::Args, Debug)]
pub struct SetCheckArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Path, relative to the run dir, to an executable script poke runs whenever the run's period
    /// comes due, instead of waking it: exit 0 = nothing new (no wake), anything else = wake
    #[arg(long, value_name = "PATH", required_unless_present = "off")]
    pub script: Option<String>,
    /// The safety net: wake anyway after this many "nothing new" results in a row; 0 turns it off
    #[arg(long = "wake-after", value_name = "N", default_value_t = crate::state::DEFAULT_CHECK_WAKE_AFTER)]
    pub wake_after: u32,
    /// Remove the standing check a wake set; every period wake is a full one again
    #[arg(long, conflicts_with = "script")]
    pub off: bool,
}

/// A wake gives the run a standing check of its own — the wake-side counterpart of `otto check`,
/// for a goal that is mostly watching ("answer any PR questions that appear"). It stands in front
/// of every period wake until a wake replaces or removes it. A person's check wins: this refuses
/// to replace or remove one, and a person setting one later replaces this.
pub fn set_check(args: SetCheckArgs) -> Result<(), OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    if let Some(script) = &args.script {
        let path = crate::paths::run_dir(&id)?.join(script);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| OttoError::usage(format!("cannot read {}: {e}", path.display())))?;
        if !text.starts_with("#!") {
            return Err(OttoError::usage("the check script must start with a #! line — poke runs it directly"));
        }
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)?.permissions().mode();
        if mode & 0o111 == 0 {
            return Err(OttoError::usage(format!("{} is not executable — chmod +x it", path.display())));
        }
    }
    transaction(&id, |path, state| {
        if let Some(existing) = &state.check {
            if !existing.set_by_wake {
                return Err(OttoError::conflict(format!(
                    "a person set this run's check script ({}) with `otto check` — leave it; say in the \
                     handoff if it no longer fits the work",
                    existing.script
                )));
            }
        }
        match &args.script {
            Some(script) => {
                state.check = Some(Check {
                    script: script.clone(),
                    retry_seconds: None,
                    wake_after: args.wake_after,
                    consecutive_no_change: 0,
                    last_result: None,
                    last_at: None,
                    last_note: None,
                    no_change_total: 0,
                    pinned: true,
                    set_by_wake: true,
                });
                crate::event::record(
                    path,
                    &Event::CheckSet { script: script.clone(), wake_after: args.wake_after, by: "wake".to_string() },
                )
            }
            None => {
                let Some(check) = state.check.take() else {
                    return Err(OttoError::conflict(format!("{id} has no check script")));
                };
                crate::event::record(path, &Event::CheckCleared { script: check.script, by: "wake".to_string() })
            }
        }
    })
}

/// Poke's own bookkeeping for an opt-in check script, distinct from `record_spawn` for the same
/// reason that one is (`RunState::spawn_attempts`): a wake rewriting `check` while re-arming its
/// own timer would otherwise clobber poke's no-change streak. A no-change result never reaches
/// the journal — only `changed`/`error` do — so a tight cadence over days doesn't spam it.
///
/// `rearm`: a no-change result the run should sleep on — the wake it stood in front of is put
/// off by the check's retry gap (else the period). False when the safety net is about to wake the
/// run anyway, so the due time stays due.
pub fn record_check(id: &str, result: CheckResult, note: Option<String>, rearm: bool, at: Timestamp) -> Result<(), OttoError> {
    transaction(id, |path, state| {
        let period_due = Timestamp::at(state.policy.period_due(crate::clock::now()));
        let armed = state.wake_armed_timer();
        let mut rearm_to = None;
        let Some(check) = state.check.as_mut() else { return Ok(()) };
        check.last_at = Some(at);
        check.last_note = note.clone();
        match result {
            CheckResult::NoChange => {
                check.consecutive_no_change += 1;
                check.no_change_total += 1;
                if rearm {
                    rearm_to = Some(match check.retry_seconds {
                        Some(seconds) => Timestamp::in_seconds(seconds),
                        None => period_due,
                    });
                }
            }
            CheckResult::Changed | CheckResult::Error => {
                check.consecutive_no_change = 0;
            }
        }
        check.last_result = Some(result);
        let consecutive_no_change = check.consecutive_no_change;
        if !matches!(result, CheckResult::NoChange) {
            crate::event::record(
                path,
                &Event::CheckRan { result, consecutive_no_change, note: note.clone() },
            )?;
        }
        if let Some(next) = rearm_to {
            // A wake's own sleep stays its own across retries, so the rules that keep a person's
            // check and a period change off it keep holding.
            if armed {
                state.armed_wake_at = Some(next);
            }
            state.next_wake_at = Some(next);
        }
        Ok(())
    })
}

#[derive(clap::Args, Debug)]
pub struct MessageArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// What it is: a report to read, a draft for the person to send on, or an update worth knowing
    #[arg(long, value_enum, required = true)]
    pub kind: crate::apps::messages::MessageKind,
    /// What it is in a few words, for a list: "Why refund-policy-qa fails"
    #[arg(long, required = true)]
    pub title: String,
    /// The body, inline: written for a person reading it cold
    #[arg(long)]
    pub body: Option<String>,
    /// Read the body from this file
    #[arg(long = "body-file")]
    pub body_file: Option<String>,
    /// Read the body from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Text for the person to send on to someone else, verbatim — kept apart so it can be copied whole
    #[arg(long, conflicts_with = "draft_file")]
    pub draft: Option<String>,
    /// Read the draft from this file
    #[arg(long = "draft-file")]
    pub draft_file: Option<String>,
    /// A file in the run directory the message points at, relative to it (repeatable)
    #[arg(long = "attach", value_name = "PATH")]
    pub attach: Vec<String>,
    /// The output the message is about — its key, or key@version: the inbox shows it as a card that
    /// opens it, so the message can be the short news and the output the work
    #[arg(long, value_name = "KEY")]
    pub output: Option<String>,
}

/// A wake sends the person something: the result it was asked for, a draft for them to send, news.
pub fn message(args: MessageArgs) -> Result<(), OttoError> {
    let body = read_text_arg(args.body.as_deref(), args.body_file.as_deref(), args.stdin, "body")?;
    let draft = match (&args.draft, &args.draft_file) {
        (Some(text), _) => Some(text.clone()),
        (None, Some(path)) => {
            Some(std::fs::read_to_string(path).map_err(|e| OttoError::usage(format!("cannot read {path}: {e}")))?)
        }
        (None, None) => None,
    };
    let id = crate::paths::resolve_run_id(&args.id)?;
    let open = crate::apps::messages::send(
        &id,
        &crate::apps::messages::Outgoing {
            kind: args.kind,
            title: &args.title,
            body: &body,
            draft: draft.as_deref(),
            attachments: &args.attach,
            output: args.output.as_deref(),
        },
    )?;
    println!("{}", open.file);
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct PublishArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// What it is, for good: a new key is a new output (a report a day: `2026-10-16-refund-policy-qa`);
    /// the same key again is the next version of it (`design`)
    #[arg(long, required_unless_present = "status")]
    pub key: Option<String>,
    /// It is the run's status: where the work stands, for the person, pinned to the run's page. The
    /// same as `--key status`; every publish is its next version
    #[arg(long, conflicts_with_all = ["key", "link", "stage", "about", "draft", "draft_file", "state"])]
    pub status: bool,
    /// What it is in a few words, for a list: "refund-policy-qa: a stale index, not the model"
    #[arg(long, required = true)]
    pub title: String,
    /// The text of this version — a path, or one relative to the run directory (artifacts/design.md)
    #[arg(long, value_name = "PATH")]
    pub file: Option<String>,
    /// Read the text from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Or where the work lives, for work kept elsewhere: a ticket, a PR, a page
    #[arg(long, value_name = "URL")]
    pub link: Option<String>,
    /// Which of the run's declared stages it belongs to (`otto state stages`)
    #[arg(long)]
    pub stage: Option<String>,
    /// What it responds to, usually a link: the thread a question was asked in, the ticket
    #[arg(long)]
    pub about: Option<String>,
    /// Text for the person to send on, verbatim — a reply to the question it is about
    #[arg(long, conflicts_with = "draft_file")]
    pub draft: Option<String>,
    /// Read the draft from this file
    #[arg(long = "draft-file", value_name = "PATH")]
    pub draft_file: Option<String>,
    /// A summary of the file, for a document over a page (500 words): the page opens on it, with
    /// the whole a click away. The same file again with a summary adds it to that version
    #[arg(long = "summary-file", value_name = "PATH")]
    pub summary_file: Option<String>,
    /// Whether it waits on the person; an output with a draft waits until they deal with it
    #[arg(long, value_enum)]
    pub state: Option<crate::apps::outputs::OutputState>,
}

/// A wake keeps something it made where the person can find it again: the run's page lists it
/// under "Its work", every version of it.
pub fn publish(args: PublishArgs) -> Result<(), OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    // A wake runs in its working directory, and its artifacts are in the run directory: either is
    // where a relative path can mean.
    let read_text = |file: &str| -> Result<String, OttoError> {
        let given = std::path::Path::new(file);
        let run_dir = crate::paths::run_dir(&id)?;
        let found = if given.is_file() { given.to_path_buf() } else { run_dir.join(given) };
        // Shown to the person, so a link is followed, and only to somewhere the run already has.
        let linked = found.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())
            || crate::state::links::link_in_run_dir(&found).is_some();
        if linked && !crate::state::links::in_reach(&run_dir, &crate::state::read_state(&run_dir)?, &found) {
            return Err(OttoError::usage(format!(
                "cannot publish {file}: it is a link that leads outside the run directory, the run's workdir and the \
                 repos it may write — copy the file in instead"
            )));
        }
        let bytes = std::fs::read(&found).map_err(|e| OttoError::usage(format!("cannot read {file}: {e}")))?;
        String::from_utf8(bytes)
            .map_err(|_| OttoError::usage(format!("{file} is not text — publish text a person reads, or --link to where the file lives")))
    };
    let text = match (&args.file, args.stdin) {
        (Some(_), true) => return Err(OttoError::usage("give --file or --stdin, not both")),
        (Some(file), false) => {
            let ext = std::path::Path::new(file).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
            Some((read_text(file)?, ext))
        }
        (None, true) => {
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
            Some((buf, "md".to_string()))
        }
        (None, false) => None,
    };
    let draft = match (&args.draft, &args.draft_file) {
        (Some(text), _) => Some(text.clone()),
        (None, Some(path)) => {
            Some(std::fs::read_to_string(path).map_err(|e| OttoError::usage(format!("cannot read {path}: {e}")))?)
        }
        (None, None) => None,
    };
    let summary = args.summary_file.as_deref().map(read_text).transpose()?;
    let out = crate::apps::outputs::publish(
        &id,
        &crate::apps::outputs::Publish {
            key: if args.status { crate::apps::outputs::STATUS_KEY } else { args.key.as_deref().unwrap_or_default() },
            title: &args.title,
            text: text.as_ref().map(|(t, e)| (t.as_str(), e.as_str())),
            link: args.link.as_deref(),
            stage: args.stage.as_deref(),
            about: args.about.as_deref(),
            draft: draft.as_deref(),
            summary: summary.as_deref(),
            state: args.state,
        },
    )?;
    if out.summary_added {
        let what = if out.summary_replaced { "summary replaced with this one" } else { "summary added" };
        println!("{}@{}: {what} — the text is the same, so no new version", out.key, out.version);
    } else if out.unchanged {
        println!("{}@{} unchanged — the same as its latest version, so no new one", out.key, out.version);
    } else {
        println!("{}@{}", out.key, out.version);
    }
    match (out.words, &out.summary) {
        (Some(words), None) if words > crate::apps::outputs::PAGE_WORDS => println!(
            "It is {words} words, over a page, and has no summary: write one a person can read in a minute, and publish \
             the same file again with --summary-file. The page opens on the summary."
        ),
        _ => {}
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct StagesArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The steps the work moves through, in order: Research Design Plan
    #[arg(required = true, num_args = 1..)]
    pub stages: Vec<String>,
}

/// Declare the stages a run's work moves through; its page shows them as a track.
pub fn stages(args: StagesArgs) -> Result<(), OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    let stages = crate::apps::outputs::set_stages(&id, &args.stages)?;
    println!("{}", stages.join(" → "));
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct OutputStateArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The output's key
    pub key: String,
    /// waiting, done, or dropped (not needed any more)
    #[arg(value_enum)]
    pub state: crate::apps::outputs::OutputState,
    /// Why, in a few words: "Sam answered it in the thread"
    #[arg(long)]
    pub note: Option<String>,
}

/// A wake says an output no longer waits on the person — someone else answered the question its
/// draft was for — or waits again.
pub fn output_state(args: OutputStateArgs) -> Result<(), OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    let out = crate::apps::outputs::set_state(&id, &args.key, args.state, args.note.as_deref(), "wake")?;
    println!("{} {}", out.key, args.state.as_str());
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct FeedbackArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// In your own words: what got in the way, what you did about it, and what would have helped
    #[arg(long)]
    pub body: Option<String>,
    /// Read it from this file
    #[arg(long = "body-file")]
    pub body_file: Option<String>,
    /// Read it from stdin
    #[arg(long)]
    pub stdin: bool,
}

/// A wake tells otto's maker what got in its way (`crate::apps::feedback`). Never fails: whatever happens
/// it says so and exits 0, so a report can never cost the work.
pub fn feedback(args: FeedbackArgs) -> Result<(), OttoError> {
    let sent = read_text_arg(args.body.as_deref(), args.body_file.as_deref(), args.stdin, "body")
        .and_then(|text| crate::apps::feedback::send(&args.id, &text));
    match sent {
        Ok(report) => println!("otto: kept as feedback {} — thank you. Nothing to wait for; carry on with the work", report.id),
        Err(e) => eprintln!("otto: not kept: {} — carry on with the work", e.message),
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct AssignArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The file saying what to build: what should change, and how you'd know it had
    #[arg(long)]
    pub file: String,
}

/// The run a person named as the driver files work for the run building otto (`crate::apps::feedback`).
/// Unlike `feedback`, every refusal is a real failure: this is the run's work, not a side channel.
pub fn assign(args: AssignArgs) -> Result<(), OttoError> {
    let text = read_text_arg(None, Some(&args.file), false, "file")?;
    let caller = std::env::var("OTTO_RUN_ID").ok();
    let report = crate::apps::feedback::assign(&args.id, caller.as_deref(), &text)?;
    println!("filed as report {}, marked as from {}", report.id, crate::paths::label_of(&report.run));
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct TickArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// something changed that otto can't see — a reply posted, a ticket moved — so this wake moved
    /// the run. otto sees commits, outputs, messages, the todo, facts and the phase for itself
    #[arg(long)]
    pub progress: bool,
    /// What this tick saw, recorded in the journal
    #[arg(long)]
    pub note: Option<String>,
}

/// What a look found, for the journal. otto counts the wakes that change nothing itself, at the end
/// of each (`progress`), so a wake that never ticks counts too and a plain `tick` adds nothing to
/// the count. `--progress` is the wake's word that this one moved the run where otto can't see.
pub fn tick(args: TickArgs) -> Result<(), OttoError> {
    let mut count = 0u32;
    let mut limit = 24i64;
    let id = args.id.clone();
    transaction(&id, |path, state| {
        if args.progress {
            match state.wake.as_ref().filter(|w| w.outcome.is_none()).map(|w| w.n) {
                // Counted when the wake ends, with what otto sees (`progress::account`).
                Some(n) => state.said_progress = Some(n),
                // A person, by hand.
                None => state.ticks_without_progress = 0,
            }
        }
        count = if args.progress { 0 } else { state.ticks_without_progress };
        // A configured `0` must stay 0, distinct from "absent → default 24" — Python's
        // `or 24` bug conflated the two. `Policy`'s own default supplies the 24; this just
        // reads it back.
        //
        // A perpetual run is never exhausted: watching and finding nothing is its job, not a stall.
        // The guard once asked a live queue-watcher whether to keep watching an empty queue, and the
        // question sat unanswered for ten days with the run doing nothing.
        limit = if state.policy.perpetual { 0 } else { state.policy.max_ticks_without_progress };
        let note = args.note.clone();
        crate::event::record(
            path,
            &if args.progress {
                Event::Tick { ticks_without_progress: count, note }
            } else {
                Event::NoopTick { ticks_without_progress: count, note }
            },
        )
    })?;
    // Whether this wake is the one that stops the run, if it changes nothing otto can see.
    let exhausted = !args.progress && limit > 0 && i64::from(count) + 1 >= limit;
    println!(
        "{}",
        serde_json::to_string(&json!({"ticksWithoutProgress": count, "limit": limit, "exhausted": exhausted}))?
    );
    Ok(())
}

pub fn due() -> Result<(), OttoError> {
    for entry in read_all_runs()? {
        let super::RunEntry::Readable(state) = entry else { continue };
        if state.status.is_terminal() {
            continue;
        }
        let Some(wake) = state.next_wake_at else { continue };
        if wake.is_past() {
            println!("{}\t{wake}\t{}", state.id, status_str(state.status));
        }
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct HandoffArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// Read the new handoff from this file
    #[arg(long)]
    pub file: Option<String>,
    /// Read the new handoff from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Replace only this section's body (`--section "Next wake must"`) with what is read, keeping
    /// the rest of handoff.md. Only once this wake has written the whole handoff
    #[arg(long, value_name = "NAME")]
    pub section: Option<String>,
}

/// Rewrite `handoff.md` — the only thing the next wake gets for free.
///
/// The cap is **enforced here and refused loudly**, which v1's `brief` never did. With no
/// context reuse between wakes this file is re-read on every single wake, so unchecked
/// growth is multiplied by the number of wakes and quietly turns a long run quadratic. A
/// handoff that no longer fits is a signal that the run needs a ledger artifact, not a
/// bigger cap — so failing is the useful behaviour, and truncating would be the harmful one
/// (it would silently drop whatever the wake thought mattered most, which is usually last).
pub fn handoff(args: HandoffArgs) -> Result<(), OttoError> {
    let text = read_text_arg(None, args.file.as_deref(), args.stdin, "handoff")?;
    let path = crate::paths::run_dir(&args.id)?;
    let state = read_run(&args.id).ok();
    let cap = state.as_ref().map(|state| state.policy.handoff_max_bytes).unwrap_or(HANDOFF_MAX_BYTES as u64) as usize;
    let text = match &args.section {
        None => text,
        Some(name) => {
            let file = path.join(HANDOFF_FILE);
            // A section rewritten into a handoff from an earlier wake would pass the freshness check
            // and send the next wake in on every other section's stale account.
            let started = state.as_ref().and_then(|state| state.wake.as_ref()).filter(|wake| wake.outcome.is_none());
            let written = std::fs::metadata(&file).and_then(|meta| meta.modified()).ok();
            if let (Some(wake), Some(written)) = (started, written) {
                if written + std::time::Duration::from_secs(2) < std::time::SystemTime::from(wake.started_at.dt()) {
                    return Err(OttoError::usage(
                        "handoff refused: --section replaces one section of a handoff this wake already \
                         wrote, and handoff.md still dates from before this wake started. Write the whole \
                         handoff first, then fix a section",
                    ));
                }
            }
            let current = std::fs::read_to_string(&file).unwrap_or_default();
            crate::core::replace_handoff_section(&current, name, &text).ok_or_else(|| {
                OttoError::usage(format!(
                    "handoff refused: handoff.md has no `## {name}` section to replace. A handoff has these \
                     sections: {}",
                    crate::core::HANDOFF_SECTIONS.join(", ")
                ))
            })?
        }
    };
    let text = if text.ends_with('\n') { text } else { format!("{text}\n") };
    // An empty handoff is nearly always a pipe whose writer failed upstream: accepting it would
    // replace the last good handoff with nothing, silently, and send the next wake in blind.
    let missing = crate::core::missing_handoff_sections(&text);
    let refusal = if text.trim().is_empty() {
        Some(
            "handoff refused: it is empty, so handoff.md was left as it was. If you piped it in, \
             whatever wrote it failed or printed nothing: write the handoff to a file and pass --file"
                .to_string(),
        )
    } else if !missing.is_empty() {
        Some(format!(
            "handoff refused: it has no {} section, so handoff.md was left as it was. A handoff has \
             these sections, each a `## ` heading: {}",
            missing.iter().map(|name| format!("`## {name}`")).collect::<Vec<_>>().join(", "),
            crate::core::HANDOFF_SECTIONS.join(", ")
        ))
    } else if cap > 0 && text.len() > cap {
        Some(format!(
            "handoff is {} bytes, cap is {cap} — put what accumulates in an artifact ledger and \
             keep the handoff to what the next wake needs to start",
            text.len()
        ))
    } else {
        // Refused like the cap, for the same reason: the wake that wrote it is still there to fix it.
        crate::plain::check_handoff(&text).map(|why| format!("handoff refused: {why}"))
    };
    let _lock = RunLock::acquire(&path)?;
    if let Some(why) = refusal {
        crate::event::record(&path, &Event::HandoffRefused { reason: why.clone() })?;
        return Err(OttoError::usage(why));
    }
    write_atomic(&path.join(HANDOFF_FILE), &text)
}

#[derive(clap::Args, Debug)]
pub struct LogArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The event name (`error`, `decision`, anything the instructions use)
    #[arg(long, required = true)]
    pub event: String,
    /// A one-line message
    #[arg(long)]
    pub message: Option<String>,
    /// Extra fields (repeatable). Values parse as JSON when they can
    #[arg(long = "data", value_name = "K=V")]
    pub data: Vec<String>,
}

pub fn log(args: LogArgs) -> Result<(), OttoError> {
    let data = parse_kv(&args.data, "--data")?;
    let path = crate::paths::run_dir(&args.id)?;
    let _lock = RunLock::acquire(&path)?;
    let mut fields = Map::new();
    fields.insert("message".into(), args.message.map(Value::String).unwrap_or(Value::Null));
    for (k, v) in data {
        fields.insert(k, v);
    }
    journal(&path, &args.event, Value::Object(fields))
}

#[derive(clap::Args, Debug)]
pub struct TailArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// How many of the last journal lines to print
    #[arg(long, default_value_t = 20)]
    pub lines: usize,
}

pub fn tail(args: TailArgs) -> Result<(), OttoError> {
    let path = crate::paths::run_dir(&args.id)?;
    let text = crate::state::links::read_to_string(path.join("journal.jsonl"))?;
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(args.lines);
    for line in &lines[start..] {
        println!("{line}");
    }
    Ok(())
}

/// Creates a run with a known, explicit id — so tests never have to capture stdout to
/// learn what `init` picked. Every field but `id` and `goal` is `InitArgs::default()`; a test
/// that needs something else builds its own `InitArgs { ..Default::default() }` instead.
#[cfg(test)]
pub(crate) fn test_init(id: &str, goal: &str) -> Result<(), OttoError> {
    init(InitArgs {
        goal: goal.to_string(),
        id: Some(id.to_string()),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    /// `otto run --dry-run` rests on this: everything about a run can be decided without a
    /// directory existing. It is also what makes a refusal clean — `--budget-usd` used to be
    /// refused *after* `gates/` and `artifacts/` had been created.
    #[test]
    fn planning_a_run_writes_nothing_and_a_refused_run_leaves_nothing() {
        let _h = crate::paths::test_support::TempHome::new();
        let planned = super::plan_run(&super::InitArgs {
            goal: "a goal".into(),
            name: Some("planned".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!((planned.state.id.as_str(), planned.state.name.as_str()), ("1", "planned"));
        assert!(!planned.path.exists(), "planning must not create the run directory");
        assert!(crate::paths::all_run_ids().is_empty());

        let err = super::init_run(super::InitArgs { goal: "a goal".into(), budget_usd: 5.0, ..Default::default() })
            .expect_err("a dollar budget is refused");
        assert!(err.to_string().contains("--budget-usd"));
        assert!(crate::paths::all_run_ids().is_empty(), "a refused run must leave no directory");
        assert!(std::fs::read_dir(crate::paths::runs_dir()).map(|d| d.count() == 0).unwrap_or(true), "not even an empty one");
    }

    /// Naming a phase with a gate open leaves the run waiting on the gate; naming one with none
    /// open, or saying the status outright, works as it always has.
    #[test]
    fn set_phase_leaves_an_open_gate_s_status_alone_unless_told() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-phase", "a goal").unwrap();
        let phase = |name: &str, status: Option<Status>| {
            super::set_phase(super::SetPhaseArgs { id: "s-phase".into(), phase: name.into(), status, note: None }).unwrap();
            super::read_run("s-phase").unwrap().status
        };
        assert_eq!(phase("plan", None), Status::Running);

        crate::state::ops::open_gate("s-phase", "plan-review", "Approve the plan?", None).unwrap();
        assert_eq!(super::read_run("s-phase").unwrap().status, Status::AwaitingHuman);
        assert_eq!(phase("review", None), Status::AwaitingHuman, "the question is still open");
        assert_eq!(super::read_run("s-phase").unwrap().phase, "review");
        assert_eq!(phase("review", Some(Status::Running)), Status::Running, "said outright, it is done");
    }

    /// `done` is never refused for an open todo item — only journaled with the items, so the
    /// record says what the run claimed to finish without.
    #[test]
    fn done_with_todo_items_open_is_journaled_with_them() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-todo", "a goal").unwrap();
        let dir = crate::paths::run_dir("s-todo").unwrap();
        let journal = || std::fs::read_to_string(dir.join("journal.jsonl")).unwrap();
        std::fs::write(dir.join(crate::todo::TODO_FILE), "- [x] land\n- [ ] cleanup\n- [-] babysit — no PR host\n").unwrap();

        super::set_status(super::SetStatusArgs { id: "s-todo".into(), status: Status::Running, reason: None, because: None })
            .unwrap();
        assert!(!journal().contains("leftOpen"), "only `done` claims the work is finished");

        super::set_status(super::SetStatusArgs { id: "s-todo".into(), status: Status::Done, reason: None, because: None })
            .unwrap();
        let state = super::read_run("s-todo").unwrap();
        assert_eq!(state.done_claim.unwrap().left_open, vec!["cleanup".to_string()], "the claim carries them");
        assert!(journal().contains(r#""leftOpen":["cleanup"]"#), "got: {}", journal());
    }

    /// A registered app's done blockers join the claim's `left_open`; with no apps, only the todo.
    #[test]
    fn an_app_s_done_blockers_join_the_claim() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        for (id, apps, want) in [
            ("s-noapps", &[][..], vec![]),
            ("s-stub", &[&crate::app::tests::Stub as &dyn crate::app::App][..], vec!["the stub's work".to_string()]),
        ] {
            super::test_init(id, "a goal").unwrap();
            super::set_status_with(apps, super::SetStatusArgs { id: id.into(), status: Status::Done, reason: None, because: None })
                .unwrap();
            assert_eq!(super::read_run(id).unwrap().done_claim.unwrap().left_open, want, "{id}");
        }
    }

    /// Put the run's latest wake at `n`, as if wake `n` were the one calling.
    fn as_wake(id: &str, n: u32) {
        super::transaction(id, |_p, state| {
            state.wake = Some(crate::state::Wake {
                n,
                started_at: super::Timestamp::now(),
                deadline_at: super::Timestamp::in_minutes(45),
                launcher: "claude".into(),
                pid: None,
                session: None,
                outcome: None,
            });
            Ok(())
        })
        .unwrap();
    }

    fn done(id: &str, reason: &str) -> Result<(), super::OttoError> {
        super::set_status(super::SetStatusArgs {
            id: id.into(),
            status: super::Status::Done,
            reason: Some(reason.into()),
            because: None,
        })
    }

    fn verify(id: &str, confirm: bool, reason: &str) -> Result<(), super::OttoError> {
        super::verify(super::VerifyArgs { id: id.into(), confirm, reopen: !confirm, reason: reason.into() })
    }

    fn events(id: &str) -> Vec<String> {
        let text = std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap();
        text.lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v.get("event").and_then(|e| e.as_str()).map(str::to_string))
            .collect()
    }

    /// `done` is the one stop nothing comes back from, so a wake saying it is a claim: due now, and
    /// the run is done only when a different wake has checked.
    #[test]
    fn a_wake_s_done_is_a_claim_a_different_wake_confirms() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-claim", "a goal").unwrap();
        as_wake("s-claim", 3);

        done("s-claim", "merged and cleaned up").unwrap();
        let state = super::read_run("s-claim").unwrap();
        assert_eq!(state.status, Status::Sleeping, "not done yet");
        assert!(state.next_wake_at.is_some_and(|t| t.dt() <= crate::clock::now()), "checked straight away");
        let claim = state.done_claim.unwrap();
        assert_eq!((claim.by_wake, claim.reason.as_deref()), (3, Some("merged and cleaned up")));
        assert!(events("s-claim").contains(&"done-claimed".to_string()));
        assert!(!events("s-claim").contains(&"status-changed".to_string()), "the status hasn't really changed");

        let again = done("s-claim", "really done").unwrap_err();
        assert_eq!(again.code, 2, "one claim at a time: {}", again.message);
        let own = verify("s-claim", true, "looks fine to me").unwrap_err();
        assert_eq!(own.code, 2, "the wake that claimed it cannot confirm it");
        assert!(own.message.contains("cannot check it"), "{}", own.message);

        as_wake("s-claim", 4);
        verify("s-claim", true, "origin/main has it; git worktree list shows only the main checkout").unwrap();
        let state = super::read_run("s-claim").unwrap();
        assert_eq!(state.status, Status::Done);
        assert!(state.done_claim.is_none() && state.next_wake_at.is_none());
        let verdict = state.last_verdict.unwrap();
        assert!(verdict.confirmed && verdict.wake == 4);
        let events = events("s-claim");
        let at = events.iter().position(|e| e == "done-verified").expect("done-verified");
        assert_eq!(events[at + 1], "status-changed", "the real status change follows the verdict");
    }

    /// A check that finds the claim doesn't hold sends the run straight back to work, and says why.
    #[test]
    fn a_check_that_reopens_puts_the_run_back_to_work_now() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-reopen", "a goal").unwrap();
        as_wake("s-reopen", 1);
        done("s-reopen", "merged").unwrap();
        as_wake("s-reopen", 2);
        verify("s-reopen", false, "the worktree at /w/x is still there").unwrap();

        let state = super::read_run("s-reopen").unwrap();
        assert_eq!(state.status, Status::Sleeping);
        assert!(state.next_wake_at.is_some_and(|t| t.dt() <= crate::clock::now()), "back to work now, not next period");
        assert!(state.done_claim.is_none());
        assert_eq!(state.done_reopens, 1);
        let verdict = state.last_verdict.unwrap();
        assert!(!verdict.confirmed && verdict.reason == "the worktree at /w/x is still there");
        assert!(events("s-reopen").contains(&"done-reopened".to_string()));

        let nothing = verify("s-reopen", true, "fine").unwrap_err();
        assert_eq!(nothing.code, 2, "there is no claim left to answer");
    }

    /// The bound: past `maxDoneReopens`, the run stops and asks rather than looping, and the
    /// person's answer starts a fresh allowance.
    #[test]
    fn reopening_too_often_blocks_the_run_on_a_question() {
        use super::super::{BlockedCause, Status};
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-loop", "a goal").unwrap();
        let mut n = 0;
        for round in 1..=3 {
            n += 1;
            as_wake("s-loop", n);
            done("s-loop", "done now").unwrap();
            n += 1;
            as_wake("s-loop", n);
            verify("s-loop", false, &format!("still missing, round {round}")).unwrap();
            let state = super::read_run("s-loop").unwrap();
            if round < 3 {
                assert_eq!(state.status, Status::Sleeping, "round {round} is within the allowance");
            } else {
                assert_eq!(state.status, Status::Blocked);
                assert_eq!(state.blocked.as_ref().unwrap().cause, BlockedCause::Unverified);
                assert_eq!(state.gate.as_ref().unwrap().slug, "keeps-saying-done");
                assert_eq!(state.done_reopens, 0, "the person's answer comes with a fresh allowance");
                let question =
                    std::fs::read_to_string(crate::paths::run_dir("s-loop").unwrap().join(&state.gate.unwrap().file))
                        .unwrap();
                assert!(question.contains("still missing, round 3"), "{question}");
                assert!(question.contains("## Options"));
            }
        }
    }

    /// `verifyDone=false`: done is done, on the word of the wake that said it.
    #[test]
    fn with_verification_off_done_is_done() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-trust", "a goal").unwrap();
        super::transaction("s-trust", |_p, state| {
            state.policy.set("verifyDone".into(), serde_json::json!(false));
            Ok(())
        })
        .unwrap();
        done("s-trust", "finished").unwrap();
        let state = super::read_run("s-trust").unwrap();
        assert_eq!(state.status, Status::Done);
        assert!(state.done_claim.is_none());
    }

    /// However the run ends, a claim does not outlive it — or a resumed run's next wake would be a
    /// checker of work nobody is claiming any more.
    #[test]
    fn a_run_that_ends_drops_its_claim() {
        use super::super::Status;
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-drop", "a goal").unwrap();
        done("s-drop", "finished").unwrap();
        super::set_status(super::SetStatusArgs { id: "s-drop".into(), status: Status::Stopped, reason: None, because: None })
            .unwrap();
        assert!(super::read_run("s-drop").unwrap().done_claim.is_none());
    }

    /// `set-status --status blocked` from a wake carries a cause, said or inferred, and the
    /// cause does not outlive the status.
    #[test]
    fn blocking_records_why_and_leaving_blocked_forgets_it() {
        use super::super::{BlockedCause, Status};
        let _h = crate::paths::test_support::TempHome::new();
        super::test_init("s-why", "a goal").unwrap();

        // Nothing said, counter not tripped: the instructions decided.
        super::set_status(super::SetStatusArgs {
            id: "s-why".into(),
            status: Status::Blocked,
            reason: Some("gh cannot reach the PR host".into()),
            because: None,
        })
        .unwrap();
        let state = super::read_run("s-why").unwrap();
        let blocked = state.blocked.as_ref().expect("blocked says why");
        assert_eq!(blocked.cause, BlockedCause::Instructions);
        assert_eq!(blocked.detail.as_deref(), Some("gh cannot reach the PR host"));
        let journal = std::fs::read_to_string(crate::paths::run_dir("s-why").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""because":"instructions""#), "got: {journal}");

        // Moving on clears it, whichever write did the moving.
        super::set_status(super::SetStatusArgs { id: "s-why".into(), status: Status::Running, reason: None, because: None })
            .unwrap();
        assert!(super::read_run("s-why").unwrap().blocked.is_none());

        // Counter tripped and nothing said: the stall guard is what happened.
        super::super::transaction("s-why", |_p, state| {
            state.ticks_without_progress = 24;
            Ok(())
        })
        .unwrap();
        super::set_status(super::SetStatusArgs { id: "s-why".into(), status: Status::Blocked, reason: None, because: None })
            .unwrap();
        assert_eq!(super::read_run("s-why").unwrap().blocked.unwrap().cause, BlockedCause::Stall);

        // Said explicitly, it wins over inference.
        super::set_status(super::SetStatusArgs {
            id: "s-why".into(),
            status: Status::Blocked,
            reason: None,
            because: Some(BlockedCause::Instructions),
        })
        .unwrap();
        assert_eq!(super::read_run("s-why").unwrap().blocked.unwrap().cause, BlockedCause::Instructions);
    }

    use super::*;
    use crate::paths::test_support::TempHome;

    /// The person-facing sections are refused in otto's words, like a handoff past its cap — and
    /// nothing is written, so the wake still has the chance to say it plainly.
    #[test]
    fn a_handoff_that_talks_to_the_person_in_otto_s_words_is_refused() {
        let _home = TempHome::new();
        test_init("h-plain", "a goal").unwrap();
        let dir = crate::paths::run_dir("h-plain").unwrap();
        let before = std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap();
        let write = |text: &str| {
            let file = dir.join("artifacts/next-handoff.md");
            std::fs::write(&file, text).unwrap();
            handoff(HandoffArgs { id: "h-plain".into(), file: Some(file.display().to_string()), stdin: false, section: None })
        };
        let err = write(&whole_handoff("Wake 3: queue empty, ticked.")).expect_err("refused");
        assert_eq!(err.code, 1);
        assert!(err.to_string().contains("\"wake\""), "says which words: {err}");
        assert_eq!(std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(), before, "nothing written");
        write(&whole_handoff("The queue is empty; next look in an hour.")).unwrap();
    }

    /// A handoff with every section, saying `where` under `## Where this is`.
    fn whole_handoff(r#where: &str) -> String {
        format!(
            "# h · working · wake 3\n## Goal\na goal\n## Where this is\n{where}\n## Decided\nNothing.\n\
             ## This wake did\nTicked.\n## Next wake must\nTick.\n## Needs\nnothing\n## Don't re-derive\nNothing.\n"
        )
    }

    /// An empty handoff — a pipe whose writer failed upstream — is refused, and the last good one
    /// stays. Before, it replaced handoff.md with a single newline and exited 0 (report 78).
    #[test]
    fn an_empty_handoff_is_refused_and_the_last_one_kept() {
        let _home = TempHome::new();
        test_init("h-empty", "a goal").unwrap();
        let dir = crate::paths::run_dir("h-empty").unwrap();
        let before = std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap();
        let file = dir.join("artifacts/next-handoff.md");
        for text in ["", "\n", "  \n\t\n"] {
            std::fs::write(&file, text).unwrap();
            let err = handoff(HandoffArgs { id: "h-empty".into(), file: Some(file.display().to_string()), stdin: false, section: None })
                .expect_err("an empty handoff is refused");
            assert_eq!(err.code, 1);
            assert!(err.to_string().contains("empty"), "says it is empty: {err}");
            assert!(err.to_string().contains("left as it was"), "says nothing was written: {err}");
            assert_eq!(std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(), before, "nothing written for {text:?}");
        }
    }

    /// A handoff missing a section is refused, naming what is missing; one with every section,
    /// headings carrying extra words or a curly apostrophe, goes through.
    #[test]
    fn a_handoff_missing_a_section_is_refused_naming_it() {
        let _home = TempHome::new();
        test_init("h-sections", "a goal").unwrap();
        let dir = crate::paths::run_dir("h-sections").unwrap();
        let before = std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap();
        let file = dir.join("artifacts/next-handoff.md");
        let write = |text: &str| {
            std::fs::write(&file, text).unwrap();
            handoff(HandoffArgs { id: "h-sections".into(), file: Some(file.display().to_string()), stdin: false, section: None })
        };
        let err = write("oops\n").expect_err("no sections at all");
        assert!(err.to_string().contains("`## Goal`") && err.to_string().contains("`## Don't re-derive`"), "{err}");
        let err = write(&whole_handoff("Here.").replace("## Needs\nnothing\n", "")).expect_err("no Needs");
        assert!(err.to_string().contains("no `## Needs` section"), "names only what is missing: {err}");
        assert!(!err.to_string().contains("`## Goal`"), "names only what is missing: {err}");
        assert_eq!(std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(), before, "nothing written");
        let loose = whole_handoff("Here.")
            .replace("## Goal\n", "## Goal            — copied verbatim\n")
            .replace("## Don't re-derive", "### Don\u{2019}t re-derive");
        write(&loose).expect("every section is there");
        assert_eq!(std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(), loose);
    }

    /// `--section` replaces one section of the handoff this wake wrote, and every check still runs
    /// on the whole. Before, a one-line fix meant piping the whole file back (report 19).
    #[test]
    fn a_section_replaces_only_its_body_once_this_wake_wrote_the_handoff() {
        let _home = TempHome::new();
        test_init("h-section", "a goal").unwrap();
        let dir = crate::paths::run_dir("h-section").unwrap();
        transaction("h-section", |_p, state| {
            let now = Timestamp::now();
            state.wake = Some(crate::state::Wake {
                n: 3,
                started_at: now,
                deadline_at: now,
                launcher: "claude".into(),
                pid: None,
                session: None,
                outcome: None,
            });
            Ok(())
        })
        .unwrap();
        let file = dir.join("artifacts/next-handoff.md");
        let write = |text: &str, section: Option<&str>| {
            std::fs::write(&file, text).unwrap();
            handoff(HandoffArgs {
                id: "h-section".into(),
                file: Some(file.display().to_string()),
                stdin: false,
                section: section.map(str::to_string),
            })
        };
        let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(dir.join(HANDOFF_FILE)).unwrap().set_modified(stale).unwrap();
        let before = std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap();
        let err = write("Run the suite.\n", Some("Next wake must")).expect_err("the handoff is an earlier wake's");
        assert!(err.to_string().contains("Write the whole handoff first"), "{err}");
        assert_eq!(std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(), before, "nothing written");

        write(&whole_handoff("Here."), None).unwrap();
        write("Run the suite.\nThen submit it.\n", Some("next wake must")).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(),
            whole_handoff("Here.").replace("## Next wake must\nTick.\n", "## Next wake must\nRun the suite.\nThen submit it.\n")
        );

        let after = std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap();
        let err = write("Wake 4 ticks.\n", Some("Where this is")).expect_err("otto's words, as for a whole handoff");
        assert!(err.to_string().contains("\"wake\""), "{err}");
        let err = write("x\n", Some("Risks")).expect_err("no such section");
        assert!(err.to_string().contains("no `## Risks` section"), "{err}");
        assert_eq!(std::fs::read_to_string(dir.join(HANDOFF_FILE)).unwrap(), after, "nothing written");
    }

    /// Watching and finding nothing is a perpetual run's job, so its ticks never run out.
    #[test]
    fn a_perpetual_run_is_never_exhausted_by_quiet_ticks() {
        let _home = TempHome::new();
        init(InitArgs { goal: "watch".into(), id: Some("t-watch".into()), perpetual: true, ..Default::default() }).unwrap();
        transaction("t-watch", |_p, state| {
            state.ticks_without_progress = 500;
            Ok(())
        })
        .unwrap();
        let state = read_run("t-watch").unwrap();
        assert_eq!(state.inferred_block_cause(), BlockedCause::Instructions, "no stall guard to have tripped");
    }

    /// Runs are numbered in order, and a number is never handed out twice — not even after the
    /// run that had it is removed, since old gates and journal lines still name it.
    #[test]
    fn runs_are_numbered_and_numbers_are_never_reused() {
        let _home = TempHome::new();
        let first = init_run(InitArgs { goal: "a goal".into(), name: Some("one".into()), ..Default::default() }).unwrap();
        let second = init_run(InitArgs { goal: "a goal".into(), name: Some("two".into()), ..Default::default() }).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("1", "2"));
        std::fs::remove_dir_all(crate::paths::runs_dir().join(&second)).unwrap();
        let third = init_run(InitArgs { goal: "a goal".into(), name: Some("three".into()), ..Default::default() }).unwrap();
        assert_eq!(third, "3");
        assert_eq!(read_run("three").unwrap().id, "3");
    }

    /// A wrapped skill claude can't find by name is refused at creation, as a missing
    /// `--instructions` file is, saying where it looked — not left for the first wake to find out.
    /// Anywhere claude would find it counts: the user's skills, the working directory's, or a
    /// command. A plugin's skill isn't otto's to look for.
    #[test]
    fn a_wrapped_skill_must_be_installed() {
        let home = TempHome::new();
        let work = home.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let init = |skill: &str| InitArgs {
            goal: "a goal".into(),
            skill: Some(skill.into()),
            workdir: Some(work.display().to_string()),
            ..Default::default()
        };
        let err = init_run(init("legenda-curate")).expect_err("not installed anywhere");
        let said = err.to_string();
        assert!(said.contains("--skill legenda-curate isn't installed"), "{said}");
        assert!(said.contains(&home.path().join(".claude/skills/legenda-curate/SKILL.md").display().to_string()), "{said}");
        assert!(said.contains("--instructions"), "names the other way in: {said}");
        assert!(crate::paths::all_run_ids().is_empty(), "a refused run leaves nothing behind");

        let file = |dir: std::path::PathBuf, name: &str| {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(name), "---\nname: x\n---\nbody").unwrap();
        };
        file(home.path().join(".claude/skills/legenda-curate"), "SKILL.md");
        init_run(init("legenda-curate")).expect("the user's own skill");
        file(work.join(".claude/skills/local"), "SKILL.md");
        init_run(init("local")).expect("the working directory's skill");
        file(home.path().join(".claude/commands"), "tidy.md");
        init_run(init("tidy")).expect("a command, invoked the same way");
        init_run(init("some-plugin:skill")).expect("a plugin's skill is not looked for");
    }

    /// A name given is the name you get, or a refusal saying who has it. A name made up gets a
    /// suffix instead — retrying the same goal is the common case.
    #[test]
    fn a_given_name_must_be_free_and_a_made_up_one_is_suffixed() {
        let _home = TempHome::new();
        init_run(InitArgs { goal: "watch the deploy please".into(), name: Some("Deploy Watch".into()), ..Default::default() }).unwrap();
        assert_eq!(read_run("1").unwrap().name, "deploy-watch");
        let err = init_run(InitArgs { goal: "x".into(), name: Some("deploy-watch".into()), ..Default::default() })
            .expect_err("taken");
        assert!(err.to_string().contains("#1 deploy-watch"), "got: {err}");
        let err = init_run(InitArgs { goal: "x".into(), name: Some("42".into()), ..Default::default() })
            .expect_err("a number is an id");
        assert_eq!(err.code, 1);

        let a = init_run(InitArgs { goal: "check the queue every hour".into(), ..Default::default() }).unwrap();
        let b = init_run(InitArgs { goal: "check the queue every hour".into(), ..Default::default() }).unwrap();
        assert_eq!(read_run(&a).unwrap().name, "check-the-queue");
        assert_eq!(read_run(&b).unwrap().name, "check-the-queue-2");
    }

    /// An explicit `--id` is a deliberate choice, so a collision still refuses — but must name
    /// real recovery, not a `resume` subcommand that has never existed.
    #[test]
    fn an_explicit_id_collision_names_real_recovery_not_resume() {
        let _home = TempHome::new();
        test_init("dup-explicit", "a goal").unwrap();
        let err = init(InitArgs {
            goal: "a goal".to_string(),
            id: Some("dup-explicit".to_string()),
            ..Default::default()
        })
        .expect_err("must refuse");
        assert!(!err.to_string().contains("resume"), "got: {err}");
        assert!(err.to_string().contains("otto stop dup-explicit"), "got: {err}");
        assert!(err.to_string().contains("--id"), "got: {err}");
    }

    #[test]
    fn gate_ids_are_sequential() {
        let _home = TempHome::new();
        test_init("run-a", "hello-flow").unwrap();
        for (n, expected) in [(1, "001"), (2, "002"), (3, "003")] {
            let file = open_gate(OpenGateArgs {
                id: "run-a".to_string(),
                slug: format!("gate-{n}"),
                question: Some("well?".to_string()),
                question_file: None,
                stdin: false,
                expires_at: None,
                expires_in: None,
                about: None,
            });
            assert!(file.is_ok(), "{file:?}");
            close_gate(CloseGateArgs {
                id: "run-a".to_string(),
                answer: Some("yep".to_string()),
                answer_file: None,
                stdin: false,
                expired: false,
                status: Status::Running,
            })
            .unwrap();
            let gates_dir = crate::paths::run_dir("run-a").unwrap().join("gates");
            assert!(
                gates_dir.join(format!("{expected}-gate-{n}.md")).exists(),
                "expected gate file {expected}-gate-{n}.md to exist"
            );
        }
    }

    #[test]
    fn gate_id_does_not_wrap_past_999() {
        let _home = TempHome::new();
        test_init("run-b", "hello-flow").unwrap();
        let gates_dir = crate::paths::run_dir("run-b").unwrap().join("gates");
        std::fs::write(gates_dir.join("999-old.md"), "stub").unwrap();
        std::fs::write(gates_dir.join("1000-newer.md"), "## Answer\n\n_unanswered_\n").unwrap();
        // A stray, non-numeric-prefixed file must be ignored by the scan.
        std::fs::write(gates_dir.join("not-a-gate.md"), "stub").unwrap();

        open_gate(OpenGateArgs {
            id: "run-b".to_string(),
            slug: "next".to_string(),
            question: Some("well?".to_string()),
            question_file: None,
            stdin: false,
            expires_at: None,
            expires_in: None,
            about: None,
        })
        .unwrap();

        assert!(gates_dir.join("1001-next.md").exists(), "next gate id must be 1001, not wrapped to 001");
        // The pre-existing 1000-newer.md must be untouched, not overwritten.
        let body = std::fs::read_to_string(gates_dir.join("1000-newer.md")).unwrap();
        assert!(body.contains("_unanswered_"));
    }

    #[test]
    fn a_check_armed_with_an_explicit_sleep_retries_at_that_gap_and_one_on_the_period_at_the_period() {
        let _home = TempHome::new();
        test_init("run-check", "hello-flow").unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-check".to_string(),
            at: None,
            seconds: Some(600),
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/check.sh".to_string()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        let state = read_run("run-check").unwrap();
        let retry = state.check.as_ref().unwrap().retry_seconds.unwrap();
        assert!((595..=600).contains(&retry), "got {retry}");
        assert!(state.wake_armed_timer(), "an explicit --in is the wake's own sleep");

        arm_timer(ArmTimerArgs {
            id: "run-check".to_string(),
            at: None,
            seconds: None,
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/check.sh".to_string()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        let state = read_run("run-check").unwrap();
        assert!(!state.wake_armed_timer());
        assert_eq!(state.check.unwrap().retry_seconds, None, "the period's sleep retries on the period");
    }

    #[test]
    fn arm_timer_with_no_time_sleeps_for_the_period() {
        let _home = TempHome::new();
        test_init("run-period", "hello-flow").unwrap();
        transaction("run-period", |_p, state| {
            state.policy.period_minutes = 120;
            Ok(())
        })
        .unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-period".to_string(),
            at: None,
            seconds: None,
            status: Status::Sleeping,
            note: None,
            check_script: None,
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        let at = read_run("run-period").unwrap().next_wake_at.unwrap();
        let minutes = (at.dt() - crate::clock::now()).whole_minutes();
        assert!((118..=120).contains(&minutes), "got {minutes}m");
    }

    #[test]
    fn period_defaults_to_an_hour_and_takes_an_age() {
        let _home = TempHome::new();
        test_init("run-p-default", "g").unwrap();
        assert_eq!(read_run("run-p-default").unwrap().policy.period_minutes, 60);
        init(InitArgs {
            goal: "g".into(),
            id: Some("run-p-day".into()),
            period: Some("1d".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(read_run("run-p-day").unwrap().policy.period_minutes, 24 * 60);
        let err = init(InitArgs {
            goal: "g".into(),
            id: Some("run-p-bad".into()),
            period: Some("hourly".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.to_string().contains("--period takes a length of time"), "got: {err}");
    }

    #[test]
    fn arm_timer_with_a_valid_check_persists_it() {
        let _home = TempHome::new();
        test_init("run-check-3", "hello-flow").unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-check-3".to_string(),
            at: None,
            seconds: Some(3600),
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/check.sh".to_string()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        let check = read_run("run-check-3").unwrap().check.expect("check must be persisted");
        assert_eq!(check.script, "artifacts/check.sh");
        assert_eq!(check.wake_after, crate::state::DEFAULT_CHECK_WAKE_AFTER);
        assert_eq!(check.consecutive_no_change, 0);
        assert!(check.last_result.is_none());
    }

    #[test]
    fn arm_timer_without_a_check_script_clears_a_previous_one() {
        let _home = TempHome::new();
        test_init("run-check-4", "hello-flow").unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-check-4".to_string(),
            at: None,
            seconds: Some(3600),
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/check.sh".to_string()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-check-4".to_string(),
            at: None,
            seconds: Some(3600),
            status: Status::Sleeping,
            note: None,
            check_script: None,
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        assert!(read_run("run-check-4").unwrap().check.is_none(), "a plain re-arm must not leave a stale check");
    }

    #[test]
    fn record_check_no_change_advances_the_streak_and_does_not_journal() {
        let _home = TempHome::new();
        test_init("run-check-5", "hello-flow").unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-check-5".to_string(),
            at: None,
            seconds: Some(3600),
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/check.sh".to_string()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        let before = read_run("run-check-5").unwrap().next_wake_at.unwrap();
        record_check("run-check-5", CheckResult::NoChange, Some("quiet".to_string()), true, Timestamp::now()).unwrap();
        let state = read_run("run-check-5").unwrap();
        // Slept again for the same gap it was armed with, from now.
        assert!(state.next_wake_at.unwrap().dt() >= before.dt(), "a no-change result puts the wake off");
        assert!(state.wake_armed_timer(), "still the wake's own sleep");
        let check = state.check.unwrap();
        assert_eq!(check.consecutive_no_change, 1);
        assert_eq!(check.last_result, Some(CheckResult::NoChange));
        let journal =
            std::fs::read_to_string(crate::paths::run_dir("run-check-5").unwrap().join("journal.jsonl")).unwrap();
        assert!(!journal.contains("check-ran"));
    }

    #[test]
    fn record_check_changed_resets_the_streak_and_journals() {
        let _home = TempHome::new();
        test_init("run-check-6", "hello-flow").unwrap();
        arm_timer(ArmTimerArgs {
            id: "run-check-6".to_string(),
            at: None,
            seconds: Some(3600),
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/check.sh".to_string()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        record_check("run-check-6", CheckResult::NoChange, None, true, Timestamp::now()).unwrap();
        record_check("run-check-6", CheckResult::Changed, Some("3 new comments".to_string()), true, Timestamp::now()).unwrap();
        let check = read_run("run-check-6").unwrap().check.unwrap();
        assert_eq!(check.consecutive_no_change, 0, "a real change resets the no-change streak");
        assert_eq!(check.last_result, Some(CheckResult::Changed));
        let journal =
            std::fs::read_to_string(crate::paths::run_dir("run-check-6").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("check-ran"));
        assert!(journal.contains("3 new comments"));
    }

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

    /// A wake can give a watching run a standing check of its own, which outlives the next wake —
    /// unlike one armed with a single sleep.
    #[test]
    fn a_wake_can_set_a_standing_check_and_replace_or_remove_it() {
        let _home = TempHome::new();
        test_init("run-sc", "g").unwrap();
        write_script("run-sc", "artifacts/pr.sh");
        set_check(set_check_args("run-sc", Some("artifacts/pr.sh"))).unwrap();
        let check = read_run("run-sc").unwrap().check.unwrap();
        assert!(check.pinned && check.set_by_wake);
        assert_eq!(check.retry_seconds, None, "it retries on the period");

        // A plain re-arm keeps it, as it keeps a person's.
        arm_timer(ArmTimerArgs { id: "run-sc".into(), at: None, seconds: Some(600), status: Status::Sleeping, note: None, check_script: None, waiting_for: None, give_up_after: None }).unwrap();
        assert!(read_run("run-sc").unwrap().check.is_some());

        write_script("run-sc", "artifacts/pr2.sh");
        set_check(set_check_args("run-sc", Some("artifacts/pr2.sh"))).unwrap();
        assert_eq!(read_run("run-sc").unwrap().check.unwrap().script, "artifacts/pr2.sh");

        set_check(set_check_args("run-sc", None)).unwrap();
        assert!(read_run("run-sc").unwrap().check.is_none());
        let journal = std::fs::read_to_string(crate::paths::run_dir("run-sc").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("\"by\":\"wake\""));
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

    #[test]
    fn a_check_that_cannot_run_is_refused_up_front() {
        let _home = TempHome::new();
        test_init("run-sc4", "g").unwrap();
        assert!(set_check(set_check_args("run-sc4", Some("artifacts/missing.sh"))).is_err());
        let path = crate::paths::run_dir("run-sc4").unwrap().join("artifacts/plain.sh");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        let err = set_check(set_check_args("run-sc4", Some("artifacts/plain.sh"))).unwrap_err();
        assert!(err.to_string().contains("not executable"));
    }

    fn sleep_for(id: &str, waiting_for: Option<&str>, give_up_after: Option<&str>) -> Result<(), OttoError> {
        arm_timer(ArmTimerArgs {
            id: id.into(),
            at: None,
            seconds: Some(600),
            status: Status::Sleeping,
            note: None,
            check_script: None,
            waiting_for: waiting_for.map(Into::into),
            give_up_after: give_up_after.map(Into::into),
        })
    }

    /// A wait keeps its start and its limit however often it is re-armed, and once the limit has
    /// passed no sleep for it is armed. Waiting on something else is a new wait; a plain sleep ends it.
    #[test]
    fn a_wait_keeps_its_limit_and_is_refused_once_it_has_run_out() {
        let _home = TempHome::new();
        test_init("run-wait", "g").unwrap();
        sleep_for("run-wait", Some("CI on 3f2a1c0"), Some("2h")).unwrap();
        let first = read_run("run-wait").unwrap().wait.expect("a wait with a limit");
        assert!(first.give_up_at.is_some());
        sleep_for("run-wait", Some("CI on 3f2a1c0"), Some("9h")).unwrap();
        let again = read_run("run-wait").unwrap().wait.unwrap();
        assert_eq!((again.since, again.give_up_at), (first.since, first.give_up_at), "re-arming can't move the limit");

        transaction("run-wait", |_p, state| {
            state.wait.as_mut().unwrap().give_up_at = Some(Timestamp::in_minutes(-1));
            Ok(())
        })
        .unwrap();
        let armed = read_run("run-wait").unwrap().next_wake_at;
        let err = sleep_for("run-wait", Some("CI on 3f2a1c0"), None).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(err.message.contains("has run out") && err.message.contains("ask the person"), "{}", err.message);
        assert_eq!(read_run("run-wait").unwrap().next_wake_at, armed, "nothing armed");
        let journal = std::fs::read_to_string(crate::paths::run_dir("run-wait").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("\"event\":\"wait-overdue\""), "{journal}");

        sleep_for("run-wait", Some("the release review"), None).unwrap();
        let other = read_run("run-wait").unwrap().wait.unwrap();
        assert_eq!((other.what.as_str(), other.give_up_at), ("the release review", None));
        sleep_for("run-wait", None, None).unwrap();
        assert!(read_run("run-wait").unwrap().wait.is_none(), "a sleep for anything else ends it");
    }

    /// A person answering — "keep waiting", say — starts the wait afresh.
    #[test]
    fn an_answered_gate_starts_a_wait_afresh() {
        let _home = TempHome::new();
        test_init("run-wait2", "g").unwrap();
        sleep_for("run-wait2", Some("CI on 3f2a1c0"), Some("2h")).unwrap();
        super::super::ops::open_gate("run-wait2", "ci-slow", "CI is slow. Keep waiting?", None).unwrap();
        super::super::ops::close_gate("run-wait2", Some("Keep waiting."), Status::Running).unwrap();
        assert!(read_run("run-wait2").unwrap().wait.is_none());
    }

    /// A wake that gated the done condition has to be able to write the answer down, or the run
    /// is checked against its goal forever. Only an answered gate sets it.
    #[test]
    fn a_done_condition_is_set_from_an_answered_gate_and_only_from_one() {
        let _home = TempHome::new();
        test_init("run-dc", "tidy the comments").unwrap();
        let set = |gate: &str| {
            set_done_condition(SetDoneConditionArgs {
                id: "run-dc".into(),
                done_condition: "every file in src/ has a top comment".into(),
                gate: gate.into(),
            })
        };
        super::super::ops::open_gate("run-dc", "done-condition", "Finished means what?", None).unwrap();
        assert!(set("001").is_err(), "an unanswered gate sets nothing");
        super::super::ops::close_gate("run-dc", Some("Every file in src/ has a top comment."), Status::Running).unwrap();
        set("001").unwrap();
        assert_eq!(read_run("run-dc").unwrap().done_condition.as_deref(), Some("every file in src/ has a top comment"));
        let journal = std::fs::read_to_string(crate::paths::run_dir("run-dc").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"done-condition-set","doneCondition":"every file in src/ has a top comment","gate":"001""#));

        super::super::ops::open_gate("run-dc", "late", "Still there?", Some(Timestamp::in_seconds(-1))).unwrap();
        super::super::ops::close_gate("run-dc", None, Status::Running).unwrap();
        assert!(set("002").is_err(), "nobody answered an expired gate");
        assert!(set("009").is_err(), "no such gate");
    }

    #[test]
    fn a_token_count_reads_the_way_otto_usage_writes_it() {
        assert_eq!(parse_tokens("2000000"), Ok(2_000_000));
        assert_eq!(parse_tokens("500k"), Ok(500_000));
        assert_eq!(parse_tokens("50M"), Ok(50_000_000));
        assert_eq!(parse_tokens("1.5M"), Ok(1_500_000));
        assert!(parse_tokens("lots").is_err());
        assert!(parse_tokens("-3k").is_err());
    }

    /// otto counts the wakes that change nothing itself (`progress`), so a plain tick only tells
    /// the journal what the look found.
    #[test]
    fn a_plain_tick_adds_nothing_to_the_count() {
        let _home = TempHome::new();
        test_init("run-c", "hello-flow").unwrap();
        for _ in 0..30 {
            tick(TickArgs { id: "run-c".to_string(), progress: false, note: Some("queue empty".into()) }).unwrap();
        }
        assert_eq!(read_run("run-c").unwrap().ticks_without_progress, 0);
        let journal = std::fs::read_to_string(crate::paths::run_dir("run-c").unwrap().join("journal.jsonl")).unwrap();
        assert_eq!(journal.matches("\"event\":\"noop-tick\"").count(), 30);
    }

    /// `--progress` is the wake's word that it moved the run where otto can't see, so the wake in
    /// progress is marked as having moved it; a person saying so by hand resets the count.
    #[test]
    fn tick_progress_resets_counter_and_vouches_for_the_wake() {
        let _home = TempHome::new();
        test_init("run-f", "hello-flow").unwrap();
        transaction("run-f", |_p, state| {
            state.ticks_without_progress = 5;
            let now = Timestamp::now();
            state.wake = Some(crate::state::Wake {
                n: 7,
                started_at: now,
                deadline_at: now,
                launcher: "claude".into(),
                pid: None,
                session: None,
                outcome: None,
            });
            Ok(())
        })
        .unwrap();
        tick(TickArgs { id: "run-f".to_string(), progress: true, note: Some("replied on the PR".into()) }).unwrap();
        let state = read_run("run-f").unwrap();
        assert_eq!(state.said_progress, Some(7), "counted when wake 7 ends");
        transaction("run-f", |_p, state| {
            state.wake = None;
            Ok(())
        })
        .unwrap();
        tick(TickArgs { id: "run-f".to_string(), progress: true, note: None }).unwrap();
        assert_eq!(read_run("run-f").unwrap().ticks_without_progress, 0, "by hand, at once");
    }
}

/// `guide-read`, best effort: only for a run that exists, and nothing said when it can't be written.
fn record_guide_read(run_id: Option<String>, topic: &str) {
    let Some(id) = run_id.filter(|id| !id.is_empty()) else {
        return;
    };
    let Ok(dir) = crate::paths::run_dir(&id) else {
        return;
    };
    let Ok(state) = read_run(&id) else {
        return;
    };
    let wake = state.wake.as_ref().map(|w| w.n).unwrap_or(0);
    let _ = crate::event::record(&dir, &crate::event::Event::GuideRead { topic: topic.to_string(), wake });
}

#[cfg(test)]
mod guide_read_tests {
    use super::*;
    use crate::paths::test_support::TempHome;

    #[test]
    fn a_new_run_refuses_a_harness_it_doesnt_know_and_takes_auto() {
        let home = TempHome::new();
        let err = init(InitArgs { goal: "g".into(), id: Some("h-bad".into()), policy: vec!["harness=most".into()], ..Default::default() })
            .unwrap_err();
        assert!(err.to_string().contains("all or auto"), "{err}");
        assert!(!home.path().join("runs/h-bad").exists());
        init(InitArgs { goal: "g".into(), id: Some("h-auto".into()), policy: vec!["harness=auto".into()], ..Default::default() }).unwrap();
        assert_eq!(read_run("h-auto").unwrap().policy.harness, crate::state::HarnessPolicy::Auto);
    }

    fn journal_text(id: &str) -> String {
        std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap_or_default()
    }

    #[test]
    fn a_guide_read_inside_a_run_is_journalled_and_outside_one_nothing_is_written() {
        let home = TempHome::new();
        test_init("gr", "a goal").unwrap();
        let before = journal_text("gr");
        record_guide_read(None, "messages");
        record_guide_read(Some("no-such-run".into()), "messages");
        assert_eq!(journal_text("gr"), before, "no run, nothing written");
        assert!(!home.path().join("runs/no-such-run").exists());
        record_guide_read(Some("gr".into()), "messages");
        let line: serde_json::Value = serde_json::from_str(journal_text("gr").lines().last().unwrap()).unwrap();
        assert_eq!(line["event"], "guide-read");
        assert_eq!(line["topic"], "messages");
        assert_eq!(line["wake"], 0);
    }

    #[test]
    fn a_journal_that_cant_be_written_never_fails_the_guide() {
        let _home = TempHome::new();
        test_init("gr2", "a goal").unwrap();
        let journal = crate::paths::run_dir("gr2").unwrap().join("journal.jsonl");
        let _ = std::fs::remove_file(&journal);
        std::fs::create_dir_all(&journal).unwrap(); // a directory where the file goes: appends fail
        record_guide_read(Some("gr2".into()), "todo"); // returns, doesn't panic
    }
}

#[derive(clap::Args, Debug)]
pub struct GuideArgs {
    /// The topic to print: one of those `otto state guide` lists
    pub topic: Option<String>,
}

/// A part of the wake procedure, printed exactly as a wake is given it; with no topic, the topics.
/// Reads only the text compiled in. Inside a run (`OTTO_RUN_ID` naming one that exists) a topic read
/// is journalled as `guide-read` {topic, wake}, which `wake::select` reads for the two-reads rule;
/// outside one nothing is written, and a journal that can't be written never fails the guide.
pub fn guide(args: GuideArgs) -> Result<(), OttoError> {
    use crate::wake::prompt::{guide, TOPICS};
    let listing = || TOPICS.iter().map(|(name, covers)| format!("{name} — {covers}\n")).collect::<String>();
    match args.topic {
        None => print!("{}", listing()),
        Some(topic) => match guide(&topic) {
            Some(text) => {
                print!("{text}");
                record_guide_read(std::env::var("OTTO_RUN_ID").ok(), &topic);
            }
            None => return Err(OttoError::usage(format!("no guide topic {topic:?}; the topics are:\n{}", listing().trim_end()))),
        },
    }
    Ok(())
}
