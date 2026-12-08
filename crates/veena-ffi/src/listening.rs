//! Measures how long each song is actually listened to, for Wrapped.

use std::time::Duration;

use veena_library::Entry;

/// A song counts as played after this long (or half of it, if shorter).
const PLAY_COUNTS_AFTER: Duration = Duration::from_secs(30);
/// Listening time is saved at least this often while playing.
const SAVE_EVERY: Duration = Duration::from_secs(60);
/// Position steps larger than this are seeks, not listening.
const LARGEST_STEP: Duration = Duration::from_secs(3);

/// Listening to save: the song, milliseconds, and whether it became a play.
pub(crate) type Heard = (Entry, u64, bool);

#[derive(Default)]
pub(crate) struct Listening {
    entry: Option<Entry>,
    needed: Duration,
    last: Duration,
    listened: Duration,
    pending: Duration,
    counted: bool,
    new_play: bool,
}

impl Listening {
    /// A new song started; returns what is left to save of the last one.
    pub(crate) fn start(&mut self, entry: Entry) -> Option<Heard> {
        let left = self.take();
        let needed = entry
            .track
            .duration
            .filter(|d| !d.is_zero())
            .map_or(PLAY_COUNTS_AFTER, |d| (d / 2).min(PLAY_COUNTS_AFTER));
        *self = Self {
            entry: Some(entry),
            needed,
            ..Self::default()
        };
        left
    }

    /// The song's length became known (local files often learn it only
    /// once playing).
    pub(crate) fn duration(&mut self, duration: Option<Duration>) {
        if let Some(d) = duration.filter(|d| !d.is_zero()) {
            self.needed = (d / 2).min(PLAY_COUNTS_AFTER);
        }
    }

    /// The playing song reached `position`. Returns listening to save when
    /// the song just became a play, or now and then.
    pub(crate) fn position(&mut self, position: Duration) -> Option<Heard> {
        let previous = std::mem::replace(&mut self.last, position);
        if position < previous {
            // Back at the start (repeat one, or played again): a new play.
            if position < LARGEST_STEP && self.counted {
                self.listened = Duration::ZERO;
                self.counted = false;
            }
            return None;
        }
        let step = position - previous;
        if step.is_zero() || step > LARGEST_STEP {
            return None;
        }
        self.listened += step;
        self.pending += step;
        if !self.counted && self.listened >= self.needed {
            self.counted = true;
            self.new_play = true;
            return self.take();
        }
        if self.pending >= SAVE_EVERY {
            return self.take();
        }
        None
    }

    /// Whatever hasn't been saved yet (on pause and stop).
    pub(crate) fn take(&mut self) -> Option<Heard> {
        let entry = self.entry.clone()?;
        if self.pending.is_zero() && !self.new_play {
            return None;
        }
        let heard = (entry, self.pending.as_millis() as u64, self.new_play);
        self.pending = Duration::ZERO;
        self.new_play = false;
        Some(heard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veena_core::{Track, TrackId};

    fn song(seconds: u64) -> Entry {
        let mut track = Track::new(TrackId::new("test", "a"), "a");
        track.duration = Some(Duration::from_secs(seconds));
        Entry {
            track,
            source: "Test".into(),
        }
    }

    /// Play from `from` to `to` seconds in half-second steps.
    fn play(l: &mut Listening, from: u64, to: u64) -> Vec<Heard> {
        (from * 2..=to * 2)
            .filter_map(|half| l.position(Duration::from_millis(half * 500)))
            .collect()
    }

    #[test]
    fn counts_a_play_after_thirty_seconds() {
        let mut l = Listening::default();
        assert!(l.start(song(200)).is_none());
        let heard = play(&mut l, 0, 29);
        assert!(heard.is_empty());
        let heard = play(&mut l, 30, 31);
        assert_eq!(heard.len(), 1);
        assert_eq!((heard[0].1, heard[0].2), (30_000, true));
        // The rest is saved later, without another play.
        play(&mut l, 32, 40);
        let (_, ms, again) = l.take().unwrap();
        assert_eq!((ms, again), (10_000, false));
        assert!(l.take().is_none());
    }

    #[test]
    fn seeks_are_not_listening_and_short_songs_need_half() {
        let mut l = Listening::default();
        l.start(song(20));
        l.position(Duration::from_secs(0));
        l.position(Duration::from_secs(15)); // a seek
        let heard = play(&mut l, 15, 20);
        assert!(heard.is_empty(), "5 s listened is less than half of 20 s");
        let heard = play(&mut l, 0, 6); // back to the start
        assert_eq!(heard.len(), 1);
        assert!(heard[0].2);
    }

    #[test]
    fn repeating_a_song_counts_again() {
        let mut l = Listening::default();
        l.start(song(60));
        let first = play(&mut l, 0, 60);
        let again = play(&mut l, 0, 40);
        let plays = first.iter().chain(&again).filter(|h| h.2).count();
        assert_eq!(plays, 2);
        // Switching songs hands back what was left.
        let left = l.start(song(60)).unwrap();
        assert!(left.1 > 0 && !left.2);
    }
}
