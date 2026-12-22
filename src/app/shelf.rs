//! Shelf: files gathered from any folder (Ctrl+S, right-click → Add to
//! Shelf, or dropped on it), then copied or moved into the folder shown all
//! at once. Files can sit in shelf folders ("Letters", "Meeting"), which
//! become real folders when copied or moved. Kept between runs.

use super::*;
use crate::ShelfItem;
use finder_rs::core::fileops::Op;
use finder_rs::core::shelf::{self as sh, Spot};
use std::path::Path;

/// A row of the shelf list.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Group(usize),
    Item(Spot, usize),
}

const DRAG_TAG: &str = "finder-rs:shelf:";

impl App {
    /// The shelf folder open in the panel (None: the top level).
    fn shelf_view(&self) -> Spot {
        self.shelf_folder.filter(|&k| k < self.settings.shelf_groups.len())
    }

    fn shelf_row(&self, i: i32) -> Option<Row> {
        let i = usize::try_from(i).ok()?;
        match self.shelf_view() {
            Some(k) => (i < self.settings.shelf_groups[k].items.len()).then_some(Row::Item(Some(k), i)),
            None => {
                let g = self.settings.shelf_groups.len();
                if i < g {
                    Some(Row::Group(i))
                } else {
                    (i - g < self.settings.shelf.len()).then_some(Row::Item(None, i - g))
                }
            }
        }
    }

    fn shelf_path(&self, spot: Spot, i: usize) -> Option<PathBuf> {
        sh::list(&self.settings, spot)?.get(i).map(PathBuf::from)
    }

    fn shelf_changed(&mut self) {
        self.sync_shelf();
        self.sync_sidebar_places();
        self.save_settings();
    }

    /// Adds `paths` (selected files by default) to the shelf folder open in
    /// the panel, and shows the shelf unless its X hid it.
    pub(super) fn add_to_shelf(&mut self, paths: Vec<PathBuf>) {
        let to = self.shelf_view();
        self.add_to_shelf_at(paths, to);
    }

    fn add_to_shelf_at(&mut self, paths: Vec<PathBuf>, to: Spot) {
        let paths = if paths.is_empty() { self.selected_paths() } else { paths };
        if paths.is_empty() {
            self.note("Select files to put on the shelf.");
            return;
        }
        let added = sh::add(&mut self.settings, &paths, to);
        if !self.settings.shelf_quiet {
            self.shelf_open = true;
        }
        self.shelf_changed();
        let n = sh::total(&self.settings);
        let place = match to.and_then(|k| self.settings.shelf_groups.get(k)) {
            Some(g) => format!("“{}”", g.name),
            None => "the shelf".to_string(),
        };
        self.note(match added {
            0 => format!("Already in {place}"),
            1 => format!("Added to {place} ({n} on the shelf)"),
            k => format!("Added {k} items to {place} ({n} on the shelf)"),
        });
    }

    /// Quick Look's shelf button: the file shown goes on the shelf, or off it.
    pub(super) fn shelf_toggle_current(&mut self) {
        let Some(p) = self.selected_paths().into_iter().next() else { return };
        if sh::remove_path(&mut self.settings, &p.to_string_lossy()) {
            self.shelf_changed();
            self.note("Removed from the shelf");
        } else {
            self.add_to_shelf(vec![p]);
        }
    }

    pub(super) fn is_on_shelf(&self, p: &Path) -> bool {
        sh::find(&self.settings, &p.to_string_lossy()).is_some()
    }

    /// Sidebar Shelf entry / Show-Hide command. Hiding it keeps Ctrl+S
    /// from popping it up again; showing it lets it.
    pub(super) fn toggle_shelf(&mut self) {
        self.shelf_open = !self.shelf_open;
        self.settings.shelf_quiet = !self.shelf_open;
        self.sync_shelf();
        self.save_settings();
    }

    /// The shelf's X.
    pub(super) fn shelf_hide(&mut self) {
        self.shelf_open = false;
        self.settings.shelf_quiet = true;
        self.sync_shelf();
        self.save_settings();
    }

