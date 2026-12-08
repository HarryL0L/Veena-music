//! Listening counts for the yearly "Wrapped": how often and how long each
//! song was played, and when. Kept in its own small file next to the
//! library, so the library file stays small.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::Entry;

/// Most songs counted per year; the least played make room when full.
const SONGS_PER_YEAR: usize = 5000;

/// All counted years.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Stats {
    #[serde(default)]
    pub(crate) years: BTreeMap<i32, Year>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Year {
    #[serde(default)]
    songs: Vec<Tally>,
    /// Milliseconds listened in each month (January first).
    #[serde(default)]
    months: Vec<u64>,
    /// Milliseconds listened in each hour of the day.
    #[serde(default)]
    hours: Vec<u64>,
    /// When counting started this year (seconds since 1970).
    #[serde(default)]
    since: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Tally {
    entry: Entry,
    plays: u32,
    ms: u64,
    /// Last listened (seconds since 1970).
    last: u64,
}

/// A moment in the listener's own time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
    /// 0 to 23.
    pub hour: u8,
    /// Seconds since 1970.
    pub unix: u64,
}

impl LocalTime {
    /// Now, in the device's time zone (UTC if it can't be found).
    pub fn now() -> Self {
        let now = jiff::ZonedDateTime::now();
        Self {
            year: i32::from(now.year()),
            month: now.month() as u8,
            hour: now.hour() as u8,
            unix: now.timestamp().as_second().max(0) as u64,
        }
    }
}

/// One song in a Wrapped.
#[derive(Clone, Debug, PartialEq)]
pub struct TopSong {
    pub entry: Entry,
    pub plays: u32,
    pub minutes: u64,
}

/// An artist or album in a Wrapped.
#[derive(Clone, Debug, PartialEq)]
pub struct TopGroup {
    pub name: String,
    /// The album's artist; empty for artists.
    pub artist: String,
    /// Artwork of its most played song.
    pub artwork: Option<String>,
    pub plays: u32,
    pub minutes: u64,
}

/// A year of listening, summed up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wrapped {
    pub year: i32,
    pub minutes: u64,
    /// Plays of at least half a minute.
    pub plays: u32,
    /// Different songs played.
    pub songs: u32,
    pub artists: u32,
    pub top_songs: Vec<TopSong>,
    pub top_artists: Vec<TopGroup>,
    pub top_albums: Vec<TopGroup>,
    /// Minutes in each month, January first.
    pub months: Vec<u64>,
    /// Minutes in the morning (5–12), afternoon (12–17), evening (17–22)
    /// and night (22–5).
    pub times_of_day: Vec<u64>,
    /// When counting started this year (seconds since 1970).
    pub since: u64,
}

