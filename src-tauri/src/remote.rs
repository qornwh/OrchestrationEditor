//! 모바일 접속 (기획서 21장). 앱 안에 작은 HTTP 서버를 띄워 폰 브라우저가 같은 화면을 보게 한다.
//!
//! - 서버는 `127.0.0.1`에만 연다. 바깥에서 들어오는 길은 Tailscale(`tailscale serve`)이 맡는다.
//! - 폰은 PC 화면의 QR 코드(일회용 코드)로 한 번 등록한다. 등록된 기기만 명령과 이벤트를 쓸 수 있다.
//! - 원격으로는 **허용 목록에 적은 명령만** 받는다 (`dispatch`). 보기, 답하기·끼어들기, 중지, 이어서 하기, 도구 허용까지다.
//!   토큰 입력, 설정 변경, 결과 반영, 컨테이너 조작은 PC에서만 한다.
//! - 화면이 받는 이벤트(`team-state`, `team-event`)를 WebSocket으로도 그대로 내보낸다.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, Request, State as Ax};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Listener, Manager};
use tokio::sync::{broadcast, watch};

use crate::commands::AppState;
use crate::run::session::now;
use crate::settings::app::AppSettings;

pub const DEFAULT_PORT: u16 = 47615;
/// 등록 코드가 살아 있는 시간(초)
const PAIR_SECS: u64 = 300;
/// 등록 코드를 이만큼 틀리면 그 코드는 버린다
const PAIR_TRIES: u32 = 5;
const COOKIE: &str = "oe_device";
/// 폰으로도 내보내는 이벤트
const FORWARDED: [&str; 2] = ["team-state", "team-event"];
const PC_ONLY: &str = "이 동작은 모바일에서 할 수 없습니다. PC에서 해 주세요";
/// 올릴 수 있는 첨부 파일 크기 (team_commands의 첨부 한도 25MB에 여유를 둔다)
const UPLOAD_LIMIT: usize = 26 * 1024 * 1024;

// ---- 저장하는 것 ----

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Device {
    id: String,
    name: String,
    /// 기기 토큰의 SHA-256 (토큰 자체는 폰의 쿠키에만 있다)
    token_hash: String,
    added: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    enabled: bool,
    port: u16,
    devices: Vec<Device>,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: false, port: DEFAULT_PORT, devices: vec![] }
    }
}

struct Pairing {
    code: String,
    expires: u64,
    tries: u32,
}

#[derive(Default)]
struct Inner {
    config: Config,
    pairing: Option<Pairing>,
    /// 서버가 떠 있으면 그것을 멈추는 손잡이
    stop: Option<watch::Sender<bool>>,
    error: Option<String>,
    /// Tailscale이 준 이 PC의 주소 (예: mypc.tail1234.ts.net)
    ts_host: Option<String>,
    /// 폰에서 여는 주소. tailnet에 HTTPS가 켜져 있으면 https://<주소>, 아니면 http://<주소>:<포트>
    ts_url: Option<String>,
    ts_note: Option<String>,
}

pub struct Remote {
    /// 앱 데이터/remote.json
    file: PathBuf,
    inner: Mutex<Inner>,
    events: broadcast::Sender<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex(len: usize) -> Result<String, String> {
    let mut buf = vec![0u8; len];
    getrandom::fill(&mut buf).map_err(|e| format!("난수를 만들지 못했습니다: {e}"))?;
    Ok(hex(&buf))
}

fn hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

impl Remote {
    pub fn open(data_dir: &Path) -> Self {
        let file = data_dir.join("remote.json");
        let config = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self { file, inner: Mutex::new(Inner { config, ..Default::default() }), events: broadcast::channel(256).0 }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, inner: &Inner) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&inner.config).map_err(|e| e.to_string())?;
        crate::settings::write_atomic(&self.file, &text).map_err(|e| format!("모바일 접속 설정을 저장하지 못했습니다: {e}"))
    }

    pub fn enabled(&self) -> bool {
        self.lock().config.enabled
    }

    /// 요청의 Host(또는 Origin의 주소 부분)가 이 서버의 주소가 맞는지.
    /// PC에서 연 다른 웹페이지가 127.0.0.1로 몰래 요청을 보내는 것(DNS 리바인딩 등)을 막는다.
    fn host_allowed(&self, host: &str) -> bool {
        let host = host.trim().to_ascii_lowercase();
        let inner = self.lock();
        let port = inner.config.port;
        if host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}") {
            return true;
        }
        inner.ts_host.as_deref().is_some_and(|t| host == t || host == format!("{t}:443") || host == format!("{t}:{port}"))
    }

    /// 쿠키에 든 기기 토큰이 등록된 것이면 그 기기 ID
    fn device_of(&self, headers: &HeaderMap) -> Option<String> {
        let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
        let value = cookies.split(';').filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == COOKIE)?.1;
        let (id, token) = value.split_once('.')?;
        let h = hash(token);
        self.lock().config.devices.iter().find(|d| d.id == id && d.token_hash == h).map(|d| d.id.clone())
    }

    fn has_device(&self, id: &str) -> bool {
        self.lock().config.devices.iter().any(|d| d.id == id)
    }
}

