//! Small covers for the Up Next list.
//!
//! Only rows on screen ask for one: the list's model is read row by row as it
//! scrolls. One worker makes them, newest request first, so adding a folder
//! with thousands of songs costs the same as adding ten. Each finished cover
//! is kept on disk, and the next time it is just a tiny JPEG to open.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::UNIX_EPOCH;

use image::{DynamicImage, RgbImage, imageops::FilterType};
use slint::{Image, Model, ModelNotify, ModelTracker, Rgba8Pixel, SharedPixelBuffer};

use crate::{TrackRow, meta};

/// Pixels: sharp at the 38px the list shows, even on a 2.5x screen.
const SIZE: u32 = 96;
const CORNER: f32 = 18.0;
/// More than fits on any screen; older requests have scrolled away.
const MAX_WAITING: usize = 64;
/// About 36 KB each.
const MAX_IN_MEMORY: usize = 400;
/// About 4 KB each on disk.
const MAX_ON_DISK: usize = 8000;

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Default)]
struct Queue {
    waiting: Mutex<Vec<PathBuf>>,
    wake: Condvar,
}

/// Covers already loaded, and the worker that loads the rest.
pub struct Thumbs {
    /// `None`: looked, and there is no cover.
    loaded: RefCell<HashMap<PathBuf, Option<Image>>>,
    order: RefCell<VecDeque<PathBuf>>,
    queue: Arc<Queue>,
}

impl Thumbs {
    /// `deliver` is called on the worker thread; false stops the worker.
    pub fn new(deliver: impl Fn(PathBuf, Option<Pixels>) -> bool + Send + 'static) -> Thumbs {
        let queue = Arc::new(Queue::default());
        let shared = queue.clone();
        std::thread::spawn(move || work(&shared, deliver));
        Thumbs { loaded: Default::default(), order: Default::default(), queue }
    }

    /// The cover if it is ready; otherwise asks for it and shows nothing yet.
    fn get(&self, path: &Path) -> Option<Image> {
        if let Some(known) = self.loaded.borrow().get(path) {
            return known.clone();
        }
        let mut waiting = self.queue.waiting.lock().unwrap();
        push_newest(&mut waiting, path);
        self.queue.wake.notify_one();
        None
    }

    pub fn insert(&self, path: PathBuf, pixels: Option<Pixels>) {
        let mut loaded = self.loaded.borrow_mut();
        let mut order = self.order.borrow_mut();
        if loaded.insert(path.clone(), pixels.map(Image::from_rgba8)).is_none() {
            order.push_back(path);
        }
        while order.len() > MAX_IN_MEMORY {
            if let Some(old) = order.pop_front() {
                loaded.remove(&old);
            }
        }
    }

    /// Look again next time: a link's picture has just been downloaded.
    pub fn forget(&self, path: &Path) {
        if self.loaded.borrow_mut().remove(path).is_some() {
            self.order.borrow_mut().retain(|p| p != path);
        }
    }
}

fn push_newest(waiting: &mut Vec<PathBuf>, path: &Path) {
    waiting.retain(|p| p != path);
    waiting.push(path.to_path_buf());
    if waiting.len() > MAX_WAITING {
        waiting.remove(0);
    }
}

fn work(queue: &Queue, deliver: impl Fn(PathBuf, Option<Pixels>) -> bool) {
    let dir = cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    prune(&dir, MAX_ON_DISK);
    // Songs of one album share a cover file: decode it once per burst.
    let mut folder: Option<(PathBuf, Option<RgbImage>)> = None;
    loop {
        let path = {
            let mut waiting = queue.waiting.lock().unwrap();
            loop {
                if let Some(p) = waiting.pop() {
                    break p;
                }
                folder = None;
                waiting = queue.wake.wait(waiting).unwrap();
            }
        };
        // A broken picture must not end the covers for the whole run.
        let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cover(&path, &dir, &mut folder))).ok().flatten();
        let pixels = img.map(|rgb| {
            let mut rgba = DynamicImage::ImageRgb8(rgb).to_rgba8();
            meta::round_corners(&mut rgba, CORNER);
            meta::to_buffer(&rgba)
        });
        if !deliver(path, pixels) {
            return;
        }
    }
}

fn cache_dir() -> PathBuf {
    crate::profile::cache_dir().join("thumbs")
}

fn hash(of: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    of.hash(&mut h);
    h.finish()
}

fn stamp(p: &Path) -> Option<(u128, u64)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos(), m.len()))
}

