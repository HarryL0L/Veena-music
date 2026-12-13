//! Veena for Linux: the desktop app.
//!
//! The window is described in `ui/app.slint`; this file connects it to the
//! same Rust core the Android app uses (search, playback, bricks, library,
//! lyrics and the offline cache).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use slint::{Color, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use veena_ffi::{
    LyricsInfo, PlayState, PlayerListener, PlayerState, PlaylistInfo, RepeatMode, TrackInfo, Veena,
    WrappedInfo,
};

slint::include_modules!();

mod ambience;
mod mpris;
mod system_theme;
mod update;

use ambience::{AmbienceSettings, Moment};

/// Bricks shipped with the app; installed on first start like on Android.
const BUNDLED: &[(&str, &str)] = &[
    ("lrclib.js", include_str!("../../../plugins/lrclib.js")),
    (
        "youtube-audio.js",
        include_str!("../../../plugins/youtube-audio.js"),
    ),
    (
        "youtube-music.js",
        include_str!("../../../plugins/youtube-music.js"),
    ),
    (
        "youtube-tv-audio.js",
        include_str!("../../../plugins/youtube-tv-audio.js"),
    ),
    (
        "youtube-videos.js",
        include_str!("../../../plugins/youtube-videos.js"),
    ),
];

/// Name of the video search brick; its results are listed under "Videos".
const VIDEO_SOURCE: &str = "YouTube videos";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    name_sound_stream();
    let options = Options::parse();
    let data = dir("XDG_DATA_HOME", ".local/share");
    let cache = dir("XDG_CACHE_HOME", ".cache");
    install_bundled_bricks(&data.join("plugins"))?;
    let veena = Veena::new(data.display().to_string(), cache.display().to_string())?;

    let window = AppWindow::new()?;
    let ui = Rc::new(RefCell::new(Ui {
        veena: veena.clone(),
        window: window.as_weak(),
        results: Vec::new(),
        recent: veena.history(),
        liked: veena.liked(),
        kept: veena.cached_tracks(),
        files: Vec::new(),
        state: veena.state(),
        playing_key: None,
        lyrics: None,
        playlists: veena.playlists(),
        open_playlist: None,
        playlist_tracks: Vec::new(),
        browse: Browse::default(),
        picking: None,
        queue_shown: None,
        lyric_lines: Rc::new(VecModel::default()),
        heard_at: (0, Instant::now()),
        seek_target: None,
        sleep: None,
        wrapped: veena.wrapped(veena.this_year()),
    }));
    window.set_lyrics(ModelRc::from(ui.borrow().lyric_lines.clone()));
    UI.with(|cell| *cell.borrow_mut() = Some(ui.clone()));
    connect(&window, &ui);
    ui.borrow().refresh_lists();
    // Show the queue saved when the app last closed (the player bar,
    // song and position) before anything plays.
    let initial = ui.borrow().veena.state();
    ui.borrow_mut().on_state(initial);

    // Player updates arrive on a core thread; hand them to the window's.
    veena.clone().set_listener(Box::new(Listener));
    // Media keys and the desktop's media controls.
    mpris::start(window.as_weak());
    // Screenshots stay offline-quiet.
    if options.screenshot.is_none() {
        check_brick_updates(veena.clone());
    }
    update::start(&window, options.screenshot.is_none());

    if let Some(shot) = options.screenshot.clone() {
        run_screenshot(&window, shot, options);
    }
    window.run()?;
    Ok(())
}

