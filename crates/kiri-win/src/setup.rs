//! First run on Windows: from a PC with no WSL to `docker run` working, in
//! the window (setup.html; the protocol is in setup-protocol.md). Steps:
//! WSL (downloaded with progress, installed after one administrator
//! approval, then a restart), a Linux for Kiri (Kiri Linux, from the
//! bundle; or Ubuntu, downloaded), the engine, the Docker tools, ready.
//! Progress lives in %LOCALAPPDATA%\Kiri\setup.json, so a restart resumes.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::app::Handle;
use crate::engine::{tr, trf};

/// A file setup downloads: what it is, from where, and what it must hash to.
#[derive(Debug)]
struct Pin {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
    size: u64,
    file: &'static str,
}

/// GitHub's asset digest for the release. WSL ships one MSI per
/// architecture; this build's own (see crate::win::arch_mismatch).
#[cfg(not(target_arch = "aarch64"))]
const WSL_MSI: Pin = Pin {
    name: "WSL 3.0.3",
    url: "https://github.com/microsoft/WSL/releases/download/3.0.3/wsl.3.0.3.0.x64.msi",
    sha256: "ae977286974255bd26bf925f00f40f5692c6b2084155cbc0563c09aea091f211",
    size: 367_575_040,
    file: "wsl.3.0.3.0.x64.msi",
};
#[cfg(target_arch = "aarch64")]
const WSL_MSI: Pin = Pin {
    name: "WSL 3.0.3",
    url: "https://github.com/microsoft/WSL/releases/download/3.0.3/wsl.3.0.3.0.arm64.msi",
    sha256: "2937c7ce840bb35ec6e97f052189bdfff27f8c3463bfdd231df9a958212787a3",
    size: 341_086_208,
    file: "wsl.3.0.3.0.arm64.msi",
};

/// Microsoft's WSL distribution list gives the hash (DistributionInfo.json
/// in microsoft/WSL: Amd64Url and Arm64Url).
#[cfg(not(target_arch = "aarch64"))]
const UBUNTU: Pin = Pin {
    name: "Ubuntu 26.04",
    url: "https://releases.ubuntu.com/26.04.1/ubuntu-26.04.1-wsl-amd64.wsl",
    sha256: "48d56724b5c8e60f24893e83e73bbb58c60b3ca22fba3da977075420acd54104",
    size: 418_495_746,
    file: "ubuntu-26.04.1-wsl-amd64.wsl",
};
#[cfg(target_arch = "aarch64")]
const UBUNTU: Pin = Pin {
    name: "Ubuntu 26.04",
    url: "https://cdimages.ubuntu.com/releases/26.04.1/release/ubuntu-26.04.1-wsl-arm64.wsl",
    sha256: "c7d893d7ccb291009e6096c5a946937337b6fd4c426f11b6541f6cd2bf894f7d",
    size: 412_840_386,
    file: "ubuntu-26.04.1-wsl-arm64.wsl",
};
const UBUNTU_DISTRO: &str = "Ubuntu-26.04";
pub(crate) const KIRI_DISTRO: &str = "kiri";

/// Personal China mirror page for the pinned WSL MSI (GitHub is often slow).
/// Browser download, then Welcome → "I already have the installer…" (SHA-256 checked).
const WSL_ALT_URL: &str = "https://docsys.tongluegroup.com:9090/DocSystem/web/project.html?vid=1&shareId=236494149";

/// Person-chosen `kiri-linux.tar.gz` staged under downloads (bypasses bundle SHA
/// so a portable/offline copy of the same arch can be imported). Soft-checked
/// as gzip ≥ 1 MB — not the release pin.
const LOCAL_KIRI_FILE: &str = "kiri-linux.tar.gz";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    done: bool,
    /// "kiri" or "ubuntu".
    linux: Option<String>,
    distro: Option<String>,
    /// Parent folder for the WSL distro disk (`{wslRoot}/{distro}/ext4.vhdx`).
    /// Images and containers live there; the app stays in `%LOCALAPPDATA%\Kiri`.
    wsl_root: Option<String>,
    /// Unix seconds of the WSL install that needs a restart.
    restart_after: Option<u64>,
    /// Why setup last stopped, kept so a restart of Kiri doesn't lose it.
    last_error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    label: String,
    state: &'static str,
    detail: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct State {
    step: &'static str,
    linux: Option<String>,
    sizes: Value,
    /// Direct download URLs for the pinned WSL MSI and Ubuntu `.wsl`
    /// (this build's architecture), so the page can open them in a browser.
    urls: Value,
    existing_ubuntu: bool,
    other_docker: bool,
    /// The engine besides Kiri, by name (crate::buildwith), for the build question.
    other_engine: Option<&'static str>,
    make_default: bool,
    /// Builds on Kiri: the answer to "Keep building with Docker / Build
    /// with Kiri", asked only with another engine here.
    build_kiri: bool,
    autostart: bool,
    /// Parent folder for the WSL virtual disk (setup Choose step).
    wsl_root: String,
    /// A first start: the page asks for the language before anything else.
    ask_lang: bool,
    progress: Option<Value>,
    tasks: Vec<Task>,
    log: Vec<String>,
    error: Option<String>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// Engine alpine test: Skip for now (vs Cancel, which aborts the step).
static SKIP_TEST: AtomicBool = AtomicBool::new(false);

pub(crate) fn dir() -> PathBuf {
    crate::paths::kiri_dir()
}

/// Strips embedded UTF-16 NULs (`\0`), byte-order marks (`\u{feff}`), and
/// surrounding whitespace from a persisted WSL distro name.
pub(crate) fn clean_distro_name(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|&c| c != '\0' && c != '\u{feff}').collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn saved_from(path: &Path) -> Saved {
    let mut s: Saved = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    s.distro = s.distro.as_deref().and_then(clean_distro_name);
    s
}

fn saved() -> Saved {
    saved_from(&dir().join("setup.json"))
}

/// The WSL distro setup put the engine in, if it has.
pub(crate) fn saved_distro() -> Option<String> {
    saved().distro.as_deref().and_then(clean_distro_name)
}

fn save_to(path: &Path, s: &Saved) {
    let mut cleaned = s.clone();
    cleaned.distro = cleaned.distro.as_deref().and_then(clean_distro_name);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, serde_json::to_vec_pretty(&cleaned).unwrap_or_default());
}

fn save(s: &Saved) {
    save_to(&dir().join("setup.json"), s);
}

/// The distro setup put Kiri in, for the bridge.
pub fn distro() -> Option<String> {
    saved_distro()
}

/// Suggested parent for a new WSL disk: `D:\kiri-wsl` when D: exists, else
/// `%LOCALAPPDATA%\Kiri\wsl`. Shown on the Choose step; install uses the
/// saved value (or the historical LocalAppData default if none was saved).
pub(crate) fn suggest_wsl_root() -> PathBuf {
    if Path::new(r"D:\").is_dir() {
        return PathBuf::from(r"D:\kiri-wsl");
    }
    dir().join("wsl")
}

/// Parent folder used for `wsl --import` (`{root}/{distro}`).
pub(crate) fn wsl_root() -> PathBuf {
    saved()
        .wsl_root
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dir().join("wsl"))
}

/// Persist the parent folder for the WSL disk (setup + Resources move).
pub(crate) fn set_wsl_root(path: &Path) {
    let mut s = saved();
    s.wsl_root = Some(path.to_string_lossy().into_owned());
    save(&s);
}

fn wsl_root_for_state(s: &Saved) -> String {
    s.wsl_root
        .clone()
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| suggest_wsl_root().to_string_lossy().into_owned())
}

