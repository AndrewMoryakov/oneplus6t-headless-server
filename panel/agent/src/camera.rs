//! Photos. The phone needs its own program for this: /opt/phone-camera/photo.sh takes one picture, puts it
//! into photos/ beside itself and ends with a line "photo FILE" or "error: REASON". If it can take pictures in other
//! ways too, a file "ways" beside it lists them, a line each: "ID LABEL". The ID becomes the program's second argument.
use crate::util::{confirmed, need_root, re, run, s, tail, R};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const PROGRAM: &str = "/opt/phone-camera/photo.sh";
const PHOTOS: &str = "/opt/phone-camera/photos";
const WAYS: &str = "/opt/phone-camera/ways";
/// a picture travels in one answer, so a stray huge file must not
const LARGEST: u64 = 24 << 20;

fn valid_name(name: &str) -> R<PathBuf> {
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

pub fn camera(_: &Value) -> R {
    let mut photos: Vec<Value> = std::fs::read_dir(PHOTOS).into_iter().flatten().flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?)))
        .filter(|(name, meta)| meta.is_file() && valid_name(name).is_ok())
        .map(|(name, meta)| json!({"name": name, "size": meta.len(), "time": meta.mtime()}))
        .collect();
    photos.sort_by_key(|p| -p["time"].as_i64().unwrap_or(0));
    photos.truncate(200);
    Ok(json!({"installed": Path::new(PROGRAM).is_file(), "photos": photos,
        "ways": ways().iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>()}))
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
    // an empty name lets the program choose one
    let done = if way.is_empty() { run(&["sh", PROGRAM], 220)? } else { run(&["sh", PROGRAM, "", &way], 220)? };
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

pub fn camera_delete(params: &Value) -> R {
    need_root()?;
    let name = s(params, "name");
    let path = valid_name(&name)?;
    confirmed(params, &name, "careful")?;
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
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
}