impl Stats {
    /// Count `ms` of listening to a song, and one play if `play`.
    pub(crate) fn add(&mut self, entry: &Entry, ms: u64, play: bool, at: LocalTime) {
        if ms == 0 && !play {
            return;
        }
        let year = self.years.entry(at.year).or_default();
        if year.since == 0 {
            year.since = at.unix;
        }
        year.months.resize(12, 0);
        year.hours.resize(24, 0);
        year.months[usize::from(at.month.clamp(1, 12) - 1)] += ms;
        year.hours[usize::from(at.hour.min(23))] += ms;
        match year
            .songs
            .iter_mut()
            .find(|t| t.entry.track.id == entry.track.id)
        {
            Some(tally) => {
                tally.ms += ms;
                tally.plays += u32::from(play);
                tally.last = at.unix;
                // Newer details (artwork, album) replace older ones.
                tally.entry = entry.clone();
            }
            None => {
                if year.songs.len() >= SONGS_PER_YEAR {
                    let least = year
                        .songs
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, t)| (t.plays, t.ms, t.last))
                        .map(|(i, _)| i);
                    if let Some(i) = least {
                        year.songs.swap_remove(i);
                    }
                }
                year.songs.push(Tally {
                    entry: entry.clone(),
                    plays: u32::from(play),
                    ms,
                    last: at.unix,
                });
            }
        }
    }

    /// Add counts from a backup. Each count keeps the larger of the two, so
    /// restoring the same backup again changes nothing.
    pub(crate) fn merge(&mut self, other: Stats) {
        for (number, theirs) in other.years {
            let mine = self.years.entry(number).or_default();
            if mine.since == 0 || (theirs.since != 0 && theirs.since < mine.since) {
                mine.since = theirs.since;
            }
            for (list, incoming, len) in [
                (&mut mine.months, theirs.months, 12),
                (&mut mine.hours, theirs.hours, 24),
            ] {
                list.resize(len, 0);
                for (slot, value) in list.iter_mut().zip(incoming) {
                    *slot = (*slot).max(value);
                }
            }
            for tally in theirs.songs {
                match mine
                    .songs
                    .iter_mut()
                    .find(|t| t.entry.track.id == tally.entry.track.id)
                {
                    Some(t) => {
                        t.plays = t.plays.max(tally.plays);
                        t.ms = t.ms.max(tally.ms);
                        t.last = t.last.max(tally.last);
                    }
                    None => mine.songs.push(tally),
                }
            }
            mine.songs
                .sort_by_key(|t| std::cmp::Reverse((t.plays, t.ms)));
            mine.songs.truncate(SONGS_PER_YEAR);
        }
    }

    /// Years with any listening, newest first.
    pub(crate) fn years(&self) -> Vec<i32> {
        self.years
            .iter()
            .filter(|(_, y)| y.songs.iter().any(|t| t.ms > 0 || t.plays > 0))
            .map(|(n, _)| *n)
            .rev()
            .collect()
    }

    /// Sum up a year, with up to `top` songs, artists and albums.
    pub(crate) fn wrapped(&self, number: i32, top: usize) -> Wrapped {
        let Some(year) = self.years.get(&number) else {
            return Wrapped {
                year: number,
                months: vec![0; 12],
                times_of_day: vec![0; 4],
                ..Wrapped::default()
            };
        };
        let minutes = |ms: u64| (ms + 30_000) / 60_000;
        let rank = |plays: u32, ms: u64| std::cmp::Reverse((plays, ms));

        let mut songs: Vec<&Tally> = year
            .songs
            .iter()
            .filter(|t| t.ms > 0 || t.plays > 0)
            .collect();
        songs.sort_by_key(|t| rank(t.plays, t.ms));

        // Sums for artists and albums, with the artwork of their top song
        // (songs are already in order, so the first one seen is the top).
        struct Sum {
            name: String,
            artist: String,
            artwork: Option<String>,
            plays: u32,
            ms: u64,
        }
        let mut artists: Vec<Sum> = Vec::new();
        let mut artist_at: HashMap<String, usize> = HashMap::new();
        let mut albums: Vec<Sum> = Vec::new();
        let mut album_at: HashMap<(String, String), usize> = HashMap::new();
        for tally in &songs {
            let track = &tally.entry.track;
            let credits = track.artist.as_deref().map(credited).unwrap_or_default();
            for name in &credits {
                let i = *artist_at.entry(name.to_lowercase()).or_insert_with(|| {
                    artists.push(Sum {
                        name: name.clone(),
                        artist: String::new(),
                        artwork: track.artwork.clone(),
                        plays: 0,
                        ms: 0,
                    });
                    artists.len() - 1
                });
                artists[i].plays += tally.plays;
                artists[i].ms += tally.ms;
            }
            if let Some(album) = track
                .album
                .as_deref()
                .map(str::trim)
                .filter(|a| !a.is_empty())
            {
                let by = credits.first().cloned().unwrap_or_default();
                let key = (album.to_lowercase(), by.to_lowercase());
                let i = *album_at.entry(key).or_insert_with(|| {
                    albums.push(Sum {
                        name: album.to_owned(),
                        artist: by.clone(),
                        artwork: track.artwork.clone(),
                        plays: 0,
                        ms: 0,
                    });
                    albums.len() - 1
                });
                albums[i].plays += tally.plays;
                albums[i].ms += tally.ms;
            }
        }
        let finish = |mut list: Vec<Sum>| -> Vec<TopGroup> {
            list.sort_by_key(|s| rank(s.plays, s.ms));
            list.into_iter()
                .take(top)
                .map(|s| TopGroup {
                    name: s.name,
                    artist: s.artist,
                    artwork: s.artwork,
                    plays: s.plays,
                    minutes: minutes(s.ms),
                })
                .collect()
        };

        let mut months: Vec<u64> = year.months.iter().map(|&ms| minutes(ms)).collect();
        months.resize(12, 0);
        let mut times_of_day = vec![0u64; 4];
        for (hour, &ms) in year.hours.iter().enumerate() {
            let part = match hour {
                5..=11 => 0,
                12..=16 => 1,
                17..=21 => 2,
                _ => 3,
            };
            times_of_day[part] += ms;
        }
        Wrapped {
            year: number,
            minutes: minutes(songs.iter().map(|t| t.ms).sum()),
            plays: songs.iter().map(|t| t.plays).sum(),
            songs: songs.len() as u32,
            artists: artists.len() as u32,
            top_songs: songs
                .iter()
                .take(top)
                .map(|t| TopSong {
                    entry: t.entry.clone(),
                    plays: t.plays,
                    minutes: minutes(t.ms),
                })
                .collect(),
            top_artists: finish(artists),
            top_albums: finish(albums),
            months,
            times_of_day: times_of_day.into_iter().map(minutes).collect(),
            since: year.since,
        }
    }
}