/// The Windows folder that holds `ext4.vhdx` for `name`, from Lxss registry.
pub(crate) fn distro_base_path(name: &str) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_READ, REG_SZ,
    };
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    unsafe fn reg_sz(key: windows_sys::Win32::System::Registry::HKEY, value: &str) -> Option<String> {
        let name = wide(value);
        let mut kind = 0u32;
        let mut len = 0u32;
        // SAFETY: valid open key; first call sizes the buffer.
        let st = unsafe { RegQueryValueExW(key, name.as_ptr(), std::ptr::null_mut(), &mut kind, std::ptr::null_mut(), &mut len) };
        if st != ERROR_SUCCESS || kind != REG_SZ || len < 2 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let st = unsafe { RegQueryValueExW(key, name.as_ptr(), std::ptr::null_mut(), &mut kind, buf.as_mut_ptr(), &mut len) };
        if st != ERROR_SUCCESS || kind != REG_SZ {
            return None;
        }
        let units: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let s = String::from_utf16_lossy(&units);
        Some(s.trim_end_matches('\0').to_owned())
    }
    let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Lxss");
    // SAFETY: opens HKCU\…\Lxss for read; closed before return.
    unsafe {
        let mut root = 0;
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut root) != ERROR_SUCCESS {
            return None;
        }
        let mut i = 0u32;
        let mut found = None;
        loop {
            let mut child_name = [0u16; 256];
            let mut child_len = child_name.len() as u32;
            let st = RegEnumKeyExW(root, i, child_name.as_mut_ptr(), &mut child_len, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            if st == ERROR_NO_MORE_ITEMS {
                break;
            }
            if st != ERROR_SUCCESS {
                i += 1;
                continue;
            }
            let mut child = 0;
            if RegOpenKeyExW(root, child_name.as_ptr(), 0, KEY_READ, &mut child) == ERROR_SUCCESS {
                if reg_sz(child, "DistributionName").as_deref() == Some(name)
                    && let Some(base) = reg_sz(child, "BasePath")
                {
                    let base = base.strip_prefix(r"\\?\").unwrap_or(&base);
                    found = Some(PathBuf::from(base));
                }
                RegCloseKey(child);
            }
            if found.is_some() {
                break;
            }
            i += 1;
        }
        RegCloseKey(root);
        found
    }
}

/// Bytes occupied by the distro's `ext4.vhdx`, if present.
pub(crate) fn distro_vhdx_bytes(name: &str) -> Option<u64> {
    let base = distro_base_path(name)?;
    std::fs::metadata(base.join("ext4.vhdx")).ok().map(|m| m.len())
}

/// The SHA-256 of each bundle file, embedded at build time by
/// `cargo xtask windows` (`name=hash;…`). A dev build has none.
const BUNDLE_SHA256: Option<&str> = option_env!("KIRI_BUNDLE_SHA256");

/// A file from the bundle, checked against its embedded SHA-256 so a file
/// swapped in the unzipped folder (a drive-by download, another process)
/// is refused rather than imported into WSL or installed on PATH. With no
/// embedded hashes (a dev build) the file is used as is.
pub(crate) fn verified(rel: &str) -> io::Result<PathBuf> {
    let path = bundle().join(rel);
    let Some(want) = BUNDLE_SHA256.and_then(|m| m.split(';').find_map(|e| e.strip_prefix(rel).and_then(|r| r.strip_prefix('=')))) else {
        // A debug build (plain `cargo build`) has no manifest and uses the
        // file as is. A release must have one: otherwise building kiri-win on
        // its own would quietly skip every bundle check.
        if cfg!(debug_assertions) {
            return Ok(path);
        }
        return Err(io::Error::other(format!("this build carries no checksum for {rel}; build the bundle with `cargo xtask windows`")));
    };
    if !path.is_file() {
        return Err(io::Error::other(format!("{rel} is missing from Kiri's folder")));
    }
    let got = sha256(&path)?;
    if got != want {
        return Err(io::Error::other(format!("{rel} in Kiri's folder does not match this build (SHA-256 {got}); download Kiri again")));
    }
    Ok(path)
}

/// Where kiri-win was started from: the unzipped bundle on first run. Debug
/// builds run from target/debug use the bundle made by `cargo xtask windows-dev`.
fn bundle() -> PathBuf {
    let local = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).unwrap_or_default();
    #[cfg(debug_assertions)]
    if !local.join("kiri-linux.tar.gz").is_file() {
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../target/kiri-windows-{}", std::env::consts::ARCH));
        if bundled.join("kiri-linux.tar.gz").is_file() {
            return bundled;
        }
    }
    local
}

fn quiet(program: &str) -> Command {
    let mut c = crate::win::tool(program);
    std::os::windows::process::CommandExt::creation_flags(&mut c, CREATE_NO_WINDOW);
    c.stdin(Stdio::null());
    // wsl.exe defaults to UTF-16; Chinese error text then mojibakes if we only
    // sniff "ASCII UTF-16". Prefer UTF-8 when the installed WSL honours it.
    if program.eq_ignore_ascii_case("wsl.exe") {
        c.env("WSL_UTF8", "1");
    }
    c
}

/// WSL's own messages are UTF-16LE, in the language of the Windows it runs
/// on; what a Linux program prints through wsl.exe is UTF-8 (`WSL_UTF8=1`
/// when the installed WSL honours it). WSL's UTF-16 always has ASCII in it
/// (its `Wsl/...` error codes, CRLFs, spaces), whose units carry a NUL high
/// byte at an odd offset; UTF-8 text has none. So a byte-order mark, or such
/// NULs in at least a quarter of the units, reads as UTF-16LE, and anything
/// else as UTF-8. UTF-16 with no ASCII and no BOM at all is the one thing this
/// cannot tell from UTF-8. NULs and a leading BOM are dropped either way.
/// Combines wsl.exe's stdout and stderr, decoding UTF-16LE when WSL speaks it.
pub(crate) fn wsl_output(stdout: &[u8], stderr: &[u8]) -> String {
    wsl_text(stdout) + &wsl_text(stderr)
}

fn wsl_text(bytes: &[u8]) -> String {
    let bytes = match bytes {
        [0xFF, 0xFE, rest @ ..] => rest,
        b => b,
    };
    if bytes.is_empty() {
        return String::new();
    }
    if is_utf16_le(bytes) {
        return utf16_le(bytes);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn is_utf16_le(bytes: &[u8]) -> bool {
    if bytes.len() < 2 || bytes.len() % 2 != 0 {
        return false;
    }
    // ASCII UTF-16LE: high bytes are 0 for the first code units.
    if bytes.iter().skip(1).step_by(2).take(8).all(|&b| b == 0) {
        return true;
    }
    // CJK UTF-16LE is almost never valid UTF-8 — take UTF-16 then.
    std::str::from_utf8(bytes).is_err()
}

fn utf16_le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units).replace('\0', "")
}

fn wsl_installed() -> bool {
    quiet("wsl.exe").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

pub(crate) fn distros() -> Vec<String> {
    quiet("wsl.exe").args(["-l", "-q"]).output().map(|o| wsl_text(&o.stdout).lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
}

fn existing_ubuntu() -> Option<String> {
    distros().into_iter().find(|d| d.starts_with("Ubuntu"))
}

/// Another Docker on this PC: Docker Desktop, or a docker CLI on PATH that is not Kiri's.
fn other_docker() -> bool {
    let desktop = std::env::var_os("ProgramFiles").is_some_and(|p| Path::new(&p).join(r"Docker\Docker\Docker Desktop.exe").is_file());
    let ours = dir().join("bin");
    let on_path = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d != ours && d.join("docker.exe").is_file()));
    desktop || on_path
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether Windows has restarted since `at`.
fn restarted_since(at: u64) -> bool {
    // SAFETY: reads the system's uptime.
    let uptime = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 1000;
    now_secs().saturating_sub(uptime) > at
}

/// Whether the window should open on setup rather than Kiri.
/// Never opens setup (which could re-create an empty distro) when a custom
/// storage folder in `storage.json` is currently offline.
pub fn needed() -> bool {
    if crate::storage::unavailable().is_some() {
        return false;
    }
    let s = saved();
    // `distros()` always answers today; wrap as Some so a future Option list
    // (WSL timeout → None) can skip re-opening setup without changing callers.
    needs_setup(s.done, s.distro.as_deref(), || Some(distros()))
}

/// Setup is needed when it never finished, or its distro has gone from
/// WSL's list. A WSL that does not answer (`listed` gives None) is not a
/// missing one: the main window says why the engine is down.
fn needs_setup(done: bool, distro: Option<&str>, listed: impl FnOnce() -> Option<Vec<String>>) -> bool {
    !done || distro.is_none_or(|d| listed().is_some_and(|l| !l.iter().any(|x| x == d)))
}

/// The step to show now, from what is on this PC.
fn current_step(s: &Saved) -> &'static str {
    if !wsl_installed() {
        return "welcome";
    }
    if let Some(at) = s.restart_after {
        if !restarted_since(at) {
            return "restart";
        }
    }
    match &s.distro {
        Some(d) if distros().iter().any(|x| x == d) => {
            if crate::client::alive() {
                "tools"
            } else {
                "engine"
            }
        }
        _ => "choose",
    }
}

fn fresh_state(step: &'static str, s: &Saved) -> State {
    let other = other_docker();
    State {
        step,
        linux: s.linux.clone(),
        sizes: json!({"wsl": WSL_MSI.size, "ubuntu": UBUNTU.size, "kiri": std::fs::metadata(bundle().join("kiri-linux.tar.gz")).map_or(0, |m| m.len())}),
        urls: json!({"wsl": WSL_MSI.url, "ubuntu": UBUNTU.url, "wslAlt": WSL_ALT_URL}),
        existing_ubuntu: existing_ubuntu().is_some(),
        other_docker: other,
        other_engine: crate::buildwith::other_engine(),
        make_default: !other,
        build_kiri: !other,
        autostart: true,
        wsl_root: wsl_root_for_state(s),
        ask_lang: crate::engine::fresh() && crate::engine::prefs()["langAsked"] != true,
        progress: None,
        tasks: Vec::new(),
        log: Vec::new(),
        error: None,
    }
}