// ---- Tailscale ----

fn ts_exe() -> Option<PathBuf> {
    let fixed = Path::new(r"C:\Program Files\Tailscale\tailscale.exe");
    if fixed.is_file() {
        return Some(fixed.to_path_buf());
    }
    let name = if cfg!(windows) { "tailscale.exe" } else { "tailscale" };
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

async fn ts_run(exe: &Path, args: &[&str], secs: u64) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    // 명령 창이 깜빡 뜨지 않게
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(secs), cmd.output())
        .await
        .map_err(|_| "Tailscale이 응답하지 않습니다".to_string())?
        .map_err(|e| format!("Tailscale을 실행하지 못했습니다: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(text.trim().to_string()) }
}

/// 로그인되어 켜져 있으면 (이 PC의 Tailscale 주소, tailnet에 HTTPS 인증서가 켜져 있는지)
async fn ts_host(exe: &Path) -> Option<(String, bool)> {
    let v: Value = serde_json::from_str(&ts_run(exe, &["status", "--json"], 4).await.ok()?).ok()?;
    if v["BackendState"].as_str() != Some("Running") {
        return None;
    }
    let name = v["Self"]["DNSName"].as_str()?.trim_end_matches('.').to_ascii_lowercase();
    let https = v["CertDomains"].as_array().is_some_and(|c| !c.is_empty());
    (!name.is_empty()).then_some((name, https))
}

/// Tailscale 상태를 다시 읽어 둔다. `serve`가 true면 이 서버를 tailnet에 내보내 달라고 한다 (여러 번 해도 같다).
///
/// tailnet에 HTTPS 인증서가 켜져 있으면 `https://<주소>`로, 아니면 `http://<주소>:<포트>`로 내보낸다.
/// HTTPS는 사람이 Tailscale 관리 화면에서 따로 켜야 해서, 꺼져 있어도 바로 쓸 수 있게 한다.
/// (tailnet 안의 통신은 Tailscale이 이미 암호화한다.)
async fn ts_refresh(remote: &Remote, serve: bool) {
    let Some(exe) = ts_exe() else {
        let mut inner = remote.lock();
        (inner.ts_host, inner.ts_url, inner.ts_note) = (None, None, None);
        return;
    };
    let port = remote.lock().config.port;
    let target = format!("http://127.0.0.1:{port}");
    let (mut host, mut url, mut note) = (None, None, None);
    match ts_host(&exe).await {
        None => note = Some("Tailscale이 꺼져 있거나 로그인되어 있지 않습니다".to_string()),
        Some((name, https)) => {
            let plain = format!("http://{name}:{port}");
            let secure = format!("https://{name}");
            // 인증서가 꺼진 tailnet에서 HTTPS로 내보내려 하면 명령이 켜는 방법을 보여 주며 기다리기만 한다. 그래서 켜져 있을 때만 시도한다
            let mut served_https = false;
            if https && serve {
                served_https = ts_run(&exe, &["serve", "--bg", &target], 8).await.is_ok();
            }
            if serve && !served_https {
                match ts_run(&exe, &["serve", "--bg", &format!("--http={port}"), &target], 8).await {
                    Ok(_) => url = Some(plain),
                    Err(e) => note = Some(format!("Tailscale로 내보내지 못했습니다 ({})", e.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim())),
                }
            } else {
                url = Some(if https { secure } else { plain });
            }
            host = Some(name);
        }
    }
    let mut inner = remote.lock();
    (inner.ts_host, inner.ts_url, inner.ts_note) = (host, url, note);
}

/// 이 서버를 tailnet에 내보내던 것을 거둔다 (HTTPS와 HTTP 둘 다).
async fn ts_unserve(remote: &Remote) {
    let Some(exe) = ts_exe() else { return };
    let port = remote.lock().config.port;
    let _ = ts_run(&exe, &["serve", "--https=443", "off"], 8).await;
    let _ = ts_run(&exe, &["serve", &format!("--http={port}"), "off"], 8).await;
}

// ---- 서버 ----

#[derive(Clone)]
struct Ctx {
    app: AppHandle,
    remote: Arc<Remote>,
    stop: watch::Receiver<bool>,
}

fn deny(code: StatusCode, text: &str) -> Response {
    (code, Json(text.to_string())).into_response()
}

/// 모든 요청이 먼저 지나는 문: 주소 확인 → (바꾸는 요청이면) 출처 확인 → (명령·이벤트면) 등록된 기기인지
async fn guard(Ax(ctx): Ax<Ctx>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    if !ctx.remote.host_allowed(host) {
        return deny(StatusCode::FORBIDDEN, "허용되지 않은 주소입니다");
    }
    let path = req.uri().path();
    if req.method() != Method::GET || path == "/events" {
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
            let origin_host = origin.split_once("://").map(|(_, h)| h).unwrap_or(origin);
            if !ctx.remote.host_allowed(origin_host) {
                return deny(StatusCode::FORBIDDEN, "허용되지 않은 출처입니다");
            }
        }
    }
    // 등록 전에 쓸 수 있는 것은 화면 파일과 등록 절차뿐이다
    let open = !path.starts_with("/api/") && path != "/events" || path == "/api/session" || path == "/api/pair";
    if !open && ctx.remote.device_of(headers).is_none() {
        return deny(StatusCode::UNAUTHORIZED, "등록되지 않은 기기입니다. PC의 앱 설정에서 QR 코드를 찍어 주세요");
    }
    let mut res = next.run(req).await;
    res.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    res.headers_mut().insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
    res
}

