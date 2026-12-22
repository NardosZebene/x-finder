//! X Finder registered with Windows as an Explorer-like window
//! ("shell window"), so "Show in folder" from browsers, Telegram… reaches
//! it directly: `SHOpenFolderAndSelectItems` finds this window by its
//! folder and asks its view to select the file. No Explorer window opens.
//!
//! Windows talks to it through `IWebBrowser2::Document` ->
//! `IServiceProvider` (SID_SFolderView) -> `IShellView::SelectItem`; the
//! rest of these interfaces are stubs.
#![allow(non_snake_case, clippy::too_many_arguments)]

use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

struct Reg {
    windows: IShellWindows,
    cookie: i32,
    hwnd: isize,
    /// The folder Windows was last told this window shows.
    path: Option<PathBuf>,
}

/// The folder shown, for SelectItem (relative item names). Windows' calls
/// may come in on another thread.
static CURRENT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

fn current() -> Option<PathBuf> {
    CURRENT.lock().ok().and_then(|c| c.clone())
}

/// Set in a process started only to learn what to select (`catch_selection`).
static HELPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PICKED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// An app asked Windows to show a file in `dir` and Windows started X Finder
/// with just the folder: stand in as a window on `dir` for up to `wait`,
/// for Windows to say which item it meant.
pub(crate) fn catch_selection(dir: &Path, wait: std::time::Duration) -> Option<String> {
    HELPER.store(true, std::sync::atomic::Ordering::Relaxed);
    let start = std::time::Instant::now();
    unsafe {
        OleInitialize(None).ok()?;
        let hwnd = CreateWindowExW(Default::default(), w!("STATIC"), w!("X Finder"), WS_POPUP, 0, 0, 0, 0, None, None, None, None).ok()?;
        if let Ok(mut c) = CURRENT.lock() {
            *c = Some(dir.to_path_buf());
        }
        register(hwnd.0 as isize);
        let mut msg = MSG::default();
        let picked = loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(p) = PICKED.lock().ok().and_then(|mut p| p.take()) {
                break Some(p);
            }
            if start.elapsed() >= wait {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        revoke();
        let _ = DestroyWindow(hwnd);
        // This process usually goes on as the X Finder window: later
        // "Show in folder" requests must reach it, not this catch.
        HELPER.store(false, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut p) = PICKED.lock() {
            *p = None;
        }
        finder_rs::core::explorer_catch::log(&format!("catch_selection {dir:?} -> {picked:?} in {:?}", start.elapsed()));
        picked
    }
}

thread_local! {
    static REG: RefCell<Option<Reg>> = const { RefCell::new(None) };
}

/// The folder's ID as apps build it (Chrome, Telegram: the desktop folder
/// parses the path). SHParseDisplayName gives a different one for known
/// folders (Downloads, Documents… as "This PC › Downloads"), which
/// `SHOpenFolderAndSelectItems` from those apps doesn't match.
fn pidl_variant(path: &Path) -> Option<VARIANT> {
    unsafe {
        let desktop = SHGetDesktopFolder().ok()?;
        let mut w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut pidl = std::ptr::null_mut();
        desktop.ParseDisplayName(HWND::default(), None, PWSTR(w.as_mut_ptr()), None, &mut pidl, std::ptr::null_mut()).ok()?;
        let v = InitVariantFromBuffer(pidl as _, ILGetSize(Some(pidl))).ok();
        CoTaskMemFree(Some(pidl as _));
        v
    }
}

/// Registers the window `hwnd` (call on the UI thread). No-op when it is already.
pub(crate) fn register(hwnd: isize) {
    if REG.with(|r| r.borrow().as_ref().is_some_and(|r| r.hwnd == hwnd)) {
        return;
    }
    revoke();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(windows) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) else { return };
        // Announced first (as Explorer does): an app waiting for a window
        // on this folder finds it.
        if let Some(v) = current().and_then(|p| pidl_variant(&p)) {
            let _ = windows.RegisterPending(windows::Win32::System::Threading::GetCurrentThreadId() as i32, &v, &VARIANT::default(), SWC_BROWSER);
        }
        let browser: IWebBrowser2 = Browser { hwnd: HWND(hwnd as _) }.into();
        let Ok(cookie) = windows.Register(&browser, hwnd as i32, SWC_BROWSER) else { return };
        REG.with(|r| *r.borrow_mut() = Some(Reg { windows, cookie, hwnd, path: None }));
    }
    let cur = current();
    if let Some(p) = cur {
        navigated(Some(&p));
    }
}

