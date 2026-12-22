//! "Last watched": the newest video or audio file played anywhere inside a
//! folder, read from what the players remember (VLC, PotPlayer) and from
//! files opened in X Finder.
//!
//! The players' memories are awkward: VLC keeps a list with one date for
//! the whole list, PotPlayer only writes when it closes, and where it writes
//! depends on how it was installed. So X Finder keeps its own log
//! ([`Log`]): every time it notices a player's memory change, the files it
//! names are stamped with that time. "Newest" then means newest in the log.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A file last played inside a folder.
#[derive(Clone, Debug)]
pub struct Watched {
    /// Path below the folder: ["Courses", "Video Editing", "03 Cuts.mp4"].
    pub rel: Vec<String>,
    /// Where it stopped, in seconds (when the player says).
    pub stopped_at: Option<u64>,
    pub when: SystemTime,
}

/// X Finder's own log: lower-cased path → (real path, unix seconds, stop
/// position in seconds). Saved with the settings.
pub type Log = BTreeMap<String, (String, u64, Option<u64>)>;

const LOG_MAX: usize = 600;

/// The file's path below `dir`, if it is inside it (any depth).
pub fn below(file: &Path, dir: &Path) -> Option<Vec<String>> {
    let f = file.to_string_lossy().replace('/', "\\");
    let d = dir.to_string_lossy();
    let d = d.trim_end_matches('\\');
    let head = f.get(..d.len())?;
    if !head.eq_ignore_ascii_case(d) {
        return None;
    }
    let rest = f[d.len()..].strip_prefix('\\')?;
    let rel: Vec<String> = rest.split('\\').filter(|s| !s.is_empty()).map(String::from).collect();
    (!rel.is_empty()).then_some(rel)
}

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut v = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(x) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            v.push(x);
            i += 3;
        } else {
            v.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&v).into_owned()
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

/// Text of a file in UTF-8, UTF-16 (PotPlayer's .ini) or the local code page.
fn read_text(p: &Path) -> Option<String> {
    let b = std::fs::read(p).ok()?;
    if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
        let w: Vec<u16> = b[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return Some(String::from_utf16_lossy(&w));
    }
    Some(String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_string())
}

/// One thing a player remembers: a file, its stop position, and how recent
/// it is within that source (0 = newest).
#[derive(Clone, Debug)]
struct Seen {
    path: PathBuf,
    stopped_at: Option<u64>,
    rank: usize,
}

/// A player's memory file and what it names.
struct Source {
    when: SystemTime,
    items: Vec<Seen>,
}

/// VLC: `[RecentsMRL]` in vlc-qt-interface.ini, newest first, with the
/// stop positions (ms) in `times`.
fn vlc() -> Option<Source> {
    let ini = env_dir("APPDATA")?.join("vlc").join("vlc-qt-interface.ini");
    let text = read_text(&ini)?;
    let when = modified(&ini)?;
    let section = text.split("[RecentsMRL]").nth(1)?;
    let value = |key: &str| {
        section
            .lines()
            .take_while(|l| !l.starts_with('['))
            .find_map(|l| l.trim().strip_prefix(key))
            .map(|v| v.trim().trim_matches('"').to_string())
    };
    let list = value("list=")?;
    let times = value("times=").unwrap_or_default();
    let times: Vec<i64> = times.split(',').map(|t| t.trim().parse().unwrap_or(-1)).collect();
    let items = list
        .split(", ")
        .enumerate()
        .filter_map(|(i, url)| {
            let path = url.trim().strip_prefix("file:///")?;
            let path = PathBuf::from(unpercent(path).replace('/', "\\"));
            let stopped_at = times.get(i).filter(|t| **t > 0).map(|t| *t as u64 / 1000);
            Some(Seen { path, stopped_at, rank: i })
        })
        .collect();
    Some(Source { when, items })
}

/// Every folder PotPlayer may keep its memory in: AppData (normal install)
/// or next to the program (portable install), 64- and 32-bit.
fn potplayer_dirs() -> Vec<PathBuf> {
    let names = ["PotPlayerMini64", "PotPlayerMini", "PotPlayer64", "PotPlayer"];
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(a) = env_dir("APPDATA") {
        v.extend(names.iter().map(|n| a.join(n)));
    }
    for pf in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(p) = env_dir(pf) {
            v.push(p.join("DAUM").join("PotPlayer"));
            v.push(p.join("PotPlayer"));
        }
    }
    v.sort();
    v.dedup();
    v.into_iter().filter(|p| p.is_dir()).collect()
}

