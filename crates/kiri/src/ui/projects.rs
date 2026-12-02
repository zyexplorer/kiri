//! Local project workspaces: linked directories and distributable kits.
//!
//! Host-side only. A project points at a root folder (an IDE `src/docker`
//! tree, or an imported kit under `kits/<id>/`). The page lists scanned
//! scripts, compose files and Dockerfiles, pins favourites, runs scripts
//! against Kiri's engine, opens compose in the Compose section, and
//! exports/imports `.kirikit` zip packs.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_DEPTH: usize = 3;
const SKIP_DIRS: &[&str] = &[".git", "context", "node_modules", "target", ".idea", ".vscode", "__pycache__"];

/// True when `cmd` is handled here.
pub fn handle(
    cmd: &str,
    id: &str,
    value: &Value,
    state: Option<PathBuf>,
    emit: impl Fn(String) + Send + Sync + Clone + 'static,
    open_compose: impl Fn(PathBuf) + Send + Sync + Clone + 'static,
) -> bool {
    if !matches!(
        cmd,
        "projects"
            | "projectremove"
            | "projectscan"
            | "projectpin"
            | "projectmeta"
            | "projectrun"
            | "projectbuild"
            | "projectcompose"
            | "projectreveal"
            | "projecttree"
            | "projectexport"
            | "projectimport"
            | "projectadd"
            | "projectcancel"
            | "projectmkdir"
            | "projectrmpath"
            | "projectwrite"
            | "projectcopyin"
            | "projectpaste"
            | "projectread"
            | "projectsave"
            | "projectrename"
            | "projectexec"
            | "projectnewfile"
            | "projectcoverclear"
    ) {
        return false;
    }
    let Some(state) = state else {
        emit(err("Could not find Kiri's data folder"));
        return true;
    };
    match cmd {
        "projects" => emit(list_event(&state)),
        "projectadd" => match create_project(&state, value) {
            Ok(p) => {
                emit(json!({"type": "project", "project": project_view(&state, &p)}).to_string());
                emit(list_event(&state));
                emit(notice("ok", &format!("Created {}", p.name)));
            }
            Err(e) => emit(err(&e)),
        },
        "projectimport" => match import_kit(&state, value) {
            Ok(p) => {
                emit(json!({"type": "project", "project": project_view(&state, &p)}).to_string());
                emit(list_event(&state));
                emit(notice("ok", &format!("Imported {}", p.name)));
            }
            Err(e) => emit(err(&e)),
        },
        "projectremove" => match remove_project(&state, id) {
            Ok(()) => {
                emit(json!({"type": "projectremoved", "id": id}).to_string());
                emit(list_event(&state));
            }
            Err(e) => emit(err(&e)),
        },
        "projectscan" => match with_project(&state, id, |p| {
            p.missing = !Path::new(&p.root).is_dir();
            Ok(project_view(&state, p))
        }) {
            Ok(v) => emit(json!({"type": "project", "project": v}).to_string()),
            Err(e) => emit(err(&e)),
        },
        "projectpin" => match set_pins(&state, id, value) {
            Ok(v) => {
                emit(json!({"type": "project", "project": v}).to_string());
                emit(list_event(&state));
            }
            Err(e) => emit(err(&e)),
        },
        "projectmeta" => match set_meta(&state, id, value) {
            Ok(v) => {
                emit(json!({"type": "project", "project": v}).to_string());
                emit(list_event(&state));
            }
            Err(e) => emit(err(&e)),
        },
        "projectcoverclear" => match clear_cover(&state, id) {
            Ok(v) => {
                emit(json!({"type": "project", "project": v}).to_string());
                emit(list_event(&state));
                emit(notice("ok", "Cover removed"));
            }
            Err(e) => emit(err(&e)),
        },
        "projecttree" => match project_by_id(&state, id) {
            Ok(p) => emit(json!({"type": "projecttree", "id": id, "entries": tree_entries(Path::new(&p.root), 0)}).to_string()),
            Err(e) => emit(err(&e)),
        },
        "projectreveal" => match project_by_id(&state, id) {
            Ok(p) => {
                let path = value.get("path").and_then(|v| v.as_str()).map(|rel| Path::new(&p.root).join(rel)).unwrap_or_else(|| PathBuf::from(&p.root));
                super::reveal(&path);
            }
            Err(e) => emit(err(&e)),
        },
        "projectcompose" => match project_by_id(&state, id) {
            Ok(p) => {
                let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let path = safe_join(Path::new(&p.root), rel);
                match path {
                    Ok(path) if path.is_file() => open_compose(path),
                    Ok(_) => emit(err("Compose file not found")),
                    Err(e) => emit(err(&e)),
                }
            }
            Err(e) => emit(err(&e)),
        },
        "projectrun" => {
            let emit2 = emit.clone();
            let state2 = state.clone();
            let id = id.to_owned();
            let value = value.clone();
            std::thread::spawn(move || match run_script(&state2, &id, &value, emit2.clone()) {
                Ok(()) => {}
                Err(e) => emit2(err(&e)),
            });
        }
        "projectcancel" => {
            CANCEL.store(true, Ordering::SeqCst);
            emit(json!({"type": "projectrun", "id": id, "phase": "cancelled"}).to_string());
        }
        "projectbuild" => {
            let emit2 = emit.clone();
            let state2 = state.clone();
            let id = id.to_owned();
            let value = value.clone();
            std::thread::spawn(move || match run_build(&state2, &id, &value, emit2.clone()) {
                Ok(()) => {}
                Err(e) => emit2(err(&e)),
            });
        }
        "projectexport" => match export_kit(&state, id, value) {
            Ok(out) => {
                emit(json!({"type": "projectexported", "id": id, "path": out}).to_string());
                emit(notice("ok", "Kit exported"));
                super::reveal(Path::new(&out));
            }
            Err(e) => emit(err(&e)),
        },
        "projectmkdir" => match mkdir_in(&state, id, value) {
            Ok(()) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
            }
            Err(e) => emit(err(&e)),
        },
        "projectrmpath" => match rm_in(&state, id, value) {
            Ok(()) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
            }
            Err(e) => emit(err(&e)),
        },
        "projectwrite" => match write_in(&state, id, value) {
            Ok(()) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
                emit(notice("ok", "Uploaded"));
            }
            Err(e) => emit(err(&e)),
        },
        "projectcopyin" => match copy_paths_in(&state, id, value) {
            Ok(n) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
                emit(notice("ok", &format!("Added {n} item(s)")));
            }
            Err(e) => emit(err(&e)),
        },
        // Tree Copy → Paste: duplicate paths already in this project into a folder.
        "projectpaste" => match paste_within(&state, id, value) {
            Ok(n) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
                let _ = n;
                emit(notice("ok", "Pasted"));
            }
            Err(e) => emit(err(&e)),
        },
        "projectread" => match read_file(&state, id, value) {
            Ok((path, text)) => emit(json!({"type": "projectfile", "id": id, "path": path, "text": text}).to_string()),
            Err(e) => emit(err(&e)),
        },
        "projectsave" => match save_file(&state, id, value) {
            Ok(path) => {
                emit(json!({"type": "projectfilesaved", "id": id, "path": path}).to_string());
                emit(notice("ok", "Saved"));
            }
            Err(e) => emit(err(&e)),
        },
        "projectrename" => match rename_in(&state, id, value) {
            Ok(()) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
            }
            Err(e) => emit(err(&e)),
        },
        "projectnewfile" => match new_file(&state, id, value) {
            Ok(path) => {
                emit(json!({"type": "projecttree", "id": id, "entries": tree_for(&state, id)}).to_string());
                emit(refresh_project(&state, id));
                emit(json!({"type": "projectfile", "id": id, "path": path, "text": ""}).to_string());
            }
            Err(e) => emit(err(&e)),
        },
        "projectexec" => {
            let emit2 = emit.clone();
            let state2 = state.clone();
            let id = id.to_owned();
            let value = value.clone();
            std::thread::spawn(move || match exec_line(&state2, &id, &value, emit2.clone()) {
                Ok(()) => {}
                Err(e) => emit2(err(&e)),
            });
        }
        _ => {}
    }
    true
}

/// After the folder picker when creating a linked project (dialog already has name/code/summary/icon).
pub fn add_linked_path(
    state: &Path,
    path: PathBuf,
    name: String,
    code: String,
    summary: String,
    icon: String,
    color: String,
    emit: impl Fn(String),
) {
    let value = json!({
        "source": "linked",
        "root": path.to_string_lossy(),
        "name": if name.is_empty() { path.file_name().and_then(|s| s.to_str()).unwrap_or("project") } else { name.as_str() },
        "code": code,
        "summary": summary,
        "icon": icon,
        "color": color,
    });
    match create_project(state, &value) {
        Ok(p) => {
            emit(json!({"type": "project", "project": project_view(state, &p)}).to_string());
            emit(list_event(state));
            emit(notice("ok", &format!("Created {}", p.name)));
        }
        Err(e) => emit(err(&e)),
    }
}

/// After the cover-image picker: store under `{DATA_ROOT}/cover/` and refresh the card.
pub fn set_cover_path(state: &Path, id: &str, path: PathBuf, emit: impl Fn(String)) {
    match set_cover(state, id, &path) {
        Ok(v) => {
            emit(json!({"type": "project", "project": v}).to_string());
            emit(list_event(state));
            emit(notice("ok", "Cover updated"));
        }
        Err(e) => emit(err(&e)),
    }
}