fn update(f: impl FnOnce(&mut State)) {
    let json = {
        let mut st = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(s) = st.as_mut() else { return };
        f(s);
        let mut v = serde_json::to_value(&*s).unwrap_or(Value::Null);
        v["type"] = json!("setup");
        v.to_string()
    };
    Handle.eval(format!("window.kiri && kiri.on({json})"));
}

fn tasks(labels: &[String]) -> Vec<Task> {
    labels.iter().map(|l| Task { label: l.clone(), state: "todo", detail: String::new() }).collect()
}

fn task(i: usize, state: &'static str, detail: &str) {
    update(|s| {
        if let Some(t) = s.tasks.get_mut(i) {
            t.state = state;
            t.detail = detail.to_owned();
        }
        // An unsized step's progress follows its tasks.
        let n = s.tasks.len().max(1);
        let done = s.tasks.iter().filter(|t| t.state == "done").count();
        if s.progress.as_ref().is_none_or(|p| p["total"].is_null()) {
            let label = s.tasks.iter().find(|t| t.state == "active").map_or(String::new(), |t| t.label.clone());
            s.progress = Some(json!({"pct": done * 100 / n, "done": null, "total": null, "rate": null, "eta": null, "label": label}));
        }
    });
}

fn log_line(line: &str) {
    let line = line.trim().to_owned();
    if !line.is_empty() {
        update(|s| {
            s.log.push(line);
            let n = s.log.len();
            if n > 8 {
                s.log.drain(..n - 8);
            }
        });
    }
}

/// Runs a step's work on its own thread; an error stays on its screen with "Try again".
fn run(step: &'static str, work: impl FnOnce() -> io::Result<()> + Send + 'static) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    CANCEL.store(false, Ordering::SeqCst);
    SKIP_TEST.store(false, Ordering::SeqCst);
    update(|s| {
        s.step = step;
        s.error = None;
        s.progress = None;
        s.log.clear();
    });
    if let Err(e) = crate::win::spawn_thread("kiri-setup-step", move || {
        let r = work();
        BUSY.store(false, Ordering::SeqCst);
        if let Err(e) = r {
            crate::serve::log(&format!("setup {step}: {e}"));
            let cancelled = CANCEL.load(Ordering::SeqCst);
            if !cancelled {
                let mut saved = saved();
                saved.last_error = Some(e.to_string());
                save(&saved);
            }
            update(|s| {
                if cancelled {
                    s.step = if step == "wsl" { "welcome" } else if step == "linux" { "choose" } else { step };
                    s.progress = None;
                    s.tasks.clear();
                } else {
                    s.error = Some(e.to_string());
                    for t in &mut s.tasks {
                        if t.state == "active" {
                            t.state = "error";
                        }
                    }
                }
            });
        }
    }) {
        BUSY.store(false, Ordering::SeqCst);
        update(|s| s.error = Some(e.to_string()));
    }
}

/// Bytes in MB as the page shows them (1 MB = 1,000,000 bytes, rounded),
/// so a task's "4 / 368 MB" agrees with the bar's "4 of 368 MB".
fn mb(bytes: u64) -> u64 {
    (bytes + 500_000) / 1_000_000
}

/// Copies a person-chosen file into %LOCALAPPDATA%\Kiri\downloads as
/// `pin.file` after SHA-256 matches. `Ok(false)` means the open dialog was
/// cancelled (leave the current error alone).
fn stage_local(pin: &Pin, title: &str, filter_label: &str, filter_pattern: &str) -> io::Result<bool> {
    if let Some(e) = crate::win::arch_mismatch() {
        return Err(io::Error::other(e));
    }
    let Some(src) = crate::app::pick_file_blocking(title, filter_label, filter_pattern) else {
        return Ok(false);
    };
    if !src.is_file() {
        return Err(io::Error::other(format!("could not read {}", src.display())));
    }
    let got = sha256(&src)?;
    if got != pin.sha256 {
        return Err(io::Error::other(format!("{} did not match its SHA-256 (got {got})", pin.name)));
    }
    let dl = dir().join("downloads");
    std::fs::create_dir_all(&dl)?;
    let dest = dl.join(pin.file);
    if src != dest {
        let part = dl.join(format!("{}.part", pin.file));
        let _ = std::fs::remove_file(&part);
        std::fs::copy(&src, &part).map_err(|e| io::Error::other(format!("could not copy {}: {e}", src.display())))?;
        let got = sha256(&part)?;
        if got != pin.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(io::Error::other(format!("{} did not match its SHA-256 after copy (got {got})", pin.name)));
        }
        std::fs::rename(&part, &dest)?;
    }
    Ok(true)
}

fn local_kiri_path() -> PathBuf {
    dir().join("downloads").join(LOCAL_KIRI_FILE)
}

/// Soft-check a person-chosen kiri-linux archive (gzip magic + ≥ 1 MB).
fn looks_like_kiri_linux_tar(path: &Path) -> io::Result<()> {
    let meta = std::fs::metadata(path)?;
    if meta.len() < 1_000_000 {
        return Err(io::Error::other("that file is too small to be kiri-linux.tar.gz"));
    }
    let mut f = std::fs::File::open(path)?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)?;
    if magic != [0x1f, 0x8b] {
        return Err(io::Error::other("that file is not a gzip archive (expected kiri-linux.tar.gz)"));
    }
    Ok(())
}

/// Offline / portable: pick `kiri-linux.tar.gz`, stage it under downloads
/// (no bundle SHA — release pins differ across builds). Soft-checked only.
fn stage_local_kiri() -> io::Result<bool> {
    if let Some(e) = crate::win::arch_mismatch() {
        return Err(io::Error::other(e));
    }
    let Some(src) = crate::app::pick_file_blocking("Choose Kiri Linux (kiri-linux.tar.gz)", "Kiri Linux (*.tar.gz)", "*.tar.gz") else {
        return Ok(false);
    };
    if !src.is_file() {
        return Err(io::Error::other(format!("could not read {}", src.display())));
    }
    looks_like_kiri_linux_tar(&src)?;
    let dl = dir().join("downloads");
    std::fs::create_dir_all(&dl)?;
    let dest = local_kiri_path();
    if src != dest {
        let part = dl.join(format!("{LOCAL_KIRI_FILE}.part"));
        let _ = std::fs::remove_file(&part);
        std::fs::copy(&src, &part).map_err(|e| io::Error::other(format!("could not copy {}: {e}", src.display())))?;
        looks_like_kiri_linux_tar(&part)?;
        std::fs::rename(&part, &dest)?;
    }
    Ok(true)
}

/// Prefer a staged local archive; otherwise the verified bundle copy.
fn kiri_linux_tar() -> io::Result<PathBuf> {
    let local = local_kiri_path();
    if local.is_file() {
        looks_like_kiri_linux_tar(&local)?;
        return Ok(local);
    }
    verified("kiri-linux.tar.gz")
}

