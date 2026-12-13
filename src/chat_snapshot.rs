//! What a chat that may edit changed, and putting it back (plans/threads-agents.md, step 4).
//!
//! Before such a chat starts, its folders (`otto chat-edits`), `.git` aside, are copied to
//! `runs/<id>/chats/<n>/before/<i>/`, one numbered copy per folder. When it ends, each file is
//! compared with its copy: what differs is the chat's change, written as a unified diff at
//! `chats/<n>.diff`, and recorded in `chats/<n>/chat.json` with a hash of each file as the chat
//! left it. `otto chat undo` puts those files back — only those, so whatever else has changed in
//! the folder since stays — and only while each is still as the chat left it: once a wake or
//! another chat has built on one, putting it back would undo their work too.
//!
//! The chat holds the run's wake lock all the while (`chat::hold`), so nothing else is writing the
//! folder between the copy and the comparison. Something outside otto can — a `claude` started in
//! the folder by hand, an editor — and its change is then counted as the chat's. The diff says
//! what changed, not who changed it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::clock::Timestamp;
use crate::error::OttoError;

/// The chats whose copies are kept, per run, newest first. An older chat keeps its diff and its
/// record; only its copy goes, and with it its undo.
pub const KEPT: usize = 20;

pub const DIR: &str = "chats";
const RECORD: &str = "chat.json";
const BEFORE: &str = "before";

/// One file the chat changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Changed {
    /// Which of the chat's folders it is in: an index into `Record::folders`.
    pub folder: usize,
    /// Inside that folder.
    pub path: String,
    /// It was there when the chat began: false for a file the chat made.
    pub existed: bool,
    /// Its hash as the chat left it (`fingerprint`); absent for a file the chat removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub n: u32,
    pub session: String,
    pub started_at: Timestamp,
    /// The folders, canonical, as they were when it began.
    pub folders: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    #[serde(default)]
    pub changed: Vec<Changed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_at: Option<Timestamp>,
}

impl Record {
    /// A changed file as a person would write it: `~/threads/srx/log.md`.
    pub fn shown(&self, change: &Changed) -> String {
        let folder = self.folders.get(change.folder).map(String::as_str).unwrap_or("?");
        crate::apps::changes::home_relative(&format!("{folder}/{}", change.path))
    }

    pub fn shown_all(&self) -> Vec<String> {
        self.changed.iter().map(|c| self.shown(c)).collect()
    }
}

/// The copies taken as a chat began, to compare with as it ends.
#[derive(Debug)]
pub struct Snapshot {
    dir: PathBuf,
    record: Record,
}

fn chats(run_dir: &Path) -> PathBuf {
    run_dir.join(DIR)
}

/// The chats with a record, oldest first.
fn numbers(run_dir: &Path) -> Vec<u32> {
    let mut found: Vec<u32> = std::fs::read_dir(chats(run_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok()))
        .collect();
    found.sort_unstable();
    found
}

pub fn diff_path(run_dir: &Path, n: u32) -> PathBuf {
    chats(run_dir).join(format!("{n}.diff"))
}

fn write_record(dir: &Path, record: &Record) -> Result<(), OttoError> {
    crate::state::write_atomic(&dir.join(RECORD), &serde_json::to_string_pretty(record).map_err(|e| OttoError::new(e.to_string(), 1))?)
}

pub fn read(run_dir: &Path, n: u32) -> Option<Record> {
    serde_json::from_str(&std::fs::read_to_string(chats(run_dir).join(n.to_string()).join(RECORD)).ok()?).ok()
}

/// Copy `folders` before a chat that may edit them begins. Refused when one has grown past what a
/// snapshot copies since it was named (`chat_edits::MAX_FILES`), with nothing left behind.
pub fn take(run_dir: &Path, folders: &[PathBuf], session: &str) -> Result<Snapshot, OttoError> {
    for folder in folders {
        let (files, bytes) = crate::chat_edits::size(folder)?;
        if files > crate::chat_edits::MAX_FILES || bytes > crate::chat_edits::MAX_BYTES {
            return Err(OttoError::usage(format!(
                "{} has grown past the {} files or {} MB a chat's snapshot copies (`.git` not counted): \
                 name a smaller folder with `otto chat-edits`, or chat with --read-only",
                crate::apps::changes::home_relative(&folder.to_string_lossy()),
                crate::chat_edits::MAX_FILES,
                crate::chat_edits::MAX_BYTES / (1024 * 1024)
            )));
        }
    }
    let n = numbers(run_dir).last().map_or(1, |n| n + 1);
    let dir = chats(run_dir).join(n.to_string());
    std::fs::create_dir_all(dir.join(BEFORE))?;
    let copied = folders.iter().enumerate().try_for_each(|(i, folder)| copy_tree(folder, &dir.join(BEFORE).join(i.to_string())));
    if let Err(e) = copied {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e.into());
    }
    let record = Record {
        n,
        session: session.to_string(),
        started_at: Timestamp::now(),
        folders: folders.iter().map(|f| f.to_string_lossy().into_owned()).collect(),
        ended_at: None,
        changed: Vec::new(),
        undone_at: None,
    };
    write_record(&dir, &record)?;
    Ok(Snapshot { dir, record })
}

