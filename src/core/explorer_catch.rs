//! Default file explorer, the rest of the way: some apps don't open folders
//! the normal way (Directory "open" verb) but start Explorer directly
//! (PotPlayer's "Open folder", `explorer /select,…`, installers…). While X
//! Finder runs as the default, new Explorer windows are noticed, their
//! folder and selected files read, the window closed, and the folder opened
//! here instead, with the same files selected.
//!
//! Explorer windows X Finder opens itself ("Show in Windows Explorer") are
//! left alone, as are windows on virtual folders (Control Panel, This PC…).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Until this time (ms since 1970) new Explorer windows are X Finder's own.
static ALLOW_UNTIL: AtomicU64 = AtomicU64::new(0);

/// How folders reach X Finder ("Show in folder", caught Explorer windows),
/// for finding out what was slow: %TEMP%\xfinder-open.log (kept small).
pub fn log(msg: &str) {
    use std::io::Write;
    let p = std::env::var_os("FINDER_CATCH_LOG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("xfinder-open.log"));
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::remove_file(&p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} [{}] {msg}", now_ms(), std::process::id());
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Folder to open in Explorer as soon as the watcher is ready (see `relay`).
static RELAY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Opens `dir` in Explorer so it is caught: Windows selects the file an
/// app's "Show in folder" meant only in an Explorer window, never in the
/// folder handed to the default explorer. With no watcher running yet, it
/// waits for `start`.
pub fn relay(dir: PathBuf, watcher_running: bool) {
    if watcher_running {
        let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
    } else if let Ok(mut r) = RELAY.lock() {
        *r = Some(dir);
    }
}

/// X Finder is about to open Explorer on purpose: don't catch it.
pub fn allow_explorer() {
    ALLOW_UNTIL.store(now_ms() + 6000, Ordering::Relaxed);
}

/// Stops the watcher when dropped.
pub struct Catcher {
    running: Arc<AtomicBool>,
}

impl Drop for Catcher {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

/// Starts watching. `caught(folder, selected file names)` runs on the
/// watcher thread for each Explorer window taken over.
pub fn start(caught: impl Fn(PathBuf, Vec<String>) + Send + 'static) -> Option<Catcher> {
    #[cfg(windows)]
    {
        let running = Arc::new(AtomicBool::new(true));
        let r = running.clone();
        std::thread::Builder::new().name("explorer-catch".into()).spawn(move || imp::run(r, caught)).ok()?;
        Some(Catcher { running })
    }
    #[cfg(not(windows))]
    {
        let _ = caught;
        None
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::*;
    use windows::core::Interface;

    /// What is known about one Explorer window while it settles.
    struct Watch {
        first_seen: std::time::Instant,
        /// The real folder it shows, and since when.
        folder: Option<(PathBuf, std::time::Instant)>,
        /// Where it was before being moved out of sight (put back if it
        /// stays with Explorer).
        rect: Option<windows::Win32::Foundation::RECT>,
    }

    /// Moves a new Explorer window off-screen while it is read, so it isn't seen.
    unsafe fn hide(hwnd: isize) -> Option<windows::Win32::Foundation::RECT> {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let h = windows::Win32::Foundation::HWND(hwnd as _);
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe {
            GetWindowRect(h, &mut r).ok()?;
            SetWindowPos(h, None, -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE).ok()?;
        }
        Some(r)
    }

    /// Puts a window that stays with Explorer back where it was.
    unsafe fn unhide(hwnd: isize, r: windows::Win32::Foundation::RECT) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        unveil(hwnd);
        unsafe {
            let _ = SetWindowPos(windows::Win32::Foundation::HWND(hwnd as _), None, r.left, r.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        }
    }

    pub fn run(running: Arc<AtomicBool>, caught: impl Fn(PathBuf, Vec<String>)) {
        use std::collections::HashMap;
        use std::time::Instant;
        // How long a window may take to reach its folder, and then to
        // select the file it was asked to show ("Show in folder").
        const FOLDER_WAIT: Duration = Duration::from_millis(6000);
        const SELECT_WAIT: Duration = Duration::from_millis(1500);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            log("catcher started");
            start_veil();
            let Ok(windows) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) else { return };
            // Windows already open when X Finder started are the user's.
            let mut done: HashSet<isize> = browsers(&windows).into_iter().map(|(h, _)| h).collect();
            if let Some(dir) = RELAY.lock().ok().and_then(|mut r| r.take()) {
                ALLOW_UNTIL.store(0, Ordering::Relaxed);
                let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
            }
            let mut watching: HashMap<isize, Watch> = HashMap::new();
            while running.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(40));
                let now = browsers(&windows);
                let present: HashSet<isize> = now.iter().map(|(h, _)| *h).collect();
                done.retain(|h| present.contains(h));
                watching.retain(|h, w| present.contains(h) || w.first_seen.elapsed() < FOLDER_WAIT);
                for (hwnd, wb) in now {
                    if done.contains(&hwnd) {
                        continue;
                    }
                    if now_ms() < ALLOW_UNTIL.load(Ordering::Relaxed) {
                        unveil(hwnd);
                        done.insert(hwnd);
                        continue;
                    }
                    let w = watching
                        .entry(hwnd)
                        .or_insert_with(|| Watch { first_seen: Instant::now(), folder: None, rect: hide(hwnd) });
                    let Some(view) = wb.Document().ok().and_then(|d| d.cast::<IShellFolderViewDual>().ok()) else {
                        continue;
                    };
                    let path = view
                        .Folder()
                        .ok()
                        .and_then(|f| f.cast::<Folder2>().ok())
                        .and_then(|f| f.Self_().ok())
                        .and_then(|i| i.Path().ok())
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    let p = PathBuf::from(&path);
                    if path.is_empty() || path.starts_with("::") || !p.is_dir() {
                        // Home page first, then the folder; a window that
                        // stays on a virtual folder is left to Explorer.
                        // Show it again soon (virtual folders open quickly).
                        let virt = path.starts_with("::") && w.first_seen.elapsed() >= Duration::from_millis(1500);
                        if virt || w.first_seen.elapsed() >= FOLDER_WAIT {
                            if let Some(r) = w.rect.take() {
                                unhide(hwnd, r);
                            }
                            unveil(hwnd);
                            done.insert(hwnd);
                        }
                        continue;
                    }
                    if w.folder.as_ref().map(|(d, _)| d) != Some(&p) {
                        w.folder = Some((p.clone(), Instant::now()));
                    }
                    let since = w.folder.as_ref().map_or(Duration::ZERO, |(_, t)| t.elapsed());
                    let total = view.Folder().ok().and_then(|f| f.Items().ok()).and_then(|i| i.Count().ok()).unwrap_or(0);
                    let Ok(items) = view.SelectedItems() else { continue };
                    let n = items.Count().unwrap_or(0);
                    if since < SELECT_WAIT && (n == 0 || (n > 1 && n >= total)) {
                        continue;
                    }
                    let n = if n > 1 && n >= total { 0 } else { n };
                    let mut names = Vec::new();
                    for i in 0..n {
                        if let Ok(item) = items.Item(&VARIANT::from(i))
                            && let Ok(ip) = item.Path()
                            && let Some(name) = PathBuf::from(ip.to_string()).file_name()
                        {
                            names.push(name.to_string_lossy().into_owned());
                        }
                    }
                    log(&format!("caught {p:?} {names:?} after {:?} (folder {:?}, sel {n}/{total})", w.first_seen.elapsed(), since));
                    // Closed unseen: no need to make it visible again.
                    if let Ok(mut v) = VEILED.lock() {
                        v.retain(|e| e.0 != hwnd);
                    }
                    done.insert(hwnd);
                    watching.remove(&hwnd);
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(windows::Win32::Foundation::HWND(hwnd as _)),
                        windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                    caught(p, names);
                }
            }
            CoUninitialize();
        }
    }

    /// Explorer windows made see-through the moment they were created:
    /// (window, when, already layered before).
    static VEILED: std::sync::Mutex<Vec<(isize, std::time::Instant, bool)>> = std::sync::Mutex::new(Vec::new());

    /// Watches window creation: a new Explorer window is made fully
    /// transparent before it is ever drawn, so the catcher can read and
    /// close it without it being seen. Windows left to Explorer are made
    /// visible again (by the catcher, or after a few seconds at most).
    fn start_veil() {
        let _ = std::thread::Builder::new().name("explorer-veil".into()).spawn(|| unsafe {
            use windows::Win32::UI::Accessibility::SetWinEventHook;
            use windows::Win32::UI::WindowsAndMessaging::*;
            let hook = SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_SHOW,
                None,
                Some(on_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if hook.is_invalid() {
                log("veil: no hook");
                return;
            }
            let mut msg = MSG::default();
            loop {
                // Pump the hook's messages; every half second, give back
                // windows that stayed (never caught, never closed).
                let _ = windows::Win32::UI::WindowsAndMessaging::MsgWaitForMultipleObjects(None, false, 500, QS_ALLINPUT);
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                let stale: Vec<isize> = VEILED
                    .lock()
                    .map(|v| v.iter().filter(|e| e.1.elapsed() >= Duration::from_secs(8)).map(|e| e.0).collect())
                    .unwrap_or_default();
                for h in stale {
                    unveil(h);
                }
            }
        });
    }

    unsafe extern "system" fn on_event(
        _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
        event: u32,
        hwnd: windows::Win32::Foundation::HWND,
        id_object: i32,
        id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        if (event != EVENT_OBJECT_CREATE && event != EVENT_OBJECT_SHOW) || id_object != OBJID_WINDOW.0 || id_child != 0 {
            return;
        }
        if now_ms() < ALLOW_UNTIL.load(Ordering::Relaxed) {
            return;
        }
        unsafe {
            let mut class = [0u16; 32];
            let n = GetClassNameW(hwnd, &mut class);
            if String::from_utf16_lossy(&class[..n.max(0) as usize]) != "CabinetWClass" {
                return;
            }
            let h = hwnd.0 as isize;
            let Ok(mut v) = VEILED.lock() else { return };
            if v.iter().any(|e| e.0 == h) {
                return;
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let layered = ex & WS_EX_LAYERED.0 as isize != 0;
            if !layered {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            }
            if SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 0, LWA_ALPHA).is_ok() {
                v.push((h, std::time::Instant::now(), layered));
            }
        }
    }

    /// Makes a veiled window visible again (no-op for others).
    fn unveil(hwnd: isize) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let entry = VEILED.lock().ok().and_then(|mut v| v.iter().position(|e| e.0 == hwnd).map(|i| v.remove(i)));
        let Some((_, _, layered)) = entry else { return };
        let h = windows::Win32::Foundation::HWND(hwnd as _);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return;
            }
            let _ = SetLayeredWindowAttributes(h, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
            if !layered {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
            }
            let _ = windows::Win32::Graphics::Gdi::RedrawWindow(Some(h), None, None, windows::Win32::Graphics::Gdi::RDW_INVALIDATE | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN | windows::Win32::Graphics::Gdi::RDW_FRAME);
        }
    }

    /// Open Explorer windows: (window handle, browser).
    unsafe fn browsers(windows: &IShellWindows) -> Vec<(isize, IWebBrowser2)> {
        let mut out = Vec::new();
        unsafe {
            let n = windows.Count().unwrap_or(0);
            for i in 0..n {
                let Ok(d) = windows.Item(&VARIANT::from(i)) else { continue };
                let Ok(wb) = d.cast::<IWebBrowser2>() else { continue };
                let Ok(h) = wb.HWND() else { continue };
                // X Finder's own shell window (see app/shell_window.rs).
                let mut pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(windows::Win32::Foundation::HWND(h.0 as _), Some(&mut pid));
                if pid == std::process::id() {
                    continue;
                }
                out.push((h.0 as isize, wb));
            }
        }
        out
    }

}
