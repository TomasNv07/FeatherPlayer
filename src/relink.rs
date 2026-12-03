//! Keeps a clip's info (likes, stars, trims, speed, audio choices, cloud record) when the
//! clip is renamed or moved outside the app (Rust only).
//!
//! Every scan, clips that have info are written to `<data>\rs_clip_index.json`
//! (path -> [size, mtime]). Info whose clip is gone ("orphans", only when the old path's drive
//! is there, so an unplugged drive loses nothing) is moved to a scanned clip that has no
//! info of its own, when exactly one matches:
//! 1. same size and modified time (within 2 s, FAT keeps 2 s) as the indexed old file: a rename;
//! 2. else the same file name (case ignored), and the same size when the old size is known:
//!    a move to another folder.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::prefs::data_dir;

/// path -> (size, mtime)
pub type Index = HashMap<String, (u64, f64)>;

fn index_file() -> PathBuf {
    data_dir().join("rs_clip_index.json")
}

pub fn load_index() -> Index {
    let Ok(text) = std::fs::read_to_string(index_file()) else { return Index::new() };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) else { return Index::new() };
    m.into_iter()
        .filter_map(|(p, v)| {
            let a = v.as_array()?;
            Some((p, (a.first()?.as_u64()?, a.get(1)?.as_f64()?)))
        })
        .collect()
}

pub fn save_index(idx: &Index) {
    let mut v: Vec<(&String, &(u64, f64))> = idx.iter().collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    let m: Map<String, Value> = v.into_iter().map(|(p, (s, t))| (p.clone(), json!([s, t]))).collect();
    let _ = std::fs::create_dir_all(data_dir());
    let tmp = index_file().with_extension("json.tmp");
    if std::fs::write(&tmp, Value::Object(m).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, index_file());
    }
}

/// The path's drive (or UNC share) root, like `D:\`.
fn root_of(path: &str) -> Option<std::ffi::OsString> {
    match Path::new(path).components().next() {
        Some(Component::Prefix(p)) => {
            let mut root = p.as_os_str().to_owned();
            root.push("\\");
            Some(root)
        }
        _ => None,
    }
}

/// Info keys whose file is gone while its drive is there.
pub fn orphans<'a>(with_info: impl Iterator<Item = &'a String>, scanned: &HashSet<&str>) -> Vec<String> {
    let mut roots: HashMap<std::ffi::OsString, bool> = HashMap::new();
    let mut out: Vec<String> = with_info
        .filter(|k| !scanned.contains(k.as_str()))
        .filter(|k| root_of(k).is_some_and(|r| *roots.entry(r.clone()).or_insert_with(|| Path::new(&r).exists())))
        .filter(|k| !Path::new(k.as_str()).exists())
        .cloned()
        .collect();
    out.sort();
    out.dedup();
    out
}

fn base_lower(p: &str) -> String {
    p.rsplit(['\\', '/']).next().unwrap_or(p).to_lowercase()
}