/// Downloads `pin` into %LOCALAPPDATA%\Kiri\downloads with curl.exe (part
/// of Windows), showing bytes, speed and time left, then checks its SHA-256.
fn download(pin: &Pin, task_index: usize) -> io::Result<PathBuf> {
    let dl = dir().join("downloads");
    std::fs::create_dir_all(&dl)?;
    let dest = dl.join(pin.file);
    if dest.is_file() && sha256(&dest)? == pin.sha256 {
        task(task_index, "done", &trf("{size} MB · already here", &[("size", &mb(pin.size))]));
        return Ok(dest);
    }
    let part = dl.join(format!("{}.part", pin.file));
    let _ = std::fs::remove_file(&part);
    let label = trf("Downloading {name} from {source}", &[("name", &pin.name), ("source", &if pin.url.contains("github.com/microsoft") { "Microsoft" } else { "ubuntu.com" })]);
    task(task_index, "active", &format!("0 / {} MB", mb(pin.size)));
    let mut child = quiet("curl.exe").args(["-fsSL", "--retry", "3", "-o"]).arg(&part).arg(pin.url).spawn()?;
    let (start, mut last, mut rate) = (Instant::now(), (Instant::now(), 0u64), 0f64);
    loop {
        if CANCEL.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = std::fs::remove_file(&part);
            return Err(io::Error::other("cancelled"));
        }
        let finished = child.try_wait()?;
        let got = std::fs::metadata(&part).map_or(0, |m| m.len());
        let dt = last.0.elapsed().as_secs_f64();
        if dt >= 0.25 {
            let now = (got - last.1.min(got)) as f64 / dt;
            rate = if rate == 0.0 { now } else { rate * 0.7 + now * 0.3 };
            last = (Instant::now(), got);
        }
        let eta = if rate > 0.0 { ((pin.size.saturating_sub(got)) as f64 / rate).ceil() as u64 } else { 0 };
        update(|s| {
            s.progress = Some(json!({"pct": got * 100 / pin.size.max(1), "done": got, "total": pin.size, "rate": rate as u64, "eta": eta, "label": label}));
            if let Some(t) = s.tasks.get_mut(task_index) {
                t.detail = format!("{} / {} MB", mb(got), mb(pin.size));
            }
        });
        if let Some(status) = finished {
            if !status.success() {
                return Err(io::Error::other(format!("downloading {} failed: check the internet connection", pin.name)));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let got = sha256(&part)?;
    if got != pin.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(io::Error::other(format!("{} did not match its SHA-256 (got {got})", pin.name)));
    }
    std::fs::rename(&part, &dest)?;
    task(task_index, "done", &trf("{size} MB in {secs} s", &[("size", &mb(pin.size)), ("secs", &start.elapsed().as_secs())]));
    Ok(dest)
}

pub(crate) fn sha256(path: &Path) -> io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Runs kiri-admin.ps1 (contrib/windows, installed beside this exe) with
/// `args` in an elevated PowerShell (Windows asks for approval) and returns
/// its exit code; a refusal is "cancelled". A script file checked against
/// this build's SHA-256, not script text in this binary run with
/// -EncodedCommand: an elevated, hidden PowerShell fed an encoded script is
/// what malware droppers do, and Defender quarantined kiri-win.exe 0.1.7 as
/// Trojan:Win32/Bearfoos.A!ml for carrying it.
fn elevated(args: &[&str]) -> io::Result<i32> {
    let script = verified("kiri-admin.ps1")?;
    match crate::win::elevated_script(&script, args) {
        // As before: anything that kept it from starting reads as declined.
        Err(e) => {
            crate::serve::log(&format!("setup: the elevated PowerShell did not start ({e})"));
            Err(io::Error::other("cancelled: Windows' approval was declined"))
        }
        Ok(1223) => Err(io::Error::other("cancelled: Windows' approval was declined")),
        Ok(c) => Ok(c as i32),
    }
}

/// Step 1: download WSL, then in one elevated run turn on Virtual Machine
/// Platform and install WSL. Exit 3010 from either means a restart.
fn install_wsl() -> io::Result<()> {
    update(|s| s.tasks = tasks(&[tr("Download WSL"), tr("Administrator approval"), tr("Turn on Virtual Machine Platform"), tr("Install WSL")]));
    // WSL_MSI is this build's architecture's; on another PC it would not install.
    if let Some(e) = crate::win::arch_mismatch() {
        return Err(io::Error::other(e));
    }
    let msi = download(&WSL_MSI, 0)?;
    update(|s| s.progress = Some(json!({"pct": null, "done": null, "total": null, "rate": null, "eta": null, "label": tr("Waiting for Windows' approval")})));
    task(1, "active", &tr("Windows is asking"));
    // The downloaded MSI lives in a user-writable folder, so a process at
    // the user's own integrity could swap it between its SHA-256 check above
    // and the elevated install. kiri-admin.ps1 -Wsl re-verifies it, as admin,
    // on a copy the user cannot touch, and requires it to be Microsoft-signed,
    // before running it; its exit codes are read below.
    let msi = msi.to_string_lossy();
    let code = elevated(&["-Wsl", "-Msi", &msi, "-Sha256", WSL_MSI.sha256])?;
    task(1, "done", &tr("approved"));
    match code {
        22 => return Err(io::Error::other("the downloaded WSL installer changed on disk; try again")),
        23 => return Err(io::Error::other("the WSL installer is not validly signed by Microsoft")),
        20 => {
            task(2, "error", "");
            return Err(io::Error::other("Windows could not turn on Virtual Machine Platform (is virtualization on in the BIOS?)"));
        }
        21 => {
            task(2, "done", "");
            task(3, "error", "");
            return Err(io::Error::other("the WSL installer failed"));
        }
        _ => {}
    }
    task(2, "done", "");
    task(3, "done", "");
    if code == 3010 || !wsl_installed() {
        let mut s = saved();
        s.restart_after = Some(now_secs());
        save(&s);
        // After the restart, Kiri opens once by itself and carries on.
        if let Ok(exe) = std::env::current_exe() {
            let registered = quiet("reg.exe")
                .args(["add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce", "/v", "KiriSetup", "/t", "REG_SZ", "/d", &format!("\"{}\"", exe.display()), "/f"])
                .status()
                .is_ok_and(|s| s.success());
                if !registered {
                    return Err(io::Error::other("Windows would not register Kiri to carry on after the restart"));
                }
        }
        update(|s| {
            s.step = "restart";
            s.progress = None;
        });
    } else {
        update(|s| {
            s.step = "choose";
            s.progress = None;
        });
    }
    Ok(())
}

/// Step 2: Kiri Linux from the bundle, or Ubuntu (already here, or downloaded).
fn install_linux(kind: &str) -> io::Result<()> {
    // The engine and Kiri Linux in the bundle are this build's architecture.
    if let Some(e) = crate::win::arch_mismatch() {
        return Err(io::Error::other(e));
    }
    let base = wsl_root();
    std::fs::create_dir_all(&base)?;
    log_line(&format!("WSL disk folder: {}", base.display()));
    let distro = if kind == "kiri" {
        update(|s| s.tasks = tasks(&[tr("Unpack Kiri Linux"), tr("Add it to WSL"), tr("Start it")]));
        task(0, "active", "");
        let tar = kiri_linux_tar()?;
        let from_local = tar == local_kiri_path();
        task(0, "done", &format!("{} MB{}", std::fs::metadata(&tar)?.len().div_ceil(1_000_000), if from_local { " · local" } else { "" }));
        task(1, "active", "");
        if !distros().iter().any(|d| d == KIRI_DISTRO) {
            log_line(&format!(
                "wsl --import {KIRI_DISTRO} {} {} --version 2{}",
                base.join(KIRI_DISTRO).display(),
                if from_local { "downloads/kiri-linux.tar.gz" } else { "kiri-linux.tar.gz" },
                if from_local { " (local file)" } else { "" }
            ));
            wsl_ok(quiet("wsl.exe").args(["--import", KIRI_DISTRO]).arg(base.join(KIRI_DISTRO)).arg(&tar).args(["--version", "2"]))?;
        }
        task(1, "done", "");
        task(2, "active", "");
        wsl_ok(quiet("wsl.exe").args(["-d", KIRI_DISTRO, "-u", "root", "--", "/usr/local/bin/kiri-start"]))?;
        // Hub mirrors before the engine test (mainland China often cannot
        // reach docker.io). Best-effort: a failure is logged in engine().
        let _ = seed_hub_mirror(KIRI_DISTRO);
        task(2, "done", "");
        KIRI_DISTRO.to_owned()
    } else {
        let existing = existing_ubuntu();
        let distro = match existing {
            Some(d) => {
                update(|s| s.tasks = tasks(&[tr("Use the Ubuntu already here"), tr("Install Kiri's engine in it"), tr("Start it")]));
                task(0, "done", &d);
                d
            }
            None => {
                update(|s| s.tasks = tasks(&[tr("Download Ubuntu"), tr("Unpack it into WSL"), tr("Install Kiri's engine in it"), tr("Start it")]));
                let file = download(&UBUNTU, 0)?;
                update(|s| s.progress = None);
                task(1, "active", "≈ 1.6 GB");
                // Prefer --import into the chosen disk folder so the VHDX
                // lands off C: when the person picked another drive. The
                // Microsoft --install path picks its own BasePath.
                let dest = base.join(UBUNTU_DISTRO);
                let imported = quiet("wsl.exe").args(["--import", UBUNTU_DISTRO]).arg(&dest).arg(&file).args(["--version", "2"]).status().is_ok_and(|s| s.success());
                if !imported {
                    // Fallback: Store-style install (location chosen by WSL).
                    wsl_ok(quiet("wsl.exe").args(["--install", "--from-file"]).arg(&file).args(["--name", UBUNTU_DISTRO, "--no-launch"]))?;
                } else {
                    log_line(&format!("wsl --import {UBUNTU_DISTRO} {} …", dest.display()));
                }
                task(1, "done", "");
                update(|s| {
                    s.tasks.remove(0);
                });
                UBUNTU_DISTRO.to_owned()
            }
        };
        task(1, "active", "");
        // The engine binaries install.sh copies are checked too.
        verified("kiri")?;
        verified("kiri-init")?;
        if bundle().join("kiri-forge").is_file() {
            verified("kiri-forge")?;
        }
        let install = to_wsl(&distro, &verified("install.sh")?)?;
        wsl_ok(quiet("wsl.exe").args(["-d", &distro, "-u", "root", "--", "sh", &install]))?;
        let _ = seed_hub_mirror(&distro);
        task(1, "done", "");
        task(2, "done", "");
        distro
    };
    let mut s = saved();
    s.linux = Some(kind.to_owned());
    s.distro = Some(distro.clone());
    if s.wsl_root.is_none() {
        s.wsl_root = Some(base.to_string_lossy().into_owned());
    }
    save(&s);
    crate::serve::set_distro(&distro);
    update(|st| st.linux = Some(kind.to_owned()));
    engine()
}

/// A Windows path as `distro` sees it. Killed after WSL_LIMIT, as the
/// other calls into WSL to start or restart the engine.
pub(crate) fn to_wsl(distro: &str, path: &Path) -> io::Result<String> {
    let out = crate::update::output_within(quiet("wsl.exe").args(["-d", distro, "--", "wslpath", "-a"]).arg(path.to_string_lossy().replace('\\', "/")), crate::update::WSL_LIMIT)?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn wsl_ok(cmd: &mut Command) -> io::Result<()> {
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = wsl_text(&out.stdout) + &wsl_text(&out.stderr);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("WSL failed");
    // WSL --import with VMP / hypervisor features off often says this; map
    // to the same wording install_wsl uses so setup.html can translate it.
    let line = if line.contains("required features are not installed")
        || line.contains("未安装所需的特性")
        || line.contains("未安裝所需的功能")
    {
        "Windows could not turn on Virtual Machine Platform (is virtualization on in the BIOS?)"
    } else {
        line
    };
    Err(io::Error::other(line.to_owned()))
}

fn docker() -> PathBuf {
    let ours = dir().join("bin").join("docker.exe");
    if ours.is_file() { ours } else { bundle().join("bin").join("docker.exe") }
}

/// Same Hub mirrors as crates/kiri daemon defaults (mainland China).
const HUB_MIRRORS: &[&str] = &[
    "https://docker.m.daocloud.io",
    "https://docker.1ms.run",
    "https://docker.xuanyuan.me",
];

fn hub_mirror_daemon_json() -> String {
    format!(
        "{{\n  \"registry-mirrors\": [{}],\n  \"max-concurrent-downloads\": 4,\n  \"max-concurrent-uploads\": 5\n}}\n",
        HUB_MIRRORS.iter().map(|u| format!("\"{u}\"")).collect::<Vec<_>>().join(", ")
    )
}

/// Writes `daemon.json` with the three default Hub mirrors when the file is
/// absent. Does not restart the daemon. Returns whether a new file was written.
pub(crate) fn ensure_hub_mirror_file(distro: &str) -> io::Result<bool> {
    let seed_dir = dir().join("downloads");
    std::fs::create_dir_all(&seed_dir)?;
    let seed = seed_dir.join("daemon.json.seed");
    std::fs::write(&seed, hub_mirror_daemon_json())?;
    let wsl_seed = to_wsl(distro, &seed)?;
    // One line, no CR from the Rust source file. Echo "seeded" only when we create it.
    let script = format!(
        "d=/var/lib/kiri-daemon/.kiri; mkdir -p \"$d\"; if [ -f \"$d/daemon.json\" ]; then exit 0; fi; cp \"{wsl_seed}\" \"$d/daemon.json\" && echo seeded"
    );
    let out = quiet("wsl.exe").args(["-d", distro, "-u", "root", "--", "sh", "-c", &script]).output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("WSL failed").to_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).contains("seeded"))
}