async fn session(Ax(ctx): Ax<Ctx>, headers: HeaderMap) -> Json<Value> {
    Json(serde_json::json!({ "paired": ctx.remote.device_of(&headers).is_some() }))
}

#[derive(Deserialize)]
struct PairBody {
    code: String,
}

fn device_name(headers: &HeaderMap) -> String {
    let ua = headers.get(header::USER_AGENT).and_then(|u| u.to_str().ok()).unwrap_or_default();
    let kind = if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android"
    } else {
        "브라우저"
    };
    kind.to_string()
}

/// QR 코드의 일회용 코드로 이 브라우저를 등록하고, 기기 토큰을 쿠키로 준다.
async fn pair(Ax(ctx): Ax<Ctx>, headers: HeaderMap, Json(body): Json<PairBody>) -> Response {
    let made = (|| -> Result<String, String> {
        let mut inner = ctx.remote.lock();
        let p = inner.pairing.as_mut().filter(|p| p.expires > now()).ok_or("등록 코드가 없거나 시간이 지났습니다. PC에서 QR 코드를 다시 만들어 주세요")?;
        if p.code != body.code.trim() {
            p.tries += 1;
            if p.tries >= PAIR_TRIES {
                inner.pairing = None;
            }
            return Err("등록 코드가 맞지 않습니다".into());
        }
        inner.pairing = None;
        let (id, token) = (random_hex(8)?, random_hex(32)?);
        inner.config.devices.push(Device { id: id.clone(), name: device_name(&headers), token_hash: hash(&token), added: now() });
        ctx.remote.save(&inner)?;
        Ok(format!("{id}.{token}"))
    })();
    match made {
        Ok(value) => {
            let _ = ctx.app.emit("remote-changed", ());
            // Tailscale을 거쳐 HTTPS로 온 요청이면 쿠키도 HTTPS에서만 보내게 한다
            let secure = headers.get("x-forwarded-proto").and_then(|p| p.to_str().ok()) == Some("https");
            let cookie = format!("{COOKIE}={value}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict{}", if secure { "; Secure" } else { "" });
            ([(header::SET_COOKIE, cookie)], Json(serde_json::json!({ "paired": true }))).into_response()
        }
        Err(e) => deny(StatusCode::FORBIDDEN, &e),
    }
}

