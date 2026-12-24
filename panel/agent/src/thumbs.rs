//! Small pictures for the page's grid, so that it never has to fetch full ones. They are made on the phone: a full one
//! is 2 to 8 MB and everything shares one SSH link with the live readings. Each is made once, one at a time and at low
//! priority (the battery is old), and kept in a private folder below the user's home.
use crate::util::{home, inside, is_root, private_write, ACCOUNT, R};
use jpeg_decoder::{Decoder, PixelFormat};
use jpeg_encoder::{ColorType, Encoder};
use std::collections::HashSet;
use std::fs::{DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Mutex;

/// long side of a small picture
const SIDE: usize = 480;
/// more pixels than any camera of the phone gives: a header that claims more is not worth the memory
const MOST_PIXELS: usize = 40_000_000;
/// the folder, step by step below the home
const BELOW_HOME: [&str; 3] = [".cache", "phone-panel", "thumbs"];
/// one picture is made at a time, also where there is no folder to lock
static ONE: Mutex<()> = Mutex::new(());

/// The home to keep them in. Root under sudo keeps none: it would be writing where the user decides what is there.
pub fn keeper() -> Option<&'static Path> {
    (!is_root() || ACCOUNT.uid == 0).then(|| Path::new(home()))
}

/// The name one state of a photo is kept under: a replaced or still half-copied picture gets another.
pub fn key(name: &str, meta: &Metadata) -> String {
    format!("{}.{}-{}.jpg", name.trim_end_matches(".jpg"), meta.mtime(), meta.len())
}

/// A plain file of a sensible size, opened without following a link.
fn plain(path: impl AsRef<Path>) -> Option<(File, Metadata)> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= crate::camera::LARGEST).then_some((file, meta))
}

/// Width and height from the header, so that the page can keep room for a picture it has not got yet.
pub fn dimensions(path: &Path) -> Option<(u16, u16)> {
    let mut picture = Decoder::new(BufReader::new(plain(path)?.0));
    picture.read_info().ok()?;
    picture.info().map(|i| (i.width, i.height))
}

/// The folder, opened one step at a time and never through a link: root removes files in it (those of a deleted
/// photo), and the user could have put a link on the way that leads anywhere.
fn folder(home: &Path, make: bool) -> Option<File> {
    let mut folder = File::open(home).ok()?;
    for step in BELOW_HOME {
        let path = inside(&folder, step);
        if make {
            let _ = DirBuilder::new().mode(0o700).create(&path);
        }
        folder = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path).ok()?;
    }
    if make {
        let _ = folder.set_permissions(Permissions::from_mode(0o700));
    }
    Some(folder)
}

/// Held until the folder is closed, against every other thread and agent.
fn lock(folder: &File, how: libc::c_int) -> bool {
    unsafe { libc::flock(folder.as_raw_fd(), how) == 0 }
}