/// Tell the desktop's sound server who is playing, so its volume controls
/// list "Veena Music" with its icon (not "ALSA plug-in [veena-desktop]").
/// PulseAudio and PipeWire read these from the environment when the sound
/// output opens. A value the user set is left alone.
fn name_sound_stream() {
    let props = [
        // OVERRIDE: the ALSA-to-PulseAudio bridge (Termux, many distros)
        // sets its own "ALSA plug-in [...]" name, which plain PULSE_PROP
        // cannot replace.
        (
            "PULSE_PROP_OVERRIDE",
            "application.name='Veena Music' application.icon_name=veena-music media.role=music",
        ),
        (
            "PIPEWIRE_PROPS",
            "{ application.name = \"Veena Music\" application.icon-name = veena-music media.role = Music }",
        ),
    ];
    for (key, value) in props {
        if std::env::var_os(key).is_none() {
            // SAFETY: called first thing in main, before any other thread
            // exists, so nothing can read the environment concurrently.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

// ---------------------------------------------------------------- State

thread_local! {
    static UI: RefCell<Option<Rc<RefCell<Ui>>>> = const { RefCell::new(None) };
    /// Screenshots: pause as soon as the song starts, so a machine without
    /// a sound card (which plays instantly) shows the song.
    static PAUSE_ON_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn with_ui(f: impl FnOnce(&mut Ui)) {
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            f(&mut ui.borrow_mut());
        }
    });
}

/// What the window shows, kept on the window's thread.
pub(crate) struct Ui {
    veena: Arc<Veena>,
    window: slint::Weak<AppWindow>,
    results: Vec<TrackInfo>,
    recent: Vec<TrackInfo>,
    liked: Vec<TrackInfo>,
    kept: Vec<TrackInfo>,
    /// Music files from the chosen folder.
    files: Vec<TrackInfo>,
    state: PlayerState,
    playing_key: Option<String>,
    lyrics: Option<(String, LyricsInfo)>,
    playlists: Vec<PlaylistInfo>,
    /// The playlist open in the Library, and its songs.
    open_playlist: Option<String>,
    playlist_tracks: Vec<TrackInfo>,
    /// The artist or album page.
    browse: Browse,
    /// The song waiting for "Add to playlist".
    picking: Option<TrackInfo>,
    /// What the queue panel shows, to rebuild it only when it changes.
    queue_shown: Option<(Vec<String>, Option<u32>)>,
    /// The lyrics as shown, changed line by line so the list keeps its place.
    lyric_lines: Rc<VecModel<LyricLine>>,
    /// The last position the player reported, and when.
    heard_at: (u64, Instant),
    /// Where the last relative seek was sent (for which song, and when), so
    /// quick repeated presses add up before the player reports it back.
    seek_target: Option<(Option<String>, u64, Instant)>,
    sleep: Option<Sleep>,
    /// The year shown in Wrapped, summed up.
    wrapped: WrappedInfo,
}

/// The artist or album page: its songs, the page to go back to, and a
/// number that changes with each opening so a slow, older answer is ignored.
#[derive(Default)]
struct Browse {
    tracks: Vec<TrackInfo>,
    /// The page's picture (an album's cover, or an artist's top song).
    art: Option<String>,
    back_to: i32,
    opened: u64,
}

/// When the sleep timer pauses playback.
enum Sleep {
    At(Instant),
    /// When the current song ends; the player does this itself. `armed`
    /// once the player has reported the request back.
    EndOfSong {
        armed: bool,
    },
}

pub(crate) fn key(t: &TrackInfo) -> String {
    format!("{}:{}", t.kind, t.id)
}

impl Ui {
    fn current(&self) -> Option<&TrackInfo> {
        self.state
            .current
            .and_then(|i| self.state.queue.get(i as usize))
    }

    /// The songs in one of the window's lists (see `song-action`).
    fn list(&self, list: i32) -> Vec<TrackInfo> {
        match list {
            0 => self.shown(self.window.upgrade().is_some_and(|w| w.get_videos())),
            1 => self.recent.clone(),
            2 => self.liked.clone(),
            4 => self.picks(),
            5 => self.playlist_tracks.clone(),
            6 => self.state.queue.clone(),
            7 => self.browse.tracks.clone(),
            8 => self.files.clone(),
            9 => self
                .wrapped
                .top_songs
                .iter()
                .map(|s| s.track.clone())
                .collect(),
            _ => self.kept.clone(),
        }
    }

    /// Up to six songs from what was played and liked, for Quick picks.
    fn picks(&self) -> Vec<TrackInfo> {
        let mut seen = HashSet::new();
        self.recent
            .iter()
            .chain(self.liked.iter())
            .filter(|t| seen.insert(key(t)))
            .take(6)
            .cloned()
            .collect()
    }

    /// Search results in the chosen section.
    fn shown(&self, videos: bool) -> Vec<TrackInfo> {
        self.results
            .iter()
            .filter(|t| (t.source == VIDEO_SOURCE) == videos)
            .cloned()
            .collect()
    }

    fn song(&self, t: &TrackInfo, liked: &HashSet<String>, kept: &HashSet<String>) -> Song {
        let k = key(t);
        Song {
            title: t.title.clone().into(),
            artist: t.artist.clone().unwrap_or_default().into(),
            album: t.album.clone().unwrap_or_default().into(),
            detail: t.source.clone().into(),
            duration: t.duration_ms.map(clock).unwrap_or_default().into(),
            art: art(t.artwork.as_deref()),
            playing: self.playing_key.as_deref() == Some(k.as_str()),
            liked: liked.contains(&k),
            kept: kept.contains(&k),
        }
    }

    /// Fill the Wrapped part of the Library from `self.wrapped`.
    fn show_wrapped(&self, window: &AppWindow) {
        let w = &self.wrapped;
        let items = |list: Vec<WrapItem>| ModelRc::new(VecModel::from(list));
        let empty = w.plays == 0 && w.minutes == 0;
        window.set_wrap_year(w.year);
        let mut years = self.veena.wrapped_years();
        if !years.contains(&w.year) {
            years.insert(0, w.year);
        }
        window.set_wrap_years(ModelRc::new(VecModel::from(years)));
        window.set_wrap_empty(empty);
        window.set_wrap_minutes(thousands(w.minutes).into());
        window.set_wrap_summary(
            if empty {
                format!(
                    "Nothing counted for {} yet. Veena counts the songs you play from now on, so come back after a few.",
                    w.year
                )
            } else {
                [
                    count(w.songs as u64, "song", "songs"),
                    count(w.artists as u64, "artist", "artists"),
                    count(w.plays as u64, "play", "plays"),
                ]
                .join(" · ")
            }
            .into(),
        );
        window.set_wrap_note(wrapped_note(w).into());
        let top = w.top_songs.first();
        window.set_wrap_hero_art(art(top.and_then(|s| s.track.artwork.as_deref())));
        window.set_wrap_hero_title(
            top.map(|s| s.track.title.clone())
                .unwrap_or_default()
                .into(),
        );
        window.set_wrap_songs(items(
            w.top_songs
                .iter()
                .take(5)
                .map(|s| WrapItem {
                    title: s.track.title.clone().into(),
                    detail: format!(
                        "{} · {}",
                        s.track.artist.as_deref().unwrap_or("Unknown artist"),
                        count(s.plays as u64, "play", "plays")
                    )
                    .into(),
                    art: art(s.track.artwork.as_deref()),
                    ..Default::default()
                })
                .collect(),
        ));
        window.set_wrap_artists(items(
            w.top_artists
                .iter()
                .map(|a| WrapItem {
                    title: a.name.clone().into(),
                    detail: format!(
                        "{} · {} min",
                        count(a.plays as u64, "play", "plays"),
                        thousands(a.minutes)
                    )
                    .into(),
                    art: art(a.artwork.as_deref()),
                    ..Default::default()
                })
                .collect(),
        ));
        window.set_wrap_albums(items(
            w.top_albums
                .iter()
                .map(|a| WrapItem {
                    title: a.name.clone().into(),
                    detail: a.artist.clone().into(),
                    art: art(a.artwork.as_deref()),
                    ..Default::default()
                })
                .collect(),
        ));
        let bars = |values: &[u64], names: &[&str]| -> (Vec<WrapItem>, usize) {
            let most = values.iter().copied().max().unwrap_or(0);
            let top = values
                .iter()
                .position(|&v| v == most && v > 0)
                .unwrap_or(usize::MAX);
            let list = names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let v = values.get(i).copied().unwrap_or(0);
                    WrapItem {
                        title: (*name).into(),
                        detail: format!("{} min", thousands(v)).into(),
                        fraction: if most == 0 {
                            0.0
                        } else {
                            v as f32 / most as f32
                        },
                        highlight: i == top,
                        ..Default::default()
                    }
                })
                .collect();
            (list, top)
        };
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let short: Vec<&str> = MONTHS.iter().map(|m| &m[..3]).collect();
        let (months, busiest) = bars(&w.months, &short);
        window.set_wrap_months(items(months));
        window.set_wrap_month_line(
            match MONTHS.get(busiest) {
                Some(name) => format!("Busiest: {name}, {} minutes", thousands(w.months[busiest])),
                None => String::new(),
            }
            .into(),
        );
        let (times, most) = bars(
            &w.times_of_day,
            &["Morning", "Afternoon", "Evening", "Night"],
        );
        window.set_wrap_times(items(times));
        window.set_wrap_time_line(
            [
                "Morning person",
                "Afternoon listener",
                "Evening listener",
                "Night owl",
            ]
            .get(most)
            .copied()
            .unwrap_or("When you listen")
            .into(),
        );
    }

    /// Rebuild every list of songs (after a search, a like, a new song or new artwork).
    fn refresh_lists(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let liked: HashSet<String> = self.liked.iter().map(key).collect();
        let kept: HashSet<String> = self.kept.iter().map(key).collect();
        let model = |tracks: &[TrackInfo]| -> ModelRc<Song> {
            ModelRc::new(VecModel::from(
                tracks
                    .iter()
                    .map(|t| self.song(t, &liked, &kept))
                    .collect::<Vec<_>>(),
            ))
        };
        window.set_results(model(&self.shown(window.get_videos())));
        window.set_recent(model(
            &self.recent.iter().take(20).cloned().collect::<Vec<_>>(),
        ));
        window.set_recent_all(model(&self.recent));
        window.set_liked(model(&self.liked));
        window.set_kept(model(&self.kept));
        window.set_files(model(&self.files));
        window.set_open_playlist_songs(model(&self.playlist_tracks));
        window.set_browse_songs(model(&self.browse.tracks));
        // Pictures arrive later; each refresh shows it once it has.
        window.set_browse_art(art(self.browse.art.as_deref()));
        window.set_playlists(ModelRc::new(VecModel::from(
            self.playlists
                .iter()
                .map(|p| PlaylistItem {
                    id: p.id.clone().into(),
                    name: p.name.clone().into(),
                    count: p.count as i32,
                    art: art(p.artwork.as_deref()),
                })
                .collect::<Vec<_>>(),
        )));
        let open = self
            .open_playlist
            .as_ref()
            .and_then(|id| self.playlists.iter().find(|p| &p.id == id));
        window.set_open_playlist_id(open.map(|p| p.id.clone()).unwrap_or_default().into());
        window.set_open_playlist_name(open.map(|p| p.name.clone()).unwrap_or_default().into());
        self.show_wrapped(&window);
        window.set_queue(model(&self.state.queue));
        window.set_queue_current(self.state.current.map_or(-1, |c| c as i32));
        // Quick picks: two rows of three, only once there are a few.
        let picks = self.picks();
        let (a, b) = if picks.len() >= 3 {
            picks.split_at(picks.len().min(3))
        } else {
            (&[][..], &[][..])
        };
        window.set_picks_a(model(a));
        window.set_picks_b(model(b));
        match self.current() {
            Some(t) => window.set_now(self.song(t, &liked, &kept)),
            // Nothing playing: no old cover or artist left in the player bar.
            None => window.set_now(Song::default()),
        }
        window.set_usage(
            format!(
                "{} kept · {} used",
                songs(self.kept.len()),
                size(self.veena.cache_usage_bytes())
            )
            .into(),
        );
    }

    /// Read playlists again after a change, and the open one's songs.
    fn reload_playlists(&mut self) {
        self.playlists = self.veena.playlists();
        if let Some(id) = &self.open_playlist {
            if self.playlists.iter().any(|p| &p.id == id) {
                self.playlist_tracks = self.veena.playlist_tracks(id.clone());
            } else {
                self.open_playlist = None;
                self.playlist_tracks.clear();
            }
        }
        self.refresh_lists();
    }

    fn on_state(&mut self, state: PlayerState) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        self.state = state;
        // The player pauses at the end of the song by itself; the label
        // goes when it reports that it has.
        if let Some(Sleep::EndOfSong { armed }) = &mut self.sleep {
            if self.state.pause_at_end {
                *armed = true;
            } else if *armed {
                self.sleep = None;
                self.show_sleep();
            }
        }
        self.heard_at = (self.state.position_ms, Instant::now());
        let shown = (
            self.state.queue.iter().map(key).collect::<Vec<_>>(),
            self.state.current,
        );
        let queue_changed = self.queue_shown.as_ref() != Some(&shown);
        self.queue_shown = Some(shown);
        let current = self.current().cloned();
        let new_key = current.as_ref().map(key);
        let changed = new_key != self.playing_key;
        self.playing_key = new_key;
        // The seek has landed (or the song changed): count from what the
        // player reports again.
        if let Some((for_key, at, _)) = &self.seek_target
            && (*for_key != self.playing_key || self.state.position_ms.abs_diff(*at) < 1500)
        {
            self.seek_target = None;
        }

        if self.state.state == PlayState::Playing && PAUSE_ON_START.with(|p| p.replace(false)) {
            background(&self.veena, |v| v.pause());
        }
        window.set_has_song(current.is_some());
        window.set_playing(self.state.state == PlayState::Playing);
        window.set_loading(self.state.state == PlayState::Loading);
        window.set_shuffle(self.state.shuffle);
        window.set_repeat(match self.state.repeat {
            RepeatMode::Off => 0,
            RepeatMode::All => 1,
            RepeatMode::One => 2,
        });
        let duration = self
            .state
            .duration_ms
            .or(current.as_ref().and_then(|t| t.duration_ms));
        window.set_position(clock(self.state.position_ms).into());
        window.set_duration(duration.map(clock).unwrap_or_default().into());
        window.set_progress(match duration {
            Some(d) if d > 0 => (self.state.position_ms as f32 / d as f32).clamp(0.0, 1.0),
            _ => 0.0,
        });

        if changed {
            self.lyrics = None;
            self.lyric_lines.set_vec(Vec::new());
            window.set_lyrics_note("Looking for lyrics…".into());
            if let Some(track) = current.clone() {
                // Colours, history, lyrics and the offline list follow the song.
                accent_from(track.artwork.as_deref());
                self.recent = self.veena.history();
                self.kept = self.veena.cached_tracks();
                let veena = self.veena.clone();
                std::thread::spawn(move || {
                    let found = veena.lyrics(track.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        with_ui(|ui| ui.set_lyrics(key(&track), found));
                    });
                });
            }
            self.refresh_lists();
        } else if queue_changed {
            self.refresh_lists();
        }
        self.show_lyrics();
        mpris::update(&self.state, current);
    }

    fn set_lyrics(&mut self, for_key: String, found: Option<LyricsInfo>) {
        if self.playing_key.as_deref() != Some(for_key.as_str()) {
            return;
        }
        if let Some(window) = self.window.upgrade() {
            window.set_lyrics_note(match &found {
                Some(l) if l.instrumental => "Instrumental: no words in this one.".into(),
                Some(_) => "".into(),
                None => "No lyrics found for this song.".into(),
            });
        }
        self.lyrics = found.filter(|l| !l.instrumental).map(|l| (for_key, l));
        self.kept = self.veena.cached_tracks();
        self.refresh_lists();
        self.show_lyrics();
    }

    /// Seek `delta_ms` from where the song is, or from where the previous
    /// relative seek is headed when the player has not reported it yet.
    fn seek_by(&mut self, delta_ms: i64) {
        let base = match &self.seek_target {
            Some((for_key, at, when))
                if *for_key == self.playing_key && when.elapsed() < Duration::from_secs(2) =>
            {
                *at
            }
            _ => self.position_now(),
        };
        let at = (base as i64 + delta_ms).max(0) as u64;
        self.seek_target = Some((self.playing_key.clone(), at, Instant::now()));
        background(&self.veena, move |v| v.seek(at));
    }

    /// Where the song is now: the last reported position plus the time
    /// since, while playing.
    fn position_now(&self) -> u64 {
        let (at, when) = self.heard_at;
        if self.state.state == PlayState::Playing {
            at + when.elapsed().as_millis() as u64
        } else {
            at
        }
    }

    /// All the lines, highlighting the one being sung (and its words, when
    /// the lyrics have word timings). Only lines that changed are updated.
    fn show_lyrics(&self) {
        let Some((_, lyrics)) = &self.lyrics else {
            return;
        };
        let now = self.position_now() + 300;
        let current = if lyrics.synced {
            lyrics
                .lines
                .iter()
                .rposition(|l| l.time_ms.is_some_and(|t| t <= now))
        } else {
            None
        };
        let lines: Vec<LyricLine> = lyrics
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let text = if l.text.trim().is_empty() {
                    "♪".to_string()
                } else {
                    l.text.clone()
                };
                let state = match current {
                    _ if !lyrics.synced => -1,
                    Some(c) if i == c => 0,
                    Some(c) if i < c => -1,
                    _ => 1,
                };
                // Word by word on the line being sung: with the lyrics' own
                // word timings, or the line's time shared out by word length.
                let words = if state == 0 {
                    word_times(&lyrics.lines, i)
                } else {
                    Vec::new()
                };
                let by_word = !words.is_empty();
                let (sung, rest) = if by_word {
                    let word_now = self.position_now() + 100;
                    let split = words.iter().take_while(|(_, at)| *at <= word_now).count();
                    let join =
                        |w: &[(String, u64)]| w.iter().map(|(t, _)| t.as_str()).collect::<String>();
                    (join(&words[..split]), join(&words[split..]))
                } else {
                    Default::default()
                };
                LyricLine {
                    text: text.into(),
                    state,
                    words: by_word,
                    sung: sung.into(),
                    rest: rest.into(),
                }
            })
            .collect();
        let model = &self.lyric_lines;
        if model.row_count() != lines.len() {
            model.set_vec(lines);
            return;
        }
        for (i, line) in lines.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&line) {
                model.set_row_data(i, line);
            }
        }
    }

    /// The player bar's sleep timer label.
    fn show_sleep(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        window.set_sleep_label(
            match &self.sleep {
                None => String::new(),
                Some(Sleep::EndOfSong { .. }) => "End of song".into(),
                Some(Sleep::At(at)) => {
                    let left = at.saturating_duration_since(Instant::now()).as_secs();
                    format!("{}:{:02}", left / 60, left % 60)
                }
            }
            .into(),
        );
    }
}

