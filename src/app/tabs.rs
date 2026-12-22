//! Tabs like a browser: pinned tabs (small, first), coloured tab groups
//! (a named chip before their tabs; click it to collapse them), and tab
//! history (open tabs + recently closed, Ctrl+Shift+T reopens).

use super::*;
use finder_rs::core::settings::{LiveGroupSave, TabGroup};

/// Most recently closed tabs kept for reopening.
const CLOSED_MAX: usize = 25;

/// Group colours (Chrome's): grey, blue, red, yellow, green, pink, purple, cyan, orange.
pub(super) const GROUP_COLORS: [&str; 9] = ["Grey", "Blue", "Red", "Yellow", "Green", "Pink", "Purple", "Cyan", "Orange"];

#[derive(Clone, Debug)]
pub(super) struct LiveGroup {
    pub id: u32,
    pub name: String,
    pub color: u8,
    pub collapsed: bool,
}

impl App {
    fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Moves tab `from` to position `to` (after removal), keeping the
    /// active tab the same.
    pub(super) fn move_tab_to(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() {
            return;
        }
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        let tab = self.tabs.remove(from);
        let to = to.min(self.tabs.len());
        self.tabs.insert(to, tab);
        if let Some(id) = active_id {
            self.active = self.tabs.iter().position(|t| t.id == id).unwrap_or(0);
        }
    }

    /// Where a new tab opened from the active one goes, and its group.
    pub(super) fn new_tab_slot(&self) -> (usize, u32) {
        let pinned = self.pinned_count();
        let Some(cur) = self.tabs.get(self.active) else { return (self.tabs.len(), 0) };
        if cur.pinned {
            return (pinned, 0);
        }
        (self.active + 1, cur.group)
    }

    pub(super) fn toggle_pin(&mut self, i: usize) {
        let Some(t) = self.tabs.get_mut(i) else { return };
        t.pinned = !t.pinned;
        if t.pinned {
            t.group = 0;
        }
        // Pinned tabs come first: the end of that block either way.
        let others = self.tabs.iter().enumerate().filter(|(k, t)| *k != i && t.pinned).count();
        self.move_tab_to(i, others);
        self.prune_groups();
        self.sync_tabs();
    }

    fn group_end(&self, gid: u32) -> Option<usize> {
        self.tabs.iter().rposition(|t| t.group == gid)
    }