async fn call(Ax(ctx): Ax<Ctx>, UrlPath(cmd): UrlPath<String>, body: Bytes) -> Response {
    let args: Value = if body.is_empty() { Value::Object(Default::default()) } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };
    match dispatch(&ctx.app, &cmd, &args).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => deny(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
struct UploadQuery {
    project: String,
    name: String,
}

/// 폰에서 붙인 사진·파일을 받아 팀 첨부 폴더에 저장하고 그 경로를 돌려준다 (PC의 붙여넣기와 같은 길).
async fn upload(Ax(ctx): Ax<Ctx>, Query(q): Query<UploadQuery>, body: Bytes) -> Response {
    let state = ctx.app.state::<AppState>();
    let saved = allowed_project(&state, &q.project).and_then(|project| json(crate::team_commands::team_save_paste(state.clone(), project, q.name, body.to_vec())));
    match saved {
        Ok(v) => Json(v).into_response(),
        Err(e) => deny(StatusCode::BAD_REQUEST, &e),
    }
}

async fn events(Ax(ctx): Ax<Ctx>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let Some(device) = ctx.remote.device_of(&headers) else {
        return deny(StatusCode::UNAUTHORIZED, "등록되지 않은 기기입니다");
    };
    ws.on_upgrade(move |socket| pump(socket, ctx, device))
}

/// 이벤트를 폰으로 흘려 보낸다. 밀려서 놓친 것이 있으면 `resync`를 보내 화면이 상태를 다시 읽게 한다.
async fn pump(mut socket: WebSocket, ctx: Ctx, device: String) {
    let mut rx = ctx.remote.events.subscribe();
    let mut stop = ctx.stop.clone();
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let text = match ev {
                    Ok(t) => t,
                    Err(broadcast::error::RecvError::Lagged(_)) => r#"{"event":"resync","payload":null}"#.to_string(),
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                // 보는 중에 PC에서 등록을 지웠으면 바로 끊는다
                if !ctx.remote.has_device(&device) || socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                if !matches!(msg, Some(Ok(_))) {
                    break;
                }
            }
            _ = stop.changed() => break,
        }
    }
}

/// 빌드된 화면(dist)을 그대로 준다. 앱 창이 쓰는 것과 같은 파일이다.
async fn asset(Ax(ctx): Ax<Ctx>, uri: Uri) -> Response {
    let path = if uri.path() == "/" { "/index.html" } else { uri.path() };
    match ctx.app.asset_resolver().get(path.to_string()) {
        Some(a) => ([(header::CONTENT_TYPE, a.mime_type), (header::CACHE_CONTROL, "no-cache".to_string())], a.bytes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// 서버를 띄운다 (이미 떠 있으면 그대로 둔다).
async fn start(app: &AppHandle) -> Result<(), String> {
    let remote = app.state::<Arc<Remote>>().inner().clone();
    let port = {
        let inner = remote.lock();
        if inner.stop.is_some() {
            return Ok(());
        }
        inner.config.port
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("포트 {port}을 열지 못했습니다 (다른 프로그램이 쓰고 있을 수 있습니다): {e}"))?;
    let (tx, rx) = watch::channel(false);
    let ctx = Ctx { app: app.clone(), remote: remote.clone(), stop: rx.clone() };
    let router = Router::new()
        .route("/api/session", get(session))
        .route("/api/pair", post(pair))
        .route("/api/call/{cmd}", post(call))
        .route("/api/upload", post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/events", get(events))
        .fallback(asset)
        .layer(axum::middleware::from_fn_with_state(ctx.clone(), guard))
        .with_state(ctx);
    let mut stop = rx;
    tauri::async_runtime::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stop.wait_for(|v| *v).await;
            })
            .await;
    });
    remote.lock().stop = Some(tx);
    Ok(())
}

/// 앱을 켤 때: 화면 이벤트를 받아 둘 준비를 하고, 켜 둔 상태였으면 서버를 다시 띄운다.
pub fn init(app: &AppHandle, remote: Arc<Remote>) {
    for name in FORWARDED {
        let tx = remote.events.clone();
        app.listen_any(name, move |ev| {
            // 보는 폰이 없으면 버려진다
            let _ = tx.send(format!(r#"{{"event":"{name}","payload":{}}}"#, ev.payload()));
        });
    }
    if remote.enabled() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let result = start(&app).await;
            remote.lock().error = result.err();
            ts_refresh(&remote, true).await;
            let _ = app.emit("remote-changed", ());
        });
    }
}