/// When each word of line `i` is sung: the lyrics' own word timings, or,
/// for lines timed only as a whole, the line's time shared out by word
/// length (like the Android app). Empty for untimed or blank lines.
fn word_times(lines: &[veena_ffi::LyricLineInfo], i: usize) -> Vec<(String, u64)> {
    let line = &lines[i];
    let Some(start) = line.time_ms else {
        return Vec::new();
    };
    if !line.words.is_empty() {
        return line
            .words
            .iter()
            .map(|w| (w.text.clone(), w.time_ms))
            .collect();
    }
    let words: Vec<&str> = line
        .text
        .split_inclusive(char::is_whitespace)
        .filter(|w| !w.trim().is_empty())
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    // A short pause before the next line; long gaps (instrumental breaks)
    // capped, as the singing does not stretch over them.
    let next = lines.get(i + 1).and_then(|l| l.time_ms);
    let end = next
        .map_or(start + 4000, |n| n.saturating_sub(150))
        .min(start + 8000)
        .max(start + 300);
    let length = |w: &str| w.trim().chars().count().max(1) as u64;
    let total: u64 = words.iter().map(|w| length(w)).sum();
    let span = end - start;
    let mut at = 0;
    words
        .into_iter()
        .map(|w| {
            let word = (w.to_string(), start + span * at / total);
            at += length(w);
            word
        })
        .collect()
}

struct Listener;

impl PlayerListener for Listener {
    fn on_state(&self, state: PlayerState) {
        let _ = slint::invoke_from_event_loop(move || with_ui(|ui| ui.on_state(state)));
    }

    fn on_error(&self, message: String) {
        eprintln!("veena: {message}");
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| {
                if let Some(window) = ui.window.upgrade() {
                    window.set_search_message(friendly(&message).into());
                }
            })
        });
    }
}

// ---------------------------------------------------------------- Actions