fn clear(folder: &File, unwanted: impl Fn(&str) -> bool) {
    for entry in std::fs::read_dir(inside(folder, ".")).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(&unwanted) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// What is left of photos that are gone or have changed goes too; `keep` names those of the photos there are.
pub fn sweep(home: &Path, keep: &HashSet<String>) {
    let Some(folder) = folder(home, false) else { return };
    // not while one is being written, and a listing does not wait for that: the next one sweeps
    if lock(&folder, libc::LOCK_EX | libc::LOCK_NB) {
        clear(&folder, |n| !keep.contains(n));
    }
}

/// What was kept of a deleted photo.
pub fn forget(home: &Path, name: &str) {
    let stem = format!("{}.", name.trim_end_matches(".jpg"));
    if let Some(folder) = folder(home, false) {
        clear(&folder, |n| n.starts_with(&stem));
    }
}

/// Each pixel of the smaller picture is the mean of the area it covers.
fn average(pixels: &[u8], from: (usize, usize), to: (usize, usize), channels: usize) -> Vec<u8> {
    // the source pixels under target pixel t along one side, and how much of each
    let under = |from: usize, to: usize, t: usize| {
        (t * from / to..((t + 1) * from).div_ceil(to)).map(move |i| (i, ((i + 1) * to).min((t + 1) * from) - (i * to).max(t * from)))
    };
    let area = from.0 * from.1;
    let mut small = Vec::with_capacity(to.0 * to.1 * channels);
    for y in 0..to.1 {
        for x in 0..to.0 {
            for c in 0..channels {
                let sum: usize = under(from.1, to.1, y)
                    .flat_map(|(j, high)| under(from.0, to.0, x).map(move |(i, wide)| pixels[(j * from.0 + i) * channels + c] as usize * high * wide))
                    .sum();
                small.push(((sum + area / 2) / area) as u8);
            }
        }
    }
    small
}

/// The picture with its long side at SIDE, as a JPEG. The decoder reduces it by 2, 4 or 8 on the way, which takes a
/// fraction of the time and memory of reading it whole (49 MB for 16 MP); the rest of the way is averaged.
fn reduce(jpeg: impl Read) -> Option<Vec<u8>> {
    let mut picture = Decoder::new(jpeg);
    picture.read_info().ok()?;
    let full = picture.info()?;
    if full.width as usize * full.height as usize > MOST_PIXELS {
        return None;
    }
    picture.scale(SIDE as u16, SIDE as u16).ok()?;
    let pixels = picture.decode().ok()?;
    let info = picture.info()?;
    let (channels, colour) = match info.pixel_format {
        PixelFormat::RGB24 => (3, ColorType::Rgb),
        PixelFormat::L8 => (1, ColorType::Luma),
        _ => return None,
    };
    let from = (info.width as usize, info.height as usize);
    let long = from.0.max(from.1);
    let to = if long <= SIDE { from } else { ((from.0 * SIDE / long).max(1), (from.1 * SIDE / long).max(1)) };
    let mut small = Vec::new();
    Encoder::new(&mut small, 75).encode(&average(&pixels, from, to, channels), to.0 as u16, to.1 as u16, colour).ok()?;
    Some(small)
}

/// The small picture of a photo: the kept one, or made now. Without a home nothing is kept.
pub fn small(photos: &Path, name: &str, home: Option<&Path>) -> R<Vec<u8>> {
    crate::camera::valid_name(name)?;
    let (photo, meta) = plain(photos.join(name)).ok_or("no such photo")?;
    let key = key(name, &meta);
    let folder = home.and_then(|h| folder(h, true));
    let kept = || {
        let (mut file, _) = plain(inside(folder.as_ref()?, &key))?;
        let mut jpeg = Vec::new();
        file.read_to_end(&mut jpeg).ok()?;
        Some(jpeg)
    };
    // a ready one is handed out at once; otherwise wait for the turn and look again
    if let Some(jpeg) = kept() {
        return Ok(jpeg);
    }
    let _turn = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(folder) = &folder {
        lock(folder, libc::LOCK_EX);
    }
    if let Some(jpeg) = kept() {
        return Ok(jpeg);
    }
    // this thread only: the live readings are answered by others
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
    let jpeg = reduce(BufReader::new(photo)).ok_or("the picture cannot be read")?;
    if let (Some(home), true) = (home, folder.is_some()) {
        let path = BELOW_HOME.iter().fold(home.to_path_buf(), |p, step| p.join(step)).join(&key);
        // a full disk must not lose the picture just made
        let _ = path.to_str().map(|p| private_write(p, &jpeg));
    }
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A home and a folder of photos of its own, removed at the end.
    struct Place(PathBuf);

    impl Place {
        fn new(tag: &str) -> Place {
            let dir = std::env::temp_dir().join(format!("pp-thumbs-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("photos")).unwrap();
            std::fs::create_dir_all(dir.join("home")).unwrap();
            Place(dir)
        }
        fn photos(&self) -> PathBuf {
            self.0.join("photos")
        }
        fn home(&self) -> PathBuf {
            self.0.join("home")
        }
        fn thumbs(&self) -> PathBuf {
            self.0.join("home/.cache/phone-panel/thumbs")
        }
        fn small(&self, name: &str) -> R<Vec<u8>> {
            small(&self.photos(), name, Some(&self.home()))
        }
        fn kept(&self) -> Vec<String> {
            crate::util::list(self.thumbs().to_str().unwrap())
        }
        /// Red in the top left quarter, blue elsewhere: a picture turned or stretched shows it.
        fn shoot(&self, name: &str, width: usize, height: usize) {
            let pixels: Vec<u8> = (0..height)
                .flat_map(|y| (0..width).flat_map(move |x| if x < width / 2 && y < height / 2 { [220, 20, 20] } else { [20, 20, 220] }))
                .collect();
            let mut jpeg = Vec::new();
            Encoder::new(&mut jpeg, 90).encode(&pixels, width as u16, height as u16, ColorType::Rgb).unwrap();
            std::fs::write(self.photos().join(name), jpeg).unwrap();
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn open(jpeg: &[u8]) -> (usize, usize, Vec<u8>) {
        let mut picture = Decoder::new(jpeg);
        let pixels = picture.decode().unwrap();
        let info = picture.info().unwrap();
        (info.width.into(), info.height.into(), pixels)
    }

    #[test]
    fn portrait_and_landscape_are_reduced_the_way_they_stand() {
        let place = Place::new("shapes");
        for (name, width, height, want) in [("wide.jpg", 1164, 874, (480, 360)), ("tall.jpg", 874, 1164, (360, 480)), ("tiny.jpg", 64, 48, (64, 48))] {
            place.shoot(name, width, height);
            assert_eq!(dimensions(&place.photos().join(name)), Some((width as u16, height as u16)));
            let (w, h, pixels) = open(&place.small(name).unwrap());
            assert_eq!((w, h), want, "{name}");
            let at = |x: usize, y: usize| &pixels[(y * w + x) * 3..][..3];
            assert!(at(w / 4, h / 4)[0] > 180 && at(w / 4, h / 4)[2] < 60, "{name} top left");
            for (x, y) in [(w * 3 / 4, h / 4), (w / 4, h * 3 / 4), (w * 3 / 4, h * 3 / 4)] {
                assert!(at(x, y)[2] > 180 && at(x, y)[0] < 60, "{name} at {x},{y}");
            }
        }
    }

    #[test]
    fn a_broken_file_a_wrong_name_and_a_link_are_refused() {
        let place = Place::new("refused");
        place.shoot("good.jpg", 640, 480);
        let whole = std::fs::read(place.photos().join("good.jpg")).unwrap();
        std::fs::write(place.photos().join("cut.jpg"), &whole[..whole.len() / 2]).unwrap();
        std::fs::write(place.photos().join("junk.jpg"), "not a picture").unwrap();
        std::fs::write(place.photos().join("empty.jpg"), "").unwrap();
        for broken in ["cut.jpg", "junk.jpg", "empty.jpg"] {
            assert_eq!(place.small(broken).unwrap_err(), "the picture cannot be read", "{broken}");
        }
        assert_eq!(dimensions(&place.photos().join("junk.jpg")), None);
        for wrong in ["", "../photos/good.jpg", "good.png", "good", "gone.jpg"] {
            assert_eq!(place.small(wrong).unwrap_err(), "no such photo", "{wrong:?}");
        }
        // a link is not a photo, wherever it leads
        std::os::unix::fs::symlink(place.photos().join("good.jpg"), place.photos().join("link.jpg")).unwrap();
        assert_eq!(place.small("link.jpg").unwrap_err(), "no such photo");
        assert_eq!(dimensions(&place.photos().join("link.jpg")), None);
        assert!(place.kept().is_empty());
    }

    #[test]
    fn it_is_made_once_kept_private_and_made_anew_for_a_changed_photo() {
        let place = Place::new("once");
        place.shoot("a.jpg", 640, 480);
        let made = place.small("a.jpg").unwrap();
        let kept = place.kept();
        assert_eq!(kept.len(), 1);
        let file = place.thumbs().join(&kept[0]);
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&place.thumbs()), mode(&file)), (0o700, 0o600));
        assert_eq!(std::fs::read(&file).unwrap(), made);
        // what is kept is what comes back: nothing is decoded again
        std::fs::write(&file, "from the folder").unwrap();
        assert_eq!(place.small("a.jpg").unwrap(), b"from the folder");
        place.shoot("a.jpg", 480, 640);
        assert_eq!(open(&place.small("a.jpg").unwrap()).1, 480);
        // without a home nothing is written
        let bare = Place::new("bare");
        bare.shoot("a.jpg", 64, 48);
        small(&bare.photos(), "a.jpg", None).unwrap();
        assert!(!bare.home().join(".cache").exists());
    }

    #[test]
    fn what_is_left_of_gone_photos_is_removed() {
        let place = Place::new("cleaned");
        for name in ["a.jpg", "a-sabre.jpg", "b.jpg"] {
            place.shoot(name, 64, 48);
            place.small(name).unwrap();
        }
        forget(&place.home(), "a.jpg");
        let kept = place.kept();
        assert!(kept.len() == 2 && kept[0].starts_with("a-sabre.") && kept[1].starts_with("b."), "{kept:?}");
        let meta = std::fs::metadata(place.photos().join("b.jpg")).unwrap();
        sweep(&place.home(), &HashSet::from([key("b.jpg", &meta)]));
        assert_eq!(place.kept(), [key("b.jpg", &meta)]);
    }

    #[test]
    fn a_link_on_the_way_is_never_followed() {
        let place = Place::new("links");
        place.shoot("a.jpg", 64, 48);
        // somebody else's folder, holding a file named just like a kept one
        let other = place.0.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("a.1-2.jpg"), "theirs").unwrap();
        std::fs::create_dir_all(place.home().join(".cache/phone-panel")).unwrap();
        std::os::unix::fs::symlink(&other, place.thumbs()).unwrap();
        // the picture is still made, but nothing is written or removed there
        place.small("a.jpg").unwrap();
        forget(&place.home(), "a.jpg");
        sweep(&place.home(), &HashSet::new());
        assert_eq!(crate::util::list(other.to_str().unwrap()), ["a.1-2.jpg"]);
        // nor is a link planted in place of a kept picture read
        std::fs::remove_file(place.thumbs()).unwrap();
        place.small("a.jpg").unwrap();
        let file = place.thumbs().join(&place.kept()[0]);
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(other.join("a.1-2.jpg"), &file).unwrap();
        assert_ne!(place.small("a.jpg").unwrap(), b"theirs");
        assert_eq!(std::fs::read(other.join("a.1-2.jpg")).unwrap(), b"theirs");
        assert!(!file.is_symlink());
    }
}
