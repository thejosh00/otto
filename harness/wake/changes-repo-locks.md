## Repo locks

`otto state lock <id> --repo <path>` before creating a worktree or a branch, `otto state
unlock <id>` when done with it. Hold a lock while using the repo and **not one moment longer** —
never across a gate, never through a sleep. Exit 2 means another run holds it: stop and report
which, and don't `--force`.