impl Snapshot {
    pub fn n(&self) -> u32 {
        self.record.n
    }

    /// Compare each folder with its copy, and write down what changed: the diff, and the record
    /// with each changed file's hash as left. Older chats' copies past `KEPT` are let go.
    pub fn end(mut self, run_dir: &Path) -> Result<Record, OttoError> {
        let mut diff = String::new();
        for (i, folder) in self.record.folders.clone().iter().enumerate() {
            let folder = Path::new(folder);
            let before = self.dir.join(BEFORE).join(i.to_string());
            let mut paths = files(&before);
            paths.extend(files(folder));
            paths.sort();
            paths.dedup();
            for path in paths {
                let (was, now) = (fingerprint(&before.join(&path)), fingerprint(&folder.join(&path)));
                if was == now {
                    continue;
                }
                let change = Changed { folder: i, path: path.to_string_lossy().into_owned(), existed: was.is_some(), after: now };
                diff.push_str(&unified(&before.join(&path), &folder.join(&path), &self.record.shown(&change)));
                self.record.changed.push(change);
            }
        }
        self.record.ended_at = Some(Timestamp::now());
        if !self.record.changed.is_empty() {
            crate::state::write_atomic(&diff_path(run_dir, self.record.n), &diff)?;
        }
        write_record(&self.dir, &self.record)?;
        prune(run_dir);
        Ok(self.record)
    }
}

/// Every file and link under `root`, relative to it, `.git` aside. None when it isn't there.
fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&rel)) else { continue };
        for entry in entries.flatten() {
            let rel = rel.join(entry.file_name());
            match std::fs::symlink_metadata(entry.path()) {
                Ok(meta) if meta.is_dir() => {
                    if entry.file_name() != ".git" {
                        todo.push(rel);
                    }
                }
                Ok(_) => found.push(rel),
                Err(_) => {}
            }
        }
    }
    found
}

/// What a file is, for telling whether it changed: its bytes' hash, or a link's target's. None
/// when there is nothing there.
fn fingerprint(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        return Some(format!("link:{}", crate::fnv::hex(target.as_os_str().as_encoded_bytes())));
    }
    if meta.is_dir() {
        return Some("dir".to_string());
    }
    std::fs::read(path).ok().map(|bytes| crate::fnv::hex(&bytes))
}

/// One file's change as a unified diff, by the system's `diff`: `/dev/null` stands for a side
/// where it isn't. Said in a line when `diff` can't run. Each file opens with git's header line,
/// and git's word for a file made or removed, so the web page reads it as it reads a change's.
fn unified(before: &Path, after: &Path, shown: &str) -> String {
    let there = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let side = |p: &Path| if there(p) { p.to_path_buf() } else { PathBuf::from("/dev/null") };
    let mut header = format!("diff --git a/{shown} b/{shown}\n");
    if !there(before) {
        header.push_str("new file\n");
    } else if !there(after) {
        header.push_str("deleted file\n");
    }
    let out = std::process::Command::new("diff")
        .arg("-u")
        .arg("--label")
        .arg(format!("a/{shown}"))
        .arg("--label")
        .arg(format!("b/{shown}"))
        .arg(side(before))
        .arg(side(after))
        .output();
    let body = match out {
        Ok(out) if out.status.code().is_some_and(|c| c <= 1) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Ok(out) => format!("Binary files differ? diff said: {}\n", String::from_utf8_lossy(&out.stderr).trim()),
        Err(e) => format!("Binary files not compared: diff could not run: {e}\n"),
    };
    header + &body
}

/// Copy `from` to `to`, `.git` aside, links as links.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for rel in files(from) {
        place(&from.join(&rel), &to.join(&rel))?;
    }
    Ok(())
}

