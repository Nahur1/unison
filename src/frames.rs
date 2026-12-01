//! One frame of a video, as a picture for lists.
//!
//! A second, hidden libmpv decodes it: no window, no sound, no subtitles, no
//! scripts and no network. It writes a small image and is closed again.

use std::path::Path;
use std::time::{Duration, Instant};

use image::DynamicImage;

use crate::mpv::{Event, Mpv};

/// For all attempts on one file. A heavy or broken video keeps the film icon.
const LIMIT: Duration = Duration::from_secs(4);
/// Places to look, in percent, until a frame isn't nearly black or blank.
const SPOTS: [u32; 3] = [20, 40, 65];

/// `Err` means it took too long, which may go better another time.
pub fn grab(video: &Path, work: &Path) -> Result<Option<DynamicImage>, ()> {
    let deadline = Instant::now() + LIMIT;
    let _ = std::fs::remove_dir_all(work);
    if std::fs::create_dir_all(work).is_err() {
        return Ok(None);
    }
    let out = work.to_string_lossy().into_owned();
    let mpv = Mpv::headless(&[
        ("config", "no"),
        ("terminal", "no"),
        ("idle", "yes"),
        ("load-scripts", "no"),
        ("ytdl", "no"),
        ("osc", "no"),
        ("access-references", "no"),
        ("autoload-files", "no"),
        ("vo", "image"),
        ("vo-image-format", "png"),
        ("vo-image-outdir", &out),
        ("ao", "null"),
        ("aid", "no"),
        ("sid", "no"),
        ("osd-level", "0"),
        ("hwdec", "no"),
        ("vd-lavc-threads", "2"),
        ("untimed", "yes"),
        ("hr-seek", "no"),
        ("resume-playback", "no"),
        ("vf", "scale=256:-2"),
        ("frames", "1"),
    ]);
    let mpv = match mpv {
        Ok(m) => m,
        Err(e) => {
            eprintln!("unison: video covers unavailable: {e}");
            return Ok(None);
        }
    };
    let mut dim = None;
    for spot in SPOTS {
        mpv.set_string("start", &format!("{spot}%"));
        if mpv.command(&["loadfile", &video.to_string_lossy()]).is_err() {
            break;
        }
        if !finished(&mpv, deadline)? {
            break;
        }
        let Some(img) = newest_image(work) else { continue };
        if !is_blank(&img) {
            dim = Some(img);
            break;
        }
        dim = dim.or(Some(img));
    }
    drop(mpv);
    let _ = std::fs::remove_dir_all(work);
    Ok(dim)
}

/// Waits for the file to end. False if it could not be played.
fn finished(mpv: &Mpv, deadline: Instant) -> Result<bool, ()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(());
        }
        match mpv.wait_event(left.as_secs_f64().min(0.5)) {
            Some(Event::EndOfFile) => return Ok(true),
            Some(Event::FileError | Event::Shutdown) => return Ok(false),
            _ => {}
        }
    }
}

/// Read the frame and clear the folder for the next one.
fn newest_image(dir: &Path) -> Option<DynamicImage> {
    let file = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).max()?;
    let img = image::open(&file).ok();
    let _ = std::fs::remove_file(file);
    img
}

/// Nearly all one brightness: a fade, a black intro or a white flash.
fn is_blank(img: &DynamicImage) -> bool {
    let px = img.thumbnail(32, 32).to_luma8();
    let n = px.pixels().len().max(1) as f32;
    let mean = px.pixels().map(|p| p.0[0] as f32).sum::<f32>() / n;
    let spread = px.pixels().map(|p| (p.0[0] as f32 - mean).abs()).sum::<f32>() / n;
    mean < 14.0 || spread < 4.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_frames_are_recognised() {
        let black = DynamicImage::new_rgb8(64, 36);
        assert!(is_blank(&black));
        let busy = image::RgbImage::from_fn(64, 36, |x, _| image::Rgb([(x * 4) as u8; 3]));
        assert!(!is_blank(&DynamicImage::ImageRgb8(busy)));
    }

    /// The hidden player really writes a frame (needs libmpv).
    #[test]
    fn grabs_a_frame_and_survives_garbage() {
        let dir = std::env::temp_dir().join(format!("unison-frames-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = Path::new(env!("CARGO_MANIFEST_DIR")).join("mobile/tests/fixtures/film.mp4");
        let img = grab(&video, &dir.join("out")).unwrap().expect("a frame");
        assert_eq!(img.width(), 256);
        assert!(!dir.join("out").exists());
        let broken = dir.join("broken.mp4");
        std::fs::write(&broken, b"not a video").unwrap();
        assert!(grab(&broken, &dir.join("out")).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
