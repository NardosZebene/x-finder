//! Shelf contents: loose files plus named shelf folders ("Letters",
//! "Meeting"). Shelf folders only group paths; copying or moving the shelf
//! somewhere turns each into a real folder of the same name there.

use super::fileops::Op;
use super::settings::{Settings, ShelfGroup};
use std::path::{Path, PathBuf};

/// Where an entry sits: `None` loose, `Some(k)` in shelf folder `k`.
pub type Spot = Option<usize>;

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Files on the shelf, loose and in folders.
pub fn total(s: &Settings) -> usize {
    s.shelf.len() + s.shelf_groups.iter().map(|g| g.items.len()).sum::<usize>()
}

/// Where `path` is on the shelf.
pub fn find(s: &Settings, path: &str) -> Option<(Spot, usize)> {
    if let Some(i) = s.shelf.iter().position(|x| same(x, path)) {
        return Some((None, i));
    }
    s.shelf_groups
        .iter()
        .enumerate()
        .find_map(|(k, g)| g.items.iter().position(|x| same(x, path)).map(|i| (Some(k), i)))
}

pub fn list(s: &Settings, spot: Spot) -> Option<&Vec<String>> {
    match spot {
        None => Some(&s.shelf),
        Some(k) => s.shelf_groups.get(k).map(|g| &g.items),
    }
}

fn list_mut(s: &mut Settings, spot: Spot) -> Option<&mut Vec<String>> {
    match spot {
        None => Some(&mut s.shelf),
        Some(k) => s.shelf_groups.get_mut(k).map(|g| &mut g.items),
    }
}

/// Puts `paths` in `to`. Already on the shelf elsewhere: moved there.
/// Returns how many were added or moved.
pub fn add(s: &mut Settings, paths: &[PathBuf], to: Spot) -> usize {
    if list(s, to).is_none() {
        return 0;
    }
    let mut n = 0;
    for p in paths {
        let p = p.to_string_lossy().into_owned();
        match find(s, &p) {
            Some((spot, _)) if spot == to => {}
            Some((spot, i)) => {
                let item = list_mut(s, spot).unwrap().remove(i);
                list_mut(s, to).unwrap().push(item);
                n += 1;
            }
            None => {
                list_mut(s, to).unwrap().push(p);
                n += 1;
            }
        }
    }
    n
}

/// Moves entry `i` of `from` into `to`.
pub fn move_item(s: &mut Settings, from: Spot, i: usize, to: Spot) -> bool {
    if from == to || list(s, to).is_none() || list(s, from).is_none_or(|l| i >= l.len()) {
        return false;
    }
    let item = list_mut(s, from).unwrap().remove(i);
    list_mut(s, to).unwrap().push(item);
    true
}

pub fn remove_item(s: &mut Settings, spot: Spot, i: usize) -> Option<String> {
    let l = list_mut(s, spot)?;
    (i < l.len()).then(|| l.remove(i))
}

/// Takes `path` off the shelf wherever it is.
pub fn remove_path(s: &mut Settings, path: &str) -> bool {
    match find(s, path) {
        Some((spot, i)) => remove_item(s, spot, i).is_some(),
        None => false,
    }
}

/// A file or folder name Windows accepts, or None.
pub fn clean_name(name: &str) -> Option<String> {
    let n: String = name.chars().filter(|c| !"<>:\"/\\|?*".contains(*c) && !c.is_control()).collect();
    let n = n.trim().trim_end_matches(['.', ' ']).to_string();
    let reserved = ["CON", "PRN", "AUX", "NUL"];
    let up = n.to_ascii_uppercase();
    let dev = (up.starts_with("COM") || up.starts_with("LPT")) && up.len() == 4 && up.as_bytes()[3].is_ascii_digit();
    (!n.is_empty() && !reserved.contains(&up.as_str()) && !dev).then_some(n)
}

fn name_taken(s: &Settings, name: &str, except: Option<usize>) -> bool {
    s.shelf_groups.iter().enumerate().any(|(k, g)| Some(k) != except && same(&g.name, name))
}

