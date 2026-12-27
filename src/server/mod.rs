//! `otto serve` — the web UI.
//!
//! A view over the run directory: every handler calls the same `core` function the matching CLI
//! command does. The one thing it holds rather than reads is the chats open in the page (`chats`),
//! each an `otto chat` that journals itself and changes no run. Stop it and nothing about any run
//! changes; runs keep waking under poke, and `otto ls` still answers. So keeping it
//! running is a convenience, not a correctness matter: `otto service start` has launchd do it (see
//! `launchd`), and nothing breaks when it is down.
//!
//! It binds 127.0.0.1 and nothing else, with no login. A POST here can start `claude` with
//! bypassed permissions, so "only this machine" has to hold against the browser too, not just the
//! network: see [`guard`] for how another website is kept from driving it.

mod assets;
mod chats;
mod handlers;
mod live;
mod pty;

use crate::error::OttoError;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use std::sync::Arc;

pub use crate::paths::DEFAULT_PORT;

#[derive(clap::Args, Debug)]
pub struct ServeArgs {
    /// Port on 127.0.0.1 to listen on
    #[arg(long, default_value_t = DEFAULT_PORT)]
    pub port: u16,
    /// Open the page in your browser once it is listening
    #[arg(long)]
    pub open: bool,
}

/// What every handler can see. `offset` is read before the runtime starts any thread — see
/// `clock::local_offset`. `chats` is the one thing the server holds rather than reads (`chats`).
#[derive(Clone)]
pub struct AppState {
    pub port: u16,
    pub offset: time::UtcOffset,
    pub chats: Arc<chats::Chats>,
}

pub fn serve(args: ServeArgs) -> Result<(), OttoError> {
    crate::logs::stamp_output();
    let offset = crate::clock::local_offset();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| OttoError::usage(format!("cannot start the server runtime: {e}")))?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.port))
            .await
            .map_err(|e| OttoError::usage(format!("cannot listen on 127.0.0.1:{}: {e}", args.port)))?;
        let port = listener.local_addr()?.port();
        // So a wake's sandbox closes this port too, whatever it is (`launchd::web_ports`).
        let port_file = crate::launchd::serve_ports_dir().join(format!("{}.port", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(crate::launchd::serve_ports_dir()).and_then(|()| std::fs::write(&port_file, port.to_string())) {
            eprintln!("otto: couldn't record this port for the sandbox ({e}); a sandboxed wake may reach it");
        }
        let url = format!("http://127.0.0.1:{port}/");
        println!("otto: serving {} on {url}", crate::paths::otto_home().display());
        println!("  Ctrl-C to stop; runs carry on without it");
        if let Err(e) = crate::apps::changes::agents::ensure() {
            eprintln!("otto: couldn't check on the system agents: {e}");
        }
        if args.open {
            let _ = std::process::Command::new("open").arg(&url).spawn();
        }
        let chats = chats::Chats::new(chats::otto_chat(), chats::Timing::default());
        chats.keep_reaping();
        tokio::spawn(end_chats_on_the_way_out(chats.clone(), port_file.clone()));
        let served = axum::serve(listener, router(AppState { port, offset, chats })).await;
        let _ = std::fs::remove_file(&port_file);
        served.map_err(|e| OttoError::usage(format!("the server stopped: {e}")))
    })
}

/// Ctrl-C, or launchd stopping the service: hang up every live chat and give each the moment it
/// needs to journal its end, then go. Without this the chats' terminals close under them with the
/// process, and only `otto chat` itself is told.
async fn end_chats_on_the_way_out(chats: Arc<chats::Chats>, port_file: std::path::PathBuf) {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut interrupt), Ok(mut terminate)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else {
        return;
    };
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    chats.hang_up_all().await;
    let _ = std::fs::remove_file(&port_file);
    std::process::exit(0);
}

