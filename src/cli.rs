use clap::{Parser, Subcommand};

use crate::state::authorize::{AuthorizeArgs, CheckAuthorizedArgs};
use crate::apps::feedback::{AssignArgs, FeedbackArgs};
use crate::apps::messages::MessageArgs;
use crate::apps::outputs::{OutputStateArgs, PublishArgs, StagesArgs};
use crate::state::commands::{
    ArmTimerArgs, CloseGateArgs, SetCheckArgs, GetArgs, HandoffArgs, InitArgs, ListArgs, LogArgs,
    OpenGateArgs, RecordFactArgs, SetDoneConditionArgs, SetPhaseArgs, SetStatusArgs, TailArgs,
    GuideArgs, TickArgs, VerifyArgs,
};
use crate::state::locks::{LockArgs, LocksArgs, UnlockArgs};

#[derive(Parser, Debug)]
#[command(name = "otto", version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("OTTO_BUILD_COMMIT"), ")"), about = "Durable long-horizon agent runs: wrap a skill, a runbook, or a goal")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Start a run: wrap a skill, a runbook, or a bare goal, and take the first wake.
    Run(crate::human::RunArgs),
    /// Every live run, and what each is waiting on.
    Ls(crate::human::LsArgs),
    /// Where one run stands, and the open question in full.
    Show(crate::human::ShowArgs),
    /// What every run has put in front of you: questions to answer, and messages to read.
    Inbox(crate::human::InboxArgs),
    /// What a run has made: its reports, documents and drafts, every version kept.
    Outputs(crate::human::OutputsArgs),
    /// Code runs have handed back: what waits on your review, what is landing, what landed.
    Changes(crate::apps::changes::human::ChangesArgs),
    /// Answer the open gate, then continue the run.
    Answer(crate::human::AnswerArgs),
    /// Leave a note for the run, gated or not; its next wake reads it, verbatim.
    Note(crate::human::NoteArgs),
    /// Ask a run about its work, in a conversation. It reads everything the run has done and
    /// changes none of it, but for any folders you let its chats edit (`otto chat-edits`): what you
    /// decide, it leaves as a note.
    Chat(crate::chat::ChatArgs),
    /// See or set the folders a run's chats may edit — where what you tell a chat gets recorded.
    /// Yours to set: refused from a wake or a chat.
    ChatEdits(crate::chat_edits::ChatEditsArgs),
    /// The hook a chat with folders checks every edit with: claude runs it, not you
    #[command(hide = true)]
    ChatGuard,
    /// Give a run a check script poke runs instead of a wake, see it, or remove it.
    Check(crate::human::CheckArgs),
    /// The run's journal, readably.
    Logs(crate::human::LogsArgs),
    /// One wake's account, in order: what started it, how it ended, and what happened around it.
    Why(crate::why::WhyArgs),
    /// What wakes and chats have used, in tokens, across every run — by run or by day.
    Usage(crate::human::UsageArgs),
    /// What wakes have said about otto itself: where it got in their way.
    Feedback(crate::human::FeedbackArgs),
    /// Follow what the running wake is saying and doing, as it happens.
    Attach(crate::human::AttachArgs),
    /// See or change how often a run wakes.
    Period(crate::human::PeriodArgs),
    /// See or change a run's policy: how long a wake may take, and the rest of what `--policy` sets.
    Policy(crate::human::PolicyArgs),
    /// Give a run a new name.
    Rename(crate::human::RenameArgs),
    /// Give every run from before run numbers a number, keeping its old id as an alias.
    Renumber,
    /// Hold back a run's scheduled wakes — for a while, or until you resume it.
    Pause(crate::human::PauseArgs),
    /// Retire a run.
    Stop(crate::human::StopArgs),
    /// Lift a pause, or bring a stopped or failed run back and wake it.
    Resume(crate::human::ResumeArgs),
    /// Delete runs for good, after stopping any still going. It asks first, and whether to keep
    /// their data until `otto cleanup`.
    #[command(visible_alias = "rm")]
    Delete(crate::human::DeleteArgs),
    /// What otto keeps that no agent uses — deleted agents' data, and anything else left over —
    /// with its size and when it was last used, to delete.
    Cleanup(crate::apps::changes::human::CleanupArgs),
    /// Run one wake: spawn the model, then validate what it left behind.
    Wake(crate::wake::WakeArgs),
    /// Start the wakes that are due, and clean up after the ones that are over. Run this from
    /// launchd (see `otto agent start`) every ~5 minutes, or by hand.
    Poke(crate::poke::PokeArgs),
    /// The background reviver that wakes runs whose timer has passed.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// The web UI: everything above, in a browser, on 127.0.0.1.
    Serve(crate::server::ServeArgs),
    /// The web UI as a launchd service: running from login, restarted if it exits.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Symlink otto's Claude Code skills into ~/.claude/skills/, and put the sandbox wrapper in $OTTO_HOME/sandbox/.
    Install(crate::install::InstallArgs),
    /// The sandbox a launcher can run wakes under. See docs/guides/sandboxing.md.
    Sandbox {
        #[command(subcommand)]
        command: SandboxCommand,
    },
    /// See or change otto's settings in $OTTO_HOME/config.json.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Live tests from outside the sandbox: what poke starts for `otto state live-tests`
    #[command(hide = true)]
    LiveTests {
        #[command(subcommand)]
        command: LiveTestsCommand,
    },
    /// Check that the installed claude still behaves the way otto assumes (four live sessions on
    /// the smallest model), or say how it went last time.
    Contract {
        #[command(subcommand)]
        command: ContractCommand,
    },
    /// The only writer of a run's durable state.
    State {
        #[command(subcommand)]
        command: StateCommand,
    },
}