/// Copy picked files/folders into a project (upload materials).
pub fn copy_picked_into(state: &Path, id: &str, paths: Vec<PathBuf>, into: &str, emit: impl Fn(String)) {
    let value = json!({
        "into": into,
        "paths": paths.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    });
    match copy_paths_in(state, id, &value) {
        Ok(n) => {
            emit(json!({"type": "projecttree", "id": id, "entries": tree_for(state, id)}).to_string());
            emit(refresh_project(state, id));
            emit(notice("ok", &format!("Added {n} item(s)")));
        }
        Err(e) => emit(err(&e)),
    }
}

/// After the kit file picker.
pub fn import_kit_path(state: &Path, path: PathBuf, emit: impl Fn(String)) {
    let value = json!({"path": path.to_string_lossy()});
    match import_kit(state, &value) {
        Ok(p) => {
            emit(json!({"type": "project", "project": project_view(state, &p)}).to_string());
            emit(list_event(state));
            emit(notice("ok", &format!("Imported {}", p.name)));
        }
        Err(e) => emit(err(&e)),
    }
}

/// After the save panel for export.
pub fn export_kit_to(state: &Path, id: &str, dest: PathBuf, emit: impl Fn(String)) {
    let value = json!({"path": dest.to_string_lossy(), "includeContext": false});
    match export_kit(state, id, &value) {
        Ok(out) => {
            emit(json!({"type": "projectexported", "id": id, "path": out}).to_string());
            emit(notice("ok", "Kit exported"));
            super::reveal(Path::new(&out));
        }
        Err(e) => emit(err(&e)),
    }
}

// —— store ——

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Store {
    projects: Vec<Project>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: String,
    name: String,
    /// Stable ASCII code for paths / DATA_ROOT (`szda`, `my-app`). Unique.
    /// Empty on older projects until the person sets one in Edit.
    #[serde(default)]
    code: String,
    /// `workspace` | `linked` | `kit`
    source: String,
    root: String,
    #[serde(default)]
    summary: String,
    /// Phosphor icon key shown on the card (e.g. `briefcase`).
    #[serde(default = "default_icon")]
    icon: String,
    /// Accent colour for the card icon (`#RRGGBB`).
    #[serde(default = "default_color")]
    color: String,
    /// Cover image extension under `{DATA_ROOT}/cover/cover.{ext}` (e.g. `jpg`). Empty = none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    cover: String,
    #[serde(default)]
    pins: Vec<Pin>,
    #[serde(default, skip_serializing)]
    missing: bool,
}

fn default_icon() -> String {
    "briefcase".into()
}

fn default_color() -> String {
    "#84CC16".into()
}

fn sanitize_icon(s: &str) -> String {
    // Keep in sync with PROJ_ICONS in index.html (plus a few aliases still on cards).
    let ok = [
        "briefcase", "cube", "stack", "hammer", "database", "globe", "lightning", "harddrive", "package", "rocket",
        "code", "folder", "network", "gear", "sparkle", "shieldcheck", "bug", "github", "lock", "note", "plug",
        "usb", "circuitry", "broadcast", "terminal", "desktop", "browser", "cloud", "gitbranch", "cpu", "tree",
        "appwindow", "flask", "atom", "robot", "puzzle", "paintbrush", "camera", "music", "gamepad",
        "storefront", "users", "chart", "mappin", "house", "car", "airplane", "leaf", "fire", "drop", "planet",
        "magicwand", "anchor", "coffee", "book", "heart", "star", "flower", "boat", "bike", "palette", "megaphone",
        "bell", "key", "wallet", "shopping", "firstaid", "gradcap", "lightbulb", "fingerprint", "compass", "flag",
        "trophy", "timer", "infinity", "diamond", "circles", "train", "cloudarrow", "buildings", "wrench",
        "calendar", "clock", "confetti", "trendup",
    ];
    if ok.contains(&s) {
        s.to_owned()
    } else {
        default_icon()
    }
}

fn sanitize_color(s: &str) -> String {
    let t = s.trim();
    if t.len() == 7
        && t.starts_with('#')
        && t.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit())
    {
        t.to_ascii_uppercase()
    } else {
        default_color()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pin {
    kind: String,
    path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    args: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    kind: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

fn store_path(state: &Path) -> PathBuf {
    state.join("projects.json")
}

fn kits_dir(state: &Path) -> PathBuf {
    state.join("kits")
}

fn workspaces_dir(state: &Path) -> PathBuf {
    state.join("projects")
}

fn tree_for(state: &Path, id: &str) -> Vec<Value> {
    project_by_id(state, id)
        .map(|p| tree_entries(Path::new(&p.root), 0))
        .unwrap_or_default()
}

fn refresh_project(state: &Path, id: &str) -> String {
    match project_by_id(state, id) {
        Ok(p) => json!({"type": "project", "project": project_view(state, &p)}).to_string(),
        Err(e) => err(&e),
    }
}

fn load_store(state: &Path) -> Store {
    let path = store_path(state);
    match fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s).unwrap_or(Store { projects: Vec::new() }),
        Err(_) => Store { projects: Vec::new() },
    }
}

/// Windows' canonical form `\\?\C:\x` → `C:\x`, `\\?\UNC\server\share\x` →
/// `\\server\share\x`. Same idea as compose::plain_path / termwire::plain_path;
/// kept local so this file works both under `ui` (macOS) and as a top-level
/// `#[path]` module in kiri-win (where compose lives under `engine`).
fn plain_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            return PathBuf::from(rest);
        }
    }
    p
}

/// Strip Windows `\\?\` / `\\?\UNC\` prefixes from stored roots so projects.json
/// matches what Explorer and shells show. Returns true when any root changed.
fn normalize_store_roots(store: &mut Store) -> bool {
    let mut changed = false;
    for p in &mut store.projects {
        let plain = plain_path(PathBuf::from(&p.root));
        let s = plain.to_string_lossy();
        if s != p.root {
            p.root = s.into_owned();
            changed = true;
        }
    }
    changed
}

/// Move legacy blank workspaces from `%LOCALAPPDATA%/Kiri/projects/{code}`
/// into `kiri-projects/{code}/data` so uploads share the same tree as DATA_ROOT.
fn migrate_workspace_roots_to_data(state: &Path, store: &mut Store) -> bool {
    let legacy = workspaces_dir(state);
    let mut changed = false;
    for p in &mut store.projects {
        if p.source != "workspace" {
            continue;
        }
        let old_root = PathBuf::from(&p.root);
        let target = projects_data_root().join(project_data_slug(p)).join("data");
        if paths_equal(&old_root, &target) {
            continue;
        }
        if !old_root.starts_with(&legacy) || !old_root.is_dir() {
            continue;
        }
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if !target.exists() {
            if let Err(e) = fs::rename(&old_root, &target) {
                eprintln!("kiri: migrate workspace {} → {}: {e}", old_root.display(), target.display());
                continue;
            }
        } else if dir_is_empty(&target) {
            let _ = fs::remove_dir(&target);
            if let Err(e) = fs::rename(&old_root, &target) {
                eprintln!("kiri: migrate workspace {} → {}: {e}", old_root.display(), target.display());
                continue;
            }
        }
        // Target already has materials: point the card at it and leave the
        // legacy folder alone (do not risk deleting user files).
        p.root = target.to_string_lossy().into_owned();
        changed = true;
    }
    changed
}

fn dir_is_empty(path: &Path) -> bool {
    fs::read_dir(path).map(|mut it| it.next().is_none()).unwrap_or(false)
}

fn save_store(state: &Path, store: &Store) -> Result<(), String> {
    let path = store_path(state);
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn new_id() -> String {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("p{n:x}")
}

fn list_event(state: &Path) -> String {
    let mut store = load_store(state);
    let mut dirty = normalize_store_roots(&mut store);
    dirty |= migrate_workspace_roots_to_data(state, &mut store);
    if dirty {
        let _ = save_store(state, &store);
    }
    for p in &mut store.projects {
        p.missing = !Path::new(&p.root).is_dir();
    }
    let projects: Vec<Value> = store.projects.iter().map(|p| project_view(state, p)).collect();
    json!({
        "type": "projects",
        "projectsRoot": path_slash(&projects_data_root()),
        "projects": projects,
    })
    .to_string()
}

fn project_view(state: &Path, p: &Project) -> Value {
    let root = Path::new(&p.root);
    let targets = if root.is_dir() { scan_targets(root) } else { Vec::new() };
    let mut v = json!({
        "id": p.id,
        "name": p.name,
        "code": p.code,
        "dataRoot": project_data_root(p),
        "source": p.source,
        "root": p.root,
        "summary": p.summary,
        "icon": if p.icon.is_empty() { default_icon() } else { p.icon.clone() },
        "color": if p.color.is_empty() { default_color() } else { p.color.clone() },
        "pins": p.pins,
        "missing": p.missing || !root.is_dir(),
        "targets": targets,
    });
    // Only the file extension (e.g. "png"). The page loads the bytes from
    // https://kiri.invalid/project-cover/{id}.{ext} (Windows) or a data: URL
    // (macOS / Linux) — never embed the image in the projects list event.
    if !p.cover.is_empty() && resolve_cover_file(state, p).is_some() {
        #[cfg(windows)]
        {
            v["cover"] = json!(p.cover);
        }
        #[cfg(not(windows))]
        if let Some(url) = cover_data_url(state, p) {
            v["cover"] = json!(url);
        }
    }
    v
}

/// Bytes + MIME for the host-served cover URL (Windows WebView2).
pub fn read_cover(state: &Path, id: &str) -> Option<(Vec<u8>, &'static str)> {
    let p = project_by_id(state, id).ok()?;
    let path = resolve_cover_file(state, &p)?;
    let bytes = fs::read(path).ok()?;
    let mime = match p.cover.as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    Some((bytes, mime))
}

fn project_by_id(state: &Path, id: &str) -> Result<Project, String> {
    let store = load_store(state);
    store.projects.into_iter().find(|p| p.id == id).ok_or_else(|| "Project not found".into())
}

fn with_project<F>(state: &Path, id: &str, f: F) -> Result<Value, String>
where
    F: FnOnce(&mut Project) -> Result<Value, String>,
{
    let mut store = load_store(state);
    let p = store.projects.iter_mut().find(|p| p.id == id).ok_or_else(|| "Project not found".to_owned())?;
    let v = f(p)?;
    save_store(state, &store)?;
    Ok(v)
}

/// ASCII project code for DATA_ROOT / workspace folder: `^[a-z][a-z0-9_-]{1,47}$`.
/// Lowercased on accept so paths stay stable across display names.
fn validate_project_code(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("Project code is required".into());
    }
    if s.len() < 2 || s.len() > 48 {
        return Err("Project code must be 2–48 characters".into());
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return Err("Project code is required".into());
    };
    if !first.is_ascii_lowercase() {
        return Err("Project code must start with a letter".into());
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
        return Err("Project code: only letters, digits, _ and -".into());
    }
    if s.contains("--") || s.contains("__") || s.ends_with('-') || s.ends_with('_') {
        return Err("Project code cannot end with -/_ or repeat them".into());
    }
    Ok(s)
}