/// Adds "New folder" (or "New folder 2", …); returns its index.
pub fn new_group(s: &mut Settings) -> usize {
    let mut name = "New folder".to_string();
    let mut n = 2;
    while name_taken(s, &name, None) {
        name = format!("New folder {n}");
        n += 1;
    }
    s.shelf_groups.push(ShelfGroup { name, items: Vec::new() });
    s.shelf_groups.len() - 1
}

pub fn rename_group(s: &mut Settings, k: usize, name: &str) -> Result<(), String> {
    let Some(name) = clean_name(name) else {
        return Err("That name can't be used for a folder.".into());
    };
    if k >= s.shelf_groups.len() {
        return Err("That shelf folder is gone.".into());
    }
    if name_taken(s, &name, Some(k)) {
        return Err(format!("There's already a shelf folder named “{name}”."));
    }
    s.shelf_groups[k].name = name;
    Ok(())
}

/// What Copy here / Move here does.
#[derive(Debug, Default)]
pub struct Plan {
    pub ops: Vec<Op>,
    /// Files no longer there (left out).
    pub missing: usize,
    /// Files copied or moved.
    pub files: usize,
    /// Real folders the shelf folders become.
    pub folders: usize,
}

/// Copy/Move into `dest` of the view `spot` (None: everything — loose files
/// straight in, each shelf folder as `dest\<name>`; Some(k): that folder as
/// `dest\<name>`). Err when something would land inside itself.
pub fn plan(s: &Settings, spot: Spot, dest: &Path, mv: bool) -> Result<Plan, String> {
    let mut p = Plan::default();
    let mut batch = |sources: &[String], to: PathBuf, p: &mut Plan| -> Result<bool, String> {
        let (ok, gone): (Vec<PathBuf>, Vec<PathBuf>) = sources.iter().map(PathBuf::from).partition(|x| x.exists());
        p.missing += gone.len();
        if ok.is_empty() {
            return Ok(false);
        }
        if let Some(x) = ok.iter().find(|x| to.starts_with(x)) {
            return Err(format!("Can't put “{}” inside itself.", x.file_name().unwrap_or_default().to_string_lossy()));
        }
        p.files += ok.len();
        let sources = ok;
        p.ops.push(if mv { Op::Move { sources, dest: to } } else { Op::Copy { sources, dest: to } });
        Ok(true)
    };
    let groups: Vec<&ShelfGroup> = match spot {
        None => {
            batch(&s.shelf, dest.to_path_buf(), &mut p)?;
            s.shelf_groups.iter().collect()
        }
        Some(k) => s.shelf_groups.get(k).into_iter().collect(),
    };
    for g in groups {
        let name = clean_name(&g.name).unwrap_or_else(|| "Shelf folder".into());
        if batch(&g.items, dest.join(name), &mut p)? {
            p.folders += 1;
        }
    }
    Ok(p)
}

