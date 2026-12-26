//! Photos. The phone needs its own program for this: /opt/phone-camera/photo.sh takes one picture, puts it
//! into photos/ beside itself and ends with a line "photo FILE" or "error: REASON". If it can take pictures in other
//! ways too, a file "ways" beside it lists them, a line each: "ID LABEL". The ID becomes the program's second argument.
//! If it can light up the dark, a file "lamp" beside it says when: "off", "focus" (while the lens looks) or "picture"
//! (to the end of the picture). The page changes the word; without the file it offers no such choice.
//! The same with a file "mode": how a picture is taken when no way is asked for, the phone's own keys included:
//! "plain", "sabre", "hdr" (a few much darker frames save what is very bright) or "mixed" (a few longer ones for the shadows).
//! The page shows the photos as a grid of small pictures, see thumbs.rs.
use crate::manage::own_unit;
use crate::thumbs;
use crate::util::{confirmed, home, need_root, random, re, run, s, tail, R};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

const PROGRAM: &str = "/opt/phone-camera/photo.sh";
const PHOTOS: &str = "/opt/phone-camera/photos";
const WAYS: &str = "/opt/phone-camera/ways";
const LAMP: &str = "/opt/phone-camera/lamp";
const LAMPS: [&str; 3] = ["off", "focus", "picture"];
const MODE: &str = "/opt/phone-camera/mode";
const MODES: [&str; 4] = ["plain", "sabre", "hdr", "mixed"];
/// a picture travels in one answer, so a stray huge file must not
pub const LARGEST: u64 = 24 << 20;
/// width and height already read from the headers, by the name the small picture is kept under
static SIZES: LazyLock<Mutex<HashMap<String, (u16, u16)>>> = LazyLock::new(Default::default);

pub fn valid_name(name: &str) -> R<PathBuf> {
    if !re(r"^[A-Za-z0-9_-]{1,80}\.jpg$").is_match(name) {
        return Err("no such photo".into());
    }
    Ok(Path::new(PHOTOS).join(name))
}

fn ways() -> Vec<(String, String)> {
    let known = re(r"^([a-z0-9-]{1,20}) (\S.{0,39})$");
    std::fs::read_to_string(WAYS).unwrap_or_default().lines().take(8)
        .filter_map(|l| known.captures(l.trim()).map(|c| (c[1].to_owned(), c[2].to_owned())))
        .collect()
}

/// The word a setting file holds; an unknown one reads as the first. None: this camera program has no such setting
fn setting(file: &Path, words: &[&'static str]) -> Option<&'static str> {
    let text = std::fs::read_to_string(file).ok()?;
    Some(words.iter().copied().find(|w| *w == text.trim()).unwrap_or(words[0]))
}

pub fn camera_lamp(params: &Value) -> R {
    need_root()?;
    choose(Path::new(LAMP), &LAMPS, &s(params, "lamp"), "the lamp")
}

pub fn camera_mode(params: &Value) -> R {
    need_root()?;
    choose(Path::new(MODE), &MODES, &s(params, "mode"), "modes")
}

fn choose(file: &Path, words: &[&'static str], word: &str, what: &str) -> R {
    if !words.contains(&word) {
        return Err(format!("no such setting of {what}"));
    }
    if setting(file, words).is_none() {
        return Err(format!("this camera program does not use {what}"));
    }
    let new = file.with_extension("new");
    std::fs::write(&new, format!("{word}\n")).and_then(|_| std::fs::rename(&new, file)).map_err(|e| e.to_string())?;
    Ok(json!(true))
}

/// The photos there are, newest first. A link is not one.
fn shots(dir: &Path) -> std::io::Result<Vec<(String, Metadata)>> {
    let mut shots: Vec<_> = std::fs::read_dir(dir)?.flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?)))
        .filter(|(name, meta)| meta.is_file() && valid_name(name).is_ok())
        .collect();
    shots.sort_by(|a, b| (b.1.mtime(), &b.0).cmp(&(a.1.mtime(), &a.0)));
    shots.truncate(200);
    Ok(shots)
}

pub fn camera(_: &Value) -> R {
    let found = shots(Path::new(PHOTOS));
    // photos also go by other hands than the page's; not when the folder could not be read
    if let (Ok(found), Some(home)) = (&found, thumbs::keeper()) {
        thumbs::sweep(home, &found.iter().map(|(name, meta)| thumbs::key(name, meta)).collect());
    }
    let mut sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
    if sizes.len() > 1000 {
        sizes.clear();
    }
    let photos: Vec<Value> = found.unwrap_or_default().iter().map(|(name, meta)| {
        let mut photo = json!({"name": name, "size": meta.len(), "time": meta.mtime()});
        let key = thumbs::key(name, meta);
        if let Some((width, height)) = sizes.get(&key).copied().or_else(|| thumbs::dimensions(&Path::new(PHOTOS).join(name))) {
            sizes.insert(key, (width, height));
            photo["width"] = json!(width);
            photo["height"] = json!(height);
        }
        photo
    }).collect();
    Ok(json!({"installed": Path::new(PROGRAM).is_file(), "photos": photos, "lamp": setting(Path::new(LAMP), &LAMPS), "mode": setting(Path::new(MODE), &MODES),
        "ways": ways().iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>()}))
}