/// Path slug for seed/compose isolation: prefer `code`, else a safe fallback
/// from `id` so older projects without a code still get an ASCII DATA_ROOT.
fn project_data_slug(p: &Project) -> String {
    if let Ok(c) = validate_project_code(&p.code) {
        return c;
    }
    let id = p.id.trim();
    let cleaned: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        "project".into()
    } else if cleaned.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("p{cleaned}")
    } else {
        cleaned
    }
}

/// Shared parent for every project's seed/middleware data:
/// `…/kiri-projects/{code}/data`. Prefer `KIRI_PROJECTS_ROOT`; on Windows use
/// `D:/kiri-projects` when D: exists, else `%LOCALAPPDATA%/Kiri/kiri-projects`;
/// elsewhere `~/kiri-projects`.
fn projects_data_root() -> PathBuf {
    if let Some(v) = std::env::var_os("KIRI_PROJECTS_ROOT").filter(|s| !s.is_empty()) {
        return PathBuf::from(v);
    }
    #[cfg(windows)]
    {
        if Path::new(r"D:\").is_dir() {
            return PathBuf::from(r"D:\kiri-projects");
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("Kiri").join("kiri-projects");
        }
        return PathBuf::from(r"C:\kiri-projects");
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("kiri-projects");
        }
        PathBuf::from("/var/lib/kiri-projects")
    }
}

/// Host path string with `/` separators (compose/scripts prefer this on Windows).
fn path_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// `…/kiri-projects/{code}/data` for this project; creates the directory.
fn project_data_root(p: &Project) -> String {
    let slug = project_data_slug(p);
    let dir = projects_data_root().join(&slug).join("data");
    let _ = fs::create_dir_all(&dir);
    path_slash(&dir)
}

/// ASCII folder slug for a blank workspace (`kiri-projects/{code}/data`).
/// Unicode display names must not become path segments.
fn workspace_folder_name(code: &str) -> Result<String, String> {
    validate_project_code(code)
}

fn create_project(state: &Path, value: &Value) -> Result<Project, String> {
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Name is required".to_owned())?
        .to_owned();
    let code = validate_project_code(value.get("code").and_then(|v| v.as_str()).unwrap_or(""))?;
    let summary = value.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let icon = sanitize_icon(value.get("icon").and_then(|v| v.as_str()).unwrap_or(""));
    let color = sanitize_color(value.get("color").and_then(|v| v.as_str()).unwrap_or(""));
    let source = value.get("source").and_then(|v| v.as_str()).unwrap_or("workspace");
    let store = load_store(state);
    if store.projects.iter().any(|p| p.name == name) {
        return Err("A project with that name already exists".into());
    }
    if store.projects.iter().any(|p| !p.code.is_empty() && p.code.eq_ignore_ascii_case(&code)) {
        return Err("A project with that code already exists".into());
    }
    let id = new_id();
    let (source, root) = if source == "linked" {
        let root = value.get("root").and_then(|v| v.as_str()).unwrap_or("").trim();
        if root.is_empty() {
            return Err("Pick a folder".into());
        }
        // canonicalize resolves `.` / links; on Windows it also adds `\\?\` —
        // strip that so projects.json keeps a normal path (same as workspace).
        let path = plain_path(PathBuf::from(root).canonicalize().map_err(|e| e.to_string())?);
        if !path.is_dir() {
            return Err("Not a directory".into());
        }
        // Several projects may link the same materials folder: each keeps its
        // own name/code and DATA_ROOT (`kiri-projects/{code}/data`). Runtime
        // isolation is by code, not by owning the folder exclusively.
        ("linked".into(), path.to_string_lossy().into_owned())
    } else {
        // Blank workspace: materials live in DATA_ROOT (`kiri-projects/{code}/data`),
        // same tree scripts/containers use — not under %LOCALAPPDATA%/Kiri/projects.
        let dir_name = workspace_folder_name(&code)?;
        let root = projects_data_root().join(&dir_name).join("data");
        if store.projects.iter().any(|p| paths_equal(Path::new(&p.root), &root)) {
            return Err("A project with that code already exists".into());
        }
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        ("workspace".into(), root.to_string_lossy().into_owned())
    };
    let p = Project {
        id,
        name,
        code,
        source,
        root,
        summary,
        icon,
        color,
        cover: String::new(),
        pins: Vec::new(),
        missing: false,
    };
    let mut store = load_store(state);
    store.projects.insert(0, p.clone());
    save_store(state, &store)?;
    Ok(p)
}

fn remove_project(state: &Path, id: &str) -> Result<(), String> {
    let mut store = load_store(state);
    let Some(idx) = store.projects.iter().position(|p| p.id == id) else {
        return Err("Project not found".into());
    };
    let p = store.projects.remove(idx);
    // Snapshot who still points at this materials folder *after* we drop `p`.
    let others_share_root = store.projects.iter().any(|o| paths_equal(Path::new(&o.root), Path::new(&p.root)));
    save_store(state, &store)?;
    // Covers + runtime data live under kiri-projects/{code}/ — unique per project
    // code, never shared with another card that only links the same materials root.
    // Do not call remove_cover_files here: it goes through project_data_root()
    // which create_dir_all's the tree we are about to wipe.
    if !p.cover.is_empty() {
        let _ = fs::remove_file(legacy_cover_path(state, &p.id, &p.cover));
    }
    remove_project_data_dir(&p);
    match p.source.as_str() {
        "kit" => {
            let kit = kits_dir(state).join(&p.id);
            if kit.is_dir() {
                let _ = fs::remove_dir_all(&kit);
            }
        }
        "workspace" => {
            // New blanks use kiri-projects/{code}/ (cleared above). Legacy blanks
            // still under %LOCALAPPDATA%/Kiri/projects/{code} need a separate wipe.
            let root = PathBuf::from(&p.root);
            let legacy = workspaces_dir(state);
            if !others_share_root && root.starts_with(&legacy) && root.is_dir() {
                let _ = fs::remove_dir_all(&root);
            }
        }
        // "linked": materials folder is the user's. Never delete it — other
        // projects may still link the same tree, and even alone we leave disk alone.
        _ => {}
    }
    Ok(())
}

/// `kiri-projects/{code}/` for this project (data, cover, …). Safe to wipe on
/// remove: slug is unique and not the linked materials root.
fn remove_project_data_dir(p: &Project) {
    let slug = project_data_slug(p);
    if slug.is_empty() {
        return;
    }
    let dir = projects_data_root().join(&slug);
    if dir.is_dir() {
        let _ = fs::remove_dir_all(&dir);
    }
}

fn mkdir_in(state: &Path, id: &str, value: &Value) -> Result<(), String> {
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
    if rel.is_empty() {
        return Err("Folder name required".into());
    }
    let dest = join_new(Path::new(&p.root), rel)?;
    fs::create_dir_all(&dest).map_err(|e| e.to_string())
}

fn rm_in(state: &Path, id: &str, value: &Value) -> Result<(), String> {
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
    if rel.is_empty() {
        return Err("Path required".into());
    }
    let path = safe_join(Path::new(&p.root), rel)?;
    if path.is_dir() {
        fs::remove_dir_all(&path).map_err(|e| e.to_string())
    } else {
        fs::remove_file(&path).map_err(|e| e.to_string())
    }
}

fn write_in(state: &Path, id: &str, value: &Value) -> Result<(), String> {
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
    if rel.is_empty() {
        return Err("Path required".into());
    }
    let b64 = value.get("base64").and_then(|v| v.as_str()).unwrap_or("");
    let bytes = decode_b64(b64)?;
    let dest = join_new(Path::new(&p.root), rel)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&dest, bytes).map_err(|e| e.to_string())
}

fn copy_paths_in(state: &Path, id: &str, value: &Value) -> Result<usize, String> {
    let p = project_by_id(state, id)?;
    let into = value.get("into").and_then(|v| v.as_str()).unwrap_or("").trim();
    let base = if into.is_empty() {
        PathBuf::from(&p.root)
    } else {
        join_new(Path::new(&p.root), into)?
    };
    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let paths = value
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(PathBuf::from)).collect::<Vec<_>>())
        .unwrap_or_default();
    if paths.is_empty() {
        return Err("Nothing to add".into());
    }
    let mut n = 0;
    for src in paths {
        if !src.exists() {
            continue;
        }
        let name = src.file_name().ok_or_else(|| "Invalid path".to_owned())?;
        let dest = base.join(name);
        if src.is_dir() {
            copy_dir(&src, &dest)?;
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::copy(&src, &dest).map_err(|e| e.to_string())?;
        }
        n += 1;
    }
    Ok(n)
}