/// The artists credited on a song: "A, B & C feat. D" is four.
fn credited(artists: &str) -> Vec<String> {
    let mut names = vec![artists.to_owned()];
    for separator in [" feat. ", " ft. ", " featuring ", ", ", " & ", " x ", " X "] {
        names = names
            .iter()
            .flat_map(|n| n.split(separator))
            .map(str::to_owned)
            .collect();
    }
    let mut seen = Vec::<String>::new();
    for name in names {
        let name = name.trim().trim_end_matches(')').trim();
        if !name.is_empty() && !seen.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            seen.push(name.to_owned());
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use veena_core::{Track, TrackId};

    fn song(id: &str, artist: &str, album: &str) -> Entry {
        let mut track = Track::new(TrackId::new("test", id), id);
        track.artist = Some(artist.into());
        track.album = Some(album.into());
        track.artwork = Some(format!("{id}.jpg"));
        Entry {
            track,
            source: "Test".into(),
        }
    }

    fn at(month: u8, hour: u8) -> LocalTime {
        LocalTime {
            year: 2026,
            month,
            hour,
            unix: 1_780_000_000 + u64::from(month) * 100 + u64::from(hour),
        }
    }

    #[test]
    fn sums_up_a_year() {
        let mut stats = Stats::default();
        let a = song("a", "Asha & Kishore", "Gold");
        let b = song("b", "Asha", "Gold");
        let c = song("c", "Rafi", "Silver");
        for _ in 0..3 {
            stats.add(&a, 180_000, true, at(3, 21));
        }
        stats.add(&b, 120_000, true, at(3, 8));
        stats.add(&c, 240_000, true, at(11, 23));
        stats.add(&c, 20_000, false, at(11, 23)); // listened, not a play

        let w = stats.wrapped(2026, 5);
        assert_eq!(w.plays, 5);
        assert_eq!(w.songs, 3);
        assert_eq!(w.minutes, 15); // 9 + 2 + 4⅓
        assert_eq!(w.top_songs[0].entry, a);
        assert_eq!(w.top_songs[0].plays, 3);
        // Asha is on a and b; Kishore only on a.
        let names: Vec<_> = w.top_artists.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Asha", "Kishore", "Rafi"]);
        assert_eq!(w.top_artists[0].plays, 4);
        assert_eq!(w.top_artists[0].artwork.as_deref(), Some("a.jpg"));
        assert_eq!(w.artists, 3);
        assert_eq!(w.top_albums[0].name, "Gold");
        assert_eq!(w.top_albums[0].artist, "Asha");
        assert_eq!(w.top_albums[0].plays, 4);
        assert_eq!(w.months[2], 11);
        assert_eq!(w.months[10], 4);
        assert_eq!(w.times_of_day, [2, 0, 9, 4]);
        assert_eq!(stats.years(), [2026]);
        // A year with nothing has empty, zeroed parts.
        let empty = stats.wrapped(2020, 5);
        assert_eq!((empty.plays, empty.months.len()), (0, 12));
    }

    #[test]
    fn merging_twice_adds_nothing_more() {
        let mut theirs = Stats::default();
        theirs.add(&song("a", "X", "Y"), 60_000, true, at(1, 10));
        let mut mine = Stats::default();
        mine.add(&song("b", "Z", "W"), 60_000, true, at(2, 10));
        mine.merge(theirs.clone());
        let once = mine.clone();
        mine.merge(theirs);
        assert_eq!(mine, once);
        assert_eq!(mine.wrapped(2026, 5).plays, 2);
    }

    #[test]
    fn splits_credits() {
        assert_eq!(
            credited("A, B & C feat. D"),
            ["A", "B", "C", "D"].map(String::from)
        );
        assert_eq!(credited("Solo"), ["Solo"]);
    }
}
