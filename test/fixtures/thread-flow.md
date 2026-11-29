# thread-flow

A thread of work kept in its own folder — the working directory — by the rules in that folder's
`CLAUDE.md`. `tests/live_chat_edits.rs` wraps it to check that a chat which may edit the folder
records what the person tells it there, and that the next wake hears what the chat changed.

Each wake:

1. Read your notes. For each note from otto saying a chat changed files, re-read every file it
   names, in the working directory, as it is now.
2. Append to `artifacts/reread.md`, in the run directory, one line per file you re-read:
   `<file name>: <its last non-empty line>`. Create it if it isn't there.
3. Change nothing in the working directory: the thread's files are the person's to keep, through
   their chats.
4. Nothing else is to be done until the next note: hand off, and sleep until your next period.