/// From the disk cache, or made from the file and put there.
fn cover(path: &Path, dir: &Path, folder: &mut Option<(PathBuf, Option<RgbImage>)>) -> Option<RgbImage> {
    if crate::library::is_link(path) {
        // Never downloads: shows up once the link has been played.
        return image::open(meta::link_thumbnail_file(path)).ok().map(shrink);
    }
    // Retagging a file changes its stamp, so it gets a fresh cover.
    let key = (path, stamp(path)?);
    let file = dir.join(format!("{:016x}.jpg", hash(key)));
    if let Ok(img) = image::open(&file) {
        return Some(img.to_rgb8());
    }
    // "No cover" is remembered too, until something in the folder changes.
    let parent = path.parent()?.to_path_buf();
    let none = dir.join(format!("{:016x}.none", hash((key, stamp(&parent)))));
    if none.exists() {
        return None;
    }
    let mut found = meta::embedded_cover(path).map(shrink);
    if found.is_none() && crate::library::is_video(path) {
        // Took too long: show the icon for now, but try again another day.
        found = crate::frames::grab(path, &dir.join("frame")).ok()?.map(shrink);
    }
    let found = found.or_else(|| {
        if folder.as_ref().is_none_or(|(d, _)| *d != parent) {
            *folder = Some((parent, meta::folder_cover(path).map(shrink)));
        }
        folder.as_ref().and_then(|(_, img)| img.clone())
    });
    match &found {
        Some(img) => save(img, &file),
        None => {
            let _ = std::fs::write(&none, b"");
        }
    }
    found
}

fn shrink(img: DynamicImage) -> RgbImage {
    img.resize_to_fill(SIZE, SIZE, FilterType::Triangle).to_rgb8()
}

/// Written aside and renamed, so a crash never leaves half a picture.
fn save(img: &RgbImage, file: &Path) {
    let part = file.with_extension("part");
    let mut bytes = Vec::new();
    let done = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(img)
        .is_ok()
        && std::fs::write(&part, &bytes).is_ok()
        && std::fs::rename(&part, file).is_ok();
    if !done {
        let _ = std::fs::remove_file(&part);
    }
}

/// Keep the folder from growing forever: the oldest covers go first.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort();
    for (_, p) in &files[..files.len() - keep] {
        let _ = std::fs::remove_file(p);
    }
}

/// The Up Next rows. A row's cover is looked up when the row is drawn.
pub struct QueueModel {
    rows: RefCell<Vec<TrackRow>>,
    paths: Vec<PathBuf>,
    thumbs: std::rc::Rc<Thumbs>,
    notify: ModelNotify,
}

impl QueueModel {
    pub fn new(rows: Vec<TrackRow>, paths: Vec<PathBuf>, thumbs: std::rc::Rc<Thumbs>) -> QueueModel {
        QueueModel { rows: RefCell::new(rows), paths, thumbs, notify: ModelNotify::default() }
    }

    /// Redraw the rows of a file whose cover has arrived.
    pub fn cover_changed(&self, path: &Path) {
        for (i, p) in self.paths.iter().enumerate() {
            if p == path {
                self.notify.row_changed(i);
            }
        }
    }
}

impl Model for QueueModel {
    type Data = TrackRow;

    fn row_count(&self) -> usize {
        self.paths.len()
    }

    fn row_data(&self, i: usize) -> Option<TrackRow> {
        let mut row = self.rows.borrow().get(i)?.clone();
        if let Some(cover) = self.thumbs.get(&self.paths[i]) {
            row.cover = cover;
            row.has_cover = true;
        }
        Some(row)
    }

    fn set_row_data(&self, i: usize, data: TrackRow) {
        if let Some(row) = self.rows.borrow_mut().get_mut(i) {
            *row = data;
        } else {
            return;
        }
        self.notify.row_changed(i);
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("unison-thumbs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("music")).unwrap();
        std::fs::create_dir_all(d.join("cache")).unwrap();
        d
    }

    #[test]
    fn newest_request_wins_and_old_ones_drop() {
        let mut w = Vec::new();
        for i in 0..MAX_WAITING + 5 {
            push_newest(&mut w, Path::new(&format!("/{i}")));
        }
        assert_eq!(w.len(), MAX_WAITING);
        assert_eq!(w[0], PathBuf::from("/5"));
        push_newest(&mut w, Path::new("/5"));
        assert_eq!(w.len(), MAX_WAITING);
        assert_eq!(w.last().unwrap(), &PathBuf::from("/5"));
    }

    #[test]
    fn cover_is_cached_and_missing_cover_is_noticed_later() {
        let d = scratch("cache");
        let song = d.join("music/a.mp3");
        std::fs::write(&song, b"not really music").unwrap();
        assert!(cover(&song, &d.join("cache"), &mut None).is_none());
        assert_eq!(std::fs::read_dir(d.join("cache")).unwrap().count(), 1);

        // Coarse file clocks: make sure the folder's stamp moves on.
        std::thread::sleep(std::time::Duration::from_millis(30));
        let art = RgbImage::from_pixel(300, 200, image::Rgb([200, 40, 40]));
        art.save(d.join("music/cover.png")).unwrap();
        let first = cover(&song, &d.join("cache"), &mut None).expect("folder cover");
        assert_eq!(first.dimensions(), (SIZE, SIZE));

        // Served from disk: the source is gone, the cover is not.
        std::fs::remove_file(d.join("music/cover.png")).unwrap();
        assert!(cover(&song, &d.join("cache"), &mut None).is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_keeps_the_newest() {
        let d = scratch("prune").join("cache");
        for i in 0..6 {
            std::fs::write(d.join(format!("{i}.jpg")), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        prune(&d, 2);
        let mut left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, ["4.jpg", "5.jpg"]);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }
}