fn connect(window: &AppWindow, ui: &Rc<RefCell<Ui>>) {
    // The living background: settings from disk, then refreshed every half
    // minute so the sky follows the clock.
    let settings = AmbienceSettings::load();
    window.set_amb_enabled(settings.enabled);
    window.set_amb_day(settings.day_part.unwrap_or(-1));
    window.set_amb_season(settings.season.unwrap_or(-1));
    window.set_amb_southern(settings.southern);
    window.set_amb_special(settings.special_days);
    window.set_autoplay(settings.autoplay);
    ui.borrow().veena.set_autoplay(settings.autoplay);
    window.set_cache_limit(settings.cache_limit);
    ui.borrow()
        .veena
        .set_cache_limit_mb(cache_limit_mb(settings.cache_limit));
    show_moment(window);
    let weak = window.as_weak();
    let weak_autoplay = window.as_weak();
    let veena_autoplay = ui.borrow().veena.clone();
    window.on_set_autoplay(move |on| {
        veena_autoplay.set_autoplay(on);
        if let Some(w) = weak_autoplay.upgrade() {
            ambience_settings(&w).save();
        }
    });
    window.on_ambience_changed(move || {
        if let Some(w) = weak.upgrade() {
            ambience_settings(&w).save();
            show_moment(&w);
        }
    });
    let weak = window.as_weak();
    let clock = slint::Timer::default();
    clock.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(30),
        move || {
            if let Some(w) = weak.upgrade() {
                show_moment(&w);
            }
        },
    );
    // The timer lives as long as the app.
    std::mem::forget(clock);

    window.set_theme_mode(settings.theme);
    system_theme::watch(window.as_weak());

    // Your own music files.
    window.set_music_folder(tidy_path(&expand_home(&settings.music_folder)).into());
    scan_music(&ui.borrow().veena, window);
    let weak = window.as_weak();
    let veena_files = ui.borrow().veena.clone();
    window.on_set_music_folder(move |path| {
        let Some(w) = weak.upgrade() else { return };
        let path = path.trim();
        if !path.is_empty() {
            w.set_music_folder(tidy_path(&expand_home(path)).into());
            ambience_settings(&w).save();
        }
        scan_music(&veena_files, &w);
    });
    window.on_wrap_pick_year(|year| {
        with_ui(|ui| {
            ui.wrapped = ui.veena.wrapped(year);
            ui.refresh_lists();
        })
    });
    window.on_wrap_play_song(|index| with_ui(|ui| play(ui, ui.list(9), index)));
    window.on_wrap_play_top(|shuffle| {
        with_ui(|ui| {
            let tracks = ui.list(9);
            if tracks.is_empty() {
                return;
            }
            let start = if shuffle {
                random_below(tracks.len())
            } else {
                0
            };
            background(&ui.veena, move |v| {
                v.set_shuffle(shuffle);
                v.play(tracks, start);
            });
        })
    });
    window.on_play_files(|shuffle| {
        with_ui(|ui| {
            let tracks = ui.files.clone();
            if tracks.is_empty() {
                return;
            }
            let start = if shuffle {
                random_below(tracks.len())
            } else {
                0
            };
            background(&ui.veena, move |v| {
                v.set_shuffle(shuffle);
                v.play(tracks, start);
            });
        })
    });
    let weak = window.as_weak();
    window.on_theme_changed(move || {
        if let Some(w) = weak.upgrade() {
            ambience_settings(&w).save();
        }
    });

    // Ten times a second: lyrics word by word, and the sleep timer.
    let ticker = slint::Timer::default();
    ticker.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(100),
        || {
            with_ui(|ui| {
                if ui.state.state == PlayState::Playing {
                    ui.show_lyrics();
                }
                if let Some(Sleep::At(at)) = ui.sleep {
                    if Instant::now() >= at {
                        ui.sleep = None;
                        background(&ui.veena, |v| v.pause());
                    }
                    ui.show_sleep();
                }
            })
        },
    );
    std::mem::forget(ticker);
    window.on_set_sleep(|minutes| {
        with_ui(|ui| {
            ui.sleep = match minutes {
                m if m < 0 => None,
                0 => Some(Sleep::EndOfSong { armed: false }),
                m => Some(Sleep::At(
                    Instant::now() + Duration::from_secs(m as u64 * 60),
                )),
            };
            let end_of_song = minutes == 0;
            background(&ui.veena, move |v| v.set_pause_at_end(end_of_song));
            ui.show_sleep();
        })
    });

    load_bricks(window.as_weak(), ui.borrow().veena.clone());
    let weak = window.as_weak();
    let v = ui.borrow().veena.clone();
    window.on_check_bricks(move || {
        let (url, key) = (veena_ffi::brick_update_url(), veena_ffi::brick_update_key());
        let Some(w) = weak.upgrade() else { return };
        if url.is_empty() || key.is_empty() {
            w.set_brick_note("This build has no update address.".into());
            return;
        }
        w.set_brick_note("Checking…".into());
        let (v, weak) = (v.clone(), weak.clone());
        std::thread::spawn(move || {
            let note = match v.update_plugins(url, key) {
                Ok(report) => report.replace('\n', " · "),
                Err(e) => format!("Couldn't check: {e}"),
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_brick_note(note.into());
                    load_bricks(w.as_weak(), v);
                }
            });
        });
    });
    let weak = window.as_weak();
    window.on_refresh_logs(move || {
        if let Some(w) = weak.upgrade() {
            w.set_logs(veena_ffi::recent_logs().join("\n").into());
        }
    });

    window.on_search(|query| search(query.to_string()));
    if let Some(found) = latest_backup() {
        window.set_restore_path(tidy_path(&found).into());
    }
    window.on_back_up(|| with_ui(back_up));
    window.on_restore(|path| with_ui(|ui| restore(ui, path.as_str())));
    let v = ui.borrow().veena.clone();
    window.on_typed(move |text| suggest(v.clone(), text.to_string()));
    show_search_history(window, &ui.borrow().veena);
    let (weak, v) = (window.as_weak(), ui.borrow().veena.clone());
    window.on_forget_search(move |query| {
        v.remove_search(query.to_string());
        if let Some(w) = weak.upgrade() {
            show_search_history(&w, &v);
        }
    });
    let (weak, v) = (window.as_weak(), ui.borrow().veena.clone());
    window.on_clear_searches(move || {
        v.clear_search_history();
        if let Some(w) = weak.upgrade() {
            show_search_history(&w, &v);
        }
    });
    window.on_show_videos(|videos| {
        with_ui(|ui| {
            if let Some(w) = ui.window.upgrade() {
                w.set_videos(videos);
            }
            ui.refresh_lists();
        })
    });
    window.on_song_action(|list, index, action| {
        with_ui(|ui| {
            let tracks = ui.list(list);
            match action {
                // A search result starts a radio of similar songs.
                SongAction::Play if list == 0 => background(&ui.veena, move |v| {
                    v.play_search_result(tracks, index.max(0) as u32)
                }),
                SongAction::Play if list == 6 => {
                    background(&ui.veena, move |v| v.play_at(index.max(0) as u32))
                }
                SongAction::Play => play(ui, tracks, index),
                SongAction::Like => toggle_like(ui, tracks.get(index as usize).cloned()),
                SongAction::PlayNext => {
                    if let Some(t) = tracks.get(index as usize).cloned() {
                        background(&ui.veena, move |v| v.play_next(t));
                    }
                }
                SongAction::RemoveFromHistory => {
                    if let Some(t) = tracks.get(index as usize).cloned() {
                        let k = key(&t);
                        // Gone at once; the core saves the change.
                        ui.recent.retain(|r| key(r) != k);
                        ui.refresh_lists();
                        background(&ui.veena, move |v| v.remove_from_history(t));
                    }
                }
                SongAction::Queue => {
                    if let Some(t) = tracks.get(index as usize).cloned() {
                        background(&ui.veena, move |v| v.enqueue(vec![t]));
                    }
                }
                SongAction::AddToPlaylist => {
                    if let Some(t) = tracks.get(index as usize).cloned() {
                        if let Some(w) = ui.window.upgrade() {
                            w.set_picking_for(t.title.clone().into());
                        }
                        ui.picking = Some(t);
                    }
                }
                SongAction::RemoveFromPlaylist => {
                    if let Some(id) = ui.open_playlist.clone() {
                        ui.veena.remove_from_playlist(id, index as u32);
                        ui.reload_playlists();
                    }
                }
                SongAction::RemoveFromKept => {
                    if let Some(t) = tracks.get(index as usize).cloned() {
                        ui.veena.remove_from_cache(t);
                        ui.kept = ui.veena.cached_tracks();
                        ui.refresh_lists();
                    }
                }
                SongAction::RemoveFromQueue => {
                    background(&ui.veena, move |v| v.remove(index as u32));
                }
                SongAction::GoToArtist | SongAction::GoToAlbum => {
                    if let Some(t) = tracks.get(index as usize) {
                        open_browse(ui, t, action == SongAction::GoToAlbum);
                    }
                }
                SongAction::MoveUp | SongAction::MoveDown => {
                    let to = if action == SongAction::MoveUp {
                        index - 1
                    } else {
                        index + 1
                    };
                    if index < 0 || to < 0 || to as usize >= tracks.len() {
                        return;
                    }
                    reorder(ui, list, index as u32, to as u32);
                }
            }
        })
    });

    let veena = ui.borrow().veena.clone();
    let v = veena.clone();
    window.on_toggle(move || background(&v, |v| v.toggle_pause()));
    let v = veena.clone();
    window.on_next(move || background(&v, |v| v.next()));
    let v = veena.clone();
    window.on_previous(move || background(&v, |v| v.previous()));
    window.on_seek(|fraction| {
        with_ui(|ui| {
            let total = ui
                .state
                .duration_ms
                .or(ui.current().and_then(|t| t.duration_ms));
            if let Some(total) = total {
                let at = (total as f32 * fraction) as u64;
                background(&ui.veena, move |v| v.seek(at));
            }
        })
    });
    window.on_toggle_shuffle(|| {
        with_ui(|ui| {
            let on = !ui.state.shuffle;
            background(&ui.veena, move |v| v.set_shuffle(on));
        })
    });
    window.on_cycle_repeat(|| {
        with_ui(|ui| {
            let next = match ui.state.repeat {
                RepeatMode::Off => RepeatMode::All,
                RepeatMode::All => RepeatMode::One,
                RepeatMode::One => RepeatMode::Off,
            };
            background(&ui.veena, move |v| v.set_repeat(next));
        })
    });
    window.on_like_now(|| with_ui(|ui| toggle_like(ui, ui.current().cloned())));
    window.on_shuffle_liked(|| {
        with_ui(|ui| {
            let liked = ui.liked.clone();
            if liked.is_empty() {
                return;
            }
            // A different song to start with each time.
            let start = random_below(liked.len());
            background(&ui.veena, move |v| {
                v.set_shuffle(true);
                v.play(liked, start);
            });
        })
    });
    window.on_seek_by(|delta| with_ui(|ui| ui.seek_by(delta as i64)));
    window.on_set_volume(|volume| {
        with_ui(|ui| {
            if let Some(w) = ui.window.upgrade() {
                w.set_volume(volume);
            }
            background(&ui.veena, move |v| v.set_volume(volume));
        })
    });
    connect_library(window);
    let v = veena.clone();
    window.on_set_keep_songs(move |on| v.set_cache_enabled(on));
    let v = veena;
    window.on_set_offline(move |on| v.set_offline(on));
}