/// Stops being found as a shell window.
pub(crate) fn revoke() {
    if let Some(r) = REG.with(|r| r.borrow_mut().take()) {
        unsafe {
            let _ = r.windows.Revoke(r.cookie);
        }
    }
}

pub(crate) fn is_registered() -> bool {
    REG.with(|r| r.borrow().is_some())
}

/// The window now shows `path` (None: not a folder on disk).
pub(crate) fn navigated(path: Option<&Path>) {
    if let Ok(mut c) = CURRENT.lock() {
        *c = path.map(Path::to_path_buf);
    }
    REG.with(|r| {
        let mut r = r.borrow_mut();
        let Some(reg) = r.as_mut() else { return };
        if reg.path.as_deref() == path {
            return;
        }
        reg.path = path.map(Path::to_path_buf);
        // Somewhere no app asks to show a file in: Windows gets a place
        // nothing will match.
        let target = path.map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
        if let Some(v) = pidl_variant(&target) {
            unsafe {
                let _ = reg.windows.OnNavigate(reg.cookie, &v);
            }
        }
    });
}

/// Windows asks to select `child` (relative to the folder shown).
fn select(child: *const ITEMIDLIST) {
    let Some(dir) = current() else {
        finder_rs::core::explorer_catch::log("shell window: no folder");
        return;
    };
    let name = unsafe {
        let mut parent = std::ptr::null_mut();
        if SHParseDisplayName(&HSTRING::from(dir.as_os_str()), None, &mut parent, 0, None).is_err() {
            return;
        }
        let full = ILCombine(Some(parent), Some(child));
        CoTaskMemFree(Some(parent as _));
        if full.is_null() {
            return;
        }
        let path = SHGetNameFromIDList(full, SIGDN_FILESYSPATH).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            s
        });
        ILFree(Some(full));
        path.and_then(|p| PathBuf::from(p).file_name().map(|n| n.to_string_lossy().into_owned()))
    };
    if let Some(name) = name {
        finder_rs::core::explorer_catch::log(&format!("shell window: select {name:?} in {dir:?}"));
        if HELPER.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(mut p) = PICKED.lock() {
                *p = Some(name);
            }
        } else {
            super::instance::open_caught(dir, vec![name]);
        }
    }
}

#[implement(IWebBrowser2, IServiceProvider, IShellBrowser)]
struct Browser {
    hwnd: HWND,
}

#[implement(IShellFolderViewDual, IShellView, IServiceProvider)]
struct View {
    hwnd: HWND,
}

impl IDispatch_Impl for Browser_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        Err(E_NOTIMPL.into())
    }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> {
                Err(E_NOTIMPL.into())
    }
    fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: DISPATCH_FLAGS, _: *const DISPPARAMS, _: *mut VARIANT, _: *mut EXCEPINFO, _: *mut u32) -> Result<()> {
                Err(E_NOTIMPL.into())
    }
}

impl IServiceProvider_Impl for Browser_Impl {
    fn QueryService(&self, service: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        let _ = service;
        let r = unsafe { *riid };
        let me: IUnknown = self.to_interface();
        unsafe { me.query(&r, ppv).ok() }
    }
}