/// After Move here: what was moved leaves the shelf (`spot` None: all).
pub fn clear_moved(s: &mut Settings, spot: Spot) {
    match spot {
        None => {
            s.shelf.clear();
            s.shelf_groups.clear();
        }
        Some(k) if k < s.shelf_groups.len() => {
            s.shelf_groups.remove(k);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st() -> Settings {
        Settings::default()
    }

    #[test]
    fn add_move_remove() {
        let mut s = st();
        assert_eq!(add(&mut s, &[PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")], None), 2);
        assert_eq!(add(&mut s, &[PathBuf::from("c:\\A.TXT")], None), 0, "same file, other case");
        let k = new_group(&mut s);
        assert_eq!(s.shelf_groups[k].name, "New folder");
        assert_eq!(new_group(&mut s), 1);
        assert_eq!(s.shelf_groups[1].name, "New folder 2");
        // Adding into a folder takes it from the loose list.
        assert_eq!(add(&mut s, &[PathBuf::from("C:\\a.txt")], Some(0)), 1);
        assert_eq!(s.shelf, vec!["C:\\b.txt"]);
        assert_eq!(total(&s), 2);
        assert!(move_item(&mut s, None, 0, Some(1)));
        assert!(s.shelf.is_empty());
        assert!(move_item(&mut s, Some(1), 0, None));
        assert!(!move_item(&mut s, None, 5, Some(0)), "bad index");
        assert!(!move_item(&mut s, None, 0, Some(9)), "bad folder");
        assert!(remove_path(&mut s, "C:\\A.txt"));
        assert_eq!(total(&s), 1);
        assert_eq!(add(&mut s, &[], Some(7)), 0);
    }

    #[test]
    fn rename_rules() {
        let mut s = st();
        new_group(&mut s);
        new_group(&mut s);
        assert!(rename_group(&mut s, 0, "  Letters. ").is_ok());
        assert_eq!(s.shelf_groups[0].name, "Letters");
        assert!(rename_group(&mut s, 1, "letters").is_err(), "duplicate");
        assert!(rename_group(&mut s, 1, "???").is_err());
        assert!(rename_group(&mut s, 1, "con").is_err());
        assert!(rename_group(&mut s, 1, "a/b:c").is_ok());
        assert_eq!(s.shelf_groups[1].name, "abc");
        assert!(rename_group(&mut s, 1, "COM1").is_err());
        assert!(rename_group(&mut s, 1, "Combined").is_ok());
        assert!(rename_group(&mut s, 5, "x").is_err());
    }
    /// Real files: copy/move the shelf into folders, like the buttons do.
    #[cfg(windows)]
    #[test]
    fn copy_move_on_disk() {
        use std::fs;
        let root = std::env::temp_dir().join("xf-shelf-sim");
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let mk = |rel: &str, body: &str| {
            let p = src.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            p
        };
        let a = mk("Downloads\\a.txt", "a");
        let b = mk("Desktop\\b report.docx", "b");
        let l1 = mk("Documents\\letter one.txt", "l1");
        let l2 = mk("Documents\\old\\ደብዳቤ.txt", "l2");
        let m1 = mk("Work\\agenda.pdf", "m1");
        let notes_dir = src.join("Work\\Notes");
        mk("Work\\Notes\\n1.md", "n1");
        mk("Work\\Notes\\deep\\n2.md", "n2");
        let gone = src.join("Downloads\\deleted.mp4");
        let run = |ops: Vec<Op>| {
            crate::core::shell::init_thread(true);
            for op in ops {
                if let Op::Copy { dest, .. } | Op::Move { dest, .. } = &op {
                    fs::create_dir_all(dest).unwrap();
                }
                crate::core::fileops::run(&op).unwrap();
            }
        };
        let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_else(|_| "MISSING".into());

        let mut s = st();
        add(&mut s, &[a.clone(), b.clone(), gone.clone()], None);
        let letters = new_group(&mut s);
        rename_group(&mut s, letters, "Letters").unwrap();
        add(&mut s, &[l1.clone(), l2.clone()], Some(letters));
        let meeting = new_group(&mut s);
        rename_group(&mut s, meeting, "Meeting 12/5").unwrap(); // "/" dropped
        add(&mut s, &[m1.clone(), notes_dir.clone()], Some(meeting));
        new_group(&mut s); // empty: makes no folder

        // 1. Copy everything.
        let d1 = root.join("dest1");
        fs::create_dir_all(&d1).unwrap();
        let p = plan(&s, None, &d1, false).unwrap();
        assert_eq!((p.files, p.folders, p.missing), (6, 2, 1));
        run(p.ops);
        assert_eq!(read(d1.join("a.txt")), "a");
        assert_eq!(read(d1.join("b report.docx")), "b");
        assert_eq!(read(d1.join("Letters\\letter one.txt")), "l1");
        assert_eq!(read(d1.join("Letters\\ደብዳቤ.txt")), "l2");
        assert_eq!(read(d1.join("Meeting 125\\agenda.pdf")), "m1");
        assert_eq!(read(d1.join("Meeting 125\\Notes\\deep\\n2.md")), "n2");
        assert!(!d1.join("New folder").exists(), "empty shelf folder");
        assert!(a.exists() && l2.exists(), "copy keeps sources");
        assert_eq!(total(&s), 7, "copy keeps the shelf");

        // 2. One shelf folder into a place that already has that folder: merged.
        let d2 = root.join("dest2");
        fs::create_dir_all(d2.join("Letters")).unwrap();
        fs::write(d2.join("Letters\\already.txt"), "x").unwrap();
        let p = plan(&s, Some(letters), &d2, false).unwrap();
        assert_eq!((p.files, p.folders), (2, 1));
        run(p.ops);
        assert_eq!(read(d2.join("Letters\\already.txt")), "x");
        assert_eq!(read(d2.join("Letters\\letter one.txt")), "l1");
        assert!(!d2.join("a.txt").exists(), "only that folder");

        // 3. Into a folder inside a shelf item: refused.
        assert!(plan(&s, None, &notes_dir.join("deep"), false).is_err());
        assert!(plan(&s, Some(meeting), &notes_dir, true).is_err());
        assert!(plan(&s, Some(letters), &notes_dir, true).is_ok(), "other folder is fine");

        // 4. Move one shelf folder: files leave their places and the shelf.
        let d3 = root.join("dest3");
        fs::create_dir_all(&d3).unwrap();
        let p = plan(&s, Some(meeting), &d3, true).unwrap();
        run(p.ops);
        clear_moved(&mut s, Some(meeting));
        assert_eq!(read(d3.join("Meeting 125\\agenda.pdf")), "m1");
        assert_eq!(read(d3.join("Meeting 125\\Notes\\n1.md")), "n1");
        assert!(!m1.exists() && !notes_dir.exists(), "moved away");
        assert_eq!(s.shelf_groups.len(), 2);
        assert!(s.shelf_groups.iter().all(|g| g.name != "Meeting 125"));

        // 5. Move everything left (loose + Letters) to a new place.
        let d4 = root.join("dest4");
        fs::create_dir_all(&d4).unwrap();
        let p = plan(&s, None, &d4, true).unwrap();
        assert_eq!((p.files, p.folders, p.missing), (4, 1, 1));
        run(p.ops);
        clear_moved(&mut s, None);
        assert_eq!(total(&s), 0);
        assert!(s.shelf_groups.is_empty());
        assert_eq!(read(d4.join("a.txt")), "a");
        assert_eq!(read(d4.join("Letters\\ደብዳቤ.txt")), "l2");
        assert!(!a.exists() && !b.exists() && !l1.exists() && !l2.exists());

        // 6. Everything gone: nothing to do.
        let mut s = st();
        add(&mut s, &[gone.clone()], None);
        let p = plan(&s, None, &d4, false).unwrap();
        assert!(p.ops.is_empty());
        assert_eq!(p.missing, 1);

        // 7. Saved and loaded again.
        let mut s = st();
        add(&mut s, &[PathBuf::from("C:\\x.txt")], None);
        let k = new_group(&mut s);
        rename_group(&mut s, k, "Taxes").unwrap();
        add(&mut s, &[PathBuf::from("C:\\y.pdf")], Some(k));
        s.shelf_quiet = true;
        let text = toml::to_string(&s).unwrap();
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(back.shelf, s.shelf);
        assert_eq!(back.shelf_groups, s.shelf_groups);
        assert!(back.shelf_quiet);
        // Old settings without shelf folders still load.
        let old: Settings = toml::from_str("shelf = [\"C:\\\\a.txt\"]").unwrap();
        assert_eq!(old.shelf.len(), 1);
        assert!(old.shelf_groups.is_empty() && !old.shelf_quiet);

        let _ = fs::remove_dir_all(&root);
    }
}