/// Move a song within the queue (list 6) or the open playlist (list 5).
fn reorder(ui: &mut Ui, list: i32, from: u32, to: u32) {
    if list == 6 {
        background(&ui.veena, move |v| v.move_track(from, to));
    } else if let Some(id) = ui.open_playlist.clone() {
        ui.veena.move_in_playlist(id, from, to);
        ui.reload_playlists();
    }
}

/// The bricks for Settings: what each does, or why it failed. They load
/// in the background at start, so this waits for them off the window's
/// thread.
fn load_bricks(window: slint::Weak<AppWindow>, veena: Arc<Veena>) {
    std::thread::spawn(move || {
        let mut plugins = veena.plugins();
        for _ in 0..60 {
            if !plugins.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            plugins = veena.plugins();
        }
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = window.upgrade() {
                show_bricks(&w, plugins);
            }
        });
    });
}

fn show_bricks(w: &AppWindow, plugins: Vec<veena_ffi::PluginInfo>) {
    let items: Vec<BrickItem> = plugins
        .into_iter()
        .map(|p| {
            let kinds: Vec<&str> = [(p.search, "Search"), (p.audio_links, "Audio links")]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
            BrickItem {
                name: if p.name.is_empty() {
                    p.id.clone()
                } else {
                    p.name.clone()
                }
                .into(),
                detail: match &p.error {
                    Some(e) => e.clone(),
                    None if kinds.is_empty() => "Lyrics".into(),
                    None => kinds.join(" · "),
                }
                .into(),
                version: p.version.into(),
                failed: p.error.is_some(),
            }
        })
        .collect();
    w.set_bricks(ModelRc::new(VecModel::from(items)));
}

/// Playlists, history and kept songs.
fn connect_library(window: &AppWindow) {
    window.on_reorder(|list, from, to| {
        with_ui(|ui| {
            if from >= 0 && to >= 0 {
                reorder(ui, list, from as u32, to as u32);
            }
        })
    });
    window.on_open_playlist(|id| {
        with_ui(|ui| {
            ui.open_playlist = Some(id.to_string());
            ui.reload_playlists();
        })
    });
    window.on_close_playlist(|| {
        with_ui(|ui| {
            ui.open_playlist = None;
            ui.playlist_tracks.clear();
            ui.refresh_lists();
        })
    });
    window.on_new_playlist(|name| {
        with_ui(|ui| {
            let id = ui.veena.create_playlist(name.trim().to_string());
            ui.open_playlist = Some(id);
            ui.reload_playlists();
        })
    });
    window.on_rename_playlist(|name| {
        with_ui(|ui| {
            if let Some(id) = ui.open_playlist.clone() {
                ui.veena.rename_playlist(id, name.trim().to_string());
                ui.reload_playlists();
            }
        })
    });
    window.on_delete_playlist(|| {
        with_ui(|ui| {
            if let Some(id) = ui.open_playlist.take() {
                ui.veena.delete_playlist(id);
                ui.reload_playlists();
            }
        })
    });
    window.on_browse_back(|| {
        with_ui(|ui| {
            ui.browse.opened += 1;
            if let Some(w) = ui.window.upgrade() {
                w.set_page(ui.browse.back_to);
            }
        })
    });
    window.on_browse_play(|shuffle| {
        with_ui(|ui| {
            let tracks = ui.browse.tracks.clone();
            if tracks.is_empty() {
                return;
            }
            let start = if shuffle {
                random_below(tracks.len())
            } else {
                0
            };
            background(&ui.veena, move |v| {
                v.set_shuffle(shuffle);
                v.play(tracks, start);
            });
        })
    });
    window.on_now_artist(|| {
        with_ui(|ui| {
            if let Some(t) = ui.current().cloned() {
                open_browse(ui, &t, false);
            }
        })
    });
    window.on_play_playlist(|shuffle| {
        with_ui(|ui| {
            let tracks = ui.playlist_tracks.clone();
            if tracks.is_empty() {
                return;
            }
            let start = if shuffle {
                random_below(tracks.len())
            } else {
                0
            };
            background(&ui.veena, move |v| {
                v.set_shuffle(shuffle);
                v.play(tracks, start);
            });
        })
    });
    window.on_pick_playlist(|id| {
        with_ui(|ui| {
            if let Some(t) = ui.picking.take() {
                ui.veena.add_to_playlist(id.to_string(), t);
            }
            if let Some(w) = ui.window.upgrade() {
                w.set_picking_for("".into());
            }
            ui.reload_playlists();
        })
    });
    window.on_pick_new_playlist(|name| {
        with_ui(|ui| {
            let id = ui.veena.create_playlist(name.trim().to_string());
            if let Some(t) = ui.picking.take() {
                ui.veena.add_to_playlist(id, t);
            }
            if let Some(w) = ui.window.upgrade() {
                w.set_picking_for("".into());
            }
            ui.reload_playlists();
        })
    });
    window.on_close_picker(|| {
        with_ui(|ui| {
            ui.picking = None;
            if let Some(w) = ui.window.upgrade() {
                w.set_picking_for("".into());
            }
        })
    });
    window.on_clear_history(|| {
        with_ui(|ui| {
            ui.veena.clear_history();
            ui.recent.clear();
            ui.refresh_lists();
        })
    });
    window.on_clear_kept(|| {
        with_ui(|ui| {
            ui.veena.clear_cache();
            ui.kept.clear();
            ui.refresh_lists();
        })
    });
    window.on_set_cache_limit(|choice| {
        with_ui(|ui| {
            ui.veena.set_cache_limit_mb(cache_limit_mb(choice));
            ui.kept = ui.veena.cached_tracks();
            ui.refresh_lists();
            if let Some(w) = ui.window.upgrade() {
                ambience_settings(&w).save();
            }
        })
    });
}

/// The space choices in Settings: 512 MB, 1, 2, 4 and 8 GB.
fn cache_limit_mb(choice: i32) -> u32 {
    512 << choice.clamp(0, 4)
}

/// A number below `n`, different each time (for where shuffle starts).
fn random_below(n: usize) -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as usize);
    (nanos % n.max(1)) as u32
}