/// Old path -> new path. `orphans`: (path, indexed size+mtime); `candidates`: scanned clips
/// without info (path, size, mtime). Only one-to-one matches are taken.
pub fn find_moves(orphans: &[(String, Option<(u64, f64)>)], candidates: &[(String, u64, f64)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut used_o: HashSet<usize> = HashSet::new();
    let mut used_c: HashSet<usize> = HashSet::new();
    let same_file = |a: (u64, f64), c: &(String, u64, f64)| a.0 == c.1 && (a.1 - c.2).abs() <= 2.0;

    // 1. size + modified time
    let mut by_c: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut by_o: HashMap<usize, Vec<usize>> = HashMap::new();
    for (oi, (_, known)) in orphans.iter().enumerate() {
        let Some(k) = known else { continue };
        for (ci, c) in candidates.iter().enumerate() {
            if same_file(*k, c) {
                by_o.entry(oi).or_default().push(ci);
                by_c.entry(ci).or_default().push(oi);
            }
        }
    }
    for (oi, cs) in &by_o {
        if let [ci] = cs[..] {
            if by_c[&ci].len() == 1 {
                used_o.insert(*oi);
                used_c.insert(ci);
                out.push((orphans[*oi].0.clone(), candidates[ci].0.clone()));
            }
        }
    }

    // 2. same file name
    let mut c_names: HashMap<String, Vec<usize>> = HashMap::new();
    for (ci, c) in candidates.iter().enumerate() {
        if !used_c.contains(&ci) {
            c_names.entry(base_lower(&c.0)).or_default().push(ci);
        }
    }
    let mut o_names: HashMap<String, usize> = HashMap::new();
    for (oi, (p, _)) in orphans.iter().enumerate() {
        if !used_o.contains(&oi) {
            *o_names.entry(base_lower(p)).or_default() += 1;
        }
    }
    for (oi, (p, known)) in orphans.iter().enumerate() {
        if used_o.contains(&oi) {
            continue;
        }
        let name = base_lower(p);
        if o_names[&name] != 1 {
            continue;
        }
        let Some([ci]) = c_names.get(&name).map(|v| &v[..]) else { continue };
        if known.is_some_and(|k| k.0 != candidates[*ci].1) {
            continue;
        }
        out.push((p.clone(), candidates[*ci].0.clone()));
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_and_move_are_matched() {
        let orphans = vec![
            ("D:/Clips\\Valorant 2026-01-01.mkv".to_owned(), Some((100, 50.0))), // renamed
            ("D:/Clips\\Apex 2026-01-02.mkv".to_owned(), None),                  // moved, old info
            ("D:/Clips\\Gone.mkv".to_owned(), Some((7, 1.0))),                   // deleted
        ];
        let cands = vec![
            ("D:/Clips\\Ace clutch.mkv".to_owned(), 100, 51.0),
            ("E:/Best\\apex 2026-01-02.mkv".to_owned(), 5, 9.0),
            ("D:/Clips\\Other.mkv".to_owned(), 8, 1.0),
        ];
        let m = find_moves(&orphans, &cands);
        assert_eq!(
            m,
            vec![
                ("D:/Clips\\Apex 2026-01-02.mkv".to_owned(), "E:/Best\\apex 2026-01-02.mkv".to_owned()),
                ("D:/Clips\\Valorant 2026-01-01.mkv".to_owned(), "D:/Clips\\Ace clutch.mkv".to_owned()),
            ]
        );
    }

    #[test]
    fn orphans_need_a_missing_file_on_a_present_drive() {
        let dir = std::env::temp_dir().join(format!("fp_relink_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.to_string_lossy().replace('\\', "/");
        let here = format!("{base}\\here.mkv");
        let scanned_one = format!("{base}\\scanned.mkv");
        let gone = format!("{base}\\gone.mkv");
        std::fs::write(&here, b"x").unwrap();
        // a drive letter that isn't there (unplugged): its clips keep their info as it is
        let unplugged = (b'B'..=b'Z').map(|l| format!("{}:\\", l as char)).find(|r| !Path::new(r).exists()).map(|r| format!("{r}Clips\\a.mkv"));
        let mut keys = vec![here.clone(), scanned_one.clone(), gone.clone()];
        keys.extend(unplugged);
        let scanned: HashSet<&str> = [scanned_one.as_str()].into_iter().collect();
        assert_eq!(orphans(keys.iter(), &scanned), vec![gone]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ambiguous_matches_are_skipped() {
        // two new files look like the same old one
        let orphans = vec![("D:/a.mkv".to_owned(), Some((100, 50.0)))];
        let cands = vec![("D:/b.mkv".to_owned(), 100, 50.0), ("D:/c.mkv".to_owned(), 100, 50.5)];
        assert!(find_moves(&orphans, &cands).is_empty());
        // same name but a different size than the old file had
        let orphans = vec![("D:/x\\a.mkv".to_owned(), Some((100, 50.0)))];
        let cands = vec![("D:/y\\a.mkv".to_owned(), 999, 70.0)];
        assert!(find_moves(&orphans, &cands).is_empty());
    }
}

#[cfg(test)]
mod real {
    use super::*;
    use crate::prefs::{read_settings, Prefs};

    /// What the first scan would relink with the real data (read-only):
    /// `cargo test --release -- --ignored real_relink_dry_run --nocapture`
    #[test]
    #[ignore]
    fn real_relink_dry_run() {
        let p = Prefs::load();
        let st = read_settings();
        let mut info: HashSet<String> = p.info_keys().cloned().collect();
        for k in ["clip_audio_tracks", "clip_audio_volumes", "clip_speeds"] {
            if let Some(m) = st.get(k).and_then(|v| v.as_object()) {
                info.extend(m.keys().cloned());
            }
        }
        if let Some(a) = st.get("start_from_beginning_clips").and_then(|v| v.as_array()) {
            info.extend(a.iter().filter_map(|x| x.as_str().map(str::to_owned)));
        }
        let rec: Map<String, Value> = std::fs::read_to_string(data_dir().join("cloud_copied.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        info.extend(rec.keys().cloned());
        let mut clips = Vec::new();
        for f in &p.checked_folders {
            crate::scanner::scan_dir(f, &mut clips);
        }
        let scanned: HashSet<&str> = clips.iter().map(|c| c.path.as_str()).collect();
        let orph = orphans(info.iter(), &scanned);
        let idx = load_index();
        let o: Vec<(String, Option<(u64, f64)>)> = orph
            .iter()
            .map(|k| (k.clone(), idx.get(k).copied().or_else(|| rec.get(k).and_then(|r| Some((r.get(0)?.as_u64()?, r.get(1)?.as_f64()?))))))
            .collect();
        let cands: Vec<(String, u64, f64)> = clips.iter().filter(|c| !info.contains(&c.path)).map(|c| (c.path.clone(), c.size, c.mtime)).collect();
        println!("{} with info, {} scanned, {} orphans, {} candidates", info.len(), clips.len(), orph.len(), cands.len());
        for (a, b) in find_moves(&o, &cands) {
            println!("{a}\n  -> {b}");
        }
    }
}