/// Default Hub mirrors as JSON for `POST /kiri/daemon` after a seed.
pub(crate) fn hub_mirror_settings() -> serde_json::Value {
    serde_json::json!({
        "registry-mirrors": HUB_MIRRORS,
        "max-concurrent-downloads": 4,
        "max-concurrent-uploads": 5,
    })
}

/// Writes `daemon.json` with Hub mirrors when absent. Copies a file from
/// Windows into the distro (avoids CRLF / quoting breakage of `sh -c`
/// multi-line scripts on Alpine). Restarts the daemon so it reloads the file.
fn seed_hub_mirror(distro: &str) -> io::Result<()> {
    let _ = ensure_hub_mirror_file(distro)?;
    let _ = quiet("wsl.exe")
        .args(["-d", distro, "-u", "root", "--", "sh", "-c", "pkill -f '/usr/local/bin/kiri daemon' 2>/dev/null; true"])
        .status();
    wsl_ok(quiet("wsl.exe").args(["-d", distro, "-u", "root", "--", "/usr/local/bin/kiri-start"]))?;
    Ok(())
}

fn docker_on_kiri(args: &[&str]) -> io::Result<std::process::Output> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    if !dir().join("bin").join("docker.exe").is_file() {
        verified("bin/docker.exe")?;
    }
    let pipe = crate::client::pipe();
    let host = format!("npipe://{}", pipe.replace('\\', "/"));
    let mut cmd = quiet(&docker().to_string_lossy());
    cmd.args(["--host", &host]);
    cmd.args(args);
    // Poll so Cancel / Skip for now can kill a hung Hub pull.
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    loop {
        if CANCEL.load(Ordering::SeqCst) || SKIP_TEST.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("cancelled"));
        }
        // SAFETY: child's process handle is valid while `child` lives.
        let waited = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(child.as_raw_handle() as _, 200) };
        if waited == WAIT_OBJECT_0 {
            return child.wait_with_output();
        }
        if waited != WAIT_TIMEOUT {
            return Err(io::Error::last_os_error());
        }
    }
}

fn skip_test_now() -> io::Result<()> {
    SKIP_TEST.store(false, Ordering::SeqCst);
    CANCEL.store(false, Ordering::SeqCst);
    update(|s| {
        s.error = None;
        if let Some(t) = s.tasks.get_mut(2) {
            t.state = "done";
            t.detail = "skipped".into();
        }
    });
    log_line("test container skipped");
    tools()
}

fn docker_or_skip(args: &[&str]) -> io::Result<std::process::Output> {
    match docker_on_kiri(args) {
        Ok(o) => {
            if SKIP_TEST.load(Ordering::SeqCst) {
                return Err(io::Error::other("skipped"));
            }
            Ok(o)
        }
        Err(e) => {
            if SKIP_TEST.load(Ordering::SeqCst) {
                Err(io::Error::other("skipped"))
            } else {
                Err(e)
            }
        }
    }
}

fn test_hello_ok(out: &std::process::Output) -> bool {
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    out.status.success() && text.contains("hello")
}

fn log_docker_tail(out: &std::process::Output) {
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    for l in text.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev() {
        log_line(l);
    }
}

/// Pull alpine via an explicit mirror host (not registry-mirrors), then tag
/// it as `alpine:latest`. Works even when the engine in WSL is old and does
/// not honour daemon.json mirrors for `docker pull alpine`.
fn pull_alpine_via_mirrors() -> io::Result<bool> {
    for base in HUB_MIRRORS {
        if SKIP_TEST.load(Ordering::SeqCst) {
            return Err(io::Error::other("skipped"));
        }
        let host = base.trim_end_matches('/').trim_start_matches("https://").trim_start_matches("http://");
        let ref_img = format!("{host}/library/alpine:latest");
        task(2, "active", &format!("mirror {host}"));
        log_line(&format!("$ docker pull {ref_img}"));
        let pull = match docker_or_skip(&["pull", &ref_img]) {
            Ok(o) => o,
            Err(e) if e.to_string().contains("skipped") => return Err(e),
            Err(e) => {
                log_line(&format!("pull failed: {e}"));
                continue;
            }
        };
        log_docker_tail(&pull);
        if !pull.status.success() {
            continue;
        }
        let _ = docker_on_kiri(&["tag", &ref_img, "alpine:latest"]);
        log_line("$ docker run --rm alpine echo hello");
        match docker_or_skip(&["run", "--rm", "alpine", "echo", "hello"]) {
            Ok(run) => {
                log_docker_tail(&run);
                if test_hello_ok(&run) {
                    return Ok(true);
                }
            }
            Err(e) if e.to_string().contains("skipped") => return Err(e),
            Err(e) => log_line(&format!("run failed: {e}")),
        }
    }
    Ok(false)
}