fn ambience_settings(w: &AppWindow) -> AmbienceSettings {
    let choice = |n: i32| (0..4).contains(&n).then_some(n);
    AmbienceSettings {
        enabled: w.get_amb_enabled(),
        day_part: choice(w.get_amb_day()),
        season: choice(w.get_amb_season()),
        southern: w.get_amb_southern(),
        special_days: w.get_amb_special(),
        autoplay: w.get_autoplay(),
        cache_limit: w.get_cache_limit(),
        theme: w.get_theme_mode(),
        music_folder: w.get_music_folder().to_string(),
    }
}

/// Read the music folder again (off the window's thread) and show its songs.
fn scan_music(veena: &Arc<Veena>, w: &AppWindow) {
    let folder = expand_home(w.get_music_folder().trim());
    w.set_scanning(true);
    // Scanning can take a while; it gets its own thread so player commands
    // queued behind it are not held up.
    let v = veena.clone();
    std::thread::spawn(move || {
        v.set_music_folders(vec![folder.to_string_lossy().into_owned()]);
        let files = v.local_tracks();
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| {
                ui.files = files;
                if let Some(w) = ui.window.upgrade() {
                    w.set_scanning(false);
                }
                ui.refresh_lists();
            })
        });
    });
}

/// Greeting, sky and suggestions for right now.
fn show_moment(w: &AppWindow) {
    let m = Moment::now(&ambience_settings(w));
    w.set_scene(m.scene(Color::from_rgb_u8(0x11, 0x13, 0x18)));
    w.set_greeting(m.greeting().into());
    w.set_home_line(m.line().into());
    w.set_date_line(m.date_line().into());
    w.set_moods_title(format!("For this {}", m.moment_name()).into());
    let moods: Vec<slint::SharedString> = m.moods().into_iter().map(Into::into).collect();
    w.set_moods(ModelRc::new(VecModel::from(moods)));
    let mut label = format!(
        "{} · {}",
        ambience::DAY_PARTS[m.day_part()],
        ambience::SEASONS[m.season as usize]
    );
    if m.occasion.is_some() {
        label = format!("{label} · {}", m.greeting());
    }
    w.set_scene_label(label.into());
}

type Job = Box<dyn FnOnce() + Send>;

/// Run a player command off the window's thread. Commands run one at a
/// time, in the order given, on one long-lived thread, so the core sees
/// them in the order the listener made them.
pub(crate) fn background(veena: &Arc<Veena>, f: impl FnOnce(&Veena) + Send + 'static) {
    static WORKER: OnceLock<Mutex<std::sync::mpsc::Sender<Job>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                // One failing command must not stop the ones after it.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        Mutex::new(tx)
    });
    let veena = veena.clone();
    let _ = worker.lock().unwrap().send(Box::new(move || f(&veena)));
}

fn search(query: String) {
    let query = query.trim().to_string();
    if query.is_empty() {
        return;
    }
    with_ui(|ui| {
        if let Some(w) = ui.window.upgrade() {
            w.set_searching(true);
            w.set_search_message("".into());
            w.set_search_text(query.clone().into());
            w.set_page(1);
        }
        let veena = ui.veena.clone();
        std::thread::spawn(move || {
            let result = veena.search(query.clone());
            let _ = slint::invoke_from_event_loop(move || {
                with_ui(|ui| {
                    let Some(w) = ui.window.upgrade() else { return };
                    w.set_searching(false);
                    match result {
                        Ok(tracks) => {
                            if tracks.is_empty() {
                                w.set_search_message(
                                    format!("Nothing found for \"{query}\"").into(),
                                );
                            }
                            ui.results = tracks;
                        }
                        Err(e) => w.set_search_message(e.to_string().into()),
                    }
                    show_search_history(&w, &ui.veena);
                    ui.refresh_lists();
                })
            });
        });
    });
}

// ---------------------------------------------------------------- Backup

/// Where backups go: the Documents folder if there is one, else home.
fn backup_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let documents = home.join("Documents");
    if documents.is_dir() { documents } else { home }
}

/// The newest backup in the usual places, to offer for restoring.
fn latest_backup() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    [home.join("Documents"), home.join("Downloads"), home]
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("veena-library") && name.ends_with(".json")
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// `~/...` with the home folder written out.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// The path as the listener would write it, with `~` for home.
fn tidy_path(path: &Path) -> String {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) if path.starts_with(&home) => {
            format!("~/{}", path.strip_prefix(&home).unwrap_or(path).display())
        }
        _ => path.display().to_string(),
    }
}

fn back_up(ui: &mut Ui) {
    let Some(w) = ui.window.upgrade() else { return };
    let date = jiff::ZonedDateTime::now().date();
    let path = backup_dir().join(format!("veena-library-{date}.json"));
    match std::fs::write(&path, ui.veena.export_library()) {
        Ok(()) => {
            w.set_backup_note(format!("Saved to {}", tidy_path(&path)).into());
            w.set_restore_path(tidy_path(&path).into());
        }
        Err(e) => w.set_backup_note(format!("Couldn't save the backup: {e}").into()),
    }
}

fn restore(ui: &mut Ui, path: &str) {
    let Some(w) = ui.window.upgrade() else { return };
    let path = expand_home(path.trim());
    if path.as_os_str().is_empty() {
        w.set_restore_note("Type the path to a backup file first.".into());
        return;
    }
    let note = match std::fs::read_to_string(&path) {
        Ok(text) => match ui.veena.import_library(text) {
            Ok(summary) => {
                ui.liked = ui.veena.liked();
                ui.recent = ui.veena.history();
                ui.reload_playlists();
                show_search_history(&w, &ui.veena);
                summary
            }
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            format!("There's no file at {}.", tidy_path(&path))
        }
        Err(e) => format!("Couldn't open {}: {e}", tidy_path(&path)),
    };
    w.set_restore_note(note.into());
}

/// Suggestions for what is being typed, after a short pause so each key
/// press does not ask the internet. Older answers are dropped.
fn suggest(veena: Arc<Veena>, text: String) {
    static TYPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let typed = TYPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let current = move || TYPED.load(std::sync::atomic::Ordering::Relaxed) == typed;
    let text = text.trim().to_string();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        if !current() {
            return;
        }
        let found = if text.is_empty() {
            Vec::new()
        } else {
            veena.search_suggestions(text)
        };
        let _ = slint::invoke_from_event_loop(move || {
            if !current() {
                return;
            }
            with_ui(|ui| {
                if let Some(w) = ui.window.upgrade() {
                    let items: Vec<Suggestion> = found
                        .into_iter()
                        .map(|s| Suggestion {
                            text: s.text.into(),
                            past: s.past,
                        })
                        .collect();
                    w.set_suggestions(ModelRc::new(VecModel::from(items)));
                }
            })
        });
    });
}

/// Past searches for the Search page, newest first.
fn show_search_history(w: &AppWindow, veena: &Veena) {
    let history: Vec<slint::SharedString> =
        veena.search_history().into_iter().map(Into::into).collect();
    w.set_search_history(ModelRc::new(VecModel::from(history)));
}

/// The first of a song's artists ("A, B & C" gives "A").
fn main_artist(artist: &str) -> String {
    artist
        .split([',', '&'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Open the page of a song's artist (or album) and fetch its songs.
fn open_browse(ui: &mut Ui, track: &TrackInfo, album: bool) {
    let Some(w) = ui.window.upgrade() else { return };
    let artist = track
        .artist
        .as_deref()
        .map(main_artist)
        .filter(|a| !a.is_empty());
    let (kind, title, subtitle) = if album {
        let Some(title) = track.album.clone() else {
            return;
        };
        ("Album", title, artist.clone().unwrap_or_default())
    } else {
        let Some(name) = artist.clone() else { return };
        ("Artist", name, String::new())
    };
    if w.get_page() != 4 {
        ui.browse.back_to = w.get_page();
    }
    ui.browse.opened += 1;
    ui.browse.tracks.clear();
    let opened = ui.browse.opened;
    w.set_browse_kind(kind.into());
    w.set_browse_title(title.clone().into());
    w.set_browse_subtitle(subtitle.into());
    ui.browse.art = album.then(|| track.artwork.clone()).flatten();
    w.set_browse_message("".into());
    w.set_browse_loading(true);
    w.set_page(4);
    ui.refresh_lists();
    let (veena, source) = (ui.veena.clone(), track.source.clone());
    std::thread::spawn(move || {
        let result = if album {
            veena.album_tracks(title, artist, source)
        } else {
            veena.artist_tracks(title, source)
        };
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| {
                if ui.browse.opened != opened {
                    return;
                }
                let Some(w) = ui.window.upgrade() else { return };
                w.set_browse_loading(false);
                match result {
                    Ok(tracks) => {
                        if tracks.is_empty() {
                            w.set_browse_message("No songs found.".into());
                        }
                        // An artist page takes its picture from the top song.
                        if let Some(cover) = tracks.iter().find_map(|t| t.artwork.clone())
                            && (!album || ui.browse.art.is_none())
                        {
                            ui.browse.art = Some(cover);
                        }
                        let count = tracks.len();
                        if count > 0 {
                            let songs = if count == 1 {
                                "1 song".to_string()
                            } else {
                                format!("{count} songs")
                            };
                            let line = if album {
                                format!("{} · {songs}", w.get_browse_subtitle())
                                    .trim_start_matches(" · ")
                                    .to_string()
                            } else {
                                songs
                            };
                            w.set_browse_subtitle(line.into());
                        }
                        ui.browse.tracks = tracks;
                    }
                    Err(e) => w.set_browse_message(format!("Couldn't load: {e}").into()),
                }
                ui.refresh_lists();
            })
        });
    });
}

