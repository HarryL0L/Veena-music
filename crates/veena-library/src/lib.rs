//! The listener's own music: liked songs, recently played and playlists.
//!
//! Everything is kept in one small JSON file, written whole after each
//! change (to a temporary file first, so a crash never leaves it half
//! written). A damaged file is set aside and a fresh library started.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use veena_core::{Track, TrackId};

mod stats;
use stats::Stats;
pub use stats::{LocalTime, TopGroup, TopSong, Wrapped};

/// Most songs kept in "recently played".
pub const HISTORY_LIMIT: usize = 200;
const FORMAT: u32 = 1;

/// A track together with the name of the catalog it came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub track: Track,
    #[serde(default)]
    pub source: String,
}

/// A song in the history, with when it was played (seconds since 1970).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Played {
    pub entry: Entry,
    pub at: u64,
}

/// A song the listener skipped early, and how often.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skip {
    pub id: TrackId,
    #[serde(default)]
    pub artist: Option<String>,
    pub count: u32,
    pub at: u64,
}

/// Most skipped songs remembered.
const SKIP_LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub tracks: Vec<Entry>,
    pub created: u64,
    pub updated: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    format: u32,
    /// Newest first.
    #[serde(default)]
    liked: Vec<Entry>,
    /// Newest first.
    #[serde(default)]
    history: Vec<Played>,
    #[serde(default)]
    playlists: Vec<Playlist>,
    /// Songs skipped in their first seconds, most recent first. Used to
    /// leave them out of recommendations.
    #[serde(default)]
    skips: Vec<Skip>,
    /// Things searched for, newest first.
    #[serde(default)]
    searches: Vec<String>,
}

/// How many searches are remembered.
const SEARCHES_KEPT: usize = 30;

pub struct Library {
    path: PathBuf,
    data: Mutex<Data>,
    stats_path: PathBuf,
    stats: Mutex<Stats>,
}

impl Library {
    /// Open the library stored at `path`, or start an empty one.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let data = load(&path, "library file");
        let stats_path = path.with_file_name("stats.json");
        let stats = load(&stats_path, "listening counts");
        Self {
            path,
            data: Mutex::new(data),
            stats_path,
            stats: Mutex::new(stats),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn change<T>(&self, f: impl FnOnce(&mut Data) -> T) -> T {
        let mut data = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let result = f(&mut data);
        data.format = FORMAT;
        if let Err(e) = save(&self.path, &*data) {
            log::warn!("could not save the library: {e}");
        }
        result
    }

    fn read<T>(&self, f: impl FnOnce(&Data) -> T) -> T {
        f(&self.data.lock().unwrap_or_else(|e| e.into_inner()))
    }

    // ------------------------------------------------------------ Liked

    /// Liked songs, most recently liked first.
    pub fn liked(&self) -> Vec<Entry> {
        self.read(|d| d.liked.clone())
    }

    pub fn is_liked(&self, id: &TrackId) -> bool {
        self.read(|d| d.liked.iter().any(|e| &e.track.id == id))
    }

    /// Like or unlike a song.
    pub fn set_liked(&self, entry: Entry, liked: bool) {
        self.change(|d| {
            d.liked.retain(|e| e.track.id != entry.track.id);
            if liked {
                d.liked.insert(0, entry);
            }
        });
    }

    // ------------------------------------------------------------ History

    /// Recently played songs, newest first, each song once.
    pub fn history(&self) -> Vec<Played> {
        self.read(|d| d.history.clone())
    }

    /// Note that a song started playing.
    pub fn record_played(&self, entry: Entry) {
        self.change(|d| {
            d.history.retain(|p| p.entry.track.id != entry.track.id);
            d.history.insert(0, Played { entry, at: now() });
            d.history.truncate(HISTORY_LIMIT);
        });
    }

    /// Take one song out of the history; returns whether it was there.
    pub fn remove_from_history(&self, id: &TrackId) -> bool {
        self.change(|d| {
            let before = d.history.len();
            d.history.retain(|p| &p.entry.track.id != id);
            d.history.len() != before
        })
    }

    pub fn clear_history(&self) {
        self.change(|d| {
            d.history.clear();
            d.skips.clear();
        });
    }

    // ------------------------------------------------------------ Searches

    /// Remember a search, newest first; searching again moves it to the top.
    pub fn record_search(&self, query: &str) {
        let query = query.trim();
        if query.is_empty() {
            return;
        }
        self.change(|d| {
            d.searches.retain(|q| !q.eq_ignore_ascii_case(query));
            d.searches.insert(0, query.to_owned());
            d.searches.truncate(SEARCHES_KEPT);
        });
    }

    /// Past searches, newest first.
    pub fn searches(&self) -> Vec<String> {
        self.read(|d| d.searches.clone())
    }

    pub fn remove_search(&self, query: &str) {
        self.change(|d| d.searches.retain(|q| q != query));
    }

    pub fn clear_searches(&self) {
        self.change(|d| d.searches.clear());
    }

    // ------------------------------------------------------------ Wrapped

    /// Count `ms` of listening to a song, and one play if `play`, at the
    /// current local time.
    pub fn add_listening(&self, entry: &Entry, ms: u64, play: bool) {
        self.add_listening_at(entry, ms, play, LocalTime::now());
    }

    pub fn add_listening_at(&self, entry: &Entry, ms: u64, play: bool, at: LocalTime) {
        let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        stats.add(entry, ms, play, at);
        if let Err(e) = save(&self.stats_path, &*stats) {
            log::warn!("could not save the listening counts: {e}");
        }
    }

    /// A year of listening summed up, with up to `top` of each kind.
    pub fn wrapped(&self, year: i32, top: usize) -> Wrapped {
        self.stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wrapped(year, top)
    }

    /// Years with any listening counted, newest first.
    pub fn wrapped_years(&self) -> Vec<i32> {
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).years()
    }