pub fn router(state: AppState) -> Router {
    let state = Arc::new(state);
    let api = Router::new()
        .route("/meta", get(handlers::meta))
        .route("/usage", get(handlers::usage))
        .route("/config/workdir", post(handlers::set_workdir))
        .route("/processes", get(handlers::processes).post(handlers::save_process))
        .route("/processes/delete", post(handlers::delete_process))
        .route("/projects", post(handlers::set_project))
        .route("/cleanup", get(handlers::unused).post(handlers::cleanup))
        .route("/runs", get(handlers::list_runs).post(handlers::start_run))
        .route("/agents", get(handlers::standard_agents))
        .route("/runs/{id}", get(handlers::run_detail))
        .route("/runs/{id}/answer", post(handlers::answer))
        .route("/runs/{id}/notes", post(handlers::add_note))
        .route("/runs/{id}/notes/{note}/drop", post(handlers::drop_note))
        .route("/runs/{id}/period", post(handlers::period))
        .route("/runs/{id}/rename", post(handlers::rename))
        .route("/runs/{id}/stop", post(handlers::stop))
        .route("/runs/{id}/resume", post(handlers::resume))
        .route("/runs/{id}/delete", post(handlers::delete))
        .route("/runs/{id}/wake", post(handlers::wake))
        .route("/runs/{id}/chats/{n}/diff", get(chats::diff))
        .route("/runs/{id}/chats/{n}/undo", post(chats::undo))
        .route("/runs/{id}/chat-edits", post(chats::set_edits))
        .route("/runs/{id}/pause", post(handlers::pause))
        .route("/runs/{id}/messages/{message}", get(handlers::message))
        .route("/runs/{id}/messages/{message}/done", post(handlers::message_done))
        .route("/runs/{id}/outputs/{key}", get(handlers::output))
        .route("/runs/{id}/outputs/{key}/state", post(handlers::output_state))
        .route("/inbox", get(handlers::inbox))
        .route("/feedback", get(handlers::feedback).post(handlers::add_feedback))
        .route("/feedback/{id}/close", post(handlers::close_feedback))
        .route("/feedback/{id}/reopen", post(handlers::reopen_feedback))
        .route("/changes", get(handlers::changes))
        .route("/changes/approve", post(handlers::approve_changes))
        .route("/changes/{id}/{n}", get(handlers::change))
        .route("/changes/{id}/{n}/delta", get(handlers::change_delta))
        .route("/changes/{id}/{n}/evidence/{k}/{*name}", get(handlers::change_evidence))
        .route("/changes/{id}/{n}/revise", post(handlers::revise_change))
        .route("/changes/{id}/{n}/drop", post(handlers::drop_change))
        .route("/changes/{id}/{n}/merge", post(handlers::merge_change))
        .route("/changes/{id}/{n}/post", post(handlers::post_replies))
        .route("/changes/{id}/{n}/discard", post(handlers::discard_replies))
        .route("/changes/{id}/{n}/answer", post(handlers::answer_change))
        .route("/changes/{id}/{n}/allow", post(handlers::allow_change))
        .route("/health", get(handlers::health))
        .route("/runs/{id}/logs", get(handlers::logs))
        .route("/runs/{id}/logs/stream", get(live::logs_stream))
        .route("/runs/{id}/live", get(live::live_stream))
        .route("/runs/{id}/chat", get(chats::socket))
        .route("/runs/{id}/chat/end", post(chats::end))
        .route("/chats", get(chats::list))
        .route("/agent", get(handlers::agent_status))
        .route("/agent/start", post(handlers::agent_start))
        .route("/agent/stop", post(handlers::agent_stop))
        .route("/poke", post(handlers::poke));
    Router::new()
        .nest("/api", api)
        .route("/", get(assets::index))
        .route("/app.js", get(assets::app_js))
        .route("/style.css", get(assets::style_css))
        .route("/favicon.svg", get(assets::favicon))
        .route("/vendor/xterm.js", get(assets::xterm_js))
        .route("/vendor/xterm.css", get(assets::xterm_css))
        .route("/vendor/addon-fit.js", get(assets::xterm_fit_js))
        .route("/fonts/jetbrains-mono.woff2", get(assets::font_mono))
        .route("/fonts/ibm-plex-sans.woff2", get(assets::font_sans))
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Keep every other website out.
///
/// - **Host** must name this server. A DNS-rebinding page resolves its own hostname to 127.0.0.1
///   and would otherwise be same-origin with us; its requests still carry its own name here.
/// - **Origin**, when a browser sends one on a request that changes anything, must be this page.
/// - **Content-Type** on a POST must be JSON. A plain HTML form cannot send that, and a script
///   on another origin can only send it after a CORS preflight this server never approves.
/// - **A websocket** is opened with a GET, and no browser applies CORS to one: any page could open
///   a chat's socket here and type into it. So an upgrade must carry an Origin, and it must be
///   this page.
async fn guard(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    if let Err(why) = check_request(state.port, request.method(), request.headers()) {
        return (StatusCode::FORBIDDEN, Json(ErrorBody { error: why.to_string(), code: 403 })).into_response();
    }
    next.run(request).await
}

fn check_request(port: u16, method: &Method, headers: &HeaderMap) -> Result<(), &'static str> {
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !ours.iter().any(|o| o == host) {
        return Err("this server only answers to 127.0.0.1 and localhost");
    }
    let origin = headers.get(header::ORIGIN).map(|o| o.to_str().unwrap_or(""));
    let from_here = |origin: &str| ours.iter().any(|o| origin == format!("http://{o}"));
    let upgrade = headers.get(header::UPGRADE).and_then(|u| u.to_str().ok()).is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if upgrade {
        return match origin {
            Some(origin) if from_here(origin) => Ok(()),
            _ => Err("a websocket is opened only from this page"),
        };
    }
    if method == Method::GET || method == Method::HEAD {
        return Ok(());
    }
    if origin.is_some_and(|origin| !from_here(origin)) {
        return Err("cross-origin requests are refused");
    }
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|c| c.to_str().ok())
        .is_some_and(|c| c.starts_with("application/json"));
    if !json {
        return Err("send JSON (Content-Type: application/json)");
    }
    Ok(())
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
    code: i32,
}

/// An `OttoError` as an HTTP answer: the status says which kind, the body says what the CLI would
/// have printed.
pub struct ApiError(pub OttoError);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(ErrorBody { error: self.0.message, code: self.0.code })).into_response()
    }
}

