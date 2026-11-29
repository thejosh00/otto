//! tests/web_chat.rs — the web page's chat panel end to end (plans/web-chat.md): a real `otto serve`,
//! a real websocket, and a real `otto chat` on the server's pseudo-terminal, with a stub in place of
//! claude that says what it was given and repeats what it is typed.

mod support;

use futures_util::{SinkExt, StreamExt};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

const OTTO: &str = support::OTTO;

/// `otto serve`, stopped as the service is — SIGTERM, so it ends its chats — when the test is done
/// with it, however the test ends. A failed assertion that left it running would leave its chats
/// running too.
struct Server(Child);

impl Server {
    fn stop(&mut self) -> std::process::ExitStatus {
        unsafe {
            libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM);
        }
        let until = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            if std::time::Instant::now() > until {
                let _ = self.0.kill();
                return self.0.wait().unwrap();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            self.stop();
        }
    }
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["home", "repo", "projects"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // claude, as a chat starts it: says whether the opening carried what the page was showing,
        // then repeats each line typed, until it is hung up.
        let stub = root.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\ncase \"$*\" in *'is looking at change 1/2'*) echo about-seen;; esac\n\
             echo \"stub-ready chat=$OTTO_CHAT\"\nwhile IFS= read -r line; do echo \"heard:$line\"; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // Named `claude`, so nothing here can reach the real one.
        std::fs::write(
            root.join("home/config.json"),
            serde_json::json!({"launchers": [{"name": "claude", "command": stub.display().to_string()}]}).to_string(),
        )
        .unwrap();
        Scratch { _dir: dir, root }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = support::otto_command();
        command
            .args(args)
            .current_dir(self.root.join("repo"))
            .env("OTTO_HOME", self.root.join("home"))
            .env("OTTO_CLAUDE_PROJECTS_DIR", self.root.join("projects"))
            .env("OTTO_BIN", OTTO)
            .env_remove("TMUX")
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .env_remove("OTTO_CHAT");
        command
    }

    fn run(&self, name: &str) -> String {
        let repo = self.root.join("repo");
        let out = self
            .command(&["state", "init", "--goal", "g", "--name", name, "--perpetual", "--detach", "none", "--workdir", repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let list = self.command(&["state", "list", "--json"]).output().unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
        list.as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
    }

    fn journal(&self, id: &str) -> String {
        std::fs::read_to_string(self.root.join("home/runs").join(id).join("journal.jsonl")).unwrap_or_default()
    }

    /// `otto serve` on a port of its own, and that port once it is listening.
    #[allow(clippy::zombie_processes)] // handed back in a `Server`, which waits on it
    fn serve(&self) -> (Server, u16) {
        let mut server = self.command(&["serve", "--port", "0"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut said = BufReader::new(server.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            if said.read_line(&mut line).unwrap() == 0 {
                let status = server.wait().unwrap();
                panic!("the server ended before it listened: {status:?}");
            }
            if let Some(at) = line.find("http://127.0.0.1:") {
                let port: String = line[at + 17..].chars().take_while(char::is_ascii_digit).collect();
                // Read on, so the server never blocks writing to a full pipe.
                std::thread::spawn(move || std::io::copy(&mut said, &mut std::io::sink()));
                return (Server(server), port.parse().unwrap());
            }
        }
    }
}

async fn open(port: u16, path: &str, origin: &str) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://127.0.0.1:{port}{path}").into_client_request().unwrap();
    request.headers_mut().insert("origin", origin.parse().unwrap());
    tokio_tungstenite::connect_async(request).await.map(|(socket, _)| socket)
}

fn ours(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// What arrives until the terminal has drawn `want`: the terminal's bytes, and the control messages.
async fn until(socket: &mut Socket, want: &str) -> (String, Vec<serde_json::Value>) {
    let mut drawn = String::new();
    let mut control = Vec::new();
    let read = async {
        while !drawn.contains(want) {
            match socket.next().await {
                Some(Ok(Message::Binary(bytes))) => drawn.push_str(&String::from_utf8_lossy(&bytes)),
                Some(Ok(Message::Text(text))) => control.push(serde_json::from_str(text.as_str()).unwrap()),
                Some(Ok(_)) => {}
                other => panic!("the socket ended before {want:?}: {other:?}\ndrawn: {drawn:?}\ncontrol: {control:?}"),
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(20), read).await.is_err() {
        panic!("never drew {want:?}\ndrawn: {drawn:?}\ncontrol: {control:?}");
    }
    (drawn, control)
}

/// The control message that says the chat ended, skipping whatever is drawn first.
async fn ended(socket: &mut Socket) -> serde_json::Value {
    let read = async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
                    if value.get("ended").is_some() {
                        return value;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the socket ended without saying so: {other:?}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), read).await.expect("the chat never ended")
}

fn post(port: u16, path: &str) -> String {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

/// A POST with `body`, as the page sends one: the status line and the JSON that came back.
fn post_json(port: u16, path: &str, body: &serde_json::Value) -> (String, serde_json::Value) {
    let body = body.to_string();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, json) = answer.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().to_string(), serde_json::from_str(json).unwrap_or_else(|_| panic!("{answer}")))
}

fn get(port: u16, path: &str) -> serde_json::Value {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    serde_json::from_str(body).unwrap_or_else(|_| panic!("{answer}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_in_the_page_is_otto_chat_on_a_terminal_and_ends_in_the_journal() {
    let s = Scratch::new();
    let id = s.run("asked");
    let (mut server, port) = s.serve();

    let path = format!("/api/runs/{id}/chat?about=change%201%2F2&cols=100&rows=30");
    let mut page = open(port, &path, &ours(port)).await.expect("the page opens a chat");
    let (drawn, control) = until(&mut page, &format!("stub-ready chat={id}")).await;
    assert_eq!(control[0]["chat"]["run"], id.as_str(), "{control:?}");
    assert_eq!(control[0]["chat"]["about"], "change 1/2");
    // `otto chat` itself started it — as a chat of this run, with what the page was showing in
    // its opening — and journaled that it did.
    assert!(drawn.contains("about-seen"), "{drawn}");
    assert!(s.journal(&id).contains("\"chat-started\""), "{}", s.journal(&id));

    page.send(Message::Binary(b"hello there\n".to_vec().into())).await.unwrap();
    until(&mut page, "heard:hello there").await;

    // Another tab: the same chat, with what it has drawn so far.
    let mut other = open(port, &format!("/api/runs/{id}/chat"), &ours(port)).await.unwrap();
    let (replayed, _) = until(&mut other, "heard:hello there").await;
    assert!(replayed.contains("stub-ready"), "{replayed}");
    let live = get(port, "/api/chats");
    assert_eq!(live[0]["run"], id.as_str(), "{live}");
    assert_eq!(live[0]["attached"], 2, "{live}");

    // Another website can't open one.
    let refused = open(port, &format!("/api/runs/{id}/chat"), "http://evil.test").await;
    assert!(refused.is_err(), "a foreign page opened a chat");

    // End chat: both tabs are told, and otto chat journaled the end.
    let answer = post(port, &format!("/api/runs/{id}/chat/end"));
    assert!(answer.starts_with("HTTP/1.1 200") && answer.contains("\"ended\":true"), "{answer}");
    ended(&mut page).await;
    ended(&mut other).await;
    let journal = s.journal(&id);
    assert!(journal.contains("\"chat-ended\""), "a hung-up chat still journals its end: {journal}");
    assert_eq!(get(port, "/api/chats"), serde_json::json!([]));
    assert!(server.stop().success());
}

/// The server stopping — Ctrl-C, or launchd stopping the service — ends each chat properly first.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_stops_ends_its_chats_in_the_journal() {
    let s = Scratch::new();
    let id = s.run("left-open");
    let (mut server, port) = s.serve();
    let mut page = open(port, &format!("/api/runs/{id}/chat"), &ours(port)).await.unwrap();
    until(&mut page, "stub-ready").await;
    drop(page); // detached: a closed tab doesn't end it
    assert_eq!(get(port, "/api/chats")[0]["attached"], 0);

    let status = server.stop();
    assert!(status.success(), "{status:?}");
    let journal = s.journal(&id);
    assert!(journal.contains("\"chat-ended\""), "{journal}");
}

/// A run that isn't there gets a word, not a hang.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_about_no_run_says_why() {
    let s = Scratch::new();
    let (mut server, port) = s.serve();
    let mut page = open(port, "/api/runs/nothing-here/chat", &ours(port)).await.unwrap();
    let said = tokio::time::timeout(Duration::from_secs(10), page.next()).await.unwrap().unwrap().unwrap();
    let said: serde_json::Value = serde_json::from_str(said.to_text().unwrap()).unwrap();
    assert!(said["error"].as_str().is_some_and(|e| !e.is_empty()), "{said}");
    assert!(server.stop().success());
}

/// A chat that may edit holds the run's wake lock while it is open: the page says a chat is open
/// rather than a wake working, a wake is refused and told why, and a note asking for one now is
/// left for the chat's end, which starts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_that_may_edit_holds_back_the_runs_wakes_until_it_ends() {
    let s = Scratch::new();
    let id = s.run("thread");
    let folder = s.root.join("repo/thread");
    std::fs::create_dir_all(&folder).unwrap();
    let set = s.command(&["chat-edits", &id, folder.to_str().unwrap()]).output().unwrap();
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let (mut server, port) = s.serve();

    let mut page = open(port, &format!("/api/runs/{id}/chat"), &ours(port)).await.unwrap();
    until(&mut page, "stub-ready").await;
    assert!(s.journal(&id).contains("\"edits\":["), "{}", s.journal(&id));
    let detail = get(port, &format!("/api/runs/{id}"));
    assert!(detail["chatOpen"].is_string(), "{}", detail["chatOpen"]);
    assert_eq!(detail["running"], false, "a chat is no wake working");
    assert!(detail["glance"]["line"].as_str().unwrap().contains("A chat is open"), "{}", detail["glance"]);

    let wake = s.command(&["wake", &id]).output().unwrap();
    assert_eq!(wake.status.code(), Some(2), "{}", String::from_utf8_lossy(&wake.stderr));
    assert!(String::from_utf8_lossy(&wake.stderr).contains("a chat that may edit is open"), "{}", String::from_utf8_lossy(&wake.stderr));
    let note = s.command(&["note", &id, "read this soon", "--now"]).output().unwrap();
    let said = String::from_utf8_lossy(&note.stdout);
    assert!(note.status.success() && said.contains("a wake starts to read it when the chat ends"), "{said}");
    let ls = s.command(&["ls"]).output().unwrap();
    assert!(String::from_utf8_lossy(&ls.stdout).contains("a chat that's open"), "{}", String::from_utf8_lossy(&ls.stdout));
    assert!(!s.journal(&id).contains("\"wake-started\""), "nothing started beside the chat");

    post(port, &format!("/api/runs/{id}/chat/end"));
    ended(&mut page).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !s.journal(&id).contains("\"wake-started\"") {
        assert!(std::time::Instant::now() < deadline, "the wake asked for never started: {}", s.journal(&id));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let journal = s.journal(&id);
    let started = journal.lines().find(|l| l.contains("\"wake-started\"")).unwrap();
    assert!(started.contains("\"cause\":\"note\""), "{started}");
    assert!(journal.find("\"chat-ended\"").unwrap() < journal.find("\"wake-started\"").unwrap(), "{journal}");
    assert!(server.stop().success());
}

/// What a chat that may edit changed is written down as it ends — on `chat-ended`, and as a diff —
/// and `otto chat undo` puts it back, but not while a chat is open, and not from a chat.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_chat_changed_is_on_record_and_can_be_put_back() {
    let s = Scratch::new();
    let id = s.run("recorded");
    let folder = s.root.join("repo/thread");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("log.md"), "- met Priya\n").unwrap();
    let set = s.command(&["chat-edits", &id, folder.to_str().unwrap()]).output().unwrap();
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let (mut server, port) = s.serve();

    let mut page = open(port, &format!("/api/runs/{id}/chat"), &ours(port)).await.unwrap();
    until(&mut page, "stub-ready").await;
    // The chat's edits, as claude's Edit and Write would leave them.
    std::fs::write(folder.join("log.md"), "- met Priya\n- going with option B\n").unwrap();
    std::fs::write(folder.join("decisions.md"), "option B\n").unwrap();
    let early = s.command(&["chat", "undo", &id]).output().unwrap();
    assert_eq!(early.status.code(), Some(2), "{}", String::from_utf8_lossy(&early.stderr));
    assert!(String::from_utf8_lossy(&early.stderr).contains("undo once it has ended"), "{}", String::from_utf8_lossy(&early.stderr));

    post(port, &format!("/api/runs/{id}/chat/end"));
    ended(&mut page).await;
    let journal = s.journal(&id);
    let end: serde_json::Value = serde_json::from_str(journal.lines().find(|l| l.contains("\"chat-ended\"")).unwrap()).unwrap();
    assert_eq!(end["chat"], 1, "{end}");
    let changed: Vec<&str> = end["changed"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    assert_eq!(changed.len(), 2, "{end}");
    assert!(changed.iter().any(|c| c.ends_with("thread/log.md")) && changed.iter().any(|c| c.ends_with("thread/decisions.md")), "{end}");
    let diff = std::fs::read_to_string(s.root.join("home/runs").join(&id).join("chats/1.diff")).unwrap();
    assert!(diff.contains("+- going with option B") && diff.contains("+option B"), "{diff}");

    let notes = || -> Vec<serde_json::Value> {
        let run: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(s.root.join("home/runs").join(&id).join("run.json")).unwrap()).unwrap();
        run["notes"].as_array().cloned().unwrap_or_default()
    };
    let told = notes();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["from"], "otto");
    assert_eq!(told[0]["about"], serde_json::json!({"kind": "chat", "ref": "1", "event": "changed"}));

    let from_chat = s.command(&["chat", "undo", &id]).env("OTTO_CHAT", &id).output().unwrap();
    assert!(!from_chat.status.success() && String::from_utf8_lossy(&from_chat.stderr).contains("person's to run"));
    let undo = s.command(&["chat", "undo", &id]).output().unwrap();
    assert!(undo.status.success(), "{}", String::from_utf8_lossy(&undo.stderr));
    assert_eq!(std::fs::read_to_string(folder.join("log.md")).unwrap(), "- met Priya\n");
    assert!(!folder.join("decisions.md").exists());
    assert!(s.journal(&id).contains("\"chat-undone\""));
    assert!(String::from_utf8_lossy(&undo.stdout).contains("the run's next wake is told"), "{}", String::from_utf8_lossy(&undo.stdout));
    let told = notes();
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[1]["about"]["event"], "undone");
    let again = s.command(&["chat", "undo", &id]).output().unwrap();
    assert!(!again.status.success(), "nothing left to undo");
    assert!(server.stop().success());
}