    // ------------------------------------------------------------ Skips

    /// Note that a song was skipped soon after it started.
    pub fn record_skip(&self, track: &Track) {
        self.change(|d| {
            let count = d
                .skips
                .iter()
                .find(|s| s.id == track.id)
                .map_or(0, |s| s.count);
            d.skips.retain(|s| s.id != track.id);
            d.skips.insert(
                0,
                Skip {
                    id: track.id.clone(),
                    artist: track.artist.clone(),
                    count: count + 1,
                    at: now(),
                },
            );
            d.skips.truncate(SKIP_LIMIT);
        });
    }

    /// Skipped songs, most recently skipped first.
    pub fn skips(&self) -> Vec<Skip> {
        self.read(|d| d.skips.clone())
    }

    // ------------------------------------------------------------ Playlists

    /// All playlists, most recently changed first.
    pub fn playlists(&self) -> Vec<Playlist> {
        self.read(|d| {
            let mut lists = d.playlists.clone();
            lists.sort_by_key(|p| std::cmp::Reverse(p.updated));
            lists
        })
    }

    pub fn playlist(&self, id: &str) -> Option<Playlist> {
        self.read(|d| d.playlists.iter().find(|p| p.id == id).cloned())
    }

    /// Create an empty playlist and return its id.
    pub fn create_playlist(&self, name: &str) -> String {
        let id = new_id();
        let at = now();
        self.change(|d| {
            d.playlists.push(Playlist {
                id: id.clone(),
                name: clean_name(name),
                tracks: Vec::new(),
                created: at,
                updated: at,
            })
        });
        id
    }

    pub fn rename_playlist(&self, id: &str, name: &str) -> bool {
        self.edit_playlist(id, |p| p.name = clean_name(name))
    }

    pub fn delete_playlist(&self, id: &str) -> bool {
        self.change(|d| {
            let before = d.playlists.len();
            d.playlists.retain(|p| p.id != id);
            d.playlists.len() != before
        })
    }

    /// Add a song to the end of a playlist.
    pub fn add_to_playlist(&self, id: &str, entry: Entry) -> bool {
        self.edit_playlist(id, |p| p.tracks.push(entry))
    }

    pub fn remove_from_playlist(&self, id: &str, index: usize) -> bool {
        self.edit_playlist(id, |p| {
            if index < p.tracks.len() {
                p.tracks.remove(index);
            }
        })
    }

    pub fn move_in_playlist(&self, id: &str, from: usize, to: usize) -> bool {
        self.edit_playlist(id, |p| {
            if from < p.tracks.len() && to < p.tracks.len() {
                let entry = p.tracks.remove(from);
                p.tracks.insert(to, entry);
            }
        })
    }

    fn edit_playlist(&self, id: &str, f: impl FnOnce(&mut Playlist)) -> bool {
        self.change(|d| match d.playlists.iter_mut().find(|p| p.id == id) {
            Some(p) => {
                f(p);
                p.updated = now();
                true
            }
            None => false,
        })
    }
}