/// "1 song", "3 songs".
fn count(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", thousands(n))
    }
}

/// 4312 as "4,312".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Says when counting started, if that was well into the year.
fn wrapped_note(w: &WrappedInfo) -> String {
    if w.since == 0 {
        return String::new();
    }
    let Ok(at) = jiff::Timestamp::from_second(w.since as i64) else {
        return String::new();
    };
    let day = at.to_zoned_datetime(jiff::tz::TimeZone::system());
    if i32::from(day.year()) != w.year || day.day_of_year() <= 7 {
        return String::new();
    }
    format!(
        "Counted since {}. Songs played before then weren't counted.",
        day.strftime("%-d %B")
    )
}

fn play(ui: &Ui, tracks: Vec<TrackInfo>, index: i32) {
    if tracks.is_empty() {
        return;
    }
    let start = (index.max(0) as usize).min(tracks.len() - 1) as u32;
    background(&ui.veena, move |v| v.play(tracks, start));
}

fn toggle_like(ui: &mut Ui, track: Option<TrackInfo>) {
    let Some(track) = track else { return };
    let liked = !ui.veena.is_liked(track.kind.clone(), track.id.clone());
    ui.veena.set_liked(track, liked);
    ui.liked = ui.veena.liked();
    ui.refresh_lists();
}

// ---------------------------------------------------------------- Artwork

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// A picture in the cache: on its way, arrived, or failed (and when).
enum Art {
    Loading,
    Ready(Pixels),
    Failed(Instant),
}

/// How long after a failed fetch a picture is tried again.
const ART_RETRY: Duration = Duration::from_secs(60);

fn art_cache() -> &'static Mutex<HashMap<String, Art>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Art>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The picture at `url` if it has arrived; otherwise start fetching it and
/// refresh the lists when it does.
fn art(url: Option<&str>) -> Image {
    let Some(url) = url else {
        return Image::default();
    };
    let mut cache = art_cache().lock().unwrap();
    match cache.get(url) {
        Some(Art::Ready(pixels)) => Image::from_rgba8(pixels.clone()),
        Some(Art::Loading) => Image::default(),
        // Failed recently: wait a while before asking again.
        Some(Art::Failed(when)) if when.elapsed() < ART_RETRY => Image::default(),
        _ => {
            cache.insert(url.to_string(), Art::Loading);
            let url = url.to_string();
            std::thread::spawn(move || {
                let pixels = fetch_art(&url);
                let ok = pixels.is_some();
                let art = pixels.map_or_else(|| Art::Failed(Instant::now()), Art::Ready);
                art_cache().lock().unwrap().insert(url, art);
                if ok {
                    let _ = slint::invoke_from_event_loop(|| with_ui(|ui| ui.refresh_lists()));
                }
            });
            Image::default()
        }
    }
}

fn fetch_art(url: &str) -> Option<Pixels> {
    fetch_picture(url).or_else(|| {
        // Not every video has the large thumbnail; the standard one always exists.
        url.contains("/hq720.jpg")
            .then(|| url.replace("/hq720.jpg", "/hqdefault.jpg"))
            .and_then(|fallback| fetch_picture(&fallback))
    })
}

fn fetch_picture(url: &str) -> Option<Pixels> {
    // Covers of the listener's own files are files too.
    let bytes = if url.starts_with('/') {
        std::fs::read(url).ok()?
    } else {
        let mut response = veena_net::agent().get(url).call().ok()?;
        response
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .ok()?
    };
    let picture = image::load_from_memory(&bytes)
        .ok()?
        .thumbnail(480, 480)
        .to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(
        picture.as_raw(),
        picture.width(),
        picture.height(),
    ))
}

/// Colour the player from the artwork: a light accent and a deep container,
/// like Material You does from a wallpaper.
fn accent_from(url: Option<&str>) {
    let Some(url) = url.map(str::to_string) else {
        return;
    };
    std::thread::spawn(move || {
        // Wait for the picture if it is still downloading.
        let mut pixels = None;
        for _ in 0..40 {
            if let Some(Art::Ready(p)) = art_cache().lock().unwrap().get(&url) {
                pixels = Some(p.clone());
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        let pixels = pixels.or_else(|| fetch_art(&url))?;
        let (r, g, b) = vivid_average(pixels.as_bytes());
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| {
                if let Some(w) = ui.window.upgrade() {
                    let theme = w.global::<Theme>();
                    theme.set_accent_dark(mix((r, g, b), (255, 255, 255), 0.55));
                    theme.set_accent_container_dark(mix((r, g, b), (10, 10, 14), 0.62));
                    theme.set_accent_light(mix((r, g, b), (16, 18, 28), 0.45));
                    theme.set_accent_container_light(mix((r, g, b), (255, 255, 255), 0.78));
                }
            })
        });
        Some(())
    });
}

/// The average colour, weighting colourful pixels far above grey ones.
fn vivid_average(rgba: &[u8]) -> (u8, u8, u8) {
    let (mut r, mut g, mut b, mut weight) = (0f64, 0f64, 0f64, 0f64);
    for px in rgba.as_chunks::<4>().0.iter().step_by(3) {
        let (pr, pg, pb) = (px[0] as f64, px[1] as f64, px[2] as f64);
        let max = pr.max(pg).max(pb);
        let min = pr.min(pg).min(pb);
        let saturation = if max > 0.0 { (max - min) / max } else { 0.0 };
        let w = 0.02 + saturation * saturation * (max / 255.0);
        r += pr * w;
        g += pg * w;
        b += pb * w;
        weight += w;
    }
    if weight == 0.0 {
        return (120, 140, 200);
    }
    ((r / weight) as u8, (g / weight) as u8, (b / weight) as u8)
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::from_rgb_u8(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

// ---------------------------------------------------------------- Helpers

fn dir(env: &str, fallback: &str) -> PathBuf {
    std::env::var_os(env)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback)
        })
        .join("veena")
}

/// Copy the bundled bricks in, unless the updater manages a newer version.
/// Put the app's bricks in the plugin folder; a newer downloaded brick is
/// kept (the core decides which is newer).
fn install_bundled_bricks(dir: &Path) -> Result<(), veena_ffi::VeenaError> {
    let bricks = BUNDLED
        .iter()
        .map(|(name, code)| veena_ffi::BundledBrick {
            name: (*name).to_owned(),
            code: (*code).to_owned(),
        })
        .collect();
    veena_ffi::install_bundled_bricks(dir.display().to_string(), bricks)
}

/// Check for signed brick updates now and then once a day, while the app
/// runs. New bricks are swapped in without restarting.
fn check_brick_updates(veena: Arc<Veena>) {
    let (url, key) = (veena_ffi::brick_update_url(), veena_ffi::brick_update_key());
    if url.is_empty() || key.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("brick-updates".into())
        .spawn(move || {
            loop {
                match veena.update_plugins(url.clone(), key.clone()) {
                    Ok(report) => eprintln!("veena: brick update: {report}"),
                    Err(e) => eprintln!("veena: brick update failed: {e}"),
                }
                std::thread::sleep(Duration::from_secs(24 * 3600));
            }
        });
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn songs(n: usize) -> String {
    if n == 1 {
        "1 song".into()
    } else {
        format!("{n} songs")
    }
}

fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MB", bytes >> 20)
    }
}

