//! nuace-db desktop app: the work between commits, for every repo on your machine.
//! Pages come straight from the engine over a `nuace://` protocol: no server, no open port.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use nuace_db::{capture, fnv, repo_root, store::Store, ui};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::http::{Request, Response};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

const HOME: &str = include_str!("../home.html");
const MAX_RECENTS: usize = 30;
static RECENTS_LOCK: Mutex<()> = Mutex::new(());

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .register_asynchronous_uri_scheme_protocol("nuace", |ctx, req, responder| {
            let app = ctx.app_handle().clone();
            if req.uri().path() == "/api/pick" {
                app.dialog().file().set_title("Open a git repository").pick_folder(move |dir| {
                    let path = dir.and_then(|d| d.into_path().ok());
                    responder.respond(json_ok(&json!({ "path": path })));
                });
                return;
            }
            // Git calls block; keep them off the UI thread.
            std::thread::spawn(move || responder.respond(route(&app, &req)));
        })
        .setup(|app| {
            let url = if cfg!(windows) { "http://nuace.localhost/" } else { "nuace://localhost/" };
            WebviewWindowBuilder::new(app, "main", WebviewUrl::CustomProtocol(url.parse()?))
                .title("nuace-db")
                .inner_size(1280.0, 820.0)
                .min_inner_size(900.0, 600.0)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("nuace-db failed to start");
}

fn route(app: &AppHandle, req: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let path = req.uri().path();
    let query = req.uri().query().unwrap_or("");
    let result = match path {
        "/" => return reply(200, "text/html; charset=utf-8", HOME.into()),
        "/api/repos" => Ok(repos_json(app)),
        "/api/open" => open(app, &param(query, "path")),
        "/api/init" => match find(app, &param(query, "id")) {
            Some(root) => capture::init(&root).map(|_| json!({ "ok": true })),
            None => Err(gone()),
        },
        "/api/forget" => forget(app, &param(query, "id")),
        p if p.starts_with("/r/") => {
            let rest = &p[3..];
            let Some((id, sub)) = rest.split_once('/') else {
                // The page fetches relative paths, so it must live under a trailing slash.
                return Response::builder().status(308).header("Location", format!("/r/{rest}/")).body(vec![]).unwrap();
            };
            let Some(root) = find(app, id) else { return error(404, &gone().to_string()) };
            if sub.is_empty() {
                return reply(200, "text/html; charset=utf-8", ui::PAGE.into());
            }
            match ui::api(&root, sub, query) {
                Some(r) => r,
                None => return error(404, "not found"),
            }
        }
        _ => return error(404, "not found"),
    };
    match result {
        Ok(v) => json_ok(&v),
        Err(e) => error(400, &e.to_string()),
    }
}

fn param(query: &str, key: &str) -> String {
    query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| ui::decode(v)).unwrap_or_default()
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "That repository isn't in your list any more.")
}

// ---------- recent repositories ----------

fn id_of(p: &Path) -> String {
    format!("{:x}", fnv(&p.to_string_lossy()))
}

fn recents_file(app: &AppHandle) -> io::Result<PathBuf> {
    app.path().app_config_dir().map(|d| d.join("repos.json")).map_err(io::Error::other)
}

fn recents(app: &AppHandle) -> Vec<PathBuf> {
    let Ok(file) = recents_file(app) else { return vec![] };
    let Ok(text) = fs::read_to_string(file) else { return vec![] };
    serde_json::from_str::<Vec<PathBuf>>(&text).unwrap_or_default()
}

fn save_recents(app: &AppHandle, list: &[PathBuf]) -> io::Result<()> {
    let file = recents_file(app)?;
    fs::create_dir_all(file.parent().unwrap())?;
    let tmp = file.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(list)?)?;
    fs::rename(tmp, file)
}

fn find(app: &AppHandle, id: &str) -> Option<PathBuf> {
    recents(app).into_iter().find(|p| id_of(p) == id)
}

fn repos_json(app: &AppHandle) -> Value {
    let repos: Vec<Value> = recents(app)
        .iter()
        .map(|p| {
            let present = p.is_dir();
            json!({
                "id": id_of(p),
                "name": p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                "path": p,
                "present": present,
                "recording": present && Store::exists(p),
            })
        })
        .collect();
    json!({ "repos": repos, "cli": cli_installed() })
}

fn open(app: &AppHandle, path: &str) -> io::Result<Value> {
    if path.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Choose a folder first."));
    }
    let root = repo_root(Path::new(path)).map_err(|e| {
        let msg = if e.kind() == io::ErrorKind::NotFound {
            "Git isn't installed, or nuace-db can't find it. Install git and try again."
        } else {
            "That folder isn't inside a git repository. Choose a folder that has a .git folder, or one inside it."
        };
        io::Error::new(io::ErrorKind::InvalidInput, msg)
    })?;
    let _guard = RECENTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = recents(app);
    list.retain(|p| p != &root);
    list.insert(0, root.clone());
    list.truncate(MAX_RECENTS);
    save_recents(app, &list)?;
    Ok(json!({ "id": id_of(&root) }))
}

fn forget(app: &AppHandle, id: &str) -> io::Result<Value> {
    let _guard = RECENTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = recents(app);
    list.retain(|p| id_of(p) != id);
    save_recents(app, &list)?;
    Ok(json!({ "ok": true }))
}

/// Recording needs the `nuace-db` command on the PATH that agent hooks run with.
fn cli_installed() -> bool {
    let exe = if cfg!(windows) { "nuace-db.exe" } else { "nuace-db" };
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = home {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".cargo/bin"));
    }
    dirs.iter().any(|d| d.join(exe).is_file())
}

// ---------- responses ----------

fn reply(status: u16, kind: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("Content-Type", kind)
        .header("Cache-Control", "no-store")
        .body(body)
        .unwrap()
}

fn json_ok(v: &Value) -> Response<Vec<u8>> {
    reply(200, "application/json", v.to_string().into_bytes())
}

fn error(status: u16, msg: &str) -> Response<Vec<u8>> {
    reply(status, "application/json", json!({ "error": msg }).to_string().into_bytes())
}