// ---------------------------------------------------------------- Backup

/// What a backup file holds: the whole library, marked as Veena's.
#[derive(Serialize, Deserialize)]
struct Backup {
    #[serde(default)]
    app: String,
    #[serde(default)]
    exported: u64,
    #[serde(flatten)]
    data: Data,
    /// Listening counts for Wrapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stats: Option<Stats>,
}

const BACKUP_APP: &str = "veena-music";

/// What a restore added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub liked: usize,
    pub playlists: usize,
    /// Songs added to playlists that were already here.
    pub playlist_songs: usize,
    pub plays: usize,
}

impl Library {
    /// The whole library as a backup file's text (JSON).
    pub fn export(&self) -> String {
        self.read(|data| {
            let backup = Backup {
                app: BACKUP_APP.into(),
                exported: now(),
                data: Data {
                    format: FORMAT,
                    liked: data.liked.clone(),
                    history: data.history.clone(),
                    playlists: data.playlists.clone(),
                    skips: data.skips.clone(),
                    searches: data.searches.clone(),
                },
                stats: Some(self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            };
            serde_json::to_string_pretty(&backup).unwrap_or_default()
        })
    }

    /// Add a backup to this library. Nothing is removed or replaced: songs
    /// not liked yet are liked, new playlists are added, playlists with the
    /// same name gain the songs they lack, and the play history is merged.
    /// Restoring the same backup twice adds nothing the second time.
    pub fn import(&self, text: &str) -> Result<Restored, String> {
        let backup: Backup = serde_json::from_str(text)
            .map_err(|_| "This isn't a Veena library backup.".to_string())?;
        let looks_right = backup.app == BACKUP_APP
            || !backup.data.liked.is_empty()
            || !backup.data.playlists.is_empty()
            || !backup.data.history.is_empty();
        if !looks_right {
            return Err("This isn't a Veena library backup.".into());
        }
        if backup.data.format > FORMAT {
            return Err("This backup is from a newer Veena. Update the app first.".into());
        }
        let incoming = backup.data;
        if let Some(counts) = backup.stats {
            let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
            stats.merge(counts);
            if let Err(e) = save(&self.stats_path, &*stats) {
                log::warn!("could not save the listening counts: {e}");
            }
        }
        Ok(self.change(|data| {
            let mut restored = Restored::default();
            for entry in incoming.liked {
                if !data.liked.iter().any(|e| e.track.id == entry.track.id) {
                    data.liked.push(entry);
                    restored.liked += 1;
                }
            }
            // Each song is listed once, at its latest play.
            for played in incoming.history {
                match data
                    .history
                    .iter_mut()
                    .find(|p| p.entry.track.id == played.entry.track.id)
                {
                    Some(mine) => mine.at = mine.at.max(played.at),
                    None => {
                        data.history.push(played);
                        restored.plays += 1;
                    }
                }
            }
            data.history.sort_by_key(|e| std::cmp::Reverse(e.at));
            data.history.truncate(HISTORY_LIMIT);
            for list in incoming.playlists {
                let same = data.playlists.iter_mut().find(|p| {
                    p.id == list.id || p.name.trim().eq_ignore_ascii_case(list.name.trim())
                });
                match same {
                    Some(mine) => {
                        let before = mine.tracks.len();
                        for entry in list.tracks {
                            if !mine.tracks.iter().any(|e| e.track.id == entry.track.id) {
                                mine.tracks.push(entry);
                            }
                        }
                        if mine.tracks.len() > before {
                            restored.playlist_songs += mine.tracks.len() - before;
                            mine.updated = now();
                        }
                    }
                    None => {
                        data.playlists.push(list);
                        restored.playlists += 1;
                    }
                }
            }
            for query in incoming.searches {
                if !data.searches.iter().any(|s| s.eq_ignore_ascii_case(&query)) {
                    data.searches.push(query);
                }
            }
            data.searches.truncate(SEARCHES_KEPT);
            for skip in incoming.skips {
                match data.skips.iter_mut().find(|s| s.id == skip.id) {
                    Some(mine) => {
                        mine.count = mine.count.max(skip.count);
                        mine.at = mine.at.max(skip.at);
                    }
                    None => data.skips.push(skip),
                }
            }
            data.skips.sort_by_key(|e| std::cmp::Reverse(e.at));
            data.skips.truncate(SKIP_LIMIT);
            restored
        }))
    }
}

/// Read a saved file, or start fresh when there is none. A file that
/// cannot be read or understood is set aside first, so the next save does
/// not write over it.
fn load<T: Default + serde::de::DeserializeOwned>(path: &Path, what: &str) -> T {
    let problem = match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(data) => return data,
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(e) => e.to_string(),
    };
    let aside = path.with_extension("damaged.json");
    log::warn!("{what} unreadable ({problem}); kept as {}", aside.display());
    let _ = fs::rename(path, aside);
    T::default()
}