/// Run a `core` call off the async threads — every one of them touches files, takes flocks, or
/// waits on a wake to start — and answer with its result as JSON.
pub async fn blocking<T, F>(f: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce() -> Result<T, OttoError> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(err)) => ApiError(err).into_response(),
        Err(join) => ApiError(OttoError::new(format!("the request failed: {join}"), 4)).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::test_support::TempHome;
    use crate::state::commands::{open_gate, test_init, OpenGateArgs};
    use axum::body::Body;
    use tower::ServiceExt;

    const PORT: u16 = 7878;

    fn app() -> Router {
        router(AppState { port: PORT, offset: time::UtcOffset::UTC, chats: chats::Chats::new(chats::otto_chat(), chats::Timing::default()) })
    }

    fn get_req(path: &str) -> axum::http::Request<Body> {
        axum::http::Request::get(path).header("host", format!("127.0.0.1:{PORT}")).body(Body::empty()).unwrap()
    }

    fn post_req(path: &str, body: serde_json::Value) -> axum::http::Request<Body> {
        axum::http::Request::post(path)
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn send(request: axum::http::Request<Body>) -> (StatusCode, serde_json::Value) {
        let response = app().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    /// The page says "from <run>" from this, and a person's and a wake's have none.
    #[test]
    fn the_feedback_page_is_told_who_assigned_an_item_by_name() {
        let _h = TempHome::new();
        test_init("f-driver", "a goal").unwrap();
        crate::apps::feedback::set_driver("f-driver").unwrap();
        crate::apps::feedback::assign("f-driver", None, "build this").unwrap();
        crate::apps::feedback::add("mine").unwrap();
        crate::apps::feedback::send("f-driver", "friction").unwrap();
        let (status, body) = rt().block_on(send(get_req("/api/feedback")));
        assert_eq!(status, StatusCode::OK, "{body}");
        let reports = body["data"]["reports"].as_array().or(body["reports"].as_array()).unwrap().clone();
        let from: Vec<(&str, Option<&str>)> = reports.iter().map(|r| (r["text"].as_str().unwrap(), r["from"].as_str())).collect();
        assert_eq!(from, vec![("friction", None), ("mine", None), ("build this", Some("f-driver"))]);
    }

    #[test]
    fn listing_runs_answers_json() {
        let _h = TempHome::new();
        test_init("2026-09-21-web", "a goal").unwrap();
        let (status, body) = rt().block_on(send(get_req("/api/runs")));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["rows"][0]["id"], "2026-09-21-web");
        assert_eq!(body["rows"][0]["short"], "web");
    }

    /// The page's Approve sends the version it showed: that one is approved; one a newer version
    /// arrived for since is refused with 409, and nothing is decided.
    #[test]
    fn approving_from_the_page_needs_the_version_it_showed() {
        use crate::apps::changes::tests::{change, repo, set_lander, submit_fix};
        let _h = TempHome::new();
        test_init("2026-09-21-wa", "a goal").unwrap();
        test_init("2026-09-21-wal", "land changes").unwrap();
        set_lander("2026-09-21-wal");
        // Stopped, so approving doesn't start it.
        crate::state::transaction("2026-09-21-wal", |_p, s| {
            s.status = crate::state::Status::Stopped;
            Ok(())
        })
        .unwrap();
        let repo = repo();
        crate::apps::changes::submit("2026-09-21-wa", &submit_fix(&repo, "t")).unwrap();
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo.wt)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        git(&["commit", "--quiet", "-am", "louder"]);
        crate::apps::changes::submit("2026-09-21-wa", &submit_fix(&repo, "t")).unwrap();

        let approve = |change: &str| rt().block_on(send(post_req("/api/changes/approve", serde_json::json!({"changes": [change]}))));
        let (status, body) = approve("wa/1@v1");
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("v2"), "{body}");
        assert!(change("2026-09-21-wa", 1).decision.is_none(), "the decision stays unset");
        let (status, body) = approve("wa/1");
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("its latest is v2"), "{body}");
        assert!(change("2026-09-21-wa", 1).decision.is_none());

        let (status, body) = approve("wa/1@v2");
        assert_eq!(status, StatusCode::OK, "{body}");
        let c = change("2026-09-21-wa", 1);
        let d = c.decision.as_ref().unwrap();
        assert_eq!((d.version, d.sha.as_str()), (2, c.latest().sha.as_str()));
        // The page's approval is on record outside the run too, as the command's is.
        let record = crate::apps::changes::approvals::read("2026-09-21-wa", 1).expect("approving from the page leaves a record");
        assert_eq!((record.version, record.sha.as_str(), record.patch_id.as_str()), (2, c.latest().sha.as_str(), c.latest().patch_id.as_str()));
    }

    /// The page's Approve for picked changes: one stale pick refuses the lot, and the others stay
    /// waiting for review, whichever order the page sends them in.
    #[test]
    fn approving_picked_changes_from_the_page_is_all_or_nothing() {
        use crate::apps::changes::tests::{change, repo, set_lander, submit_fix};
        let _h = TempHome::new();
        test_init("2026-09-21-pa", "a goal").unwrap();
        test_init("2026-09-21-pb", "a goal").unwrap();
        test_init("2026-09-21-pl", "land changes").unwrap();
        set_lander("2026-09-21-pl");
        crate::state::transaction("2026-09-21-pl", |_p, s| {
            s.status = crate::state::Status::Stopped;
            Ok(())
        })
        .unwrap();
        let (one, two) = (repo(), repo());
        crate::apps::changes::submit("2026-09-21-pa", &submit_fix(&one, "stale")).unwrap();
        crate::apps::changes::submit("2026-09-21-pb", &submit_fix(&two, "current")).unwrap();
        let approve = |changes: serde_json::Value| rt().block_on(send(post_req("/api/changes/approve", serde_json::json!({"changes": changes}))));
        for picked in [serde_json::json!(["pb/1@v1", "pa/1@v9"]), serde_json::json!(["pa/1@v9", "pb/1@v1"])] {
            let (status, body) = approve(picked);
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(body["error"].as_str().unwrap().contains("Nothing new is approved"), "{body}");
            assert!(change("2026-09-21-pb", 1).decision.is_none(), "{body}");
        }
        let (status, body) = approve(serde_json::json!(["pb/1@v1", "pa/1@v1"]));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(change("2026-09-21-pa", 1).decision.is_some() && change("2026-09-21-pb", 1).decision.is_some());
    }

    /// What the page goes by: the reason when there is one, nothing when there isn't.
    #[test]
    fn a_changes_page_is_given_its_reason_for_no_evidence() {
        use crate::apps::changes::tests::{repo, submit_fix};
        let _h = TempHome::new();
        test_init("2026-09-21-wn", "a goal").unwrap();
        let repo = repo();
        crate::apps::changes::submit("2026-09-21-wn", &crate::apps::changes::Submit { no_evidence: Some("plan only, no code"), ..submit_fix(&repo, "t") }).unwrap();
        let (_, detail) = rt().block_on(send(get_req("/api/changes/wn/1")));
        assert_eq!(detail["version"]["noEvidence"], "plan only, no code", "{detail}");
    }

    /// The review page's "Your data" line: the change JSON carries the version's realdiff.
    #[test]
    fn a_changes_page_is_given_its_versions_realdiff() {
        use crate::apps::changes::tests::{repo, submit_fix};
        let _h = TempHome::new();
        test_init("2026-09-21-rd", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.main.join("package.json"), r#"{"scripts":{"realdiff":"bun scripts/realdiff.ts"}}"#).unwrap();
        crate::apps::changes::realdiff::save(repo.main.to_str().unwrap(), true).unwrap();
        crate::apps::changes::submit("2026-09-21-rd", &submit_fix(&repo, "t")).unwrap();
        let (_, detail) = rt().block_on(send(get_req("/api/changes/rd/1")));
        assert_eq!(detail["version"]["realdiff"]["verdict"], "pending", "{detail}");
    }

    /// A change's screenshot comes back as itself, and nothing the page didn't list comes back at all.
    #[test]
    fn a_changes_evidence_is_served_as_itself_and_inert() {
        use crate::apps::changes::tests::{repo, submit_fix};
        let _h = TempHome::new();
        test_init("2026-09-21-we", "a goal").unwrap();
        let repo = repo();
        let ev = tempfile::tempdir().unwrap();
        std::fs::write(ev.path().join("after.png"), b"\x89PNGbytes").unwrap();
        let found = crate::apps::changes::find_evidence(&[ev.path().to_path_buf()]).unwrap();
        crate::apps::changes::submit("2026-09-21-we", &crate::apps::changes::Submit { evidence: found, no_evidence: None, ..submit_fix(&repo, "t") }).unwrap();

        let response = rt().block_on(app().oneshot(get_req("/api/changes/we/1/evidence/1/after.png"))).unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers["content-type"], "image/png");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert!(headers["content-security-policy"].to_str().unwrap().starts_with("sandbox"));
        let body = rt().block_on(axum::body::to_bytes(response.into_body(), 1 << 20)).unwrap();
        assert_eq!(&body[..], b"\x89PNGbytes");

        let (_, detail) = rt().block_on(send(get_req("/api/changes/we/1")));
        assert_eq!(detail["evidence"][0]["name"], "after.png", "{detail}");
        for path in ["/api/changes/we/1/evidence/1/..%2Fv1.summary.md", "/api/changes/we/1/evidence/1/nope.png", "/api/changes/we/1/evidence/2/after.png"] {
            let response = rt().block_on(app().oneshot(get_req(path))).unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[test]
    fn errors_keep_their_meaning_as_status_codes() {
        let _h = TempHome::new();
        test_init("2026-09-21-nogate", "a goal").unwrap();
        let (status, body) = rt().block_on(send(post_req("/api/runs/nogate/answer", serde_json::json!({"choice": "Approve"}))));
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("no gate open"));

        let (status, _) = rt().block_on(send(get_req("/api/runs/nothing-like-it")));
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn an_answer_from_the_page_closes_the_gate() {
        let _h = TempHome::new();
        test_init("2026-09-21-gate", "a goal").unwrap();
        open_gate(OpenGateArgs {
            id: "2026-09-21-gate".into(),
            slug: "review".into(),
            question: Some("Go?\n\n- Approve\n- Revise".into()),
            question_file: None,
            stdin: false,
            expires_at: None,
            expires_in: None,
            about: None,
        })
        .unwrap();
        let (status, body) =
            rt().block_on(send(post_req("/api/runs/gate/answer", serde_json::json!({"choice": "approve", "noWake": true}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["answer"], "Approve");
        assert!(crate::state::read_run("2026-09-21-gate").unwrap().gate.is_none());
    }

    /// A note to a gated run is recorded, shown on the run, and never wakes it — the gate is
    /// still the question, and a note is not its answer.
    #[test]
    fn a_note_from_the_page_is_recorded_and_can_be_dropped() {
        let _h = TempHome::new();
        test_init("2026-09-21-noted", "a goal").unwrap();
        open_gate(OpenGateArgs {
            id: "2026-09-21-noted".into(),
            slug: "review".into(),
            question: Some("Go?".into()),
            question_file: None,
            stdin: false,
            expires_at: None,
            expires_in: None,
            about: None,
        })
        .unwrap();
        let (status, body) = rt().block_on(send(post_req(
            "/api/runs/noted/notes",
            serde_json::json!({"text": "never touch legacy/", "standing": true, "now": true}),
        )));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["note"]["id"], "001");
        assert!(body["wake"].is_null());
        assert!(body["notWoken"].as_str().unwrap().contains("gate 001 is open"));

        let (_, detail) = rt().block_on(send(get_req("/api/runs/noted")));
        assert_eq!(detail["notes"][0]["text"], "never touch legacy/\n");
        assert_eq!(detail["notes"][0]["standing"], true);

        let (status, body) = rt().block_on(send(post_req("/api/runs/noted/notes/1/drop", serde_json::json!({}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(crate::state::read_run("2026-09-21-noted").unwrap().notes.is_empty());

        let (status, _) = rt().block_on(send(post_req("/api/runs/noted/notes", serde_json::json!({"text": "  "}))));
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn a_run_deleted_from_the_page_is_gone() {
        let _h = TempHome::new();
        crate::state::commands::test_init("2026-10-19-deleted-from-the-page", "a goal").unwrap();
        let (status, body) = rt().block_on(send(post_req("/api/runs/deleted-from-the-page/delete", serde_json::json!({}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["id"], "2026-10-19-deleted-from-the-page");
        let (status, _) = rt().block_on(send(get_req("/api/runs/2026-10-19-deleted-from-the-page")));
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["kept"], "archive/2026-10-19-deleted-from-the-page", "the page keeps the data unless told");

        let (status, unused) = rt().block_on(send(get_req("/api/cleanup")));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(unused[0]["path"], "archive/2026-10-19-deleted-from-the-page");
        let (status, _) = rt().block_on(send(post_req("/api/cleanup", serde_json::json!({"paths": ["config.json"]}))));
        assert_eq!(status, StatusCode::NOT_FOUND);
        let paths = serde_json::json!({"paths": ["archive/2026-10-19-deleted-from-the-page"]});
        let (status, removed) = rt().block_on(send(post_req("/api/cleanup", paths)));
        assert_eq!(status, StatusCode::OK, "{removed}");
        assert_eq!(rt().block_on(send(get_req("/api/cleanup"))).1, serde_json::json!([]));
    }

    #[test]
    fn a_run_deleted_from_the_page_with_its_data_leaves_nothing() {
        let _h = TempHome::new();
        crate::state::commands::test_init("2026-10-19-deleted-whole", "a goal").unwrap();
        let (status, body) =
            rt().block_on(send(post_req("/api/runs/deleted-whole/delete", serde_json::json!({"data": "delete"}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["kept"].is_null());
        assert_eq!(rt().block_on(send(get_req("/api/cleanup"))).1, serde_json::json!([]));
    }

    #[test]
    fn a_run_is_renamed_from_the_page_and_a_taken_name_is_a_conflict() {
        let _h = TempHome::new();
        crate::state::commands::test_init("1", "a goal").unwrap();
        crate::state::commands::test_init("2", "a goal").unwrap();
        let (status, body) = rt().block_on(send(post_req("/api/runs/1/rename", serde_json::json!({"name": "picks"}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["to"], "picks");
        let (status, _) = rt().block_on(send(post_req("/api/runs/2/rename", serde_json::json!({"name": "picks"}))));
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[test]
    fn a_dry_run_from_the_form_creates_nothing() {
        let h = TempHome::new();
        let workdir = h.path().display().to_string();
        let (status, body) = rt().block_on(send(post_req(
            "/api/runs?dryRun=true",
            serde_json::json!({"goal": "a goal", "name": "dry", "workdir": workdir}),
        )));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["planned"]["id"], "1");
        assert_eq!(body["planned"]["name"], "dry");
        assert!(crate::paths::all_run_ids().is_empty());
    }

    /// The page can't prompt, so a run with nowhere to run is refused rather than sent to
    /// wherever the server happened to start — until a default is set, which the page can do.
    #[test]
    fn a_run_from_the_form_needs_a_workdir_or_a_default() {
        let h = TempHome::new();
        let form = serde_json::json!({"goal": "a goal", "slug": "nowhere"});
        let (status, body) = rt().block_on(send(post_req("/api/runs?dryRun=true", form.clone())));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let workdir = h.path().display().to_string();
        let (status, body) = rt().block_on(send(post_req("/api/config/workdir", serde_json::json!({"workdir": workdir}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, meta) = rt().block_on(send(get_req("/api/meta")));
        assert_eq!(meta["workdir"].as_str(), Some(workdir.as_str()));

        let (status, body) = rt().block_on(send(post_req("/api/runs?dryRun=true", form)));
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[test]
    fn usage_answers_json_for_any_window() {
        let _h = TempHome::new();
        let (status, body) = rt().block_on(send(get_req("/api/usage?since=7d&by=day")));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["by"], "day");
        assert_eq!(body["totals"]["wakes"], 0);
        let (status, body) = rt().block_on(send(get_req("/api/usage?since=")));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["since"].is_null(), "an empty window is all time");
        let (status, _) = rt().block_on(send(get_req("/api/usage?since=lately")));
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// The inbox, a message read in full, and marking it done with a reply — the page's whole loop.
    #[test]
    fn a_message_is_read_and_answered_from_the_page() {
        let _h = TempHome::new();
        test_init("2026-09-21-msg", "a goal").unwrap();
        crate::apps::messages::send(
            "2026-09-21-msg",
            &crate::apps::messages::Outgoing {
                kind: crate::apps::messages::MessageKind::Draft,
                title: "Sam asked about rate limits",
                body: "Their key is on the default tier.",
                draft: Some("Hi Sam!"),
                attachments: &[],
                output: None,
            },
        )
        .unwrap();
        let (status, inbox) = rt().block_on(send(get_req("/api/inbox")));
        assert_eq!(status, StatusCode::OK, "{inbox}");
        assert_eq!(inbox["open"], 1);
        assert_eq!(inbox["items"][0]["kind"], "draft");

        let (status, message) = rt().block_on(send(get_req("/api/runs/msg/messages/1")));
        assert_eq!(status, StatusCode::OK, "{message}");
        assert_eq!(message["draft"], "Hi Sam!");
        assert_eq!(message["open"], true);

        let (status, done) = rt().block_on(send(post_req("/api/runs/msg/messages/1/done", serde_json::json!({"reply": "shorter, please"}))));
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(done["done"]["note"]["id"].is_string(), "the reply is a note: {done}");
        let (_, inbox) = rt().block_on(send(get_req("/api/inbox")));
        assert_eq!(inbox["open"], 0);

        let (status, _) = rt().block_on(send(get_req("/api/runs/msg/messages/9")));
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// What the "Its work" panel does: list outputs with the run, read one version, mark a draft
    /// sent, and leave a note about one.
    #[test]
    fn an_output_is_read_marked_and_noted_from_the_page() {
        let _h = TempHome::new();
        test_init("2026-09-21-work", "a goal").unwrap();
        let publish = |text| {
            crate::apps::outputs::publish(
                "2026-09-21-work",
                &crate::apps::outputs::Publish {
                    key: "thread-1",
                    title: "Sam asked about rate limits",
                    text: Some((text, "md")),
                    draft: Some("Hi Sam!"),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        publish("Their key is on the default tier.");
        publish("Their key is on the default tier, which is 100 a minute.");

        let (status, run) = rt().block_on(send(get_req("/api/runs/work")));
        assert_eq!(status, StatusCode::OK, "{run}");
        let line = &run["outputs"]["outputs"][0];
        assert_eq!((line["key"].as_str(), line["state"].as_str()), (Some("thread-1"), Some("waiting")));
        assert_eq!(line["versions"].as_array().map(Vec::len), Some(2));

        let (status, v1) = rt().block_on(send(get_req("/api/runs/work/outputs/thread-1?v=1")));
        assert_eq!(status, StatusCode::OK, "{v1}");
        assert_eq!(v1["text"], "Their key is on the default tier.\n");
        assert_eq!(v1["version"]["draft"], "Hi Sam!");
        let (status, latest) = rt().block_on(send(get_req("/api/runs/work/outputs/thread-1")));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(latest["version"]["n"], 2);

        let (status, marked) = rt().block_on(send(post_req("/api/runs/work/outputs/thread-1/state", serde_json::json!({"state": "done"}))));
        assert_eq!(status, StatusCode::OK, "{marked}");
        assert_eq!((marked["state"].as_str(), marked["stateBy"].as_str()), (Some("done"), Some("person")));

        let note = serde_json::json!({"text": "shorter, please", "standing": false, "now": false, "about": "thread-1@1"});
        let (status, noted) = rt().block_on(send(post_req("/api/runs/work/notes", note)));
        assert_eq!(status, StatusCode::OK, "{noted}");
        assert_eq!(noted["note"]["text"].as_str(), Some("shorter, please\n"), "plan v3 2.6: no \"About output\" opener: {noted}");
        assert_eq!(noted["note"]["about"].as_str(), Some("output thread-1@v1, \"Sam asked about rate limits\""), "{noted}");

        let (status, _) = rt().block_on(send(get_req("/api/runs/work/outputs/nope")));
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = rt().block_on(send(get_req("/api/runs/work/outputs/thread-1?v=9")));
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// What the Status block reads: the status apart from the work, whether it is stale, and its text.
    #[test]
    fn the_status_comes_apart_from_the_work_and_says_whether_it_is_stale() {
        let _h = TempHome::new();
        test_init("2026-09-21-stat", "a goal").unwrap();
        let publish = |key, text| {
            let p = crate::apps::outputs::Publish { key, title: "GT2 waits on PR #179", text: Some((text, "md")), ..Default::default() };
            crate::apps::outputs::publish("2026-09-21-stat", &p).unwrap();
        };
        publish(crate::apps::outputs::STATUS_KEY, "Where it stands.");
        publish("2026-11-30-report", "No regression.");

        let (status, run) = rt().block_on(send(get_req("/api/runs/stat")));
        assert_eq!(status, StatusCode::OK, "{run}");
        assert_eq!(run["outputs"]["status"]["key"], "status");
        assert_eq!(run["outputs"]["statusStale"], false);
        let keys: Vec<_> = run["outputs"]["outputs"].as_array().unwrap().iter().map(|o| o["key"].as_str().unwrap()).collect();
        assert_eq!(keys, vec!["2026-11-30-report"]);

        let dir = crate::paths::run_dir("2026-09-21-stat").unwrap();
        let flag = crate::apps::outputs::OutputsEvent::StatusNotUpdated { wake: 1, since: None, said: vec!["an output".into()] };
        crate::event::record(&dir, &flag.into()).unwrap();
        let (_, run) = rt().block_on(send(get_req("/api/runs/stat")));
        assert_eq!(run["outputs"]["statusStale"], true);

        let (status, doc) = rt().block_on(send(get_req("/api/runs/stat/outputs/status?v=1")));
        assert_eq!(status, StatusCode::OK, "{doc}");
        assert_eq!(doc["text"], "Where it stands.\n");
    }

    #[test]
    fn a_run_is_paused_and_resumed_from_the_page() {
        let _h = TempHome::new();
        test_init("2026-09-21-hold", "a goal").unwrap();
        let (status, body) = rt().block_on(send(post_req("/api/runs/hold/pause", serde_json::json!({"for": "2h"}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["until"].is_string());
        assert!(crate::state::read_run("2026-09-21-hold").unwrap().is_paused());
        let (_, detail) = rt().block_on(send(get_req("/api/runs/hold")));
        assert_eq!(detail["glance"]["mood"], "paused");

        let (status, body) = rt().block_on(send(post_req("/api/runs/hold/resume", serde_json::json!({}))));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!crate::state::read_run("2026-09-21-hold").unwrap().is_paused());

        let (status, _) = rt().block_on(send(post_req("/api/runs/hold/pause", serde_json::json!({"for": "soon"}))));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, health) = rt().block_on(send(get_req("/api/health")));
        assert_eq!(status, StatusCode::OK, "{health}");
        assert!(health["problems"].is_array());
    }

    #[test]
    fn a_path_in_place_of_an_id_names_no_run() {
        let _h = TempHome::new();
        let (status, _) = rt().block_on(send(get_req("/api/runs/..%2F..")));
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// On a phone the top nav used to scroll inside itself, hiding items (the current page's among them)
    /// with nothing to say they were there. Every item has to stay in view instead, however narrow.
    #[test]
    fn the_top_nav_wraps_on_a_row_of_its_own_when_narrow() {
        let css = include_str!("../../web/style.css");
        let at = css.find(".top nav {").expect("a rule for the top bar's nav");
        let narrow = css[..at].rfind("@media").expect("that rule sits in a media query");
        assert!(css[narrow..at].starts_with("@media (max-width: 720px)"), "only below the width it stops fitting");
        assert!(css[narrow..at].contains("flex-wrap: wrap"), "the bar wraps, to give the nav its own row");
        let rule = &css[at..at + css[at..].find('}').unwrap()];
        for wanted in ["flex: 0 0 100%", "flex-wrap: wrap", "overflow-x: visible"] {
            assert!(rule.contains(wanted), "{wanted} missing from {rule}");
        }
    }

    /// A change waiting for approval used to show only as a small number on the Changes link, and
    /// not at all in the tab, so a tab saying plain "otto" could have changes waiting behind it.
    #[test]
    fn changes_to_approve_show_in_the_top_right_and_in_the_tab() {
        let html = include_str!("../../web/index.html");
        let right = &html[html.find(r#"class="top-right""#).expect("the top right of the bar")..];
        assert!(right.contains(r##"<a class="to-approve" id="to-approve" href="#/changes" hidden>"##), "a link to Changes, hidden until there is one");

        let js = include_str!("../../web/app.js");
        let at = js.find("async function refreshChrome").unwrap();
        let chrome = &js[at..at + js[at..].find("let lastHealth").unwrap()];
        assert!(chrome.contains("${changes.textContent} to approve"), "it says what it counts");
        assert!(chrome.contains("toApprove.hidden = !inbox.changes"), "and goes away when none wait");
        assert!(chrome.contains("const waiting = inbox.open + inbox.changes"), "the tab counts changes as well as the inbox");
        assert!(chrome.contains("document.title = waiting ?"), "the tab's count is that sum");
    }

    /// A change the landing step has landed stays `landing` while otto installs it; the page said
    /// the lander was landing it all that while. The list tells it which (`changes::Line::installing`).
    #[test]
    fn a_change_otto_is_installing_is_not_shown_as_the_lander_landing_it() {
        let js = include_str!("../../web/app.js");
        let at = js.find("function changeStateText").unwrap();
        let words = &js[at..at + js[at..].find("\n}\n").unwrap()];
        assert!(words.contains(r#"l.installing ? "Landed — otto is installing it" : "The lander is landing it""#), "{words}");
        let at = js.find("function changeChip").unwrap();
        let chip = &js[at..at + js[at..].find("\n}\n").unwrap()];
        assert!(chip.contains(r#"l.installing ? "Installing" : l.state === "landing" ? "Landing""#), "{chip}");
    }

    /// Opening a change is a route, which builds the changes view again: ticks kept inside the view
    /// were lost to any click on a row. And a tick is for the version it was put on.
    #[test]
    fn changes_ticked_to_approve_stay_ticked_when_one_is_opened() {
        let js = include_str!("../../web/app.js");
        let kept = js.find("\nconst pickedChanges = new Map();").expect("the ticks, outside any view");
        let at = js.find("function changesView").unwrap();
        assert!(kept < at);
        let view = &js[at..at + js[at..].find("\n}\n").unwrap()];
        assert!(view.contains("const picked = pickedChanges;"), "the view uses the ones that outlive it");
        assert!(view.contains("if (l && l.version === version) continue;"), "a newer version isn't approved on an older one's tick");
    }

    /// The reason the guard exists: another site in the same browser must not be able to stop,
    /// wake or start anything.
    #[test]
    fn other_websites_are_refused() {
        let _h = TempHome::new();
        test_init("2026-09-21-safe", "a goal").unwrap();

        let mut foreign = post_req("/api/runs/safe/stop", serde_json::json!({}));
        foreign.headers_mut().insert("origin", "http://evil.test".parse().unwrap());
        assert_eq!(rt().block_on(send(foreign)).0, StatusCode::FORBIDDEN);

        let mut rebound = get_req("/api/runs");
        rebound.headers_mut().insert("host", "evil.test:7878".parse().unwrap());
        assert_eq!(rt().block_on(send(rebound)).0, StatusCode::FORBIDDEN);

        let form = axum::http::Request::post("/api/runs/safe/stop")
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("reason=x"))
            .unwrap();
        assert_eq!(rt().block_on(send(form)).0, StatusCode::FORBIDDEN);

        assert_eq!(crate::state::read_run("2026-09-21-safe").unwrap().status, crate::state::Status::Running);

        // The page itself is allowed.
        let mut ours = post_req("/api/runs/safe/stop", serde_json::json!({}));
        ours.headers_mut().insert("origin", format!("http://localhost:{PORT}").parse().unwrap());
        ours.headers_mut().insert("host", format!("localhost:{PORT}").parse().unwrap());
        // Stopping probes tmux for a session; with none running that is a harmless miss.
        let (status, body) = rt().block_on(send(ours));
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// A websocket is a GET no browser applies CORS to, so the guard asks it for this page's Origin
    /// where it lets any other GET through. `tests/web_chat.rs` opens real ones.
    #[test]
    fn a_websocket_opens_only_from_this_page() {
        let headers = |pairs: &[(&'static str, String)]| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, format!("127.0.0.1:{PORT}").parse().unwrap());
            for (k, v) in pairs {
                h.insert(*k, v.parse().unwrap());
            }
            h
        };
        let upgrade = ("upgrade", "websocket".to_string());
        let ours = ("origin", format!("http://127.0.0.1:{PORT}"));
        assert_eq!(check_request(PORT, &Method::GET, &headers(&[upgrade.clone(), ours.clone()])), Ok(()));
        assert_eq!(check_request(PORT, &Method::GET, &headers(&[("upgrade", "WebSocket".into()), ours.clone()])), Ok(()));
        assert!(check_request(PORT, &Method::GET, &headers(std::slice::from_ref(&upgrade))).is_err(), "no Origin: not a page of ours");
        assert!(check_request(PORT, &Method::GET, &headers(&[upgrade.clone(), ("origin", "http://evil.test".into())])).is_err());
        assert!(check_request(PORT, &Method::GET, &headers(&[upgrade, ("origin", "null".into())])).is_err(), "a sandboxed frame");
        assert_eq!(check_request(PORT, &Method::GET, &headers(&[])), Ok(()), "any other GET is as it was");
    }
}