/// Step 3: the engine answers through the pipe and runs a container.
fn engine() -> io::Result<()> {
    update(|s| {
        s.step = "engine";
        s.progress = None;
        s.tasks = tasks(&[tr("Start the engine"), tr("Connect Windows to it"), tr("Run a test container")]);
    });
    task(0, "active", "");
    let distro = saved().distro.unwrap_or_else(|| KIRI_DISTRO.to_owned());
    // Retry after a failed pull often finds the daemon gone; start it again.
    let _ = quiet("wsl.exe").args(["-d", &distro, "-u", "root", "--", "/usr/local/bin/kiri-start"]).status();
    match seed_hub_mirror(&distro) {
        Ok(()) => log_line("registry mirrors: daemon.json ready"),
        Err(e) => log_line(&format!("registry mirrors not seeded: {e}")),
    }
    let t0 = Instant::now();
    // Started here, not only waited for: setup resumed after Kiri or
    // Windows restarted finds Kiri's Linux there but its engine not running,
    // and nothing else starts it while the window is on setup.
    if !crate::client::alive()
        && let Err(e) = crate::engine::ensure_daemon()
    {
        crate::serve::log(&format!("setup engine: {e}; still waiting for it"));
    }
    while !crate::client::alive() {
        if SKIP_TEST.load(Ordering::SeqCst) {
            return skip_test_now();
        }
        if CANCEL.load(Ordering::SeqCst) {
            return Err(io::Error::other("cancelled"));
        }
        if t0.elapsed() > Duration::from_secs(60) {
            return Err(io::Error::other("Kiri's engine did not answer within a minute"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    task(0, "done", &trf("answered in {ms} ms", &[("ms", &t0.elapsed().as_millis())]));
    let pipe = crate::client::pipe();
    task(1, "done", &pipe);
    // Windows' proxy before the first pull, through the relay when it is on
    // Windows' loopback: the minute's refresh may not have come yet.
    crate::engine::send_windows_proxy();
    if SKIP_TEST.load(Ordering::SeqCst) {
        return skip_test_now();
    }
    // 1) Local image (docker load / earlier pull).
    task(2, "active", "local alpine");
    log_line("$ docker run --rm --pull=never alpine echo hello");
    let local = match docker_or_skip(&["run", "--rm", "--pull=never", "alpine", "echo", "hello"]) {
        Ok(o) => o,
        Err(e) if e.to_string().contains("skipped") => return skip_test_now(),
        Err(e) => return Err(e),
    };
    log_docker_tail(&local);
    if test_hello_ok(&local) {
        task(2, "done", "hello (local)");
        return tools();
    }
    if SKIP_TEST.load(Ordering::SeqCst) {
        return skip_test_now();
    }
    // 2) Plain `alpine` (uses daemon.json mirrors when the engine supports them).
    task(2, "active", &tr("pulling alpine"));
    log_line("$ docker run --rm alpine echo hello");
    let out = match docker_or_skip(&["run", "--rm", "alpine", "echo", "hello"]) {
        Ok(o) => o,
        Err(e) if e.to_string().contains("skipped") => return skip_test_now(),
        Err(e) => return Err(e),
    };
    log_docker_tail(&out);
    if test_hello_ok(&out) {
        task(2, "done", "hello");
        return tools();
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty()).take(20) {
        crate::serve::log(&format!("setup engine: docker: {l}"));
    }
    if SKIP_TEST.load(Ordering::SeqCst) {
        return skip_test_now();
    }
    // 3) Explicit China mirrors as image refs — reliable when Hub is blocked
    // and older engines ignore registry-mirrors.
    match pull_alpine_via_mirrors() {
        Ok(true) => {
            task(2, "done", "hello (mirror)");
            return tools();
        }
        Err(e) if e.to_string().contains("skipped") => return skip_test_now(),
        Ok(false) | Err(_) => {}
    }
    Err(io::Error::other(format!(
        "{} (import alpine with docker load, or Skip for now)",
        test_failure(&text)
    )))
}

/// Why `docker run alpine` failed, from what docker printed: the engine's
/// own words, and whether it was the pull.
fn test_failure(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let said = lines
        .iter()
        .find_map(|l| l.split_once("Error response from daemon:").map(|(_, r)| r))
        .or_else(|| lines.iter().find_map(|l| l.strip_prefix("docker: ")))
        .or_else(|| lines.iter().rev().find(|l| !l.starts_with("See '") && !l.starts_with("Run '")).copied())
        .map(|r| r.trim().trim_end_matches('.').to_owned());
    let pulling = text.contains("Unable to find image") && !text.contains("Status: Downloaded");
    match (said, pulling) {
        (Some(why), true) => trf("couldn't pull alpine: {why}", &[("why", &why)]),
        (Some(why), false) => trf("the test container did not run: {why}", &[("why", &why)]),
        (None, _) => tr("the test container did not run"),
    }
}

/// Step 4: the Docker tools (setup-tools.ps1), task by task.
fn tools() -> io::Result<()> {
    update(|s| {
        s.step = "tools";
        s.progress = None;
        s.tasks = tasks(&["docker 29.9.2".to_owned(), "Compose v5.8.0".to_owned(), "buildx v0.38.1".to_owned(), tr("docker build on Kiri"), tr("Make Kiri the default")]);
    });
    task(0, "active", "");
    for f in ["bin/docker.exe", "bin/kiri.exe", "bin/cli-plugins/docker-compose.exe", "bin/cli-plugins/docker-buildx.exe"] {
        verified(f)?;
    }
    let make_default = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|s| s.make_default);
    let before_ctx = crate::dockerctx::docker_dir().and_then(|d| {
        let cfg: Value = crate::dockerctx::read_json(&d.join("config.json")).ok()?;
        cfg["currentContext"].as_str().map(str::to_owned)
    });
    // setup-tools.ps1 (contrib/windows), checked like the bundle's other
    // files and run from its file with its parameters as arguments. Not a
    // copy in this binary run through [scriptblock]::Create from Base64:
    // that is the textbook dropper, and Defender's heuristics flagged
    // kiri-win.exe 0.1.7 for it (Trojan:Win32/Bearfoos.A!ml).
    let script = verified("setup-tools.ps1")?;
    let mut cmd = quiet("powershell.exe");
    cmd.args(crate::win::PS_FILE).arg(&script).arg("-Bundle").arg(bundle());
    if make_default {
        cmd.arg("-Default");
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("no output"))?;
    // stderr is drained as it comes: docker writes progress there, and a
    // full pipe would stall the script. It is only a fallback for the error.
    let stderr = child.stderr.take().and_then(|mut e| {
        crate::win::spawn_thread("kiri-setup-stderr", move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            s
        })
        .ok()
    });
    // The script reports its own failure as "ERROR <why>" on stdout, so
    // the message is the real one, not whatever docker said on stderr first.
    let mut error = None;
    for line in io::BufRead::lines(io::BufReader::new(stdout)).map_while(Result::ok) {
        let line = line.trim();
        if let Some(n) = line.strip_prefix("TASK ").and_then(|n| n.parse::<usize>().ok()) {
            let detail = if n == 4 && !make_default { tr("skipped") } else { String::new() };
            task(n, "done", &detail);
            task(n + 1, "active", "");
        } else if let Some(why) = line.strip_prefix("ERROR ") {
            error = Some(why.trim().to_owned());
        }
    }
    let status = child.wait()?;
    let err = stderr.and_then(|t| t.join().ok()).unwrap_or_default();
    if !status.success() {
        let why = error
            .filter(|e| !e.is_empty())
            .or_else(|| err.lines().rev().find(|l| !l.trim().is_empty() && !l.contains("Successfully")).map(|l| l.trim().to_owned()))
            .unwrap_or_else(|| "installing the Docker tools failed".to_owned());
        return Err(io::Error::other(why));
    }
    // The user may have toggled "Make Kiri the default for docker" while
    // setup-tools.ps1 ran, after `make_default` above was already read (#369).
    let want_default = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|s| s.make_default);
    if want_default {
        crate::engine::use_kiri_context()?;
        if !make_default {
            task(4, "done", "");
        }
    } else if make_default
        && let Some(dir) = crate::dockerctx::docker_dir()
    {
        let _ = crate::dockerctx::set_current(&dir.join("config.json"), before_ctx.as_deref().unwrap_or("default"));
        task(4, "done", &tr("skipped"));
    }
    let bin_dir = dir().join("bin");
    let _ = crate::dockerctx::ensure_windows_forge_exe(&bin_dir, &bin_dir.join("kiri.exe"));
    // From here on Kiri runs from %LOCALAPPDATA%\Kiri, not the download folder.
    if let Ok(exe) = std::env::current_exe() {
        let installed = dir().join("kiri-win.exe");
        if exe != installed {
            std::fs::copy(&exe, &installed).map_err(|e| io::Error::other(format!("could not install kiri-win.exe to {}: {e}", installed.display())))?;
        }
    }
    update(|s| {
        s.step = "ready";
        s.progress = None;
    });
    Ok(())
}

/// Ready → Open Kiri: remember setup is done, start at sign-in if asked.
fn finish() {
    let autostart = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_none_or(|s| s.autostart);
    crate::engine::heal_docker_config(&crate::client::pipe());
    // Apply "Make Kiri the default for docker" on finish too (e.g. if checked after tools finished).
    if STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|s| s.make_default)
        && let Err(e) = crate::engine::use_kiri_context()
    {
        crate::serve::log(&format!("docker context: could not make kiri default ({e})"));
    }
    // Which builder docker build uses: asked with another engine here, Kiri's without.
    let asked = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().filter(|s| s.other_docker).map(|s| s.build_kiri);
    let built = match asked {
        Some(kiri) => crate::buildwith::choose(if kiri { crate::buildwith::With::Kiri } else { crate::buildwith::With::Docker }),
        None => crate::buildwith::apply(),
    };
    if let Err(e) = built {
        crate::serve::log(&format!("docker build: could not set which builder it uses ({e})"));
    }
    let mut s = saved();
    s.done = true;
    s.restart_after = None;
    s.last_error = None;
    save(&s);
    crate::serve::set_setup_pending(false);
    let exe = dir().join("kiri-win.exe");
    if autostart {
        if exe.is_file() {
            let _ = set_start_at_login_named(RUN_VALUE, true, &exe);
        } else {
            crate::serve::log("not set to start at sign-in: kiri-win.exe is not installed");
        }
    } else {
        let _ = set_start_at_login_named(RUN_VALUE, false, &exe);
    }
    let _ = quiet("reg.exe").args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce", "/v", "KiriSetup", "/f"]).status();
    Handle.run(|ui| ui.navigate_main());
}