fn save(path: &Path, data: &impl Serialize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(data)?)?;
    fs::rename(tmp, path)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}{:x}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn clean_name(name: &str) -> String {
    let name: String = name.trim().chars().take(100).collect();
    if name.is_empty() {
        "New playlist".into()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> Entry {
        Entry {
            track: Track::new(TrackId::new("test", id), id),
            source: "Test".into(),
        }
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("veena-library-{name}-{}", new_id()));
        dir.join("library.json")
    }

    /// A library file that exists but cannot be read is not written over.
    #[test]
    fn sets_aside_a_file_it_cannot_read() {
        let path = temp_path("unreadable");
        // A directory where the file should be: reading it fails, but not
        // with "not found".
        fs::create_dir_all(path.join("inside")).unwrap();
        let lib = Library::open(&path);
        lib.set_liked(entry("a"), true);
        let aside = path.with_extension("damaged.json");
        assert!(aside.join("inside").is_dir());
        assert!(Library::open(&path).is_liked(&TrackId::new("test", "a")));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn keeps_everything_across_restarts() {
        let path = temp_path("restart");
        {
            let lib = Library::open(&path);
            lib.set_liked(entry("a"), true);
            lib.record_played(entry("b"));
            let id = lib.create_playlist("  Road trip  ");
            lib.add_to_playlist(&id, entry("c"));
            lib.add_to_playlist(&id, entry("d"));
            lib.move_in_playlist(&id, 1, 0);
        }
        let lib = Library::open(&path);
        assert!(lib.is_liked(&TrackId::new("test", "a")));
        assert_eq!(lib.history()[0].entry, entry("b"));
        let list = &lib.playlists()[0];
        assert_eq!(list.name, "Road trip");
        let titles: Vec<_> = list.tracks.iter().map(|e| e.track.title.as_str()).collect();
        assert_eq!(titles, ["d", "c"]);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn listening_counts_are_kept_and_backed_up() {
        let path = temp_path("wrapped");
        let at = LocalTime {
            year: 2026,
            month: 12,
            hour: 20,
            unix: 1_796_000_000,
        };
        {
            let lib = Library::open(&path);
            lib.add_listening_at(&entry("a"), 200_000, true, at);
            lib.add_listening_at(&entry("a"), 10_000, false, at);
        }
        let lib = Library::open(&path);
        let w = lib.wrapped(2026, 5);
        assert_eq!((w.plays, w.minutes, w.songs), (1, 4, 1));
        assert_eq!(lib.wrapped_years(), [2026]);

        let other = Library::open(temp_path("wrapped-other"));
        other.import(&lib.export()).unwrap();
        other.import(&lib.export()).unwrap();
        assert_eq!(other.wrapped(2026, 5), w);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        fs::remove_dir_all(other.path().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_backup_restores_into_another_library() {
        let old = Library::open(temp_path("backup-old"));
        old.set_liked(entry("a"), true);
        old.set_liked(entry("b"), true);
        old.record_played(entry("a"));
        old.record_search("raga");
        let trip = old.create_playlist("Road trip");
        old.add_to_playlist(&trip, entry("c"));
        old.add_to_playlist(&trip, entry("d"));
        let focus = old.create_playlist("Focus");
        old.add_to_playlist(&focus, entry("e"));
        let backup = old.export();
        assert!(backup.contains("\"app\": \"veena-music\""));

        // A phone that already has some of it.
        let new = Library::open(temp_path("backup-new"));
        new.set_liked(entry("b"), true);
        new.record_played(entry("z"));
        let mine = new.create_playlist("road trip");
        new.add_to_playlist(&mine, entry("c"));
        let restored = new.import(&backup).unwrap();
        assert_eq!(
            restored,
            Restored {
                liked: 1,
                playlists: 1,
                playlist_songs: 1,
                plays: 1
            }
        );
        let liked: Vec<_> = new.liked().iter().map(|e| e.track.title.clone()).collect();
        assert_eq!(liked, ["b", "a"]);
        let lists = new.playlists();
        assert_eq!(lists.len(), 2);
        let titles: Vec<_> = lists[0]
            .tracks
            .iter()
            .map(|e| e.track.title.as_str())
            .collect();
        assert_eq!(
            (lists[0].name.as_str(), titles),
            ("road trip", vec!["c", "d"])
        );
        assert_eq!(lists[1].name, "Focus");
        assert_eq!(new.history().len(), 2);
        assert_eq!(new.searches(), ["raga"]);

        // The same backup again adds nothing.
        assert_eq!(new.import(&backup).unwrap(), Restored::default());

        // Anything else is refused, and changes nothing.
        assert!(new.import("{\"hello\": 1}").is_err());
        assert!(new.import("not json").is_err());
        let newer = backup.replace("\"format\": 1", "\"format\": 99");
        assert!(new.import(&newer).unwrap_err().contains("newer"));
        assert_eq!(new.liked().len(), 2);
        for lib in [old, new] {
            let _ = fs::remove_dir_all(lib.path().parent().unwrap());
        }
    }

    #[test]
    fn history_lists_each_song_once_newest_first() {
        let lib = Library::open(temp_path("history"));
        for id in ["a", "b", "a"] {
            lib.record_played(entry(id));
        }
        let ids: Vec<_> = lib
            .history()
            .iter()
            .map(|p| p.entry.track.id.id.clone())
            .collect();
        assert_eq!(ids, ["a", "b"]);
        for i in 0..HISTORY_LIMIT + 5 {
            lib.record_played(entry(&i.to_string()));
        }
        assert_eq!(lib.history().len(), HISTORY_LIMIT);
        fs::remove_dir_all(lib.path().parent().unwrap()).unwrap();
    }

    #[test]
    fn one_song_can_leave_the_history() {
        let path = temp_path("remove-history");
        let library = Library::open(&path);
        library.record_played(entry("a"));
        library.record_played(entry("b"));
        assert!(library.remove_from_history(&entry("a").track.id));
        assert!(!library.remove_from_history(&entry("a").track.id));
        let history = Library::open(&path).history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].entry.track.id, entry("b").track.id);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn skips_are_counted() {
        let path = temp_path("skips");
        let library = Library::open(&path);
        let song = entry("a").track;
        library.record_skip(&song);
        library.record_skip(&song);
        library.record_skip(&entry("b").track);
        let skips = Library::open(&path).skips();
        assert_eq!(skips.len(), 2);
        assert_eq!(skips[1].id, song.id);
        assert_eq!(skips[1].count, 2);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn unlike_and_delete() {
        let lib = Library::open(temp_path("delete"));
        lib.set_liked(entry("a"), true);
        lib.set_liked(entry("a"), true);
        assert_eq!(lib.liked().len(), 1);
        lib.set_liked(entry("a"), false);
        assert!(lib.liked().is_empty());
        let id = lib.create_playlist("");
        assert_eq!(lib.playlist(&id).unwrap().name, "New playlist");
        assert!(lib.delete_playlist(&id));
        assert!(!lib.delete_playlist(&id));
        fs::remove_dir_all(lib.path().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_damaged_file_is_set_aside() {
        let path = temp_path("damaged");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{ not json").unwrap();
        let lib = Library::open(&path);
        assert!(lib.liked().is_empty());
        assert!(path.with_extension("damaged.json").exists());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn searches_are_remembered_newest_first_and_can_be_removed() {
        let path = temp_path("searches");
        let library = Library::open(&path);
        library.record_search("perfume");
        library.record_search("  ");
        library.record_search("lo-fi beats");
        library.record_search("Perfume"); // again, any case: moves to the top
        assert_eq!(library.searches(), ["Perfume", "lo-fi beats"]);

        // Kept across restarts.
        let library = Library::open(&path);
        assert_eq!(library.searches(), ["Perfume", "lo-fi beats"]);

        library.remove_search("lo-fi beats");
        assert_eq!(library.searches(), ["Perfume"]);
        library.clear_searches();
        assert!(library.searches().is_empty());

        for i in 0..40 {
            library.record_search(&format!("song {i}"));
        }
        assert_eq!(library.searches().len(), SEARCHES_KEPT);
        assert_eq!(library.searches()[0], "song 39");
    }
}