// ---- 원격으로 받는 명령 (허용 목록) ----

fn arg<T: DeserializeOwned>(args: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(args.get(key).cloned().unwrap_or(Value::Null)).map_err(|_| format!("요청에 '{key}' 값이 없거나 형식이 다릅니다"))
}

/// 원격으로는 PC 앱에 열려 있는 프로젝트만 다룬다 (아무 폴더나 들여다보지 못하게).
fn open_project(state: &AppState, args: &Value, key: &str) -> Result<String, String> {
    allowed_project(state, &arg::<String>(args, key)?)
}

fn allowed_project(state: &AppState, path: &str) -> Result<String, String> {
    let app = AppSettings::load(&state.settings_path).map_err(|e| e.to_string())?;
    app.recent_projects
        .iter()
        .find(|p| p.eq_ignore_ascii_case(path.trim()))
        .cloned()
        .ok_or_else(|| "PC 앱에 열려 있지 않은 프로젝트입니다".to_string())
}

fn json<T: Serialize, E: ToString>(r: Result<T, E>) -> Result<Value, String> {
    serde_json::to_value(r.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn ok<T: Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// 폰에서 붙이는 파일은 방금 `/api/upload`로 올린 것(이 프로젝트의 첨부 폴더 안)만 받는다.
/// PC의 아무 경로나 적어 보내 팀에게 읽히는 일이 없게 한다.
fn uploaded_files(state: &AppState, project: &str, args: &Value) -> Result<Vec<String>, String> {
    let files: Option<Vec<String>> = arg(args, "files")?;
    let files = files.unwrap_or_default();
    if files.is_empty() {
        return Ok(files);
    }
    let dir = crate::team_commands::attach_dir(state, Path::new(project)).canonicalize().map_err(|_| "붙인 파일을 찾을 수 없습니다. 다시 붙여 주세요".to_string())?;
    for f in &files {
        let inside = Path::new(f.trim()).canonicalize().is_ok_and(|p| p.parent() == Some(dir.as_path()));
        if !inside {
            return Err("모바일에서는 방금 올린 파일만 붙일 수 있습니다".into());
        }
    }
    Ok(files)
}

/// 여기에 적힌 명령만 원격으로 실행된다. 새 명령은 기본이 "원격 불가"다.
/// 읽기: 프로젝트 목록, 팀 상태·기록·지난 실행, 변경 내용 보기.
/// 쓰기: 팀에 말하기(질문에 답하기), 중지, 이어서 하기, 외부 도구 허용·거절. 눌렀다는 사실은 팀 대화에 남긴다.
async fn dispatch(app: &AppHandle, cmd: &str, args: &Value) -> Result<Value, String> {
    use crate::{commands, knowledge_commands as kb, settings_commands as settings, team_commands as team};
    let state = app.state::<AppState>();
    match cmd {
        "app_settings_get" => json(settings::app_settings_get(state)),
        "docker_status" => json(commands::docker_status(state).await),
        "project_open" => {
            let path = open_project(&state, args, "path")?;
            json(settings::project_view(&state, Path::new(&path)))
        }
        "kb_list" => json(kb::kb_list(state.clone(), open_project(&state, args, "project")?)),
        "team_state" => ok(team::team_state(state.clone(), open_project(&state, args, "project")?)),
        "team_logs" => ok(team::team_logs(state.clone(), open_project(&state, args, "project")?, arg(args, "who")?)),
        "team_file_diff" => json(team::team_file_diff(state.clone(), open_project(&state, args, "project")?, arg(args, "path")?)),
        "team_history" => ok(team::team_history(state.clone(), open_project(&state, args, "project")?)),
        "team_history_get" => json(team::team_history_get(state.clone(), open_project(&state, args, "project")?, arg(args, "id")?)),
        "team_history_logs" => json(team::team_history_logs(state.clone(), open_project(&state, args, "project")?, arg(args, "id")?, arg(args, "who")?)),
        "team_say" => {
            let project = open_project(&state, args, "project")?;
            let files = uploaded_files(&state, &project, args)?;
            json(team::team_say(app.clone(), state.clone(), project, arg(args, "text")?, Some(files)))
        }
        "team_resume" => {
            let project = open_project(&state, args, "project")?;
            let files = uploaded_files(&state, &project, args)?;
            let done = team::team_resume(app.clone(), state.clone(), project.clone(), arg(args, "note")?, Some(files)).await;
            if done.is_ok() {
                team::remote_note(app, &state, &project, "모바일에서 이어서 하기를 눌렀습니다");
            }
            json(done.map(|_| team::team_state(state.clone(), project)))
        }
        "team_stop" => {
            let project = open_project(&state, args, "project")?;
            team::remote_note(app, &state, &project, "모바일에서 중지를 눌렀습니다");
            json(team::team_stop(state.clone(), project).await)
        }
        "team_setup_answer" => {
            let project = open_project(&state, args, "project")?;
            let allow: bool = arg(args, "allow")?;
            // 토큰 값은 네트워크를 타지 않게 PC에서만 넣는다. 값이 이미 있을 때의 허용과, 거절만 폰에서 된다
            if allow && team::setup_needs_secret(&state, &project) {
                return Err("토큰 값이 필요한 연결입니다. PC에서 값을 넣고 허용해 주세요".into());
            }
            let done = team::team_setup_answer(state.clone(), project.clone(), allow);
            if done.is_ok() {
                team::remote_note(app, &state, &project, if allow { "모바일에서 외부 도구 연결을 허용했습니다" } else { "모바일에서 외부 도구 연결을 거절했습니다" });
            }
            json(done.map(|_| team::team_state(state.clone(), project)))
        }
        _ => Err(PC_ONLY.into()),
    }
}

// ---- PC 화면에서 부르는 명령 (앱 설정 > 모바일 접속) ----

#[derive(Serialize)]
pub struct DeviceInfo {
    id: String,
    name: String,
    added: u64,
}

#[derive(Serialize)]
pub struct RemoteStatus {
    enabled: bool,
    running: bool,
    port: u16,
    error: Option<String>,
    /// 이 PC에서 여는 주소
    local_url: String,
    tailscale_installed: bool,
    /// 폰에서 여는 주소 (Tailscale이 켜져 있을 때)
    tailscale_url: Option<String>,
    tailscale_note: Option<String>,
    devices: Vec<DeviceInfo>,
}

fn status(remote: &Remote) -> RemoteStatus {
    let inner = remote.lock();
    RemoteStatus {
        enabled: inner.config.enabled,
        running: inner.stop.is_some(),
        port: inner.config.port,
        error: inner.error.clone(),
        local_url: format!("http://127.0.0.1:{}", inner.config.port),
        tailscale_installed: ts_exe().is_some(),
        tailscale_url: inner.ts_url.clone(),
        tailscale_note: inner.ts_note.clone(),
        devices: inner.config.devices.iter().map(|d| DeviceInfo { id: d.id.clone(), name: d.name.clone(), added: d.added }).collect(),
    }
}

#[tauri::command]
pub async fn remote_status(remote: tauri::State<'_, Arc<Remote>>) -> Result<RemoteStatus, String> {
    // 켜져 있으면 내보내기도 다시 맞춘다 (나중에 Tailscale을 설치했거나 켠 경우에도 주소가 잡히게)
    let serve = remote.lock().stop.is_some();
    ts_refresh(&remote, serve).await;
    Ok(status(&remote))
}

/// 모바일 접속을 켜거나 끈다. 켜면 서버를 띄우고 Tailscale에 내보내 달라고 한다.
#[tauri::command]
pub async fn remote_set_enabled(app: AppHandle, remote: tauri::State<'_, Arc<Remote>>, enabled: bool) -> Result<RemoteStatus, String> {
    {
        let mut inner = remote.lock();
        inner.config.enabled = enabled;
        inner.pairing = None;
        remote.save(&inner)?;
    }
    if enabled {
        let result = start(&app).await;
        remote.lock().error = result.err();
        ts_refresh(&remote, true).await;
    } else {
        if let Some(stop) = remote.lock().stop.take() {
            let _ = stop.send(true);
        }
        remote.lock().error = None;
        ts_unserve(&remote).await;
        ts_refresh(&remote, false).await;
        remote.lock().ts_url = None;
    }
    Ok(status(&remote))
}

#[derive(Serialize)]
pub struct PairInfo {
    /// 폰에서 열 주소 (코드 포함). Tailscale이 없으면 이 PC에서만 열리는 주소다
    url: String,
    qr_svg: String,
    expires: u64,
    /// 폰에서 열 수 있는 주소인지 (false면 이 PC 전용)
    reachable: bool,
}

/// 새 기기를 등록할 일회용 코드와 QR 코드를 만든다 (5분 유효, 한 번 쓰면 사라진다).
#[tauri::command]
pub fn remote_pair_start(remote: tauri::State<'_, Arc<Remote>>) -> Result<PairInfo, String> {
    let code = random_hex(16)?;
    let expires = now() + PAIR_SECS;
    let (base, reachable) = {
        let mut inner = remote.lock();
        if inner.stop.is_none() {
            return Err("모바일 접속이 꺼져 있습니다".into());
        }
        inner.pairing = Some(Pairing { code: code.clone(), expires, tries: 0 });
        match &inner.ts_url {
            Some(u) => (u.clone(), true),
            None => (format!("http://127.0.0.1:{}", inner.config.port), false),
        }
    };
    // 코드는 주소의 # 뒤에 둔다 (서버 기록이나 Referer에 남지 않는다)
    let url = format!("{base}/#pair={code}");
    let qr_svg = qrcode::QrCode::new(url.as_bytes())
        .map_err(|e| format!("QR 코드를 만들지 못했습니다: {e}"))?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    Ok(PairInfo { url, qr_svg, expires, reachable })
}

/// 등록한 기기를 지운다. 그 기기는 바로 끊기고, 다시 쓰려면 QR 코드를 새로 찍어야 한다.
#[tauri::command]
pub fn remote_device_remove(remote: tauri::State<'_, Arc<Remote>>, id: String) -> Result<RemoteStatus, String> {
    {
        let mut inner = remote.lock();
        inner.config.devices.retain(|d| d.id != id);
        remote.save(&inner)?;
    }
    // 연결되어 있던 그 기기의 이벤트 통로가 다음 이벤트를 기다리지 않고 끊기게 한다
    let _ = remote.events.send(r#"{"event":"resync","payload":null}"#.to_string());
    Ok(status(&remote))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(dir: &Path) -> Remote {
        let r = Remote::open(dir);
        r.lock().config.port = 5000;
        r
    }

    #[test]
    fn only_own_addresses_pass_the_host_check() {
        let dir = tempfile::tempdir().unwrap();
        let r = remote(dir.path());
        assert!(r.host_allowed("127.0.0.1:5000"));
        assert!(r.host_allowed("LocalHost:5000"));
        assert!(!r.host_allowed("127.0.0.1:5001"), "다른 포트");
        assert!(!r.host_allowed("evil.example.com"), "DNS 리바인딩으로 들어온 이름");
        assert!(!r.host_allowed("mypc.tail1.ts.net"), "Tailscale 주소를 모를 때는 막음");
        r.lock().ts_host = Some("mypc.tail1.ts.net".into());
        assert!(r.host_allowed("mypc.tail1.ts.net"));
        assert!(r.host_allowed("mypc.tail1.ts.net:443"));
        assert!(r.host_allowed("mypc.tail1.ts.net:5000"), "HTTPS 없이 내보낼 때의 주소");
        assert!(!r.host_allowed("mypc.tail1.ts.net:8080"));
        assert!(!r.host_allowed("mypc.tail1.ts.net.evil.com"));
    }

    #[test]
    fn device_cookie_must_match_a_saved_token() {
        let dir = tempfile::tempdir().unwrap();
        let r = remote(dir.path());
        {
            let mut inner = r.lock();
            inner.config.devices.push(Device { id: "abc".into(), name: "폰".into(), token_hash: hash("secret"), added: 1 });
            r.save(&inner).unwrap();
        }
        let with = |cookie: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::COOKIE, cookie.parse().unwrap());
            h
        };
        assert_eq!(r.device_of(&with("x=1; oe_device=abc.secret")).as_deref(), Some("abc"));
        assert!(r.device_of(&with("oe_device=abc.wrong")).is_none());
        assert!(r.device_of(&with("oe_device=other.secret")).is_none());
        assert!(r.device_of(&HeaderMap::new()).is_none());
        // 저장한 파일에는 토큰이 아니라 해시만 있다
        let saved = std::fs::read_to_string(dir.path().join("remote.json")).unwrap();
        assert!(!saved.contains("secret") && saved.contains(&hash("secret")));
        // 다시 열어도 등록이 남아 있다
        assert!(Remote::open(dir.path()).has_device("abc"));
    }
}