fn friendly(message: &str) -> String {
    let title = message
        .strip_prefix("cannot play ")
        .and_then(|rest| rest.split_once(": "))
        .map(|(t, _)| t);
    match title {
        Some(t) => format!("Can't play \"{t}\"."),
        None => "Something went wrong.".into(),
    }
}

// ---------------------------------------------------------------- Screenshots

/// `--screenshot FILE [--search QUERY] [--videos] [--play N] [--play-recent N]
/// [--keep-playing] [--seek SECONDS] [--page N] [--size WxH] [--wait SECONDS]
/// [--frames N --interval MS] [--expand-lyrics-at FRAME,FRAME…]`:
/// drive the app without a person and save pictures of the window. Used to
/// show the app from a machine without a screen; several frames make a
/// recording.
#[derive(Clone, Default)]
struct Options {
    screenshot: Option<PathBuf>,
    search: Option<String>,
    play: Option<i32>,
    page: Option<i32>,
    videos: bool,
    wait: u64,
    /// Window size for the picture, e.g. 1360x1500.
    size: Option<(u32, u32)>,
    /// Play this entry of Recently played instead of a search result.
    play_recent: Option<i32>,
    /// Leave the song playing (by default it pauses, for a still picture).
    keep_playing: bool,
    seek: Option<u64>,
    frames: u32,
    interval_ms: u64,
    /// Press the lyrics' expand button when these frames are taken.
    expand_lyrics_at: Vec<u32>,
    /// Move the (paused) song this many milliseconds forward per frame, for
    /// recordings on machines without a real sound device.
    step_ms: Option<u64>,
}

impl Options {
    fn parse() -> Self {
        let mut options = Options {
            wait: 8,
            ..Default::default()
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--screenshot" => options.screenshot = args.next().map(PathBuf::from),
                "--search" => options.search = args.next(),
                "--play" => options.play = args.next().and_then(|n| n.parse().ok()),
                "--page" => options.page = args.next().and_then(|n| n.parse().ok()),
                "--videos" => options.videos = true,
                "--size" => {
                    options.size = args.next().and_then(|s| {
                        let (w, h) = s.split_once('x')?;
                        Some((w.parse().ok()?, h.parse().ok()?))
                    })
                }
                "--play-recent" => options.play_recent = args.next().and_then(|n| n.parse().ok()),
                "--keep-playing" => options.keep_playing = true,
                "--seek" => options.seek = args.next().and_then(|n| n.parse().ok()),
                "--frames" => {
                    options.frames = args.next().and_then(|n| n.parse().ok()).unwrap_or(1)
                }
                "--interval" => {
                    options.interval_ms = args.next().and_then(|n| n.parse().ok()).unwrap_or(250)
                }
                "--step-ms" => options.step_ms = args.next().and_then(|n| n.parse().ok()),
                "--expand-lyrics-at" => {
                    options.expand_lyrics_at = args
                        .next()
                        .map(|list| list.split(',').filter_map(|n| n.parse().ok()).collect())
                        .unwrap_or_default()
                }
                "--wait" => options.wait = args.next().and_then(|n| n.parse().ok()).unwrap_or(8),
                _ => {}
            }
        }
        options
    }
}

fn snapshot(w: &AppWindow, file: &Path) {
    match w.window().take_snapshot() {
        Ok(shot) => {
            let picture =
                image::RgbaImage::from_raw(shot.width(), shot.height(), shot.as_bytes().to_vec());
            if let Some(Err(e)) = picture.map(|p| p.save(file)) {
                eprintln!("could not save the picture: {e}");
            }
        }
        Err(e) => eprintln!("could not take a picture: {e}"),
    }
}

fn run_screenshot(window: &AppWindow, file: PathBuf, options: Options) {
    if let Some((w, h)) = options.size {
        window.window().set_size(slint::PhysicalSize::new(w, h));
    }
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::from_millis(500), move || {
        if options.videos {
            with_ui(|ui| {
                if let Some(w) = ui.window.upgrade() {
                    w.set_videos(true);
                }
            });
        }
        if let Some(query) = options.search.clone() {
            search(query);
        }
        let play_at = options.play;
        let page = options.page;
        let weak2 = weak.clone();
        // Give the search time to finish before playing.
        let (play_recent, keep_playing, seek) =
            (options.play_recent, options.keep_playing, options.seek);
        slint::Timer::single_shot(Duration::from_secs(6), move || {
            if let Some(i) = play_at {
                PAUSE_ON_START.with(|p| p.set(!keep_playing));
                with_ui(|ui| play(ui, ui.list(0), i));
            }
            if let Some(i) = play_recent {
                PAUSE_ON_START.with(|p| p.set(!keep_playing));
                with_ui(|ui| play(ui, ui.list(1), i));
            }
            if let Some(secs) = seek {
                slint::Timer::single_shot(Duration::from_secs(2), move || {
                    with_ui(|ui| background(&ui.veena, move |v| v.seek(secs * 1000)));
                });
            }
            let weak3 = weak2.clone();
            slint::Timer::single_shot(Duration::from_secs(options.wait), move || {
                if let (Some(w), Some(p)) = (weak3.upgrade(), page) {
                    w.set_page(p);
                }
                let frames = options.frames.max(1);
                let interval = options.interval_ms.max(50);
                let expand_at = options.expand_lyrics_at.clone();
                let (step, start) = (options.step_ms, options.seek.unwrap_or(0) * 1000);
                for n in 0..frames {
                    let weak4 = weak3.clone();
                    let press = expand_at.contains(&n);
                    // Several frames are numbered: shot-000.png, shot-001.png...
                    let file = if frames == 1 {
                        file.clone()
                    } else {
                        file.with_file_name(format!(
                            "{}-{n:03}.png",
                            file.file_stem().unwrap_or_default().to_string_lossy()
                        ))
                    };
                    let last = n + 1 == frames;
                    let delay = Duration::from_millis(800 + interval * n as u64);
                    slint::Timer::single_shot(delay, move || {
                        if let Some(w) = weak4.upgrade() {
                            if press {
                                w.set_lyrics_expanded(!w.get_lyrics_expanded());
                            }
                            if let Some(step) = step {
                                let at = start + step * n as u64;
                                with_ui(|ui| background(&ui.veena, move |v| v.seek(at)));
                            }
                            // A picture right after a press would freeze the window
                            // through the animation; recordings capture it instead.
                            if !press {
                                snapshot(&w, &file);
                            }
                        }
                        if last {
                            let _ = slint::quit_event_loop();
                        }
                    });
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use veena_ffi::{LyricLineInfo, LyricWordInfo};

    fn line(time_ms: Option<u64>, text: &str) -> LyricLineInfo {
        LyricLineInfo {
            time_ms,
            text: text.into(),
            words: Vec::new(),
        }
    }

    #[test]
    fn lines_timed_as_a_whole_share_their_time_by_word_length() {
        let lines = [
            line(Some(1000), "No one can rewrite"),
            line(Some(3150), "the stars"),
        ];
        let words = word_times(&lines, 0);
        let texts: Vec<&str> = words.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(texts, ["No ", "one ", "can ", "rewrite"]);
        // 2000 ms (to 150 ms before the next line) over 2 + 3 + 3 + 7 letters.
        let starts: Vec<u64> = words.iter().map(|(_, at)| *at).collect();
        assert_eq!(starts, [1000, 1266, 1666, 2066]);
    }

    #[test]
    fn word_timings_are_used_when_the_lyrics_have_them() {
        let mut timed = line(Some(500), "Hello there");
        timed.words = vec![
            LyricWordInfo {
                time_ms: 500,
                text: "Hello ".into(),
            },
            LyricWordInfo {
                time_ms: 900,
                text: "there".into(),
            },
        ];
        assert_eq!(
            word_times(&[timed], 0),
            [("Hello ".to_string(), 500), ("there".to_string(), 900)]
        );
    }

    #[test]
    fn long_gaps_and_blank_or_untimed_lines() {
        // A 60 s instrumental gap: the words still fit in 8 s.
        let lines = [line(Some(0), "a b"), line(Some(60_000), "c")];
        assert_eq!(word_times(&lines, 0).last().unwrap().1, 4000);
        assert!(word_times(&[line(Some(0), "   ")], 0).is_empty());
        assert!(word_times(&[line(None, "untimed")], 0).is_empty());
    }
}