/// Paste copied project-relative paths into `into` ("" = project root).
/// Names that already exist become `name copy.ext`, then `name copy 2.ext`, …
fn paste_within(state: &Path, id: &str, value: &Value) -> Result<usize, String> {
    let p = project_by_id(state, id)?;
    let root = Path::new(&p.root);
    let into = value.get("into").and_then(|v| v.as_str()).unwrap_or("").trim();
    let base = if into.is_empty() {
        root.to_path_buf()
    } else {
        let b = safe_join(root, into)?;
        if !b.is_dir() {
            return Err("Paste into a folder".into());
        }
        b
    };
    let from = value
        .get("from")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect::<Vec<_>>())
        .unwrap_or_default();
    if from.is_empty() {
        return Err("Nothing to paste".into());
    }
    let mut n = 0;
    for rel in from {
        let rel = rel.trim().trim_start_matches('/').trim_start_matches('\\');
        if rel.is_empty() {
            continue;
        }
        let src = safe_join(root, rel)?;
        if !src.exists() {
            continue;
        }
        if src.is_dir() && path_is_under(&base, &src) {
            return Err("Can't paste a folder into itself".into());
        }
        let name = src.file_name().ok_or_else(|| "Invalid path".to_owned())?;
        // Same folder as the source: always make a new name (`file copy.ext`), or
        // pasting would land on the original and look like nothing happened.
        // Other folders: keep the name, and only rename when that name is taken.
        let same_folder = src.parent().is_some_and(|p| paths_equal(p, &base));
        let dest = if same_folder {
            unique_copy_name(&base, name)
        } else {
            unique_child(&base, name)
        };
        if paths_equal(&dest, &src) {
            return Err("Can't paste onto the same file".into());
        }
        if src.is_dir() {
            copy_dir(&src, &dest)?;
        } else {
            fs::copy(&src, &dest).map_err(|e| e.to_string())?;
        }
        n += 1;
    }
    if n == 0 {
        return Err("Nothing to paste".into());
    }
    Ok(n)
}