/// Full paths of media files named anywhere in `text` ("D:\…\x.mkv").
fn media_paths(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        // A value may be "key=path", "1*file*path", "path*1234" …
        let mut rest = line;
        while let Some(i) = rest.find(":\\") {
            if i == 0 {
                rest = &rest[2..];
                continue;
            }
            let start = i - 1;
            let cand = &rest[start..];
            if !cand.as_bytes()[0].is_ascii_alphabetic() {
                rest = &rest[i + 2..];
                continue;
            }
            // Up to the end of the line or a '*' / '"' separator.
            let end = cand.find(['*', '"', '|', '\t']).unwrap_or(cand.len());
            let p = cand[..end].trim_end();
            if is_episode(p) {
                out.push(PathBuf::from(p));
            }
            rest = &cand[end..];
        }
    }
    out
}

/// PotPlayer: its playlists (.dpl, `playname` = playing at close, with
/// `playtime` in ms) and its settings file's remembered files.
fn potplayer() -> Vec<Source> {
    let mut out = Vec::new();
    for dir in potplayer_dirs() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("Playlist"))
            .map(|rd| rd.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        files.retain(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dpl")));
        for p in files {
            let (Some(text), Some(when)) = (read_text(&p), modified(&p)) else { continue };
            let field = |k: &str| text.lines().find_map(|l| l.trim_start_matches('\u{feff}').strip_prefix(k)).map(str::trim);
            let Some(name) = field("playname=") else { continue };
            let stopped_at = field("playtime=").and_then(|t| t.parse::<u64>().ok()).filter(|t| *t > 0).map(|t| t / 1000);
            out.push(Source { when, items: vec![Seen { path: PathBuf::from(name), stopped_at, rank: 0 }] });
        }
        // Remembered positions in the settings file (portable installs).
        for ini in ["PotPlayerMini64.ini", "PotPlayerMini.ini", "PotPlayer64.ini", "PotPlayer.ini"] {
            let p = dir.join(ini);
            let (Some(text), Some(when)) = (read_text(&p), modified(&p)) else { continue };
            let items = media_paths(&text)
                .into_iter()
                .enumerate()
                .map(|(rank, path)| Seen { path, stopped_at: None, rank: rank + 1 })
                .collect();
            out.push(Source { when, items });
        }
    }
    out.extend(potplayer_registry());
    out
}

/// PotPlayer installed normally keeps its settings in the registry; the
/// files it remembers are listed there.
#[cfg(windows)]
fn potplayer_registry() -> Option<Source> {
    use windows::Win32::System::Registry::*;
    use windows::core::{HSTRING, PWSTR};
    let mut items = Vec::new();
    for key in ["Software\\DAUM\\PotPlayerMini64\\RememberFiles", "Software\\DAUM\\PotPlayerMini\\RememberFiles"] {
        let mut hk = HKEY::default();
        // SAFETY: plain registry reads into local buffers; the key is closed below.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, KEY_READ, &mut hk).is_err() {
                continue;
            }
            for i in 0..2000u32 {
                let mut name = vec![0u16; 512];
                let mut nlen = name.len() as u32;
                let mut data = vec![0u8; 8192];
                let mut dlen = data.len() as u32;
                let mut kind = 0u32;
                let r = RegEnumValueW(
                    hk,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut nlen,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut dlen),
                );
                if r.is_err() {
                    break;
                }
                let name = String::from_utf16_lossy(&name[..nlen as usize]);
                let value = if kind == REG_SZ.0 || kind == REG_EXPAND_SZ.0 {
                    let w: Vec<u16> = data[..dlen as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    String::from_utf16_lossy(&w).trim_end_matches('\0').to_string()
                } else {
                    String::new()
                };
                for path in media_paths(&format!("{name}\n{value}")) {
                    items.push(Seen { path, stopped_at: None, rank: items.len() + 1 });
                }
            }
            let _ = RegCloseKey(hk);
        }
    }
    // No dates on registry values: a file showing up there for the first
    // time counts as played now (ranks start at 1, so known ones keep
    // their first date).
    (!items.is_empty()).then(|| Source { when: SystemTime::now(), items })
}

#[cfg(not(windows))]
fn potplayer_registry() -> Option<Source> {
    None
}