/// The launchd agent lives under its own noun so that `otto stop <run>` can mean the obvious
/// thing. v1 spelled these `otto start` / `otto stop`, which collided with retiring a run — a
/// collision DESIGN.md §16 had in it too.
#[derive(Subcommand, Debug)]
pub enum AgentCommand {
    /// Install (if missing) and start it
    Start,
    /// Stop it
    Stop,
    /// Is it loaded, when did it last poke, and where is its plist
    Status,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// The default directory wakes run in, for runs that don't pass --workdir
    Workdir {
        /// Set it to this directory (`~` is expanded; it must exist). Omit to print it
        dir: Option<String>,
    },
    /// The model wakes and chats run on. Unset, each takes claude's own default, which changes with `/model`
    Model {
        /// Set it: an alias (`opus`) or a full name, as `claude --model` takes it. Omit to print it
        model: Option<String>,
        /// Go back to claude's own default
        #[arg(long, conflicts_with = "model")]
        off: bool,
    },
    /// The effort level wakes and chats run at. Unset, each takes claude's own default, which changes with `/effort`
    Effort {
        /// Set it. Omit to print it
        effort: Option<crate::config::Effort>,
        /// Go back to claude's own default
        #[arg(long, conflicts_with = "effort")]
        off: bool,
    },
    /// The run that lands approved changes — the only one that pushes them
    Lander {
        /// Make this run the lander. Omit to print which run is
        run: Option<String>,
        /// There is no lander: approving a change is refused until there is one
        #[arg(long, conflicts_with = "run")]
        off: bool,
    },
    /// How a change goes from started to landed: make one, change one, or list them
    Process(crate::apps::changes::human::ConfigProcessArgs),
    /// Which process a repository follows: what approving its changes does
    Project(crate::apps::changes::human::ConfigProjectArgs),
}