/// Whether `path` is `dir` or lives under it (after canonicalize when possible).
fn path_is_under(path: &Path, dir: &Path) -> bool {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    path == dir || path.starts_with(&dir)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// `file.txt` → `file copy.txt` → `file copy 2.txt` when the name is taken.
fn unique_child(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let dest = dir.join(name);
    if !dest.exists() {
        return dest;
    }
    unique_copy_name(dir, name)
}

/// Always start at `stem copy.ext` (Finder / Explorer style for a same-folder paste).
fn unique_copy_name(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("copy");
    let ext = path.extension().and_then(|s| s.to_str());
    for i in 1..10_000 {
        let label = if i == 1 {
            format!("{stem} copy")
        } else {
            format!("{stem} copy {i}")
        };
        let candidate = match ext {
            Some(e) => dir.join(format!("{label}.{e}")),
            None => dir.join(label),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{}-{}", name.to_string_lossy(), uuid_stub()))
}

fn uuid_stub() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("{t:x}")
}

fn copy_dir(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for ent in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let path = ent.path();
        let name = ent.file_name();
        let name_s = name.to_string_lossy();
        if SKIP_DIRS.iter().any(|s| name_s.eq_ignore_ascii_case(s)) {
            continue;
        }
        let out = dest.join(&name);
        if path.is_dir() {
            copy_dir(&path, &out)?;
        } else {
            fs::copy(&path, &out).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Join a relative path that may not exist yet (upload / mkdir).
fn join_new(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim_start_matches('/').trim_start_matches('\\');
    for c in Path::new(rel).components() {
        if matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err("Invalid path".into());
        }
    }
    let joined = root.join(rel);
    let root_c = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // Ensure destination stays under root even if not created yet.
    let mut check = joined.clone();
    while !check.exists() {
        match check.parent() {
            Some(p) if p != check => check = p.to_path_buf(),
            _ => break,
        }
    }
    let check_c = check.canonicalize().unwrap_or(check);
    if !check_c.starts_with(&root_c) && check_c != root_c {
        return Err("Path outside project".into());
    }
    Ok(joined)
}

fn decode_b64(s: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return Err("Invalid upload data".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let (a, b, c, d) = (
            val(chunk[0]).ok_or("Invalid upload data")?,
            val(chunk[1]).ok_or("Invalid upload data")?,
            if chunk[2] == b'=' { 0 } else { val(chunk[2]).ok_or("Invalid upload data")? },
            if chunk[3] == b'=' { 0 } else { val(chunk[3]).ok_or("Invalid upload data")? },
        );
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn set_pins(state: &Path, id: &str, value: &Value) -> Result<Value, String> {
    with_project(state, id, |p| {
        let pins: Vec<Pin> = serde_json::from_value(value.get("pins").cloned().unwrap_or(json!([]))).map_err(|e| e.to_string())?;
        p.pins = pins;
        Ok(project_view(state, p))
    })
}

fn set_meta(state: &Path, id: &str, value: &Value) -> Result<Value, String> {
    let rename = value.get("name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let new_code = match value.get("code").and_then(|v| v.as_str()) {
        Some(s) => Some(validate_project_code(s)?),
        None => None,
    };
    if let Some(ref new_name) = rename {
        let store = load_store(state);
        if store.projects.iter().any(|p| p.id != id && p.name == *new_name) {
            return Err("A project with that name already exists".into());
        }
    }
    if let Some(ref code) = new_code {
        let store = load_store(state);
        if store.projects.iter().any(|p| p.id != id && !p.code.is_empty() && p.code.eq_ignore_ascii_case(code)) {
            return Err("A project with that code already exists".into());
        }
    }
    with_project(state, id, |p| {
        if let Some(n) = rename {
            p.name = n;
        }
        if let Some(code) = new_code {
            // Workspace folders are keyed by code; renaming the code moves the home.
            if p.source == "workspace" && code != p.code {
                let old_slug = project_data_slug(p);
                let old_home = projects_data_root().join(&old_slug);
                let new_home = projects_data_root().join(&code);
                let new_root = new_home.join("data");
                let old_root = PathBuf::from(&p.root);
                let legacy = workspaces_dir(state);
                if new_home.exists() || new_root.exists() {
                    return Err("A project with that code already exists".into());
                }
                if old_home.is_dir() {
                    fs::rename(&old_home, &new_home).map_err(|e| e.to_string())?;
                    p.root = new_root.to_string_lossy().into_owned();
                } else if old_root.is_dir() && old_root.starts_with(&legacy) {
                    // Legacy blank under %LOCALAPPDATA%/Kiri/projects/{code}.
                    fs::create_dir_all(&new_root).map_err(|e| e.to_string())?;
                    fs::rename(&old_root, &new_root).map_err(|e| e.to_string())?;
                    p.root = new_root.to_string_lossy().into_owned();
                } else {
                    fs::create_dir_all(&new_root).map_err(|e| e.to_string())?;
                    p.root = new_root.to_string_lossy().into_owned();
                }
            }
            p.code = code;
        }
        if let Some(s) = value.get("summary").and_then(|v| v.as_str()) {
            p.summary = s.to_owned();
        }
        if let Some(i) = value.get("icon").and_then(|v| v.as_str()) {
            p.icon = sanitize_icon(i);
        }
        if let Some(c) = value.get("color").and_then(|v| v.as_str()) {
            p.color = sanitize_color(c);
        }
        Ok(project_view(state, p))
    })
}

// —— cover ——

/// Card covers stay small: enough for a square tile, not a photo library.
const MAX_COVER_BYTES: u64 = 512 * 1024;

/// `{DATA_ROOT}/cover` — project resource category next to `middleware/`, etc.
fn cover_dir(p: &Project) -> PathBuf {
    PathBuf::from(project_data_root(p)).join("cover")
}

fn cover_file_path(p: &Project, ext: &str) -> PathBuf {
    cover_dir(p).join(format!("cover.{ext}"))
}

/// Pre-DATA_ROOT layout: `%LOCALAPPDATA%/Kiri/project-covers/{id}.{ext}`.
fn legacy_cover_path(state: &Path, id: &str, ext: &str) -> PathBuf {
    state.join("project-covers").join(format!("{id}.{ext}"))
}

fn remove_cover_files(state: &Path, p: &Project) {
    if !p.cover.is_empty() {
        let _ = fs::remove_file(legacy_cover_path(state, &p.id, &p.cover));
    }
    // Drop every cover.* in `{DATA_ROOT}/cover` (ext change / retries).
    if let Ok(rd) = fs::read_dir(cover_dir(p)) {
        for ent in rd.flatten() {
            let name = ent.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("cover.") {
                let _ = fs::remove_file(ent.path());
            }
        }
    }
}

/// Detect PNG / JPEG / GIF / WebP from magic bytes → (ext, mime).
fn sniff_image(bytes: &[u8]) -> Result<(&'static str, &'static str), String> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Ok(("png", "image/png"));
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Ok(("jpg", "image/jpeg"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok(("gif", "image/gif"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok(("webp", "image/webp"));
    }
    Err("That file isn't a supported image (PNG, JPEG, GIF or WebP)".into())
}

#[cfg_attr(windows, allow(dead_code))]
fn encode_b64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn resolve_cover_file(state: &Path, p: &Project) -> Option<PathBuf> {
    if p.cover.is_empty() {
        return None;
    }
    let dest = cover_file_path(p, &p.cover);
    if dest.is_file() {
        return Some(dest);
    }
    let legacy = legacy_cover_path(state, &p.id, &p.cover);
    if legacy.is_file() {
        // Move once into `{DATA_ROOT}/cover/`.
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::rename(&legacy, &dest).is_ok() || (fs::copy(&legacy, &dest).is_ok() && fs::remove_file(&legacy).is_ok()) {
            return Some(dest);
        }
        return Some(legacy);
    }
    None
}

#[cfg_attr(windows, allow(dead_code))]
fn cover_data_url(state: &Path, p: &Project) -> Option<String> {
    let path = resolve_cover_file(state, p)?;
    let bytes = fs::read(&path).ok()?;
    let mime = match p.cover.as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    Some(format!("data:{mime};base64,{}", encode_b64(&bytes)))
}

fn set_cover(state: &Path, id: &str, src: &Path) -> Result<Value, String> {
    let meta = fs::metadata(src).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("That file isn't a supported image (PNG, JPEG, GIF or WebP)".into());
    }
    if meta.len() > MAX_COVER_BYTES {
        return Err("Cover image is too large (max 512 KB)".into());
    }
    let bytes = fs::read(src).map_err(|e| e.to_string())?;
    let (ext, _) = sniff_image(&bytes)?;
    with_project(state, id, |p| {
        let dir = cover_dir(p);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        remove_cover_files(state, p);
        fs::write(cover_file_path(p, ext), &bytes).map_err(|e| e.to_string())?;
        p.cover = ext.to_owned();
        Ok(project_view(state, p))
    })
}

fn clear_cover(state: &Path, id: &str) -> Result<Value, String> {
    with_project(state, id, |p| {
        remove_cover_files(state, p);
        p.cover.clear();
        Ok(project_view(state, p))
    })
}

// —— scan ——

fn scan_targets(root: &Path) -> Vec<Target> {
    let mut out = Vec::new();
    walk(root, root, 0, &mut out);
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.path.cmp(&b.path)));
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<Target>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for ent in rd.flatten() {
        let path = ent.path();
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name != ".env" {
            continue;
        }
        if path.is_dir() {
            if SKIP_DIRS.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                continue;
            }
            walk(root, &path, depth + 1, out);
            continue;
        }
        let rel = match path.strip_prefix(root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        let lower = name.to_ascii_lowercase();
        if is_compose_name(&lower) {
            out.push(Target { kind: "compose".into(), path: rel, hint: None });
        } else if lower == "dockerfile" || lower.starts_with("dockerfile.") {
            let hint = if path.with_file_name("prepare.sh").is_file() {
                Some("Prefer prepare.sh / built.sh when present".into())
            } else {
                None
            };
            out.push(Target { kind: "dockerfile".into(), path: rel, hint });
        } else if lower.ends_with(".sh") && (depth == 0 || matches!(lower.as_str(), "prepare.sh" | "built.sh")) {
            out.push(Target { kind: "script".into(), path: rel, hint: None });
        }
    }
}

fn is_compose_name(name: &str) -> bool {
    if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
        return false;
    }
    name.starts_with("docker-compose") || name.starts_with("compose.") || name == "compose.yml" || name == "compose.yaml"
}

fn tree_entries(dir: &Path, depth: usize) -> Vec<Value> {
    if depth > MAX_DEPTH {
        return Vec::new();
    }
    let Ok(mut ents) = fs::read_dir(dir).map(|rd| rd.flatten().collect::<Vec<_>>()) else {
        return Vec::new();
    };
    ents.sort_by_key(|e| (!e.path().is_dir(), e.file_name()));
    let mut out = Vec::new();
    for ent in ents {
        let path = ent.path();
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() && SKIP_DIRS.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            continue;
        }
        if path.is_dir() {
            out.push(json!({"name": name, "dir": true, "children": tree_entries(&path, depth + 1)}));
        } else {
            out.push(json!({"name": name, "dir": false}));
        }
    }
    out
}

fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim_start_matches('/').trim_start_matches('\\');
    let joined = root.join(rel);
    let root_c = root.canonicalize().map_err(|e| e.to_string())?;
    let full = if joined.exists() {
        joined.canonicalize().map_err(|e| e.to_string())?
    } else {
        // Allow checking non-existent? No — must exist for compose/run.
        return Err("Path not found".into());
    };
    if !full.starts_with(&root_c) {
        return Err("Path outside project".into());
    }
    for c in Path::new(rel).components() {
        if matches!(c, Component::ParentDir) {
            return Err("Invalid path".into());
        }
    }
    Ok(full)
}

// —— run / build ——

static CANCEL: AtomicBool = AtomicBool::new(false);

fn docker_cmd() -> Result<Command, String> {
    let docker = crate::client::docker_cli().ok_or_else(|| "no docker CLI found".to_owned())?;
    let mut cmd = Command::new(docker);
    apply_docker_env(&mut cmd)?;
    Ok(cmd)
}

fn apply_docker_env(cmd: &mut Command) -> Result<(), String> {
    #[cfg(windows)]
    {
        // Same as Compose on Windows: the kiri / kiri-dev docker context.
        cmd.args(["--context", crate::flavor::CONTEXT.get()])
            .env_remove("DOCKER_HOST")
            .env_remove("DOCKER_CONTEXT");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let sock = crate::client::socket().map_err(|e| e.to_string())?;
        cmd.env("DOCKER_HOST", format!("unix://{}", sock.display()))
            .env_remove("DOCKER_CONTEXT");
        Ok(())
    }
}

fn apply_docker_env_to_shell(cmd: &mut Command) -> Result<(), String> {
    #[cfg(windows)]
    {
        // Child shells inherit DOCKER_CONTEXT pointing at Kiri.
        cmd.env("DOCKER_CONTEXT", crate::flavor::CONTEXT.get()).env_remove("DOCKER_HOST");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let sock = crate::client::socket().map_err(|e| e.to_string())?;
        cmd.env("DOCKER_HOST", format!("unix://{}", sock.display()))
            .env_remove("DOCKER_CONTEXT");
        Ok(())
    }
}

/// Per-project data root so seed/compose scripts don't clash across projects.
/// `DATA_ROOT=…/kiri-projects/{code}/data` under a shared `kiri-projects` parent.
fn apply_project_data_env(cmd: &mut Command, p: &Project) {
    let slug = project_data_slug(p);
    let projects_root = path_slash(&projects_data_root());
    let data_root = project_data_root(p);
    // COMPOSE_PROJECT_NAME aligns with compose file `name: ${PROJECT_SLUG}-middleware`
    // so Windows named volumes keyed by project stay isolated across A↔B switches.
    let compose_name = format!("{slug}-middleware");
    cmd.env("PROJECT_SLUG", &slug)
        .env("COMPOSE_PROJECT_NAME", &compose_name)
        .env("KIRI_PROJECTS_ROOT", &projects_root)
        .env("DATA_ROOT", &data_root)
        .env("DATA_ROOT_DOCKER", &data_root)
        .env("KIRI_PROJECT_ID", &p.id)
        .env("KIRI_PROJECT_CODE", &slug);
}

fn run_script(state: &Path, id: &str, value: &Value, emit: impl Fn(String)) -> Result<(), String> {
    CANCEL.store(false, Ordering::SeqCst);
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let script = safe_join(Path::new(&p.root), rel)?;
    if !script.is_file() {
        return Err("Script not found".into());
    }
    let args = value.get("args").and_then(|v| v.as_str()).unwrap_or("").trim();
    emit(json!({"type": "projectrun", "id": id, "phase": "start", "path": rel}).to_string());

    let mut cmd = script_command(&script, args)?;
    apply_docker_env_to_shell(&mut cmd)?;
    apply_project_data_env(&mut cmd, &p);
    cmd.current_dir(&p.root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let emit_out = |stream: &str, chunk: &str| {
        if chunk.is_empty() {
            return;
        }
        emit(json!({"type": "projectrun", "id": id, "phase": "log", "stream": stream, "text": chunk}).to_string());
    };
    let (tx, rx) = std::sync::mpsc::channel::<(String, String)>();
    if let Some(out) = stdout {
        let tx = tx.clone();
        std::thread::spawn(move || pump_lines(out, "stdout", tx));
    }
    if let Some(err) = stderr {
        let tx = tx.clone();
        std::thread::spawn(move || pump_lines(err, "stderr", tx));
    }
    drop(tx);
    while let Ok((stream, text)) = rx.recv() {
        if CANCEL.load(Ordering::SeqCst) {
            let _ = child.kill();
            emit(json!({"type": "projectrun", "id": id, "phase": "cancelled"}).to_string());
            return Ok(());
        }
        emit_out(&stream, &text);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let code = status.code().unwrap_or(-1);
    emit(json!({"type": "projectrun", "id": id, "phase": "done", "code": code}).to_string());
    if status.success() {
        emit(notice("ok", &format!("Finished {rel}")));
    } else {
        emit(notice("error", &format!("{rel} exited {code}")));
    }
    Ok(())
}

fn pump_lines(mut r: impl Read, stream: &str, tx: std::sync::mpsc::Sender<(String, String)>) {
    let mut buf = [0u8; 4096];
    let mut carry = String::new();
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                carry.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(i) = carry.find('\n') {
                    let mut line = carry[..i].to_owned();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                    let _ = tx.send((stream.to_owned(), line + "\n"));
                    carry = carry[i + 1..].to_owned();
                }
                if carry.len() > 8000 {
                    let _ = tx.send((stream.to_owned(), std::mem::take(&mut carry)));
                }
            }
            Err(_) => break,
        }
    }
    if !carry.is_empty() {
        let _ = tx.send((stream.to_owned(), carry));
    }
}