    /// Row's X: off the shelf (a shelf folder with everything in it). Nothing
    /// on disk changes.
    pub(super) fn shelf_remove(&mut self, i: i32) {
        match self.shelf_row(i) {
            Some(Row::Group(k)) => {
                self.settings.shelf_groups.remove(k);
            }
            Some(Row::Item(spot, j)) => {
                sh::remove_item(&mut self.settings, spot, j);
            }
            None => return,
        }
        self.shelf_changed();
    }

    /// 🗑 on a row (or -1: the 🗑 in the header, everything shown): ask
    /// Recycle Bin (default) or delete for good. Shift+click starts with
    /// "permanently" ticked, like Shift+Delete.
    pub(super) fn shelf_delete_ask(&mut self, i: i32) {
        let view = self.shelf_view();
        let (paths, group): (Vec<String>, Option<usize>) = if i < 0 {
            match view {
                Some(k) => (self.settings.shelf_groups[k].items.clone(), None),
                None => {
                    let mut all = self.settings.shelf.clone();
                    all.extend(self.settings.shelf_groups.iter().flat_map(|g| g.items.iter().cloned()));
                    (all, None)
                }
            }
        } else {
            match self.shelf_row(i) {
                Some(Row::Group(k)) => (self.settings.shelf_groups[k].items.clone(), Some(k)),
                Some(Row::Item(spot, j)) => (self.shelf_path(spot, j).map(|p| p.to_string_lossy().into_owned()).into_iter().collect(), None),
                None => return,
            }
        };
        if paths.is_empty() {
            // An empty shelf folder: nothing to delete, just take it off.
            if let Some(k) = group {
                self.settings.shelf_groups.remove(k);
                self.shelf_changed();
            }
            return;
        }
        let names: Vec<String> = paths
            .iter()
            .map(|p| Path::new(p).file_name().map_or(p.clone(), |n| n.to_string_lossy().into_owned()))
            .collect();
        let Some(ui) = self.ui() else { return };
        let b = ui.global::<Bridge>();
        let one = i >= 0 && group.is_none();
        let title = match group {
            Some(k) => format!("{} files in “{}”", names.len(), self.settings.shelf_groups[k].name),
            None if one => format!("“{}”", names[0]),
            None => format!("{} files from the shelf", names.len()),
        };
        let mut list: Vec<String> = names.iter().take(8).cloned().collect();
        if names.len() > 8 {
            list.push(format!("+ {} more", names.len() - 8));
        }
        self.shelf_del = (paths, group);
        b.set_shelf_del_index(if one { i } else { -1 });
        b.set_shelf_del_name(title.into());
        b.set_shelf_del_list(if one { "".into() } else { list.join("\n").into() });
        b.set_shelf_del_perm(shift_held());
        b.set_shelf_del_open(true);
    }