impl IOleWindow_Impl for Browser_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.hwnd)
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IShellBrowser_Impl for Browser_Impl {
    fn InsertMenusSB(&self, _: HMENU, _: *mut OLEMENUGROUPWIDTHS) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetMenuSB(&self, _: HMENU, _: isize, _: HWND) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn RemoveMenusSB(&self, _: HMENU) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetStatusTextSB(&self, _: &PCWSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnableModelessSB(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn TranslateAcceleratorSB(&self, _: *const MSG, _: u16) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn BrowseObject(&self, _: *const ITEMIDLIST, _: u32) -> Result<()> {
                Err(E_NOTIMPL.into())
    }
    fn GetViewStateStream(&self, _: u32) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
    fn GetControlWindow(&self, _: u32) -> Result<HWND> {
        Err(E_NOTIMPL.into())
    }
    fn SendControlMsg(&self, _: u32, _: u32, _: WPARAM, _: LPARAM, _: *mut LRESULT) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryActiveShellView(&self) -> Result<IShellView> {
                Ok(View { hwnd: self.hwnd }.into())
    }
    fn OnViewWindowActive(&self, _: Ref<IShellView>) -> Result<()> {
        Ok(())
    }
    fn SetToolbarItems(&self, _: *const TBBUTTON, _: u32, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IOleWindow_Impl for View_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.hwnd)
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IShellView_Impl for View_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        S_FALSE
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn Refresh(&self) -> Result<()> {
        Ok(())
    }
    fn CreateViewWindow(&self, _: Ref<IShellView>, _: *const FOLDERSETTINGS, _: Ref<IShellBrowser>, _: *const RECT) -> Result<HWND> {
        Err(E_NOTIMPL.into())
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        Ok(())
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        Err(E_NOTIMPL.into())
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SaveViewState(&self) -> Result<()> {
        Ok(())
    }
    fn SelectItem(&self, pidl: *const ITEMIDLIST, flags: u32) -> Result<()> {
        finder_rs::core::explorer_catch::log(&format!("shell window: SelectItem flags {flags:#x}"));
        if flags & SVSI_SELECT.0 as u32 != 0 {
            select(pidl);
        }
        Ok(())
    }
    fn GetItemObject(&self, _: &_SVGIO, _: *const GUID, _: *mut *mut core::ffi::c_void) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IWebBrowser_Impl for Browser_Impl {
    #[allow(non_snake_case)] fn GoBack(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn GoForward(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn GoHome(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn GoSearch(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Navigate(&self, _url: &windows_core::BSTR, _flags: *const windows::Win32::System::Variant::VARIANT, _targetframename: *const windows::Win32::System::Variant::VARIANT, _postdata: *const windows::Win32::System::Variant::VARIANT, _headers: *const windows::Win32::System::Variant::VARIANT) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Refresh(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Refresh2(&self, _level: *const windows::Win32::System::Variant::VARIANT) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Stop(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Application(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Parent(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Container(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Document(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { let v: IShellFolderViewDual = View { hwnd: self.hwnd }.into(); v.cast() }
    #[allow(non_snake_case)] fn TopLevelContainer(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Type(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Left(&self) -> windows_core::Result<i32> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetLeft(&self, _left: i32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Top(&self) -> windows_core::Result<i32> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetTop(&self, _top: i32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Width(&self) -> windows_core::Result<i32> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetWidth(&self, _width: i32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Height(&self) -> windows_core::Result<i32> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetHeight(&self, _height: i32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn LocationName(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn LocationURL(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Busy(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
}

impl IWebBrowserApp_Impl for Browser_Impl {
    #[allow(non_snake_case)] fn Quit(&self) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn ClientToWindow(&self, _pcx: *mut i32, _pcy: *mut i32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn PutProperty(&self, _property: &windows_core::BSTR, _vtvalue: &windows::Win32::System::Variant::VARIANT) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn GetProperty(&self, _property: &windows_core::BSTR) -> windows_core::Result<windows::Win32::System::Variant::VARIANT> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Name(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn HWND(&self) -> windows_core::Result<windows::Win32::Foundation::SHANDLE_PTR> { Ok(SHANDLE_PTR(self.hwnd.0 as _)) }
    #[allow(non_snake_case)] fn FullName(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Path(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Visible(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Ok(VARIANT_TRUE) }
    #[allow(non_snake_case)] fn SetVisible(&self, _value: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn StatusBar(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetStatusBar(&self, _value: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn StatusText(&self) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetStatusText(&self, _statustext: &windows_core::BSTR) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn ToolBar(&self) -> windows_core::Result<i32> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetToolBar(&self, _value: i32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn MenuBar(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetMenuBar(&self, _value: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn FullScreen(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetFullScreen(&self, _bfullscreen: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
}

impl IWebBrowser2_Impl for Browser_Impl {
    #[allow(non_snake_case)] fn Navigate2(&self, _url: *const windows::Win32::System::Variant::VARIANT, _flags: *const windows::Win32::System::Variant::VARIANT, _targetframename: *const windows::Win32::System::Variant::VARIANT, _postdata: *const windows::Win32::System::Variant::VARIANT, _headers: *const windows::Win32::System::Variant::VARIANT) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn QueryStatusWB(&self, _cmdid: windows::Win32::System::Ole::OLECMDID) -> windows_core::Result<windows::Win32::System::Ole::OLECMDF> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn ExecWB(&self, _cmdid: windows::Win32::System::Ole::OLECMDID, _cmdexecopt: windows::Win32::System::Ole::OLECMDEXECOPT, _pvain: *const windows::Win32::System::Variant::VARIANT, _pvaout: *mut windows::Win32::System::Variant::VARIANT) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn ShowBrowserBar(&self, _pvaclsid: *const windows::Win32::System::Variant::VARIANT, _pvarshow: *const windows::Win32::System::Variant::VARIANT, _pvarsize: *const windows::Win32::System::Variant::VARIANT) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn ReadyState(&self) -> windows_core::Result<windows::Win32::System::Ole::READYSTATE> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Offline(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetOffline(&self, _boffline: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Silent(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetSilent(&self, _bsilent: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn RegisterAsBrowser(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetRegisterAsBrowser(&self, _bregister: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn RegisterAsDropTarget(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetRegisterAsDropTarget(&self, _bregister: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn TheaterMode(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetTheaterMode(&self, _bregister: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn AddressBar(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetAddressBar(&self, _value: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Resizable(&self) -> windows_core::Result<windows::Win32::Foundation::VARIANT_BOOL> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SetResizable(&self, _value: windows::Win32::Foundation::VARIANT_BOOL) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
}

impl IShellFolderViewDual_Impl for View_Impl {
    #[allow(non_snake_case)] fn Application(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Parent(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Folder(&self) -> windows_core::Result<Folder> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SelectedItems(&self) -> windows_core::Result<FolderItems> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn FocusedItem(&self) -> windows_core::Result<FolderItem> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn SelectItem(&self, pvfi: *const windows::Win32::System::Variant::VARIANT, dwflags: i32) -> windows_core::Result<()> { let _ = pvfi; finder_rs::core::explorer_catch::log(&format!("shell window: dual SelectItem {dwflags:#x}")); Ok(()) }
    #[allow(non_snake_case)] fn PopupItemMenu(&self, _pfi: windows_core::Ref<FolderItem>, _vx: &windows::Win32::System::Variant::VARIANT, _vy: &windows::Win32::System::Variant::VARIANT) -> windows_core::Result<windows_core::BSTR> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn Script(&self) -> windows_core::Result<windows::Win32::System::Com::IDispatch> { Err(E_NOTIMPL.into()) }
    #[allow(non_snake_case)] fn ViewOptions(&self) -> windows_core::Result<i32> { Err(E_NOTIMPL.into()) }
}

impl IDispatch_Impl for View_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> { Ok(0) }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> { Err(E_NOTIMPL.into()) }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> { Err(E_NOTIMPL.into()) }
    fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: DISPATCH_FLAGS, _: *const DISPPARAMS, _: *mut VARIANT, _: *mut EXCEPINFO, _: *mut u32) -> Result<()> { Err(E_NOTIMPL.into()) }
}
impl IServiceProvider_Impl for View_Impl {
    fn QueryService(&self, service: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        let _ = service;
        let r = unsafe { *riid };
        let me: IUnknown = self.to_interface();
        unsafe { me.query(&r, ppv).ok() }
    }
}