/// The page names the folder, sees what a chat changed when it ends — the end says, and the diff
/// reads as a change's does — and puts it back.
#[tokio::test(flavor = "multi_thread")]
async fn the_page_names_the_folder_shows_what_a_chat_changed_and_undoes_it() {
    let s = Scratch::new();
    let id = s.run("paged");
    let folder = s.root.join("repo/thread");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("log.md"), "- met Priya\n").unwrap();
    let (mut server, port) = s.serve();

    let (status, said) = post_json(port, &format!("/api/runs/{id}/chat-edits"), &serde_json::json!({"dirs": ["repo/thread"]}));
    assert!(!status.contains(" 200 "), "a relative folder is refused: {status} {said}");
    let (status, said) = post_json(port, &format!("/api/runs/{id}/chat-edits"), &serde_json::json!({"dirs": [folder]}));
    assert!(status.contains(" 200 "), "{status} {said}");
    assert!(said["dirs"][0].as_str().unwrap().ends_with("repo/thread"), "{said}");
    assert_eq!(get(port, &format!("/api/runs/{id}"))["chatEdits"], said["dirs"]);

    let mut page = open(port, &format!("/api/runs/{id}/chat"), &ours(port)).await.unwrap();
    until(&mut page, "stub-ready").await;
    std::fs::write(folder.join("log.md"), "- met Priya\n- option B\n").unwrap();
    std::fs::write(folder.join("decisions.md"), "option B\n").unwrap();
    post(port, &format!("/api/runs/{id}/chat/end"));
    let end = ended(&mut page).await;
    assert_eq!(end["ended"]["chat"], 1, "{end}");
    assert_eq!(end["ended"]["changed"].as_array().unwrap().len(), 2, "{end}");

    let diff = get(port, &format!("/api/runs/{id}/chats/1/diff"));
    let text = diff["diff"].as_str().unwrap();
    assert!(text.contains("diff --git a/") && text.contains("thread/decisions.md\nnew file\n") && text.contains("+- option B"), "{text}");
    assert_eq!(diff["undoneAt"], serde_json::Value::Null);

    let (status, undone) = post_json(port, &format!("/api/runs/{id}/chats/1/undo"), &serde_json::json!({}));
    assert!(status.contains(" 200 "), "{status} {undone}");
    assert_eq!(undone["files"].as_array().unwrap().len(), 2, "{undone}");
    assert!(undone["told"].as_str().unwrap().contains("next wake is told"), "{undone}");
    assert_eq!(std::fs::read_to_string(folder.join("log.md")).unwrap(), "- met Priya\n");
    assert!(!folder.join("decisions.md").exists());
    assert!(get(port, &format!("/api/runs/{id}/chats/1/diff"))["undoneAt"].is_string());
    let (status, _) = post_json(port, &format!("/api/runs/{id}/chats/1/undo"), &serde_json::json!({}));
    assert!(!status.contains(" 200 "), "undone once: {status}");

    let (status, said) = post_json(port, &format!("/api/runs/{id}/chat-edits"), &serde_json::json!({"dirs": []}));
    assert!(status.contains(" 200 ") && said["dirs"] == serde_json::json!([]), "{status} {said}");
    assert_eq!(get(port, &format!("/api/runs/{id}"))["chatEdits"], serde_json::json!([]));
    assert!(server.stop().success());
}