/// `from` put at `to` — bytes, or a link as a link — making the folders on the way.
fn place(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(to).is_ok() {
        std::fs::remove_file(to)?;
    }
    if std::fs::symlink_metadata(from)?.file_type().is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

/// Let go of the copies of all but the newest `KEPT` chats. Their records and diffs stay.
fn prune(run_dir: &Path) {
    let all = numbers(run_dir);
    for n in &all[..all.len().saturating_sub(KEPT)] {
        let _ = std::fs::remove_dir_all(chats(run_dir).join(n.to_string()).join(BEFORE));
    }
}

/// The chat that began at or after `since` and has ended — the web page's chat, once its `otto
/// chat` has exited. None for a chat that could edit nothing, which keeps no record.
pub fn ended_since(run_dir: &Path, since: Timestamp) -> Option<Record> {
    numbers(run_dir)
        .into_iter()
        .rev()
        .filter_map(|n| read(run_dir, n))
        // To the second, as a record keeps it.
        .take_while(|r| r.started_at.dt().unix_timestamp() >= since.dt().unix_timestamp())
        .find(|r| r.ended_at.is_some())
}

/// What `undo` put back.
#[derive(Debug)]
pub struct Undone {
    pub record: Record,
}

/// Which chat `undo` means when none is named: the newest that changed something and isn't undone.
pub fn latest_undoable(run_dir: &Path) -> Option<u32> {
    numbers(run_dir).into_iter().rev().find(|&n| read(run_dir, n).is_some_and(|r| !r.changed.is_empty() && r.undone_at.is_none()))
}

/// Put back the files chat `n` changed, as they were before it — refused, with nothing touched,
/// if any of them has changed since the chat left it. The caller holds the run's wake lock.
pub fn undo(run_dir: &Path, n: u32) -> Result<Undone, OttoError> {
    let dir = chats(run_dir).join(n.to_string());
    let mut record = read(run_dir, n).ok_or_else(|| OttoError::usage(format!("there is no chat {n} that could edit, on record")))?;
    if record.ended_at.is_none() {
        return Err(OttoError::conflict(format!("chat {n} never ended — it is open, or was killed — so what it changed was never written down")));
    }
    if let Some(at) = record.undone_at {
        return Err(OttoError::conflict(format!("chat {n} was undone already, {}", crate::clock::relative(at))));
    }
    if record.changed.is_empty() {
        return Err(OttoError::usage(format!("chat {n} changed nothing")));
    }
    let before = dir.join(BEFORE);
    if !before.is_dir() {
        return Err(OttoError::conflict(format!("chat {n}'s copy is gone — only the newest {KEPT} chats' are kept — so it can't be undone; its diff is {}", diff_path(run_dir, n).display())));
    }
    let moved: Vec<String> = record
        .changed
        .iter()
        .filter(|c| fingerprint(&Path::new(&record.folders[c.folder]).join(&c.path)) != c.after)
        .map(|c| record.shown(c))
        .collect();
    if !moved.is_empty() {
        return Err(OttoError::conflict(format!(
            "changed since chat {n} left {}: {} — putting {} back would undo that too, so nothing was changed",
            if moved.len() == 1 { "it" } else { "them" },
            moved.join(", "),
            if moved.len() == 1 { "it" } else { "them" }
        )));
    }
    for change in &record.changed {
        let live = Path::new(&record.folders[change.folder]).join(&change.path);
        if change.existed {
            place(&before.join(change.folder.to_string()).join(&change.path), &live)?;
        } else if std::fs::symlink_metadata(&live).is_ok() {
            std::fs::remove_file(&live)?;
        }
    }
    record.undone_at = Some(Timestamp::now());
    write_record(&dir, &record)?;
    Ok(Undone { record })
}

/// How many files a note names; the diff has the rest.
const NAMED: usize = 20;

/// What the run's next wake is told about chat `record`: what changed — or, `undone`, what was put
/// back — and to re-read it, since what it knew of those files is out of date either way.
pub fn note_text(record: &Record, run_dir: &Path, undone: bool) -> String {
    let files = record.shown_all();
    let mut named = files.iter().take(NAMED).map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n");
    if files.len() > NAMED {
        named.push_str(&format!("\n- and {} more: see the diff", files.len() - NAMED));
    }
    let diff = diff_path(run_dir, record.n);
    let when = crate::clock::local_clock(record.started_at);
    if undone {
        format!(
            "The person undid chat {n} (from {when}): these files are back as they were before it, and what it \
             changed in them is gone:\n\n{named}\n\nWhat it had changed is `{diff}`. Re-read them before relying \
             on what you knew of them.",
            n = record.n,
            diff = diff.display()
        )
    } else {
        format!(
            "In chat {n} at {when}, the person had these files changed:\n\n{named}\n\nThe diff is `{diff}`. Re-read \
             them before relying on what you knew of them.",
            n = record.n,
            diff = diff.display()
        )
    }
}

/// Tell the run: a note from otto, about the chat. None when nothing changed, or no wake will read
/// a note — the run is over; otherwise the note's id, or why it couldn't be left.
pub fn tell_run(id: &str, run_dir: &Path, record: &Record, undone: bool) -> Option<Result<String, OttoError>> {
    if record.changed.is_empty() {
        return None;
    }
    let origin = crate::notes::Origin {
        from: Some(crate::state::NoteFrom::Otto),
        about: Some(crate::state::NoteAbout {
            kind: crate::state::NoteAboutKind::Chat,
            reference: record.n.to_string(),
            version: None,
            event: Some(if undone { "undone" } else { "changed" }.to_string()),
            title: None,
        }),
    };
    match crate::notes::add_from(id, &note_text(record, run_dir, undone), false, origin) {
        Ok(note) => Some(Ok(note.id)),
        Err(e) if e.code == 2 => None,
        Err(e) => Some(Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scene {
        _tmp: tempfile::TempDir,
        run: PathBuf,
        folder: PathBuf,
    }

    fn scene() -> Scene {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (run, folder) = (root.join("run"), root.join("thread"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        std::fs::write(folder.join("log.md"), "one\n").unwrap();
        std::fs::write(folder.join("open.md"), "- a\n").unwrap();
        std::fs::write(folder.join(".git/HEAD"), "ref\n").unwrap();
        Scene { _tmp: tmp, run, folder }
    }

    fn chat(s: &Scene, edit: impl FnOnce(&Path)) -> Record {
        let snap = take(&s.run, std::slice::from_ref(&s.folder), "sess").unwrap();
        edit(&s.folder);
        snap.end(&s.run).unwrap()
    }

    fn files_changed(record: &Record) -> Vec<(String, bool, bool)> {
        record.changed.iter().map(|c| (c.path.clone(), c.existed, c.after.is_some())).collect()
    }

    /// Edited, made and removed are each a change, in the diff and the record; `.git` and what
    /// didn't change are neither.
    #[test]
    fn a_chat_ending_writes_down_what_it_changed() {
        let s = scene();
        let record = chat(&s, |f| {
            std::fs::write(f.join("log.md"), "one\ntwo\n").unwrap();
            std::fs::write(f.join("decisions.md"), "B\n").unwrap();
            std::fs::remove_file(f.join("open.md")).unwrap();
            std::fs::write(f.join(".git/HEAD"), "moved\n").unwrap();
        });
        assert_eq!(record.n, 1);
        let mut changed = files_changed(&record);
        changed.sort();
        assert_eq!(
            changed,
            vec![("decisions.md".into(), false, true), ("log.md".into(), true, true), ("open.md".into(), true, false)]
        );
        let diff = std::fs::read_to_string(diff_path(&s.run, 1)).unwrap();
        assert!(diff.contains("+two"), "{diff}");
        assert!(diff.contains("+B") && diff.contains("-- a"), "{diff}");
        assert!(diff.contains("thread/log.md"), "{diff}");
        assert!(!diff.contains("HEAD"), "{diff}");
        assert_eq!(read(&s.run, 1).unwrap(), record);
    }

    #[test]
    fn a_chat_that_changed_nothing_leaves_no_diff_and_the_next_is_numbered_after_it() {
        let s = scene();
        let record = chat(&s, |_| {});
        assert!(record.changed.is_empty());
        assert!(!diff_path(&s.run, 1).exists());
        assert_eq!(chat(&s, |_| {}).n, 2);
        assert_eq!(latest_undoable(&s.run), None);
    }

    /// Undo puts back exactly what the chat changed, and leaves what changed elsewhere since.
    #[test]
    fn undo_puts_back_what_the_chat_changed_and_only_that() {
        let s = scene();
        chat(&s, |f| {
            std::fs::write(f.join("log.md"), "one\ntwo\n").unwrap();
            std::fs::write(f.join("decisions.md"), "B\n").unwrap();
            std::fs::remove_file(f.join("open.md")).unwrap();
        });
        std::fs::write(s.folder.join("refs.md"), "a wake's\n").unwrap();
        assert_eq!(latest_undoable(&s.run), Some(1));
        let undone = undo(&s.run, 1).unwrap();
        assert!(undone.record.undone_at.is_some());
        assert_eq!(std::fs::read_to_string(s.folder.join("log.md")).unwrap(), "one\n");
        assert_eq!(std::fs::read_to_string(s.folder.join("open.md")).unwrap(), "- a\n");
        assert!(!s.folder.join("decisions.md").exists());
        assert_eq!(std::fs::read_to_string(s.folder.join("refs.md")).unwrap(), "a wake's\n", "not the chat's");
        assert!(undo(&s.run, 1).unwrap_err().message.contains("undone already"));
        assert_eq!(latest_undoable(&s.run), None);
    }

    /// Once something has built on a file the chat left, undo would take that too: refused, and
    /// nothing is touched — not even the files that would have gone back cleanly.
    #[test]
    fn undo_is_refused_once_a_file_has_moved_on() {
        let s = scene();
        chat(&s, |f| {
            std::fs::write(f.join("log.md"), "one\ntwo\n").unwrap();
            std::fs::write(f.join("decisions.md"), "B\n").unwrap();
        });
        std::fs::write(s.folder.join("log.md"), "one\ntwo\nthree\n").unwrap();
        let err = undo(&s.run, 1).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(err.message.contains("thread/log.md") && !err.message.contains("decisions"), "{}", err.message);
        assert_eq!(std::fs::read_to_string(s.folder.join("decisions.md")).unwrap(), "B\n", "nothing touched");
        // Removed again by hand is moved on too.
        std::fs::write(s.folder.join("log.md"), "one\ntwo\n").unwrap();
        std::fs::remove_file(s.folder.join("decisions.md")).unwrap();
        assert!(undo(&s.run, 1).unwrap_err().message.contains("decisions.md"));
    }

    #[test]
    fn only_the_newest_chats_keep_their_copy() {
        let s = scene();
        for i in 0..KEPT + 2 {
            chat(&s, |f| std::fs::write(f.join("log.md"), format!("{i}\n")).unwrap());
        }
        assert!(!chats(&s.run).join("1").join(BEFORE).exists());
        assert!(!chats(&s.run).join("2").join(BEFORE).exists());
        assert!(chats(&s.run).join("3").join(BEFORE).exists());
        assert!(diff_path(&s.run, 1).exists(), "the diff stays");
        assert!(undo(&s.run, 1).unwrap_err().message.contains("copy is gone"));
    }

    /// The next wake hears from otto what a chat changed, and later that it was undone, with the
    /// files and the diff; a chat that changed nothing, or a run that is over, leaves no note.
    #[test]
    fn the_run_is_told_what_a_chat_changed_and_what_was_put_back() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("cs-tell", "a goal").unwrap();
        let s = scene();
        assert!(tell_run("cs-tell", &s.run, &chat(&s, |_| {}), false).is_none(), "nothing changed");
        let record = chat(&s, |f| std::fs::write(f.join("log.md"), "two\n").unwrap());
        let note = tell_run("cs-tell", &s.run, &record, false).unwrap().unwrap();
        let state = crate::state::read_run("cs-tell").unwrap();
        let left = state.notes.iter().find(|n| n.id == note).unwrap();
        assert_eq!(left.from, Some(crate::state::NoteFrom::Otto));
        let about = left.about.as_ref().unwrap();
        assert_eq!((about.kind, about.reference.as_str(), about.event.as_deref()), (crate::state::NoteAboutKind::Chat, "2", Some("changed")));
        let text = note_text(&record, &s.run, false);
        assert!(text.contains("In chat 2 at") && text.contains("thread/log.md") && text.contains("chats/2.diff"), "{text}");
        assert!(text.contains("Re-read them"), "{text}");
        let undone = note_text(&record, &s.run, true);
        assert!(undone.starts_with("The person undid chat 2") && undone.contains("thread/log.md"), "{undone}");

        crate::state::transaction("cs-tell", |_, st| {
            st.status = crate::state::Status::Stopped;
            Ok(())
        })
        .unwrap();
        assert!(tell_run("cs-tell", &s.run, &record, true).is_none(), "no wake will read it");
    }

    #[test]
    fn a_note_names_at_most_twenty_files() {
        let s = scene();
        let record = chat(&s, |f| (0..25).for_each(|i| std::fs::write(f.join(format!("f{i:02}")), "x").unwrap()));
        let text = note_text(&record, &s.run, false);
        assert_eq!(text.lines().filter(|l| l.starts_with("- ")).count(), NAMED + 1, "{text}");
        assert!(text.contains("and 5 more: see the diff"), "{text}");
    }

    #[test]
    fn a_folder_grown_too_big_is_refused_and_leaves_nothing() {
        let s = scene();
        for i in 0..=crate::chat_edits::MAX_FILES {
            std::fs::write(s.folder.join(format!("f{i}")), "").unwrap();
        }
        let err = take(&s.run, std::slice::from_ref(&s.folder), "sess").unwrap_err();
        assert!(err.message.contains("--read-only"), "{}", err.message);
        assert!(numbers(&s.run).is_empty());
    }
}
