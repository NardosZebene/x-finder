//! Pictures of HTML pages, made by Microsoft Edge running headless (it ships
//! with Windows, so nothing extra is needed). Kept in a cache keyed by the
//! file's path, size and date, so each page is drawn once.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One Edge at a time; a newer request makes waiting older ones give up.
static RUNNING: Mutex<()> = Mutex::new(());
static LATEST: Mutex<Option<PathBuf>> = Mutex::new(None);

const MAX_CACHED: usize = 300;

fn edge() -> Option<PathBuf> {
    ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|b| PathBuf::from(b).join(r"Microsoft\Edge\Application\msedge.exe"))
        .find(|p| p.is_file())
}

/// True when Edge is installed (the "Page (Edge)" preview can work).
pub fn available() -> bool {
    edge().is_some()
}

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("X Finder").join("webshots")
}

fn cache_file(path: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().to_lowercase().hash(&mut h);
    meta.len().hash(&mut h);
    meta.modified().ok()?.hash(&mut h);
    Some(cache_dir().join(format!("{:016x}.png", h.finish())))
}

/// The cached picture of `path`, made now if needed (blocks 1–3 s the first
/// time; run it on a worker thread). `None` when Edge is missing, fails, or
/// a newer page was asked for meanwhile.
pub fn shot(path: &Path) -> Option<PathBuf> {
    let out = cache_file(path)?;
    if out.is_file() {
        return Some(out);
    }
    if let Ok(mut l) = LATEST.lock() {
        *l = Some(path.to_path_buf());
    }
    let _turn = RUNNING.lock().ok()?;
    if LATEST.lock().ok()?.as_deref() != Some(path) {
        return None;
    }
    if out.is_file() {
        return Some(out);
    }
    let exe = edge()?;
    let dir = cache_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = out.with_extension("part.png");
    let _ = std::fs::remove_file(&tmp);
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "--headless=new",
        "--disable-gpu",
        "--hide-scrollbars",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-sync",
        "--mute-audio",
        "--window-size=1280,900",
        "--virtual-time-budget=3000",
    ])
    .arg(format!("--user-data-dir={}", dir.join("edge-profile").display()))
    .arg(format!("--screenshot={}", tmp.display()))
    .arg(path)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => break,
        }
    }
    if std::fs::metadata(&tmp).map(|m| m.len() > 0).unwrap_or(false) && std::fs::rename(&tmp, &out).is_ok() {
        prune(&dir);
        return Some(out);
    }
    let _ = std::fs::remove_file(&tmp);
    None
}

/// Keeps the cache to the newest MAX_CACHED pictures.
fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= MAX_CACHED {
        return;
    }
    files.sort();
    for (_, p) in &files[..files.len() - MAX_CACHED] {
        let _ = std::fs::remove_file(p);
    }
}
