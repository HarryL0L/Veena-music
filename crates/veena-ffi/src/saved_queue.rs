//! The queue as it was when the app closed: its songs, the current one and
//! where it was, shuffle and repeat. Saved next to the library and put back
//! at start, paused, so closing Veena (or Android stopping it) loses nothing.

use std::path::Path;

use serde::{Deserialize, Serialize};
use veena_core::Repeat;
use veena_library::Entry;

const FORMAT: u32 = 1;

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedQueue {
    #[serde(default)]
    pub format: u32,
    #[serde(default)]
    pub tracks: Vec<Entry>,
    #[serde(default)]
    pub current: Option<usize>,
    #[serde(default)]
    pub position_ms: u64,
    /// The current song's length, when known (for the progress bar).
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub repeat: Repeat,
    #[serde(default)]
    pub shuffle: bool,
}

impl SavedQueue {
    /// The saved queue, or None if there is none or it cannot be read.
    pub fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        match serde_json::from_slice(&bytes) {
            Ok(saved) => Some(saved),
            Err(e) => {
                log::warn!(target: "veena", "saved queue unreadable, starting empty: {e}");
                None
            }
        }
    }

    /// Write atomically (a half-written file is never left behind).
    pub fn save(&self, path: &Path) {
        let mut copy = serde_json::to_value(self).unwrap_or_default();
        copy["format"] = FORMAT.into();
        let tmp = path.with_extension("json.tmp");
        let result = serde_json::to_vec(&copy)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&tmp, bytes))
            .and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e) = result {
            log::warn!(target: "veena", "could not save the queue: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veena_core::{Track, TrackId};

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("veena-queue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("queue.json");
        let saved = SavedQueue {
            format: FORMAT,
            tracks: vec![Entry {
                track: Track::new(TrackId::new("youtube", "abc"), "Song"),
                source: "YouTube Music".into(),
            }],
            current: Some(0),
            position_ms: 61_000,
            duration_ms: Some(200_000),
            repeat: Repeat::All,
            shuffle: true,
        };
        saved.save(&path);
        assert_eq!(SavedQueue::load(&path), Some(saved));
        // A damaged file is ignored, not fatal.
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(SavedQueue::load(&path), None);
        assert_eq!(SavedQueue::load(&dir.join("missing.json")), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
