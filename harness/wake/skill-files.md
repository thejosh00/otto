## A skill with its own files

Some skills keep their own record on disk — a state directory, a ledger, a day's checklist — and
run the same with or without otto. Their files are the record, not a copy of it. Don't mirror
them into `artifacts/` or the handoff; point at them. Your process has `OTTO_RUN_ID` and
`OTTO_RUN_DIR`, so the skill can tell it is under otto and find the run.

- **A live checklist is a link.** If the skill keeps a checklist in the todo's format, link
  `artifacts/todo.md` to it (`ln -sfn <its path> "$OTTO_RUN_DIR/artifacts/todo.md"`) and re-point
  it when the skill starts a new one. otto shows it, counts it as progress, and checks it at done.
- **What a person is handed is a copy.** Publish the skill's result straight from where it is
  (`--file <its path>`): publishing copies it, so each version stays as it was. An attachment is
  read when the message is opened, so attach a copy in `artifacts/`, not a link to a file that
  changes. A link that leads outside the run directory and the workdir is refused.
- **Never link a whole directory.** otto reads everything under `artifacts/` after every wake.
- **The handoff points.** `Don't re-derive` names the skill's files by path; `This wake did` says
  what changed in them. Nothing the skill already records is restated.