fn sources() -> Vec<Source> {
    let mut v: Vec<Source> = vlc().into_iter().collect();
    v.extend(potplayer());
    v
}

/// A cheap fingerprint of every player memory file (dates and sizes), to
/// notice a change without reading them.
pub fn stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(a) = env_dir("APPDATA") {
        files.push(a.join("vlc").join("vlc-qt-interface.ini"));
    }
    for dir in potplayer_dirs() {
        if let Ok(rd) = std::fs::read_dir(dir.join("Playlist")) {
            files.extend(rd.flatten().map(|e| e.path()));
        }
        for ini in ["PotPlayerMini64.ini", "PotPlayerMini.ini", "PotPlayer64.ini", "PotPlayer.ini"] {
            files.push(dir.join(ini));
        }
    }
    for f in files {
        if let Ok(m) = std::fs::metadata(&f) {
            f.hash(&mut h);
            m.len().hash(&mut h);
            m.modified().ok().hash(&mut h);
        }
    }
    h.finish()
}

/// Reads the players' memories into the log. A file the log doesn't have
/// yet (or whose stop position moved) is stamped with its source's date;
/// the newest entry of a source that changed is stamped with that date
/// too, so it beats older entries of the same list.
/// Returns true when the log changed.
pub fn observe(log: &mut Log) -> bool {
    let mut changed = false;
    for src in sources() {
        let t = secs(src.when);
        for s in &src.items {
            let key = s.path.to_string_lossy().to_lowercase();
            // Lower in the list: a little older than the list itself.
            let when = t.saturating_sub(s.rank as u64);
            let real = s.path.to_string_lossy().into_owned();
            match log.get_mut(&key) {
                None => {
                    log.insert(key, (real, when, s.stopped_at));
                    changed = true;
                }
                Some(e) => {
                    let moved = s.stopped_at.is_some() && s.stopped_at != e.2;
                    if (s.rank == 0 && when > e.1) || moved {
                        *e = (real, when.max(e.1), s.stopped_at.or(e.2));
                        changed = true;
                    }
                }
            }
        }
    }
    while log.len() > LOG_MAX {
        let Some(k) = log.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone()) else { break };
        log.remove(&k);
    }
    changed
}

/// Names of the files PotPlayer and VLC are playing right now, read from
/// their window titles ("Friends.S01E03.mkv - PotPlayer"). Works however
/// the player is set up, even when it saves nothing.
#[cfg(windows)]
pub fn playing_now() -> Vec<String> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, IsWindowVisible};
    use windows::core::BOOL;
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed below; the window may vanish,
        // which just gives an empty title.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let mut buf = [0u16; 512];
                let n = GetWindowTextW(hwnd, &mut buf);
                if n > 0 {
                    let titles = &mut *(lp.0 as *mut Vec<String>);
                    titles.push(String::from_utf16_lossy(&buf[..n as usize]));
                }
            }
        }
        BOOL(1)
    }
    let mut titles: Vec<String> = Vec::new();
    // SAFETY: the callback only runs during this call, while `titles` lives.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut titles as *mut _ as isize));
    }
    titles
        .into_iter()
        .filter_map(|t| {
            let name = t
                .strip_suffix(" - PotPlayer")
                .or_else(|| t.strip_suffix(" - VLC media player"))
                .or_else(|| t.strip_suffix(" - VLC"))?
                .trim();
            is_episode(name).then(|| name.to_string())
        })
        .collect()
}

#[cfg(not(windows))]
pub fn playing_now() -> Vec<String> {
    Vec::new()
}