/// A picture is taken in a unit of its own: as a child of the SSH session it dies with it (Lock, signing out, a restart
/// of the panel), the picture is lost and the lamp may stay lit. The name is new each time, so that it is photo.sh that
/// answers "busy". At the time limit the whole unit is stopped, so that nothing goes on beside the next picture.
fn shot(way: &str, number: u64) -> Vec<String> {
    // an empty name lets the program choose one
    let mut args = vec!["sh", PROGRAM];
    if !way.is_empty() {
        args.extend(["", way]);
    }
    own_unit(&format!("phone-panel-photo-{number}.service"), "Photo asked for in the phone panel",
        &["RuntimeMaxSec=220", "TimeoutStopSec=5"], "/root", &args)
}

pub fn camera_shoot(params: &Value) -> R {
    need_root()?;
    let way = s(params, "way");
    if !way.is_empty() && !ways().iter().any(|(id, _)| *id == way) {
        return Err("no such way of taking a picture".into());
    }
    // it runs as root: nobody else may be able to change it
    let meta = std::fs::metadata(PROGRAM).map_err(|_| "the camera program is not installed")?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err("the camera program must belong to root and be writable by root only".into());
    }
    let words = shot(&way, u64::from_le_bytes(random()?));
    // longer than the unit may run, shorter than the server waits
    let done = run(&words.iter().map(String::as_str).collect::<Vec<_>>(), 228)?;
    let last = done.out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if let Some(name) = last.strip_prefix("photo ").and_then(|p| Path::new(p).file_name()).and_then(|n| n.to_str()) {
        valid_name(name)?;
        return Ok(json!({"name": name}));
    }
    Err(last.strip_prefix("error: ").map(str::to_owned).unwrap_or_else(|| format!("no picture: {}", tail(done.err.trim(), 300))))
}

pub fn camera_photo(params: &Value) -> R {
    let path = valid_name(&s(params, "name"))?;
    // a link out of the directory is not a photo
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "no such photo")?;
    if !meta.is_file() || meta.len() > LARGEST {
        return Err("no such photo".into());
    }
    Ok(json!({"jpeg": STANDARD.encode(std::fs::read(path).map_err(|e| e.to_string())?)}))
}

pub fn camera_thumb(params: &Value) -> R {
    let jpeg = thumbs::small(Path::new(PHOTOS), &s(params, "name"), thumbs::keeper())?;
    Ok(json!({"jpeg": STANDARD.encode(jpeg)}))
}

pub fn camera_delete(params: &Value) -> R {
    need_root()?;
    let name = s(params, "name");
    let path = valid_name(&name)?;
    confirmed(params, &name, "careful")?;
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    // its small picture goes with it
    thumbs::forget(Path::new(home()), &name);
    Ok(json!(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_photo_name_cannot_lead_elsewhere() {
        assert!(valid_name("20261223-034500.jpg").is_ok());
        for bad in ["", "../x.jpg", "a/b.jpg", ".jpg", "x.png", "x.jpg\n", "x.jpg.sh"] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_photo_is_taken_in_a_unit_of_its_own() {
        let words = shot("light", 7).join(" ");
        assert!(words.starts_with("systemd-run "), "{words}");
        for part in [" --unit phone-panel-photo-7.service ", " --property RuntimeMaxSec=220 ", " --property TimeoutStopSec=5 "] {
            assert!(words.contains(part), "{words}");
        }
        assert!(words.ends_with(&format!(" -- sh {PROGRAM}  light")), "{words}");
        assert!(shot("", 8).join(" ").ends_with(&format!(" -- sh {PROGRAM}")));
    }

    #[test]
    fn a_setting_is_changed_only_where_there_is_one() {
        let dir = std::env::temp_dir().join(format!("pp-setting-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, words) in [("lamp", &LAMPS[..]), ("mode", &MODES[..])] {
            let file = dir.join(name);
            assert_eq!(setting(&file, words), None);
            assert!(choose(&file, words, words[1], name).is_err() && !file.exists());
            std::fs::write(&file, "nonsense\n").unwrap();
            assert_eq!(setting(&file, words), Some(words[0]));
            assert!(choose(&file, words, words[2], name).is_ok());
            assert_eq!(setting(&file, words), Some(words[2]));
            assert!(choose(&file, words, "always", name).is_err());
            assert_eq!(setting(&file, words), Some(words[2]));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_list_is_newest_first_and_holds_photos_only() {
        let dir = std::env::temp_dir().join(format!("pp-list-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder.jpg")).unwrap();
        for (name, age) in [("old.jpg", 100), ("new.jpg", 1), ("notes.txt", 0)] {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age)).unwrap();
        }
        std::os::unix::fs::symlink(dir.join("new.jpg"), dir.join("link.jpg")).unwrap();
        let found: Vec<String> = shots(&dir).unwrap().into_iter().map(|p| p.0).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, ["new.jpg", "old.jpg"]);
        assert!(shots(&dir).is_err());
    }
}