    pub(super) fn shelf_delete(&mut self, _i: i32, permanent: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<Bridge>().set_shelf_del_open(false);
        }
        let (paths, group) = std::mem::take(&mut self.shelf_del);
        if paths.is_empty() {
            return;
        }
        for p in &paths {
            sh::remove_path(&mut self.settings, p);
        }
        // A shelf folder's 🗑 takes the folder off too.
        if let Some(k) = group
            && self.settings.shelf_groups.get(k).is_some_and(|g| g.items.is_empty())
        {
            self.settings.shelf_groups.remove(k);
            if self.shelf_folder == Some(k) {
                self.shelf_folder = None;
            }
        }
        self.shelf_changed();
        let sources: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        self.run_op(if permanent { Op::Delete { sources, quiet: true } } else { Op::Recycle { sources } });
    }

    /// Clear: everything shown leaves the shelf (files stay where they are).
    pub(super) fn shelf_clear(&mut self) {
        match self.shelf_view() {
            Some(k) => self.settings.shelf_groups[k].items.clear(),
            None => {
                self.settings.shelf.clear();
                self.settings.shelf_groups.clear();
            }
        }
        self.shelf_changed();
    }

    /// Double-click: a shelf folder opens; a file opens in its app; a
    /// folder opens here.
    pub(super) fn shelf_open_item(&mut self, i: i32) {
        match self.shelf_row(i) {
            Some(Row::Group(k)) => self.shelf_enter(k as i32),
            Some(Row::Item(spot, j)) => {
                let Some(p) = self.shelf_path(spot, j) else { return };
                if p.is_dir() {
                    self.navigate(Location::Dir(p), None);
                } else if p.exists() {
                    open_file(p);
                } else {
                    self.note(format!("“{}” is gone.", p.display()));
                }
            }
            None => {}
        }
    }

    /// The row's folder button: the item in its folder.
    pub(super) fn shelf_reveal(&mut self, i: i32) {
        let Some(Row::Item(spot, j)) = self.shelf_row(i) else { return };
        let Some(p) = self.shelf_path(spot, j) else { return };
        let Some(dir) = p.parent().map(Path::to_path_buf) else { return };
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        self.navigate(Location::Dir(dir), name);
    }

    pub(super) fn shelf_enter(&mut self, k: i32) {
        if let Ok(k) = usize::try_from(k)
            && k < self.settings.shelf_groups.len()
        {
            self.shelf_folder = Some(k);
            self.sync_shelf();
        }
    }

    pub(super) fn shelf_back(&mut self) {
        self.shelf_folder = None;
        self.sync_shelf();
    }

    /// "+ folder": a new shelf folder, named right away.
    pub(super) fn shelf_new_group(&mut self) {
        let k = sh::new_group(&mut self.settings);
        self.shelf_folder = None;
        self.shelf_changed();
        if let Some(ui) = self.ui() {
            ui.global::<Bridge>().set_shelf_edit(k as i32);
        }
    }

    pub(super) fn shelf_rename(&mut self, i: i32, name: &str) {
        let Some(Row::Group(k)) = self.shelf_row(i) else { return };
        match sh::rename_group(&mut self.settings, k, name) {
            Ok(()) => self.shelf_changed(),
            Err(e) => self.note(e),
        }
    }

    /// Drag payload for a shelf file (dropped on a shelf folder or ←).
    pub(super) fn shelf_drag(&self, i: i32) -> slint::DataTransfer {
        let mut d = slint::DataTransfer::default();
        if let Some(Row::Item(spot, j)) = self.shelf_row(i) {
            d.set_plain_text(format!("{DRAG_TAG}{}:{j}", spot.map_or(-1, |k| k as i64)).into());
        }
        d
    }

    fn shelf_drag_source(data: &slint::DataTransfer) -> Option<(Spot, usize)> {
        let t = data.plain_text().ok()?;
        let (spot, j) = t.strip_prefix(DRAG_TAG)?.split_once(':')?;
        let spot: i64 = spot.parse().ok()?;
        Some((usize::try_from(spot).ok(), j.parse().ok()?))
    }

    /// Where a drop on shelf row `i` (-1: the panel, -2: the ← button) goes.
    fn shelf_drop_spot(&self, i: i32) -> Option<Spot> {
        match i {
            -1 => Some(self.shelf_view()),
            -2 => Some(None),
            _ => match self.shelf_row(i) {
                Some(Row::Group(k)) => Some(Some(k)),
                _ => None,
            },
        }
    }

    pub(super) fn can_drop_shelf_at(&self, i: i32, data: &slint::DataTransfer) -> bool {
        let Some(to) = self.shelf_drop_spot(i) else { return false };
        if let Some((from, _)) = Self::shelf_drag_source(data) {
            return from != to;
        }
        data.file_paths().map(|mut p| p.next().is_some()).unwrap_or(false)
    }

    pub(super) fn drop_shelf_at(&mut self, i: i32, data: &slint::DataTransfer) {
        let Some(to) = self.shelf_drop_spot(i) else { return };
        if let Some((from, j)) = Self::shelf_drag_source(data) {
            if sh::move_item(&mut self.settings, from, j, to) {
                self.shelf_changed();
                if let Some(g) = to.and_then(|k| self.settings.shelf_groups.get(k)) {
                    let name = g.name.clone();
                    self.note(format!("Moved into “{name}”"));
                }
            }
            return;
        }
        let paths: Vec<PathBuf> = data.file_paths().map(|it| it.map(Path::to_path_buf).collect()).unwrap_or_default();
        if !paths.is_empty() {
            self.add_to_shelf_at(paths, to);
        }
    }

    pub(super) fn can_drop_shelf(&self, data: &slint::DataTransfer) -> bool {
        data.file_paths().map(|mut p| p.next().is_some()).unwrap_or(false)
    }

    /// Files dropped on the sidebar's Shelf entry.
    pub(super) fn drop_shelf(&mut self, data: &slint::DataTransfer) {
        let paths: Vec<PathBuf> = data.file_paths().map(|it| it.map(Path::to_path_buf).collect()).unwrap_or_default();
        if !paths.is_empty() {
            self.add_to_shelf(paths);
        }
    }

    /// Copies (or moves) what the panel shows into the folder shown: loose
    /// files straight in, each shelf folder as a real folder of its name
    /// (merged if it's there). Moved items leave the shelf; copied ones stay.
    pub(super) fn shelf_copy(&mut self, mv: bool) {
        let Some(dest) = self.current_dir() else {
            self.note("Open a folder to copy the shelf into.");
            return;
        };
        let view = self.shelf_view();
        let plan = match sh::plan(&self.settings, view, &dest, mv) {
            Ok(p) => p,
            Err(e) => {
                self.note(e);
                return;
            }
        };
        if plan.ops.is_empty() {
            self.note(if plan.missing > 0 { "The files on the shelf are gone." } else { "Nothing on the shelf to copy." });
            return;
        }
        let verb = if mv { "Moved" } else { "Copied" };
        let files = if plan.files == 1 { "1 item".to_string() } else { format!("{} items", plan.files) };
        let mut done = format!("{verb} {files}");
        match plan.folders {
            0 => {}
            1 => done.push_str(" (in 1 folder)"),
            n => done.push_str(&format!(" (in {n} folders)")),
        }
        if plan.missing > 0 {
            done.push_str(&format!(" · {} gone", plan.missing));
        }
        self.expect_new_items();
        if mv {
            sh::clear_moved(&mut self.settings, view);
            if view.is_some() {
                self.shelf_folder = None;
            }
            self.shelf_changed();
        }
        self.run_ops(plan.ops, Some(done));
    }

    pub(super) fn sync_shelf(&self) {
        let Some(ui) = self.ui() else { return };
        let b = ui.global::<Bridge>();
        let s = &self.settings;
        let file = |p: &String| {
            let p = Path::new(p);
            ShelfItem {
                name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()).into(),
                folder: p.parent().map(|d| d.display().to_string()).unwrap_or_default().into(),
                is_dir: p.is_dir(),
                group: false,
            }
        };
        let view = self.shelf_view();
        let items: Vec<ShelfItem> = match view {
            Some(k) => s.shelf_groups[k].items.iter().map(file).collect(),
            None => s
                .shelf_groups
                .iter()
                .map(|g| ShelfItem {
                    name: g.name.clone().into(),
                    folder: match g.items.len() {
                        0 => "Empty".into(),
                        1 => "1 item".into(),
                        n => format!("{n} items").into(),
                    },
                    is_dir: true,
                    group: true,
                })
                .chain(s.shelf.iter().map(file))
                .collect(),
        };
        b.set_shelf_items(ModelRc::new(VecModel::from(items)));
        b.set_shelf_folder(view.map(|k| s.shelf_groups[k].name.clone()).unwrap_or_default().into());
        b.set_shelf_files(view.map_or(sh::total(s), |k| s.shelf_groups[k].items.len()) as i32);
        b.set_shelf_open(self.shelf_open);
        b.set_shelf_here(self.current_dir().is_some());
        // Quick Look's button.
        let cur = self.selected_paths().into_iter().next();
        b.set_preview_on_shelf(cur.is_some_and(|c| self.is_on_shelf(&c)));
    }

    /// The sidebar's Shelf entry shows how many items are on it.
    pub(super) fn sync_sidebar_places(&mut self) {
        let n = sh::total(&self.settings);
        if let Some(p) = self.places.iter_mut().find(|p| p.shelf) {
            p.label = if n == 0 { "Shelf".into() } else { format!("Shelf ({n})") };
        }
        self.sync_sidebar();
    }
}

/// Shift is down right now (Shift+click on a delete button).
fn shift_held() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
        // SAFETY: plain key-state query.
        unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 }
    }
    #[cfg(not(windows))]
    false
}