/// Where a file named `name` (from a player's title) is: next to the files
/// played most recently, in a sibling folder of theirs (next season), or in
/// one of `extra` (the folder shown).
pub fn locate(log: &Log, name: &str, extra: &[PathBuf]) -> Option<PathBuf> {
    let mut recent: Vec<&(String, u64, Option<u64>)> = log.values().collect();
    recent.sort_by(|a, b| b.1.cmp(&a.1));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for (real, _, _) in recent.into_iter().take(8) {
        if let Some(d) = Path::new(real).parent()
            && !dirs.iter().any(|x| x == d)
        {
            dirs.push(d.to_path_buf());
        }
    }
    dirs.extend(extra.iter().cloned());
    for d in &dirs {
        let p = d.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    // Next season: folders beside the recent ones.
    for d in dirs.iter().take(3) {
        let Some(parent) = d.parent() else { continue };
        let Ok(rd) = std::fs::read_dir(parent) else { continue };
        for e in rd.flatten().take(200) {
            let p = e.path().join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    // The folder shown and its subfolders.
    for d in extra {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        for e in rd.flatten().take(200) {
            let p = e.path().join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Adds a file opened in X Finder to the log (now).
pub fn opened(log: &mut Log, path: &Path) {
    let key = path.to_string_lossy().to_lowercase();
    let now = secs(SystemTime::now());
    let pos = log.get(&key).and_then(|e| e.2);
    log.insert(key, (path.to_string_lossy().into_owned(), now, pos));
}

/// The newest file played inside `dir` that still exists. Nothing for drive
/// roots (too high up to mean anything).
pub fn last_watched(dir: &Path, log: &Log) -> Option<Watched> {
    if dir.parent().is_none() {
        return None;
    }
    let mut found: Vec<(u64, &String, Option<u64>)> =
        log.values().filter(|(real, _, _)| below(Path::new(real), dir).is_some()).map(|(r, t, p)| (*t, r, *p)).collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(40).find_map(|(t, real, pos)| {
        let path = Path::new(real);
        if !is_episode(&real.to_lowercase()) || !path.is_file() {
            return None;
        }
        let mut rel = below(path, dir)?;
        fix_case(dir, &mut rel);
        Some(Watched { rel, stopped_at: pos, when: UNIX_EPOCH + Duration::from_secs(t) })
    })
}

/// Paths from players may differ in letter case from the disk: use the real
/// names so the right item gets selected.
fn fix_case(dir: &Path, rel: &mut [String]) {
    let mut p = dir.to_path_buf();
    for part in rel.iter_mut() {
        if let Ok(rd) = std::fs::read_dir(&p)
            && let Some(real) = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|e| e.eq_ignore_ascii_case(part))
        {
            *part = real;
        }
        p.push(&*part);
    }
}

impl Watched {
    /// What to select in the folder: the file, or the subfolder it is in.
    pub fn select(&self) -> String {
        self.rel.first().cloned().unwrap_or_default()
    }

    /// The folders between here and the file: "Courses › Video Editing".
    pub fn folders(&self) -> String {
        self.rel[..self.rel.len().saturating_sub(1)].join(" › ")
    }

    /// The file's name without extension or PotPlayer's "~1".
    pub fn name(&self) -> String {
        let file = self.rel.last().cloned().unwrap_or_default();
        let stem = Path::new(&file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(file);
        match stem.rfind('~') {
            Some(i) if i + 1 < stem.len() && stem[i + 1..].chars().all(|c| c.is_ascii_digit()) => stem[..i].trim_end().to_string(),
            _ => stem,
        }
    }

    /// " · 23:14", or nothing.
    pub fn at(&self) -> String {
        self.stopped_at.map(|s| format!(" · {}", clock(s))).unwrap_or_default()
    }

    /// Full path, for the hover tip.
    pub fn full(&self, dir: &Path) -> String {
        let p = self.rel.iter().fold(dir.to_path_buf(), |p, s| p.join(s));
        let at = self.stopped_at.map(|s| format!("  ·  stopped at {}", clock(s))).unwrap_or_default();
        format!("{}{at}", p.display())
    }
}

/// "23:14" or "1:02:03".
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Video and audio files: the ones the feature is about.
pub fn is_episode(name: &str) -> bool {
    matches!(super::preview::classify(name), super::preview::Kind::Video | super::preview::Kind::Audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_in_text() {
        let t = "0=D:\\TV\\Friends\\S01\\E01.mkv*1234\n1*file*C:\\x\\a b.mp4\nfoo=bar\n";
        let v = media_paths(t);
        assert_eq!(v, vec![PathBuf::from("D:\\TV\\Friends\\S01\\E01.mkv"), PathBuf::from("C:\\x\\a b.mp4")]);
    }

    #[test]
    fn below_any_depth_and_roots() {
        let f = Path::new("D:\\Videos\\Courses\\Edit\\M3\\04.mp4");
        assert_eq!(below(f, Path::new("D:\\Videos")).unwrap().len(), 4);
        assert!(below(f, Path::new("D:\\Vid")).is_none());
        let log: Log = BTreeMap::new();
        assert!(last_watched(Path::new("D:\\"), &log).is_none());
    }
}