#[derive(Subcommand, Debug)]
pub enum SandboxCommand {
    /// Put a run under observation: write its sandbox record with nothing blocked and every would-be denial logged, and switch its launcher to the sandboxed one, together. Yours to run, never a wake's
    Observe(crate::sandbox::switch::OnArgs),
    /// Enforce a run's sandbox record: what it doesn't list is blocked. Keeps everything an existing record lists. Yours to run, never a wake's
    Enforce(crate::sandbox::switch::OnArgs),
    /// Take a run out of the sandbox: remove its record and put back the launcher it had. Yours to run, never a wake's
    Off(crate::sandbox::switch::OffArgs),
    /// What a run under observation would have been denied, and what an enforced one was, from the machine's log: each operation and path with a count, first and last seen. Reads only, and changes nothing. It guides a decision and proves nothing, as a sandboxed process can write to the log itself. Inside a sandbox it may not be able to read the log
    Report(crate::sandbox_report::ReportArgs),
    /// What $OTTO_HOME/sandbox/wrapper runs: the run's record becomes a profile, claude's token goes on descriptor 3, and the command after `--` starts inside. Anything wrong, and nothing starts
    Wrap {
        /// `--allow <dir>…`, ignored because the record decides, then `--` and the command
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        _args: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum LiveTestsCommand {
    /// Run request <n> of run <id>: the token read once, outside, and test/live.sh under the run's profile
    Run { id: String, n: u32 },
}

#[derive(Subcommand, Debug)]
pub enum ServiceCommand {
    /// Install (if missing) and start `otto serve` under launchd
    Start {
        /// Port on 127.0.0.1 to listen on
        #[arg(long, default_value_t = crate::server::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop it; it stays stopped until the next `otto service start`
    Stop,
    /// Restart it on the port it was installed with — after `./install.sh`, to serve the new binary
    Restart,
    /// Is it loaded, on which port, and where are its plist and log
    Status,
}

#[derive(Subcommand, Debug)]
pub enum StateCommand {
    /// Create a run directory
    Init(InitArgs),
    /// Print run.json, or one dotted field
    Get(GetArgs),
    /// One line per run
    List(ListArgs),
    /// Enter a phase
    SetPhase(SetPhaseArgs),
    /// Change status
    SetStatus(SetStatusArgs),
    /// Answer a done claim: confirm the run is done, or send it back to work
    Verify(VerifyArgs),
    /// Write re-derived facts
    RecordFact(RecordFactArgs),
    /// Write the done condition a person agreed at a gate
    SetDoneCondition(SetDoneConditionArgs),
    /// Write the gate file and stop the run on it
    OpenGate(OpenGateArgs),
    /// Record the answer verbatim and clear the gate
    CloseGate(CloseGateArgs),
    /// Send the person a message — a report, a draft to send on, an update — to their inbox
    Message(MessageArgs),
    /// Keep something the run made where the person can find it: a new key is a new output, the
    /// same key again its next version
    Publish(PublishArgs),
    /// Declare the stages the run's work moves through, in order
    Stages(StagesArgs),
    /// Mark an output waiting, done, or not needed any more
    OutputState(OutputStateArgs),
    /// Code handed back: a wake submits it, and the lander lands it
    Change {
        #[command(subcommand)]
        command: crate::apps::changes::command::ChangeCommand,
    },
    /// Record nextWakeAt. This is the whole timer: poke reads it, nothing else is needed
    ArmTimer(ArmTimerArgs),
    /// Give the run a standing check script, or remove the one a wake gave it
    SetCheck(SetCheckArgs),
    /// Account for one timer tick
    Tick(TickArgs),
    /// Tell otto's maker what got in your way: about otto itself, never the work. Always exits 0
    Feedback(FeedbackArgs),
    /// File work for the run building otto. Only the run a person named may: `otto feedback driver`
    Assign(AssignArgs),
    /// Runs whose nextWakeAt has passed
    Due,
    /// Record that a specific commit may go outward
    Authorize(AuthorizeArgs),
    /// Refuse an outward action that nobody approved
    CheckAuthorized(CheckAuthorizedArgs),
    /// Claim a repo for this run
    Lock(LockArgs),
    /// Release this run's repo lock(s)
    Unlock(UnlockArgs),
    /// Who holds which repo
    Locks(LocksArgs),
    /// Rewrite handoff.md — the only thing the next wake gets for free (capped)
    Handoff(HandoffArgs),
    /// Append one journal line
    Log(LogArgs),
    /// Last N journal lines
    Tail(TailArgs),
    /// Print a part of the wake procedure again, by topic; with no topic, list the topics. Needs no run
    Guide(GuideArgs),
    /// Ask for a commit's live tests, run from outside the sandbox under this run's profile; poke starts them
    LiveTests(crate::live_tests::RequestArgs),
}

impl StateCommand {
    /// Whether this changes anything — a run, a lock, the feedback log. A chat may run only those
    /// that don't (`chat::refuse_state_write`). No wildcard: a new command has to say which it is.
    pub fn writes(&self) -> bool {
        use StateCommand::*;
        match self {
            Get(_) | List(_) | Due | CheckAuthorized(_) | Locks(_) | Tail(_) | Guide(_) => false,
            Change { command } => command.writes(),
            Init(_) | SetPhase(_) | SetStatus(_) | Verify(_) | RecordFact(_) | SetDoneCondition(_) | OpenGate(_) | CloseGate(_)
            | Message(_) | Publish(_) | Stages(_) | OutputState(_) | ArmTimer(_) | SetCheck(_) | Tick(_)
            | Feedback(_) | Assign(_) | Authorize(_) | Lock(_) | Unlock(_) | Handoff(_) | Log(_) | LiveTests(_) => true,
        }
    }

    /// The guide topic a refusal from this command points to (`otto state guide <topic>`): the
    /// harness module that says how the command is used.
    pub fn guide_topic(&self) -> Option<&'static str> {
        use crate::apps::changes::command::ChangeCommand;
        use StateCommand::*;
        match self {
            Change { command: ChangeCommand::Submit(_) } => Some("changes"),
            Publish(_) => Some("outputs"),
            Message(_) => Some("messages"),
            SetCheck(_) => Some("check-scripts"),
            ArmTimer(a) if a.check_script.is_some() => Some("check-scripts"),
            SetStatus(a) if a.status == crate::state::Status::Done => Some("checking-done"),
            Verify(_) => Some("checking-done"),
            _ => None,
        }
    }
}

/// `docs/reference/cli.md` is generated from the help text above, so the reference cannot drift
/// from the binary: this test fails when a flag changes and the file was not regenerated.
///
/// ```text
/// OTTO_UPDATE_DOCS=1 cargo test cli_reference
/// ```
#[cfg(test)]
mod reference {
    use super::Cli;
    use clap::CommandFactory;

    const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/reference/cli.md");

    fn section(out: &mut String, cmd: &clap::Command, path: &str, depth: usize) {
        if cmd.is_hide_set() || cmd.get_name() == "help" {
            return;
        }
        out.push_str(&format!("{} `{path}`\n\n", "#".repeat(depth)));
        let help = cmd.clone().bin_name(path).render_long_help().to_string();
        out.push_str("```text\n");
        out.push_str(help.trim_end());
        out.push_str("\n```\n\n");
        for sub in cmd.get_subcommands() {
            section(out, sub, &format!("{path} {}", sub.get_name()), (depth + 1).min(3));
        }
    }

    fn render() -> String {
        let mut cmd = Cli::command();
        cmd.build();
        let mut out = String::from(
            "# CLI reference\n\n\
             <!-- Generated from otto's own --help by `OTTO_UPDATE_DOCS=1 cargo test cli_reference`. \
             Do not edit by hand. -->\n\n\
             Every command and flag, exactly as `--help` prints it. For what the commands are *for*, \
             start with [concepts](../concepts.md) and the [guides](../README.md#guides).\n\n\
             Every `<ID>` takes the run number (`otto show 7`), its name, or a unique prefix of the \
             name (`otto show leg`). Exit codes: `0` ok, `1` usage, `2` state conflict, `3` no such run.\n\n\
             `otto --version` names the commit the binary was built from, `-dirty` if a tracked file \
             differed from it and `commit unknown` if it wasn't built from a git checkout, so it \
             answers whether a fix is installed.\n\n",
        );
        for sub in cmd.get_subcommands() {
            section(&mut out, sub, &format!("otto {}", sub.get_name()), 2);
        }
        out.trim_end().to_string() + "\n"
    }

    /// Every argument a person can see says what it is for — the reference is only as good as
    /// the help it is generated from.
    #[test]
    fn every_visible_argument_has_help() {
        fn walk(cmd: &clap::Command, path: &str, missing: &mut Vec<String>) {
            if cmd.is_hide_set() {
                return;
            }
            for arg in cmd.get_arguments() {
                let id = arg.get_id().as_str();
                if arg.is_hide_set() || id == "help" || id == "version" {
                    continue;
                }
                if arg.get_help().is_none() && arg.get_long_help().is_none() {
                    missing.push(format!("{path} {id}"));
                }
            }
            for sub in cmd.get_subcommands() {
                walk(sub, &format!("{path} {}", sub.get_name()), missing);
            }
        }
        let mut missing = Vec::new();
        walk(&Cli::command(), "otto", &mut missing);
        assert!(missing.is_empty(), "arguments with no help text: {missing:?}");
    }

    #[test]
    fn cli_reference_is_up_to_date() {
        let fresh = render();
        if std::env::var_os("OTTO_UPDATE_DOCS").is_some() {
            std::fs::write(PATH, &fresh).expect("write docs/reference/cli.md");
            return;
        }
        let on_disk = std::fs::read_to_string(PATH).unwrap_or_default();
        assert!(
            on_disk == fresh,
            "docs/reference/cli.md is out of date with the CLI — regenerate it with \
             `OTTO_UPDATE_DOCS=1 cargo test cli_reference`"
        );
    }
}

#[derive(Subcommand, Debug)]
pub enum ContractCommand {
    /// Run the four checks now: a exits-by-itself, b variadic-swallows-prompt,
    /// c transcript-path-format, d token-descriptor-sign-in. Exits 0 only if all four pass.
    Run {
        /// The claude to check, in tests only (with the stand-in Keychain item); otherwise ignored, as is
        /// $OTTO_CONTRACT_CLAUDE: the check hands your sign-in to `claude` on PATH, and only to it
        #[arg(long)]
        claude: Option<std::path::PathBuf>,
        /// Print the checks as JSON
        #[arg(long)]
        json: bool,
        /// Started by poke: print nothing
        #[arg(long, hide = true)]
        background: bool,
    },
    /// What the last contract run found, and the version it last passed on
    Status,
}