pub const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "Kiri";

pub fn run_reg_value(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

pub fn run_reg_args(value_name: &str, on: bool, exe: &Path) -> Vec<String> {
    if on {
        vec![
            "add".into(),
            RUN_KEY.into(),
            "/v".into(),
            value_name.into(),
            "/t".into(),
            "REG_SZ".into(),
            "/d".into(),
            run_reg_value(exe),
            "/f".into(),
        ]
    } else {
        vec!["delete".into(), RUN_KEY.into(), "/v".into(), value_name.into(), "/f".into()]
    }
}

#[cfg(test)]
pub fn parse_run_reg_query(status_ok: bool, stdout: &str, value_name: &str) -> bool {
    status_ok
        && stdout.lines().any(|l| {
            let mut parts = l.split_whitespace();
            parts.next().is_some_and(|n| n.eq_ignore_ascii_case(value_name))
                && parts.next().is_some_and(|t| t.eq_ignore_ascii_case("REG_SZ"))
        })
}

pub fn start_at_login_named(value_name: &str) -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0".encode_utf16().collect();
    let val: Vec<u16> = value_name.encode_utf16().chain([0]).collect();
    let mut size: u32 = 0;
    // SAFETY: valid NUL-terminated UTF-16 registry subkey and value name; null pvData queries existence and type.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, subkey.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) == 0 }
}

pub fn start_at_login() -> bool {
    start_at_login_named(RUN_VALUE)
}

pub fn set_start_at_login_named(value_name: &str, on: bool, exe: &Path) -> io::Result<()> {
    if !on && !start_at_login_named(value_name) {
        return Ok(());
    }
    let args = run_reg_args(value_name, on, exe);
    let out = quiet("reg.exe").args(&args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_owned()))
    }
}

pub fn set_start_at_login(on: bool) -> io::Result<()> {
    let installed = dir().join("kiri-win.exe");
    let exe = if installed.is_file() { installed } else { std::env::current_exe()? };
    set_start_at_login_named(RUN_VALUE, on, &exe)
}

fn copy_to_clipboard(text: &str) {
    if let Ok(mut c) = quiet("clip.exe").stdin(Stdio::piped()).spawn() {
        if let Some(mut i) = c.stdin.take() {
            let _ = io::Write::write_all(&mut i, text.as_bytes());
        }
        let _ = c.wait();
    }
}

/// Whether a page message is setup's.
pub fn handles(msg: &str) -> bool {
    serde_json::from_str::<Value>(msg).ok().and_then(|v| v["cmd"].as_str().map(|c| c.starts_with("setup-") || c == "copy" || c == "open")).unwrap_or(false)
}

fn setup_open_url(url: &str) -> bool {
    url == "https://learn.microsoft.com/windows/wsl/about" || url == WSL_MSI.url || url == UBUNTU.url || url == WSL_ALT_URL
}