    pub(super) fn new_group_with(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        self.next_group += 1;
        let id = self.next_group;
        let used: Vec<u8> = self.live_groups.iter().map(|g| g.color).collect();
        let n = GROUP_COLORS.len() as u8;
        let color = (1..n).chain([0]).find(|c| !used.contains(c)).unwrap_or(1);
        let name = self.loc_title(&self.tabs[i].loc);
        self.live_groups.push(LiveGroup { id, name, color, collapsed: false });
        self.tabs[i].pinned = false;
        self.tabs[i].group = id;
        // Groups stay at the left too: after the pinned tabs and other groups.
        let to = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(k, t)| *k != i && (t.pinned || (t.group != 0 && t.group != id)))
            .map(|(k, _)| k)
            .last()
            .map_or(0, |k| if k > i { k } else { k + 1 });
        self.move_tab_to(i, to);
        self.prune_groups();
        self.sync_tabs();
    }

    pub(super) fn add_to_group(&mut self, i: usize, gid: u32) {
        if i >= self.tabs.len() || !self.live_groups.iter().any(|g| g.id == gid) {
            return;
        }
        self.tabs[i].pinned = false;
        self.tabs[i].group = gid;
        // Next to the group's other tabs.
        let end = self.tabs.iter().enumerate().filter(|(k, t)| t.group == gid && *k != i).map(|(k, _)| k).last();
        if let Some(end) = end {
            let to = if end > i { end } else { end + 1 };
            self.move_tab_to(i, to);
        }
        self.prune_groups();
        self.sync_tabs();
    }

    pub(super) fn remove_from_group(&mut self, i: usize) {
        let Some(gid) = self.tabs.get(i).map(|t| t.group).filter(|g| *g != 0) else { return };
        self.tabs[i].group = 0;
        // Out after the rest of its group, so groups stay together.
        if let Some(end) = self.group_end(gid)
            && end > i
        {
            self.move_tab_to(i, end);
        }
        self.prune_groups();
        self.sync_tabs();
    }

    /// Click on a group's chip: fold its tabs away (or show them again).
    pub(super) fn toggle_group(&mut self, gid: u32) {
        let Some(g) = self.live_groups.iter_mut().find(|g| g.id == gid) else { return };
        g.collapsed = !g.collapsed;
        let collapsed = g.collapsed;
        if collapsed && self.tabs.get(self.active).is_some_and(|t| t.group == gid) {
            // The tab in front can't be folded away: move to one outside.
            match self.tabs.iter().position(|t| t.group != gid) {
                Some(k) => self.activate(k),
                None => {
                    if let Some(g) = self.live_groups.iter_mut().find(|g| g.id == gid) {
                        g.collapsed = false;
                    }
                }
            }
        }
        self.sync_tabs();
    }

    pub(super) fn ungroup(&mut self, gid: u32) {
        for t in self.tabs.iter_mut().filter(|t| t.group == gid) {
            t.group = 0;
        }
        self.prune_groups();
        self.sync_tabs();
    }

    pub(super) fn close_group(&mut self, gid: u32) {
        while let Some(i) = self.tabs.iter().position(|t| t.group == gid) {
            if self.tabs.len() <= 1 {
                self.tabs[i].group = 0;
                break;
            }
            self.close_tab(i);
        }
        self.prune_groups();
        self.sync_tabs();
    }

    pub(super) fn set_group_color(&mut self, gid: u32, color: u8) {
        if let Some(g) = self.live_groups.iter_mut().find(|g| g.id == gid) {
            g.color = color % GROUP_COLORS.len() as u8;
        }
        self.sync_tabs();
    }

    pub(super) fn begin_rename_group(&mut self, gid: u32) {
        let Some(name) = self.live_groups.iter().find(|g| g.id == gid).map(|g| g.name.clone()) else { return };
        let Some(ui) = self.ui() else { return };
        let b = ui.global::<Bridge>();
        b.set_rename_title("Name this tab group".into());
        b.set_rename_text(SharedString::from(name.as_str()));
        b.set_rename_stem(name.len() as i32);
        b.set_rename_error(SharedString::new());
        b.set_rename_group(false);
        b.set_renaming(true);
        self.rename_target = Some(actions::RenameTarget { path: PathBuf::new(), tag: None, group: false, live_group: Some(gid) });
    }

    pub(super) fn rename_group(&mut self, gid: u32, name: String) {
        if let Some(g) = self.live_groups.iter_mut().find(|g| g.id == gid) {
            g.name = name;
        }
        self.sync_tabs();
    }

    /// Groups without tabs go away.
    pub(super) fn prune_groups(&mut self) {
        let tabs = &self.tabs;
        self.live_groups.retain(|g| tabs.iter().any(|t| t.group == g.id));
    }

    /// A closed tab, for Ctrl+Shift+T and the tab history.
    pub(super) fn remember_closed(&mut self, loc: Location) {
        if let Some(k) = groups::loc_key(&loc) {
            self.settings.closed_tabs.retain(|c| *c != k);
            self.settings.closed_tabs.insert(0, k);
            self.settings.closed_tabs.truncate(CLOSED_MAX);
        }
    }

    pub(super) fn reopen_closed(&mut self, k: usize) {
        if k >= self.settings.closed_tabs.len() {
            self.note("No closed tabs to reopen.");
            return;
        }
        let key = self.settings.closed_tabs.remove(k);
        self.open_tab(groups::loc_from_key(&key), true);
    }

    /// The ⌄ button left of the tabs: open tabs and recently closed ones.
    pub(super) fn open_tab_list(&mut self, x: f32, y: f32) {
        let mut items = vec![menu::header_entry("Open tabs")];
        for (i, t) in self.tabs.iter().enumerate() {
            let mut title = self.loc_title(&t.loc);
            if t.pinned {
                title = format!("📌 {title}");
            }
            if let Some(g) = self.live_groups.iter().find(|g| g.id == t.group) {
                title = format!("{title}   ·  {}", g.name);
            }
            items.push(menu::check_entry(&format!("goto-tab:{i}"), title, i == self.active));
        }
        if !self.settings.closed_tabs.is_empty() {
            items.push(menu::sep_entry());
            items.push(menu::header_entry("Recently closed"));
            for (k, key) in self.settings.closed_tabs.iter().take(12).enumerate() {
                let loc = groups::loc_from_key(key);
                let shortcut = if k == 0 { crate::commands::key_for(Command::ReopenTab).unwrap_or_default() } else { String::new() };
                items.push(menu::plain_entry(&format!("reopen-tab:{k}"), self.loc_title(&loc), "recent", &shortcut));
            }
        }
        self.show_menu(menu::MenuCtx::Background, items, Vec::new(), x, y);
    }

    /// Pinned tabs only (kept even without "remember open tabs").
    pub(super) fn pinned_tabs(&self) -> Option<TabGroup> {
        let tabs: Vec<String> = self.tabs.iter().filter(|t| t.pinned).filter_map(|t| groups::loc_key(&t.loc)).collect();
        if tabs.is_empty() {
            return None;
        }
        let n = tabs.len();
        Some(TabGroup { tabs, pinned: vec![true; n], groups: vec![0; n], ..Default::default() })
    }

    /// Start-up without "remember open tabs": last session's pinned tabs go
    /// back in front of the tab that was opened.
    pub(super) fn restore_pinned(&mut self, last: &TabGroup) {
        let keys: Vec<String> = last
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| last.pinned.get(*i).copied().unwrap_or(false))
            .map(|(_, k)| k.clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        let current = self.active;
        for (k, key) in keys.iter().enumerate() {
            let mut tab = self.make_tab(groups::loc_from_key(key));
            tab.pinned = true;
            tab.group = 0;
            self.tabs.insert(k, tab);
            self.start_load(k);
        }
        self.active = usize::MAX; // force a full switch
        self.activate(current + keys.len());
    }

    /// Saved with "remember tabs": pins and groups.
    pub(super) fn tabs_extra(&self, group: &mut TabGroup) {
        group.pinned = Vec::new();
        group.groups = Vec::new();
        for t in &self.tabs {
            if groups::loc_key(&t.loc).is_some() {
                group.pinned.push(t.pinned);
                group.groups.push(t.group);
            }
        }
        group.live = self
            .live_groups
            .iter()
            .map(|g| LiveGroupSave { id: g.id, name: g.name.clone(), color: g.color, collapsed: g.collapsed })
            .collect();
    }

    pub(super) fn restore_tabs_extra(&mut self, group: &TabGroup) {
        self.live_groups = group
            .live
            .iter()
            .map(|g| LiveGroup { id: g.id, name: g.name.clone(), color: g.color, collapsed: g.collapsed })
            .collect();
        self.next_group = self.live_groups.iter().map(|g| g.id).max().unwrap_or(0);
        for (i, t) in self.tabs.iter_mut().enumerate() {
            t.pinned = group.pinned.get(i).copied().unwrap_or(false);
            t.group = group.groups.get(i).copied().unwrap_or(0);
        }
        self.prune_groups();
    }

    /// "Show in folder" from another app: with the setting on, one tab is
    /// reused for these (the one used last time, else a new one); a tab
    /// already showing the folder is used as it is.
    pub(super) fn reveal_in_tab(&mut self, loc: Location, select: Option<String>) {
        if let Some(i) = self.tabs.iter().position(|t| t.loc == loc) {
            self.activate(i);
            self.navigate(loc, select);
            return;
        }
        let reuse = self.settings.reveal_one_tab.then(|| self.tabs.iter().position(|t| Some(t.id) == self.reveal_tab)).flatten();
        match reuse {
            Some(i) if !self.tabs[i].pinned => {
                self.activate(i);
                self.navigate(loc, select);
            }
            _ => {
                self.open_tab(loc, true);
                self.tabs[self.active].pending_select = select;
                self.reveal_tab = Some(self.tabs[self.active].id);
            }
        }
    }

    /// The tab bar's rows: pins, group chips, folded tabs.
    pub(super) fn tab_items(&self) -> Vec<TabItem> {
        let mut prev_group = 0;
        self.tabs
            .iter()
            .map(|t| {
                let g = self.live_groups.iter().find(|g| g.id == t.group);
                let start = t.group != 0 && t.group != prev_group;
                prev_group = t.group;
                TabItem {
                    title: self.loc_title(&t.loc).into(),
                    pinned: t.pinned,
                    hidden: g.is_some_and(|g| g.collapsed),
                    group_id: t.group as i32,
                    group_color: g.map_or(-1, |g| g.color as i32),
                    group_start: start && g.is_some(),
                    group_name: g.map(|g| short_name(&g.name)).unwrap_or_default().into(),
                    group_collapsed: g.is_some_and(|g| g.collapsed),
                }
            })
            .collect()
    }
}

/// A group's chip shows a short name: initials ("Space Station" -> "SS"),
/// or the first letters of one word.
fn short_name(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| c.is_whitespace() || c == '-' || c == '_').filter(|w| !w.is_empty()).collect();
    let s: String = if words.len() > 1 {
        words.iter().take(3).filter_map(|w| w.chars().next()).collect()
    } else {
        name.chars().take(3).collect()
    };
    s.to_uppercase()
}