fn script_command(script: &Path, args: &str) -> Result<Command, String> {
    let ext = script.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    #[cfg(windows)]
    {
        if ext == "ps1" {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(script);
            for a in shell_split(args) {
                cmd.arg(a);
            }
            return Ok(cmd);
        }
        if ext == "cmd" || ext == "bat" {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C"]).arg(script);
            for a in shell_split(args) {
                cmd.arg(a);
            }
            return Ok(cmd);
        }
        // .sh: Git Bash / WSL bash when present.
        let bash = ["bash.exe", r"C:\Program Files\Git\bin\bash.exe"]
            .into_iter()
            .find(|b| which_exists(b));
        let Some(bash) = bash else {
            return Err("Shell scripts need Git Bash or bash.exe on Windows".into());
        };
        let mut cmd = Command::new(bash);
        cmd.arg(script);
        for a in shell_split(args) {
            cmd.arg(a);
        }
        return Ok(cmd);
    }
    #[cfg(not(windows))]
    {
        let _ = ext;
        let mut cmd = Command::new("bash");
        cmd.arg(script);
        for a in shell_split(args) {
            cmd.arg(a);
        }
        Ok(cmd)
    }
}

#[cfg(windows)]
fn which_exists(name: &str) -> bool {
    if Path::new(name).is_file() {
        return true;
    }
    Command::new("where").arg(name).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn read_file(state: &Path, id: &str, value: &Value) -> Result<(String, String), String> {
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
    let path = safe_join(Path::new(&p.root), rel)?;
    if !path.is_file() {
        return Err("Not a file".into());
    }
    let bytes = fs::read(&path).map_err(|e| e.to_string())?;
    if bytes.iter().any(|&b| b == 0) {
        return Err("Binary file — open in Finder / Explorer instead".into());
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok((rel.replace('\\', "/"), text))
}

fn save_file(state: &Path, id: &str, value: &Value) -> Result<String, String> {
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
    let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let path = safe_join(Path::new(&p.root), rel)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&path, text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(rel.replace('\\', "/"))
}

fn rename_in(state: &Path, id: &str, value: &Value) -> Result<(), String> {
    let p = project_by_id(state, id)?;
    let from = value.get("from").and_then(|v| v.as_str()).unwrap_or("").trim();
    let to = value.get("to").and_then(|v| v.as_str()).unwrap_or("").trim();
    if from.is_empty() || to.is_empty() {
        return Err("Paths required".into());
    }
    let src = safe_join(Path::new(&p.root), from)?;
    let dest = join_new(Path::new(&p.root), to)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::rename(&src, &dest).map_err(|e| e.to_string())
}

fn new_file(state: &Path, id: &str, value: &Value) -> Result<String, String> {
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
    if rel.is_empty() {
        return Err("Path required".into());
    }
    let dest = join_new(Path::new(&p.root), rel)?;
    if dest.exists() {
        return Err("Already exists".into());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&dest, b"").map_err(|e| e.to_string())?;
    Ok(rel.replace('\\', "/"))
}

fn exec_line(state: &Path, id: &str, value: &Value, emit: impl Fn(String)) -> Result<(), String> {
    CANCEL.store(false, Ordering::SeqCst);
    let p = project_by_id(state, id)?;
    let line = value.get("line").and_then(|v| v.as_str()).unwrap_or("").trim();
    if line.is_empty() {
        return Ok(());
    }
    // Soft cwd: optional relative subdir under project root.
    let cwd_rel = value.get("cwd").and_then(|v| v.as_str()).unwrap_or("").trim();
    let cwd = if cwd_rel.is_empty() {
        PathBuf::from(&p.root)
    } else {
        let c = safe_join(Path::new(&p.root), cwd_rel)?;
        if !c.is_dir() {
            return Err("cwd is not a directory".into());
        }
        c
    };
    emit(json!({"type": "projectrun", "id": id, "phase": "start", "path": line, "kind": "exec"}).to_string());
    let mut cmd = line_shell(line)?;
    apply_docker_env_to_shell(&mut cmd)?;
    apply_project_data_env(&mut cmd, &p);
    cmd.current_dir(&cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_lines(out, "stdout", tx));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_lines(err, "stderr", tx));
    }
    drop(tx);
    while let Ok((stream, text)) = rx.recv() {
        if CANCEL.load(Ordering::SeqCst) {
            let _ = child.kill();
            emit(json!({"type": "projectrun", "id": id, "phase": "cancelled"}).to_string());
            return Ok(());
        }
        emit(json!({"type": "projectrun", "id": id, "phase": "log", "stream": stream, "text": text}).to_string());
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let code = status.code().unwrap_or(-1);
    emit(json!({"type": "projectrun", "id": id, "phase": "done", "code": code}).to_string());
    Ok(())
}

/// The user's login shell (same idea as Terminal.app / iTerm: `$SHELL`), so
/// aliases like `ll` from `.zshrc` / profile load. Falls back to zsh, then bash.
fn user_shell() -> PathBuf {
    if let Some(s) = std::env::var_os("SHELL") {
        let p = PathBuf::from(s);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    for cand in ["/bin/zsh", "/bin/bash", "/usr/bin/zsh", "/usr/bin/bash"] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("bash")
}

fn line_shell(line: &str) -> Result<Command, String> {
    #[cfg(windows)]
    {
        // Load the user's PowerShell profile (aliases / functions), like a normal console.
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoLogo", "-Command", line]);
        Ok(cmd)
    }
    #[cfg(not(windows))]
    {
        // Source the same rc/profile files a normal terminal would, then eval the
        // line — so aliases like `ll` work. Avoid `bash -i` (ioctl / job-control noise
        // when stdin is not a TTY).
        let shell = user_shell();
        let name = shell.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let mut cmd = Command::new(&shell);
        let prelude = if name.contains("zsh") {
            r#"[ -f "$HOME/.zprofile" ] && . "$HOME/.zprofile"
[ -f "$HOME/.zshrc" ] && . "$HOME/.zshrc"
eval "$1""#
        } else {
            // bash / sh: enable alias expansion (off by default for non-interactive).
            r#"shopt -s expand_aliases 2>/dev/null || true
[ -f "$HOME/.bash_profile" ] && . "$HOME/.bash_profile"
[ -f "$HOME/.profile" ] && . "$HOME/.profile"
[ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc"
eval "$1""#
        };
        cmd.arg("-c").arg(prelude).arg("kiri").arg(line);
        Ok(cmd)
    }
}

fn shell_split(s: &str) -> Vec<String> {
    // Light split: spaces; keep "quoted" chunks.
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q: Option<char> = None;
    for c in s.chars() {
        if let Some(qc) = q {
            if c == qc {
                q = None;
            } else {
                cur.push(c);
            }
        } else if c == '"' || c == '\'' {
            q = Some(c);
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn run_build(state: &Path, id: &str, value: &Value, emit: impl Fn(String)) -> Result<(), String> {
    CANCEL.store(false, Ordering::SeqCst);
    let p = project_by_id(state, id)?;
    let rel = value.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let dockerfile = safe_join(Path::new(&p.root), rel)?;
    let context = dockerfile.parent().unwrap_or(Path::new(&p.root));
    let tag = value
        .get("tag")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let base = context.file_name().and_then(|s| s.to_str()).unwrap_or("app");
            format!("kiri-project/{base}:latest")
        });
    emit(json!({"type": "projectrun", "id": id, "phase": "start", "path": rel, "kind": "build"}).to_string());
    let mut cmd = docker_cmd()?;
    cmd.args(["build", "-f"]).arg(&dockerfile).arg("-t").arg(&tag).arg(context);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_lines(out, "stdout", tx));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_lines(err, "stderr", tx));
    }
    drop(tx);
    while let Ok((stream, text)) = rx.recv() {
        if CANCEL.load(Ordering::SeqCst) {
            let _ = child.kill();
            emit(json!({"type": "projectrun", "id": id, "phase": "cancelled"}).to_string());
            return Ok(());
        }
        emit(json!({"type": "projectrun", "id": id, "phase": "log", "stream": stream, "text": text}).to_string());
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let code = status.code().unwrap_or(-1);
    emit(json!({"type": "projectrun", "id": id, "phase": "done", "code": code}).to_string());
    if status.success() {
        emit(notice("ok", &format!("Built {tag}")));
    } else {
        emit(notice("error", &format!("Build exited {code}")));
    }
    Ok(())
}

// —— kit export / import ——

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KitManifest {
    name: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    pins: Vec<Pin>,
    #[serde(default)]
    kiri_min: String,
    #[serde(default)]
    exclude_note: String,
}

fn export_kit(state: &Path, id: &str, value: &Value) -> Result<String, String> {
    let p = project_by_id(state, id)?;
    let root = Path::new(&p.root);
    if !root.is_dir() {
        return Err("Project folder missing".into());
    }
    let dest = value
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
            home.join("Downloads").join(format!("{}.kirikit", slug(&p.name)))
        });
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let include_context = value.get("includeContext").and_then(|v| v.as_bool()).unwrap_or(false);
    let manifest = KitManifest {
        name: p.name.clone(),
        code: p.code.clone(),
        summary: p.summary.clone(),
        pins: p.pins.clone(),
        kiri_min: "0.2.0".into(),
        exclude_note: if include_context {
            String::new()
        } else {
            "context/ directories were omitted; run prepare scripts before build if needed.".into()
        },
    };

    let file = File::create(&dest).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json", opts).map_err(|e| e.to_string())?;
    zip.write_all(serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?.as_bytes())
        .map_err(|e| e.to_string())?;

    let readme = root.join("README.md");
    if readme.is_file() {
        zip.start_file("README.md", opts).map_err(|e| e.to_string())?;
        zip.write_all(&fs::read(&readme).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    }

    pack_dir(&mut zip, root, root, "files", include_context, opts)?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(dest.to_string_lossy().into_owned())
}

fn pack_dir(
    zip: &mut zip::ZipWriter<File>,
    root: &Path,
    dir: &Path,
    prefix: &str,
    include_context: bool,
    opts: zip::write::SimpleFileOptions,
) -> Result<(), String> {
    let Ok(rd) = fs::read_dir(dir) else { return Ok(()) };
    for ent in rd.flatten() {
        let path = ent.path();
        let name = ent.file_name();
        let name_s = name.to_string_lossy();
        if name_s.starts_with('.') && name_s != ".env" && name_s != ".editorconfig" && name_s != ".gitattributes" {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let rel_s = rel.to_string_lossy().replace('\\', "/");
        if path.is_dir() {
            if !include_context && SKIP_DIRS.iter().any(|s| name_s.eq_ignore_ascii_case(s)) {
                continue;
            }
            // Depth guard for pack: skip deep product trees beyond scan depth + 1
            if rel.components().count() > MAX_DEPTH + 2 {
                continue;
            }
            pack_dir(zip, root, &path, prefix, include_context, opts)?;
        } else {
            let entry = format!("{prefix}/{rel_s}");
            zip.start_file(&entry, opts).map_err(|e| e.to_string())?;
            zip.write_all(&fs::read(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn import_kit(state: &Path, value: &Value) -> Result<Project, String> {
    let path = value.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if path.is_empty() {
        return Err("Pick a kit file".into());
    }
    let kit_path = PathBuf::from(path);
    if !kit_path.is_file() {
        return Err("Kit file not found".into());
    }
    let id = new_id();
    let dest = kits_dir(state).join(&id);
    fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    let files_root = dest.join("files");
    fs::create_dir_all(&files_root).map_err(|e| e.to_string())?;

    let file = File::open(&kit_path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut manifest = KitManifest {
        name: id.clone(),
        code: String::new(),
        summary: String::new(),
        pins: Vec::new(),
        kiri_min: String::new(),
        exclude_note: String::new(),
    };
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().to_owned();
        if name.ends_with('/') {
            continue;
        }
        // Zip-slip guard
        let out_path = if name == "manifest.json" {
            dest.join("manifest.json")
        } else if name == "README.md" {
            dest.join("README.md")
        } else if let Some(rest) = name.strip_prefix("files/") {
            safe_kit_out(&files_root, rest)?
        } else {
            continue;
        };
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut outfile = File::create(&out_path).map_err(|e| e.to_string())?;
        io::copy(&mut f, &mut outfile).map_err(|e| e.to_string())?;
        if name == "manifest.json" {
            let text = fs::read_to_string(&out_path).map_err(|e| e.to_string())?;
            if let Ok(m) = serde_json::from_str::<KitManifest>(&text) {
                manifest = m;
            }
        }
    }

    // Prefer files/ as root if it has content; else dest.
    let root = if files_root.read_dir().ok().and_then(|mut d| d.next()).is_some() {
        files_root
    } else {
        dest.clone()
    };

    let mut store = load_store(state);
    let code = validate_project_code(&manifest.code).unwrap_or_else(|_| {
        // Older kits omit code: derive a unique ASCII slug from the name/id.
        let base = slug(&manifest.name);
        let mut candidate = if base == "project" { format!("kit-{}", &id[id.len().saturating_sub(6)..]) } else { base };
        let mut n = 2u32;
        while store.projects.iter().any(|p| p.code.eq_ignore_ascii_case(&candidate)) {
            candidate = format!("{}-{n}", slug(&manifest.name));
            n += 1;
            if n > 99 {
                break;
            }
        }
        candidate
    });
    if store.projects.iter().any(|p| !p.code.is_empty() && p.code.eq_ignore_ascii_case(&code)) {
        return Err("A project with that code already exists".into());
    }
    let p = Project {
        id: id.clone(),
        name: if manifest.name.is_empty() { id } else { manifest.name },
        code,
        source: "kit".into(),
        root: root.to_string_lossy().into_owned(),
        summary: manifest.summary,
        icon: default_icon(),
        color: default_color(),
        cover: String::new(),
        pins: manifest.pins,
        missing: false,
    };
    store.projects.insert(0, p.clone());
    save_store(state, &store)?;
    Ok(p)
}

fn safe_kit_out(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim_start_matches('/');
    for c in Path::new(rel).components() {
        if matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err("Invalid kit path".into());
        }
    }
    Ok(root.join(rel))
}

fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let s = s.trim_matches('-').to_owned();
    if s.is_empty() { "project".into() } else { s }
}

fn err(text: &str) -> String {
    json!({"type": "notice", "kind": "error", "text": text}).to_string()
}

fn notice(kind: &str, text: &str) -> String {
    json!({"type": "notice", "kind": kind, "text": text}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_names() {
        assert!(is_compose_name("docker-compose.yml"));
        assert!(is_compose_name("docker-compose.middleware.linux.yml"));
        assert!(is_compose_name("compose.yaml"));
        assert!(!is_compose_name("version.env"));
    }

    #[test]
    fn linked_root_is_plain_path() {
        let state = tempfile_dir();
        let dir = state.join("linked-src");
        fs::create_dir_all(&dir).unwrap();
        let p = create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "linked-demo",
                "code": "linked-demo",
                "summary": ""
            }),
        )
        .unwrap();
        assert!(!p.root.starts_with(r"\\?\"), "root should not keep Windows verbatim prefix: {}", p.root);
        assert!(Path::new(&p.root).is_dir());
        #[cfg(windows)]
        {
            // Existing \\?\ entries are rewritten when the projects list loads.
            let mut store = load_store(&state);
            store.projects[0].root = format!(r"\\?\{}", p.root);
            save_store(&state, &store).unwrap();
            let _ = list_event(&state);
            let fixed = load_store(&state);
            assert!(!fixed.projects[0].root.starts_with(r"\\?\"));
            assert_eq!(fixed.projects[0].root, p.root);
        }
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn linked_projects_may_share_the_same_materials_folder() {
        let state = tempfile_dir();
        let projects_root = state.join("kiri-projects");
        // SAFETY: single-threaded test; restores env below.
        unsafe { std::env::set_var("KIRI_PROJECTS_ROOT", &projects_root) };
        let dir = state.join("shared-materials");
        fs::create_dir_all(&dir).unwrap();
        let a = create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "项目甲",
                "code": "proj-a",
                "summary": ""
            }),
        )
        .unwrap();
        let b = create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "项目乙",
                "code": "proj-b",
                "summary": ""
            }),
        )
        .unwrap();
        assert!(paths_equal(Path::new(&a.root), Path::new(&b.root)));
        assert_ne!(a.id, b.id);
        assert_ne!(project_data_root(&a), project_data_root(&b));
        assert!(project_data_root(&a).replace('\\', "/").contains("/kiri-projects/proj-a/data"));
        assert!(project_data_root(&b).replace('\\', "/").contains("/kiri-projects/proj-b/data"));
        // Name / code uniqueness still apply.
        assert!(create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "项目甲",
                "code": "proj-c",
                "summary": ""
            }),
        )
        .is_err());
        assert!(create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "项目丙",
                "code": "proj-a",
                "summary": ""
            }),
        )
        .is_err());
        unsafe { std::env::remove_var("KIRI_PROJECTS_ROOT") };
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn removing_one_linked_project_keeps_shared_materials_and_peer_data() {
        let state = tempfile_dir();
        let projects_root = state.join("kiri-projects");
        fs::create_dir_all(&projects_root).unwrap();
        // SAFETY: single-threaded test; restores env below.
        unsafe { std::env::set_var("KIRI_PROJECTS_ROOT", &projects_root) };
        let dir = state.join("shared-materials");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("readme.md"), b"shared").unwrap();
        let a = create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "proj-a",
                "code": "share-a",
                "summary": ""
            }),
        )
        .unwrap();
        let b = create_project(
            &state,
            &json!({
                "source": "linked",
                "root": dir.to_string_lossy(),
                "name": "proj-b",
                "code": "share-b",
                "summary": ""
            }),
        )
        .unwrap();
        let a_slug = projects_root.join("share-a");
        let a_data = a_slug.join("data");
        let b_data = projects_root.join("share-b").join("data");
        fs::create_dir_all(&a_data).unwrap();
        fs::create_dir_all(&b_data).unwrap();
        fs::write(a_data.join("only-a.txt"), b"a").unwrap();
        fs::write(b_data.join("only-b.txt"), b"b").unwrap();
        remove_project(&state, &a.id).unwrap();
        assert!(dir.is_dir(), "shared materials folder must remain");
        assert!(dir.join("readme.md").is_file());
        assert!(!a_slug.exists(), "removed project's kiri-projects/{{code}} goes away: {}", a_slug.display());
        assert!(b_data.join("only-b.txt").is_file(), "peer's DATA_ROOT stays");
        let left = load_store(&state);
        assert_eq!(left.projects.len(), 1);
        assert_eq!(left.projects[0].id, b.id);
        assert!(paths_equal(Path::new(&left.projects[0].root), &dir));
        unsafe { std::env::remove_var("KIRI_PROJECTS_ROOT") };
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn unique_child_avoids_existing_names() {
        let dir = tempfile_dir();
        fs::write(dir.join("all.cmd"), "a").unwrap();
        let once = unique_child(&dir, std::ffi::OsStr::new("all.cmd"));
        assert_eq!(once.file_name().unwrap(), "all copy.cmd");
        fs::write(&once, "b").unwrap();
        let twice = unique_child(&dir, std::ffi::OsStr::new("all.cmd"));
        assert_eq!(twice.file_name().unwrap(), "all copy 2.cmd");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn paste_within_duplicates_file_and_refuses_self_folder() {
        let state = tempfile_dir();
        let root = state.join("ws").join("demo");
        fs::create_dir_all(root.join("base")).unwrap();
        fs::write(root.join("all.cmd"), "@echo hi\n").unwrap();
        fs::write(root.join("base").join("x.txt"), "x\n").unwrap();
        let mut store = Store { projects: vec![] };
        store.projects.push(Project {
            id: "p1".into(),
            name: "demo".into(),
            code: "demo".into(),
            source: "linked".into(),
            root: root.to_string_lossy().into_owned(),
            summary: String::new(),
            icon: default_icon(),
            color: default_color(),
            cover: String::new(),
            pins: vec![],
            missing: false,
        });
        save_store(&state, &store).unwrap();

        assert_eq!(paste_within(&state, "p1", &json!({"from": ["all.cmd"], "into": "base"})).unwrap(), 1);
        assert!(root.join("base/all.cmd").is_file());
        // Second paste into another folder gets a unique name.
        assert_eq!(paste_within(&state, "p1", &json!({"from": ["all.cmd"], "into": "base"})).unwrap(), 1);
        assert!(root.join("base/all copy.cmd").is_file());
        // Same folder as the source: always `name copy.ext`, never overwrite the original.
        assert_eq!(paste_within(&state, "p1", &json!({"from": ["all.cmd"], "into": ""})).unwrap(), 1);
        assert!(root.join("all.cmd").is_file());
        assert!(root.join("all copy.cmd").is_file());
        assert_eq!(paste_within(&state, "p1", &json!({"from": ["all.cmd"], "into": ""})).unwrap(), 1);
        assert!(root.join("all copy 2.cmd").is_file());
        // Folder into itself is refused.
        let err = paste_within(&state, "p1", &json!({"from": ["base"], "into": "base"})).unwrap_err();
        assert!(err.contains("itself"), "{err}");
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn scans_szda_like_tree() {
        let dir = tempfile_dir();
        fs::write(dir.join("built.sh"), "#!/bin/bash\n").unwrap();
        fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
        fs::create_dir(dir.join("thin")).unwrap();
        fs::write(dir.join("thin/Dockerfile"), "FROM scratch\n").unwrap();
        fs::write(dir.join("thin/prepare.sh"), "#!/bin/bash\n").unwrap();
        fs::create_dir(dir.join("thin/context")).unwrap();
        fs::write(dir.join("thin/context/app.jar"), "x").unwrap();
        let t = scan_targets(&dir);
        assert!(t.iter().any(|x| x.kind == "script" && x.path == "built.sh"));
        assert!(t.iter().any(|x| x.kind == "compose" && x.path == "docker-compose.yml"));
        assert!(t.iter().any(|x| x.kind == "dockerfile" && x.path == "thin/Dockerfile"));
        assert!(t.iter().any(|x| x.kind == "script" && x.path == "thin/prepare.sh"));
        assert!(!t.iter().any(|x| x.path.contains("context")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn linked_export_import_roundtrip() {
        let Some(home) = std::env::var_os("HOME") else { return };
        let szda = PathBuf::from(home).join("IdeaProjects/tl/tl-szda-springboot/szda-application/szda-web/src/docker");
        if !szda.is_dir() {
            return;
        }
        let state = tempfile_dir();
        let linked = create_project(
            &state,
            &json!({
                "source": "linked",
                "root": szda.to_string_lossy(),
                "name": "szda-web docker",
                "code": "szda-web",
                "summary": "先 built.sh，再 apps.sh up"
            }),
        )
        .unwrap();
        assert_eq!(linked.code, "szda-web");
        assert!(!linked.missing);
        let targets = scan_targets(Path::new(&linked.root));
        assert!(targets.iter().any(|t| t.path == "built.sh"));
        assert!(targets.iter().any(|t| t.path == "apps.sh"));
        assert!(targets.iter().any(|t| t.path.starts_with("docker-compose")));

        set_pins(
            &state,
            &linked.id,
            &json!({
                "pins": [
                    {"kind": "script", "path": "built.sh", "label": "构建应用镜像"},
                    {"kind": "script", "path": "apps.sh", "args": "up", "label": "启动应用"}
                ]
            }),
        )
        .unwrap();

        let kit_path = state.join("out.kirikit");
        let exported = export_kit(
            &state,
            &linked.id,
            &json!({"path": kit_path.to_string_lossy(), "includeContext": false}),
        )
        .unwrap();
        assert!(Path::new(&exported).is_file());

        let imported = import_kit(&state, &json!({"path": exported})).unwrap();
        assert_eq!(imported.source, "kit");
        assert!(Path::new(&imported.root).is_dir());
        assert_eq!(imported.pins.len(), 2);
        assert_eq!(imported.pins[0].path, "built.sh");
        let imported_targets = scan_targets(Path::new(&imported.root));
        assert!(imported_targets.iter().any(|t| t.path == "built.sh"));
        assert!(imported_targets.iter().any(|t| t.path == "apps.sh"));
        assert!(!imported_targets.iter().any(|t| t.path.contains("context")));

        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn blank_workspace_uses_projects_data_root() {
        let state = tempfile_dir();
        let projects_root = state.join("kiri-projects");
        // SAFETY: single-threaded test; restores env below.
        unsafe { std::env::set_var("KIRI_PROJECTS_ROOT", &projects_root) };
        let blank = create_project(&state, &json!({"source": "workspace", "name": "blank", "code": "blank", "summary": ""})).unwrap();
        assert_eq!(blank.source, "workspace");
        assert!(Path::new(&blank.root).is_dir());
        assert_eq!(Path::new(&blank.root).file_name().and_then(|s| s.to_str()), Some("data"));
        let blank_slash = blank.root.replace('\\', "/");
        assert!(blank_slash.contains("/kiri-projects/blank/data"), "{blank_slash}");
        assert_eq!(project_data_root(&blank).replace('\\', "/"), blank_slash);
        write_in(&state, &blank.id, &json!({"path": "hello.sh", "base64": "IyEvYmluL2Jhc2gK"})).unwrap();
        assert!(Path::new(&blank.root).join("hello.sh").is_file());
        // Display name may be Chinese; DATA_ROOT uses ASCII code.
        let cn = create_project(&state, &json!({"source": "workspace", "name": "产品档案", "code": "szda", "summary": ""})).unwrap();
        assert_eq!(cn.code, "szda");
        assert_eq!(Path::new(&cn.root).file_name().and_then(|s| s.to_str()), Some("data"));
        assert_eq!(project_data_slug(&cn), "szda");
        let data = project_data_root(&cn);
        assert!(data.replace('\\', "/").contains("/kiri-projects/szda/data"), "{data}");
        assert_eq!(cn.root.replace('\\', "/"), data.replace('\\', "/"));
        assert!(Path::new(&data).is_dir());
        assert!(create_project(&state, &json!({"source": "workspace", "name": "blank", "code": "blank-2", "summary": ""})).is_err());
        assert!(create_project(&state, &json!({"source": "workspace", "name": "other", "code": "szda", "summary": ""})).is_err());
        assert!(validate_project_code("产品").is_err());
        assert!(validate_project_code("1abc").is_err());
        assert_eq!(validate_project_code("SzDa_Web").unwrap(), "szda_web");

        // Legacy blank under state/projects/{code} migrates on list.
        let legacy_code = "legacyblank";
        let legacy_root = workspaces_dir(&state).join(legacy_code);
        fs::create_dir_all(&legacy_root).unwrap();
        fs::write(legacy_root.join("note.txt"), "hi\n").unwrap();
        let mut store = load_store(&state);
        store.projects.push(Project {
            id: "plegacy".into(),
            name: "Legacy Blank".into(),
            code: legacy_code.into(),
            source: "workspace".into(),
            root: legacy_root.to_string_lossy().into_owned(),
            summary: String::new(),
            icon: default_icon(),
            color: default_color(),
            cover: String::new(),
            pins: vec![],
            missing: false,
        });
        save_store(&state, &store).unwrap();
        let _ = list_event(&state);
        let store = load_store(&state);
        let migrated = store.projects.iter().find(|p| p.id == "plegacy").unwrap();
        let want = projects_root.join(legacy_code).join("data");
        assert!(paths_equal(Path::new(&migrated.root), &want), "{} vs {}", migrated.root, want.display());
        assert!(want.join("note.txt").is_file());
        assert!(!legacy_root.exists());

        unsafe { std::env::remove_var("KIRI_PROJECTS_ROOT") };
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn cover_set_and_clear_round_trip() {
        let state = tempfile_dir();
        let projects_root = state.join("kiri-projects");
        // SAFETY: single-threaded test; restores env below.
        unsafe { std::env::set_var("KIRI_PROJECTS_ROOT", &projects_root) };
        let p = create_project(&state, &json!({"source": "workspace", "name": "cover-demo", "code": "coverdemo", "summary": ""})).unwrap();
        let img = state.join("sample.png");
        // Minimal valid 1×1 PNG.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x05, 0xFE, 0x02, 0xFE, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        fs::write(&img, png).unwrap();
        let view = set_cover(&state, &p.id, &img).unwrap();
        let cover = view.get("cover").and_then(|v| v.as_str()).unwrap_or("");
        #[cfg(windows)]
        assert_eq!(cover, "png");
        #[cfg(not(windows))]
        assert!(cover.starts_with("data:image/png;base64,"), "{cover}");
        let on_disk = cover_file_path(&p, "png");
        assert!(on_disk.is_file(), "{}", on_disk.display());
        assert!(on_disk.to_string_lossy().replace('\\', "/").contains("/kiri-projects/coverdemo/data/cover/cover.png"), "{}", on_disk.display());
        assert!(read_cover(&state, &p.id).is_some());
        let cleared = clear_cover(&state, &p.id).unwrap();
        assert!(cleared.get("cover").is_none());
        assert!(!on_disk.exists());
        unsafe { std::env::remove_var("KIRI_PROJECTS_ROOT") };
        let _ = fs::remove_dir_all(&state);
    }

    fn tempfile_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("kiri-proj-test-{}-{}", new_id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&p).unwrap();
        p
    }
}