pub fn on_message(msg: &str) {
    let Ok(v) = serde_json::from_str::<Value>(msg) else { return };
    match v["cmd"].as_str().unwrap_or("") {
        // This arrives on the window's thread. Working out the step asks
        // wsl.exe twice and pings the engine through the pipe, which on a
        // cold WSL can take long (and the ping has no deadline): off the
        // window's thread, so it keeps drawing and answering.
        "setup-ready" => {
            crate::win::spawn_logged("kiri-setup-ready", || {
                let s = saved();
                let step = current_step(&s);
                let mut fresh = fresh_state(step, &s);
                if let Some(e) = &s.last_error {
                    crate::serve::log(&format!("setup: carrying on at {step}; last time it stopped with: {e}"));
                    // A step that carries on by itself shows its own result;
                    // one waiting for a choice shows why setup stopped.
                    if matches!(step, "choose" | "welcome") {
                        fresh.error = Some(e.clone());
                    }
                }
                *STATE.lock().unwrap_or_else(PoisonError::into_inner) = Some(fresh);
                update(|_| {});
                // A restart finished WSL, or the engine is there already: carry on by itself.
                match step {
                    "engine" => run("engine", engine),
                    "tools" => run("tools", tools),
                    _ => {}
                }
            });
        }
        "setup-install-wsl" => run("wsl", install_wsl),
        "setup-restart" => {
            let _ = quiet("shutdown.exe").args(["/r", "/t", "5", "/c", "Kiri: finishing Windows Subsystem for Linux"]).status();
        }
        "setup-later" => Handle.run(crate::app::Ui::hide),
        "setup-browse-wsl-root" => {
            if BUSY.load(Ordering::SeqCst) {
                return;
            }
            std::thread::spawn(|| {
                let Some(path) = crate::app::pick_folder_blocking(&tr("Choose where the Linux disk should live")) else {
                    return;
                };
                set_wsl_root(&path);
                update(|s| {
                    s.wsl_root = path.to_string_lossy().into_owned();
                    s.error = None;
                });
            });
        }
        "setup-choose" => {
            let kind = if v["value"] == "ubuntu" { "ubuntu" } else { "kiri" };
            // Persist the disk folder shown on Choose before import runs.
            let root = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|s| s.wsl_root.clone()).filter(|p| !p.trim().is_empty());
            if let Some(root) = root {
                set_wsl_root(Path::new(&root));
            } else {
                set_wsl_root(&suggest_wsl_root());
            }
            update(|s| s.linux = Some(kind.to_owned()));
            run("linux", move || install_linux(kind));
        }
        "setup-switch" => {
            CANCEL.store(true, Ordering::SeqCst);
            crate::win::spawn_logged("kiri-setup-switch", || {
                while BUSY.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                update(|s| s.linux = Some("kiri".into()));
                run("linux", || install_linux("kiri"));
            });
        }
        "setup-cancel" => {
            SKIP_TEST.store(false, Ordering::SeqCst);
            CANCEL.store(true, Ordering::SeqCst);
        }
        "setup-retry" => {
            let step = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or("welcome", |s| s.step);
            let linux = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|s| s.linux.clone()).unwrap_or_else(|| "kiri".into());
            match step {
                "wsl" => run("wsl", install_wsl),
                "linux" => run("linux", move || install_linux(&linux)),
                "engine" => run("engine", engine),
                "tools" => run("tools", tools),
                _ => update(|s| s.error = None),
            }
        }
        // Engine alpine test: continue to Docker tools (error UI, or while a Hub
        // pull is still hanging — Skip for now must work before the pull fails).
        "setup-skip-test" => {
            let step = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or("", |s| s.step);
            if step != "engine" {
                return;
            }
            if BUSY.load(Ordering::SeqCst) {
                SKIP_TEST.store(true, Ordering::SeqCst);
                CANCEL.store(true, Ordering::SeqCst);
                return;
            }
            run("tools", || skip_test_now());
        }
        // Offline / flaky download: pick the pinned MSI or .wsl (SHA-256), or
        // a soft-checked kiri-linux.tar.gz; stage under downloads, then continue.
        "setup-use-local" => {
            if BUSY.load(Ordering::SeqCst) {
                return;
            }
            let (step, linux) = {
                let g = STATE.lock().unwrap_or_else(PoisonError::into_inner);
                let s = g.as_ref();
                (s.map_or("welcome", |s| s.step), s.and_then(|s| s.linux.clone()))
            };
            let which = match v["which"].as_str() {
                Some("ubuntu") => "ubuntu",
                Some("wsl") => "wsl",
                Some("kiri") => "kiri",
                _ if step == "linux" && linux.as_deref() == Some("ubuntu") => "ubuntu",
                _ if step == "linux" || step == "choose" => "kiri",
                _ => "wsl",
            };
            std::thread::spawn(move || {
                let staged = match which {
                    "ubuntu" => stage_local(&UBUNTU, "Choose the Ubuntu WSL image", "Ubuntu WSL (*.wsl)", "*.wsl"),
                    "kiri" => stage_local_kiri(),
                    _ => stage_local(&WSL_MSI, "Choose the WSL installer", "WSL installer (*.msi)", "*.msi"),
                };
                match staged {
                    Ok(false) => {}
                    Ok(true) if which == "ubuntu" => {
                        update(|s| s.linux = Some("ubuntu".into()));
                        run("linux", || install_linux("ubuntu"));
                    }
                    Ok(true) if which == "kiri" => {
                        update(|s| s.linux = Some("kiri".into()));
                        run("linux", || install_linux("kiri"));
                    }
                    Ok(true) => run("wsl", install_wsl),
                    Err(e) => {
                        crate::serve::log(&format!("setup use-local: {e}"));
                        update(|s| s.error = Some(e.to_string()));
                    }
                }
            });
        }
        "setup-default" => update(|s| s.make_default = v["value"] == true),
        "setup-autostart" => update(|s| s.autostart = v["value"] == true),
        "setup-build" => update(|s| s.build_kiri = v["value"] == "kiri"),
        "setup-open" => finish(),
        // SAFETY: ends this thread's message loop; run on the window's thread.
        "setup-quit" => Handle.run(|_| unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) }),
        "copy" => copy_to_clipboard(v["value"].as_str().unwrap_or("")),
        // Welcome / error links: only the pinned downloads and the WSL docs.
        "open" => {
            if let Some(url) = v["name"].as_str().filter(|u| setup_open_url(u)) {
                crate::app::open_url(url);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_failed_test_container_says_why() {
        let pull = "Unable to find image 'alpine:latest' locally\ndocker: Error response from daemon: the proxy http://127.0.0.1:7892 refused the connection or closed it: is it running? (network error: io: Connection refused (os error 111)).\nSee 'docker run --help'.\n";
        assert_eq!(super::test_failure(pull), "couldn't pull alpine: the proxy http://127.0.0.1:7892 refused the connection or closed it: is it running? (network error: io: Connection refused (os error 111))");
        let stream = "Unable to find image 'alpine:latest' locally\nlatest: Pulling from library/alpine\ndocker: network error: timeout: connect\n\nRun 'docker run --help' for more information\n";
        assert_eq!(super::test_failure(stream), "couldn't pull alpine: network error: timeout: connect");
        let run = "Unable to find image 'alpine:latest' locally\nlatest: Pulling from library/alpine\nStatus: Downloaded newer image for alpine:latest\ndocker: Error response from daemon: no space left on device.\n";
        assert_eq!(super::test_failure(run), "the test container did not run: no space left on device");
        assert_eq!(super::test_failure("something odd\n"), "the test container did not run: something odd");
        assert_eq!(super::test_failure(""), "the test container did not run");
    }

    #[test]
    fn looks_like_kiri_linux_tar_checks_gzip_and_size() {
        let dir = std::env::temp_dir().join(format!("kiri-setup-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.tar.gz");
        std::fs::write(&small, [0x1f, 0x8b, 0x08]).unwrap();
        assert!(super::looks_like_kiri_linux_tar(&small).is_err());
        let bad = dir.join("bad.tar.gz");
        std::fs::write(&bad, vec![0u8; 1_000_001]).unwrap();
        assert!(super::looks_like_kiri_linux_tar(&bad).is_err());
        let ok = dir.join("ok.tar.gz");
        let mut buf = vec![0u8; 1_000_001];
        buf[0] = 0x1f;
        buf[1] = 0x8b;
        std::fs::write(&ok, &buf).unwrap();
        assert!(super::looks_like_kiri_linux_tar(&ok).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wsl_text_reads_utf16_ascii_and_cjk_and_utf8() {
        // English UTF-16LE (high bytes 0) — the old sniff path.
        let en: Vec<u8> = "Error code: 0x80070005\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(super::wsl_text(&en).contains("Error code: 0x80070005"));
        // Chinese UTF-16LE — high bytes non-zero; old sniff fell through to UTF-8 lossy → mojibake.
        let zh: Vec<u8> = "由于虚拟磁盘系统的限制，无法完成请求的操作。\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(super::wsl_text(&zh).trim_end_matches('\0').trim(), "由于虚拟磁盘系统的限制，无法完成请求的操作。");
        // UTF-8 (WSL_UTF8=1).
        assert_eq!(super::wsl_text("导入失败".as_bytes()), "导入失败");
        // BOM UTF-16LE.
        let mut bom = vec![0xFF, 0xFE];
        bom.extend("WSL\0".encode_utf16().flat_map(u16::to_le_bytes));
        assert!(super::wsl_text(&bom).starts_with("WSL"));
    }

    #[test]
    fn start_at_login_registry_commands_and_query_parsing() {
        let exe = std::path::Path::new(r"C:\Users\me\AppData\Local\Kiri\kiri-win.exe");
        assert_eq!(super::run_reg_value(exe), r#""C:\Users\me\AppData\Local\Kiri\kiri-win.exe" --background"#);
        assert_eq!(
            super::run_reg_args("Kiri", true, exe),
            vec![
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "Kiri",
                "/t",
                "REG_SZ",
                "/d",
                r#""C:\Users\me\AppData\Local\Kiri\kiri-win.exe" --background"#,
                "/f",
            ]
        );
        assert_eq!(
            super::run_reg_args("Kiri", false, exe),
            vec!["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "Kiri", "/f"]
        );
        let out = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    Kiri    REG_SZ    \"C:\\Users\\me\\AppData\\Local\\Kiri\\kiri-win.exe\" --background\r\n\r\n";
        assert!(super::parse_run_reg_query(true, out, "Kiri"));
        assert!(!super::parse_run_reg_query(false, out, "Kiri"));
        assert!(!super::parse_run_reg_query(true, "", "Kiri"));

        let test_val = format!("KiriTest368_{}", std::process::id());
        let _ = super::set_start_at_login_named(&test_val, false, exe);
        assert!(!super::start_at_login_named(&test_val));
        super::set_start_at_login_named(&test_val, true, exe).unwrap();
        assert!(super::start_at_login_named(&test_val));
        super::set_start_at_login_named(&test_val, false, exe).unwrap();
        assert!(!super::start_at_login_named(&test_val));
    }

    #[test]
    fn clean_distro_name_strips_utf16_nuls_and_heals_setup_json() {
        assert_eq!(super::clean_distro_name("k\0i\0r\0i\0"), Some("kiri".to_owned()));
        assert_eq!(super::clean_distro_name("\u{feff}U\0b\0u\0n\0t\0u\0-24.04\r\0\n\0"), Some("Ubuntu-24.04".to_owned()));
        assert_eq!(super::clean_distro_name("  Ubuntu  "), Some("Ubuntu".to_owned()));
        assert_eq!(super::clean_distro_name("\0\0  \r\n\0"), None);
        assert_eq!(super::clean_distro_name(""), None);

        let tmp = std::env::temp_dir().join(format!("kiri-setup-nul-{}.json", std::process::id()));
        std::fs::write(&tmp, br#"{"done":true,"linux":"kiri","distro":"k\u0000i\u0000r\u0000i\u0000\r\u0000\n\u0000"}"#).unwrap();
        let loaded = super::saved_from(&tmp);
        assert_eq!(loaded.distro.as_deref(), Some("kiri"));
        assert!(!super::needs_setup(loaded.done, loaded.distro.as_deref(), || Some(vec!["kiri".to_owned()])));

        super::save_to(&tmp, &loaded);
        let disk = std::fs::read_to_string(&tmp).unwrap();
        assert!(!disk.contains("\\u0000") && !disk.contains('\0'), "{disk}");
        assert!(disk.contains(r#""distro": "kiri""#), "{disk}");

        std::fs::write(&tmp, br#"{"done":true,"distro":"\u0000 \u0000"}"#).unwrap();
        let empty = super::saved_from(&tmp);
        assert_eq!(empty.distro, None);
        let _ = std::fs::remove_file(&tmp);
    }
}
