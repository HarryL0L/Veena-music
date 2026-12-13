//! The Veena core for the Android app (and any other front end).
//!
//! Exposes one [`Veena`] object through UniFFI; Kotlin bindings are
//! generated from this crate. All calls are thread-safe. Calls that wait
//! for the network (`search`, `update_plugins`) block, so call them off the
//! UI thread.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use veena_core::{Catalog, Repeat, SourceRegistry, Track, TrackId, UrlSource};
use veena_player::{PlaybackState, Player, PlayerEvent, Snapshot};
use veena_plugin::Options;

mod listening;
mod radio;
mod saved_queue;

uniffi::setup_scaffolding!();

/// Pressing "next" this early in a song counts as skipping it.
const SKIP_WINDOW: Duration = Duration::from_secs(30);

/// Errors arrive in Kotlin as `VeenaException` with this text as `message`.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum VeenaError {
    #[error("{message}")]
    Failed { message: String },
}

impl VeenaError {
    fn new(message: impl ToString) -> Self {
        Self::Failed {
            message: message.to_string(),
        }
    }
}

/// A track as the interface shows it.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TrackInfo {
    /// Content kind, e.g. `youtube`.
    pub kind: String,
    /// Id within the kind.
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub artwork: Option<String>,
    /// Name of the catalog that found it, e.g. `YouTube Music`.
    pub source: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PlayState {
    Stopped,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

/// Everything the player screen needs.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PlayerState {
    pub state: PlayState,
    pub queue: Vec<TrackInfo>,
    pub current: Option<u32>,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// A sleep timer is waiting for the current song to end.
    pub pause_at_end: bool,
}

/// A search to suggest while typing.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SearchSuggestion {
    pub text: String,
    /// One of the listener's own past searches.
    pub past: bool,
}

/// One line of lyrics; `time_ms` is when it is sung, for synced lyrics.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LyricLineInfo {
    pub time_ms: Option<u64>,
    pub text: String,
    /// Word-by-word timing, when the lyrics have it.
    pub words: Vec<LyricWordInfo>,
}

/// One word (with any space after it) and when it is sung.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LyricWordInfo {
    pub time_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LyricsInfo {
    pub lines: Vec<LyricLineInfo>,
    /// Every line has a time, so the lyrics can follow the song.
    pub synced: bool,
    pub instrumental: bool,
    /// The brick that found them.
    pub source: String,
}

/// A year of listening summed up.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct WrappedInfo {
    pub year: i32,
    pub minutes: u64,
    /// Plays of at least half a minute (or half the song).
    pub plays: u32,
    /// Different songs played.
    pub songs: u32,
    pub artists: u32,
    pub top_songs: Vec<TopSongInfo>,
    pub top_artists: Vec<TopGroupInfo>,
    pub top_albums: Vec<TopGroupInfo>,
    /// Minutes in each month, January first.
    pub months: Vec<u64>,
    /// Minutes in the morning, afternoon, evening and night.
    pub times_of_day: Vec<u64>,
    /// When counting started that year (seconds since 1970; 0 if never).
    pub since: u64,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TopSongInfo {
    pub track: TrackInfo,
    pub plays: u32,
    pub minutes: u64,
}

/// An artist or album in Wrapped.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TopGroupInfo {
    pub name: String,
    /// The album's artist; empty for artists.
    pub artist: String,
    pub artwork: Option<String>,
    pub plays: u32,
    pub minutes: u64,
}

/// A playlist as the library screen lists it.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PlaylistInfo {
    pub id: String,
    pub name: String,
    pub count: u32,
    /// Artwork of the first song, if any.
    pub artwork: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub search: bool,
    pub audio_links: bool,
    /// Why it did not load, if it did not.
    pub error: Option<String>,
}

/// Receives player updates. Called from a background thread.
#[uniffi::export(callback_interface)]
pub trait PlayerListener: Send + Sync {
    fn on_state(&self, state: PlayerState);
    fn on_error(&self, message: String);
}

/// Makes YouTube proof-of-origin tokens for bricks. On Android this is a
/// hidden web view. Called from a brick's thread and may block.
#[uniffi::export(callback_interface)]
pub trait TokenMinter: Send + Sync {
    fn mint(&self, identifier: String) -> Option<String>;
}

struct MinterAdapter(Box<dyn TokenMinter>);

impl veena_plugin::TokenMinter for MinterAdapter {
    fn mint(&self, identifier: &str) -> Option<String> {
        self.0.mint(identifier.to_string())
    }
}

/// Whether a newer build of the app is out.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AppUpdateInfo {
    pub available: bool,
    /// The running build knows its commit (development builds don't, so
    /// they can't tell whether they are older).
    pub known: bool,
    /// Short commit of the running build, and of the newest.
    pub current: String,
    pub latest: String,
    /// The change the newest build brought, and when (YYYY-MM-DD).
    pub title: String,
    pub date: String,
    /// Size of the download for this device; 0 when there is none.
    pub size_bytes: u64,
}

/// Hears how much of an app update has arrived.
#[uniffi::export(callback_interface)]
pub trait DownloadProgress: Send + Sync {
    fn on_progress(&self, received: u64, total: u64);
}

fn short(commit: &str) -> String {
    commit.chars().take(7).collect()
}

/// Ask GitHub whether there is a newer build than `current_commit` (the one
/// this app was built from), with `asset` as the file for this device
/// (e.g. "veena-arm64.apk"). Blocks; call it off the main thread.
#[uniffi::export]
pub fn check_app_update(
    current_commit: String,
    asset: String,
) -> Result<AppUpdateInfo, VeenaError> {
    let release = veena_updater::check_app(&asset).map_err(VeenaError::new)?;
    Ok(AppUpdateInfo {
        available: release.is_newer_than(&current_commit) && release.download.is_some(),
        known: !current_commit.trim().is_empty(),
        current: short(current_commit.trim()),
        latest: short(&release.commit),
        title: release.title,
        date: release.date,
        size_bytes: release.download.map_or(0, |d| d.size),
    })
}

/// Download the newest build's `asset` to `dest`, checking it against the
/// hash GitHub publishes. Blocks; call it off the main thread.
#[uniffi::export]
pub fn download_app_update(
    asset: String,
    dest: String,
    progress: Box<dyn DownloadProgress>,
) -> Result<(), VeenaError> {
    let release = veena_updater::check_app(&asset).map_err(VeenaError::new)?;
    let download = release
        .download
        .ok_or_else(|| VeenaError::new(format!("the newest build has no {asset}")))?;
    let total = download.size;
    let mut last = 0u64;
    veena_updater::download_app(&download, std::path::Path::new(&dest), &mut |n| {
        // Every half megabyte is plenty for a progress bar.
        if n - last >= 512 * 1024 || n == total {
            last = n;
            progress.on_progress(n, total);
        }
    })
    .map_err(VeenaError::new)
}

/// Let bricks ask the app for proof-of-origin tokens.
#[uniffi::export]
pub fn set_token_minter(minter: Box<dyn TokenMinter>) {
    veena_plugin::set_token_minter(Some(std::sync::Arc::new(MinterAdapter(minter))));
}

#[derive(uniffi::Object)]
pub struct Veena {
    runtime: tokio::runtime::Runtime,
    registry: SourceRegistry,
    player: Player,
    plugins_dir: PathBuf,
    plugins: Mutex<Vec<PluginInfo>>,
    /// Held while bricks are updated or (re)loaded, so a slow load that
    /// started earlier never puts back bricks an update just replaced, and
    /// two update checks never install at once.
    plugins_busy: Mutex<()>,
    /// Source names by track (kind, id), to label tracks in the queue.
    sources: Mutex<std::collections::HashMap<(String, String), String>>,
    /// Liked songs, history and playlists.
    library: Arc<veena_library::Library>,
    /// Songs kept for offline listening.
    cache: Arc<veena_player::AudioCache>,
    lyric_bricks: Mutex<Vec<Arc<veena_plugin::PluginBrick>>>,
    /// Set once the bricks have loaded for the first time.
    plugins_ready: (Mutex<bool>, std::sync::Condvar),
    lyrics_cache: Mutex<std::collections::HashMap<(String, String), Option<LyricsInfo>>>,
    /// Add recommended songs when the queue is about to run out.
    autoplay: AtomicBool,
    /// The song recommendations were last fetched for, so each song asks once.
    radio_seed: Mutex<Option<TrackId>>,
    /// The song playing and how far in it is, to notice early skips.
    playing: Mutex<(Option<Track>, Duration)>,
    /// Where the queue is saved, to put it back after the app closes.
    queue_path: PathBuf,
    /// Music files on this device.
    local: Arc<veena_src_local::LocalSource>,
}

#[uniffi::export]
impl Veena {
    /// Start the core. Plugins are loaded from `<data_dir>/plugins`; songs
    /// kept for offline listening go in `cache_dir`.
    #[uniffi::constructor]
    pub fn new(data_dir: String, cache_dir: String) -> Result<Arc<Self>, VeenaError> {
        init_logging();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("veena")
            .build()
            .map_err(VeenaError::new)?;
        let library = Arc::new(veena_library::Library::open(
            PathBuf::from(&data_dir).join("library.json"),
        ));
        let queue_path = PathBuf::from(&data_dir).join("queue.json");
        let plugins_dir = PathBuf::from(data_dir).join("plugins");
        std::fs::create_dir_all(&plugins_dir).map_err(VeenaError::new)?;

        let registry = SourceRegistry::new();
        // Built-in audio sources: files on the device and direct links.
        let local = Arc::new(veena_src_local::LocalSource::with_covers(
            PathBuf::from(&cache_dir).join("covers"),
        ));
        registry.add_resolver(local.clone());
        registry.add_catalog(local.clone());
        registry.add_resolver(Arc::new(UrlSource));
        let cache = veena_player::AudioCache::open(
            PathBuf::from(cache_dir).join("songs"),
            DEFAULT_CACHE_BYTES,
        );
        let player = runtime
            .block_on(async { Player::with_cache(registry.clone(), Some(cache.clone())) })
            .map_err(VeenaError::new)?;
        let veena = Arc::new(Self {
            runtime,
            registry,
            player,
            plugins_dir,
            plugins: Mutex::default(),
            plugins_busy: Mutex::default(),
            sources: Mutex::default(),
            library,
            cache,
            lyric_bricks: Mutex::default(),
            plugins_ready: (Mutex::new(false), std::sync::Condvar::new()),
            lyrics_cache: Mutex::default(),
            autoplay: AtomicBool::new(true),
            radio_seed: Mutex::default(),
            playing: Mutex::default(),
            queue_path,
            local,
        });
        // Loading bricks runs their code, which takes a moment; do it in the
        // background so the app opens at once. Searching and playing wait
        // for it (see `wait_for_plugins`).
        let loader = veena.clone();
        std::thread::Builder::new()
            .name("veena-plugins".into())
            .spawn(move || {
                loader.reload_plugins();
                let (lock, ready) = &loader.plugins_ready;
                *lock.lock().unwrap() = true;
                ready.notify_all();
            })
            .map_err(VeenaError::new)?;
        veena.restore_queue();
        veena.record_history();
        Ok(veena)
    }

    /// (Re)load every brick from the plugin folder.
    pub fn reload_plugins(&self) {
        let _busy = self.plugins_busy.lock().unwrap_or_else(|e| e.into_inner());
        self.load_plugins();
    }

    /// Lyrics for a song from the lyrics bricks, best first; `None` if no
    /// brick found any. Blocks while searching; results are remembered.
    pub fn lyrics(&self, track: TrackInfo) -> Option<LyricsInfo> {
        self.wait_for_plugins();
        let key = (track.kind.clone(), track.id.clone());
        if let Some(found) = self.lyrics_cache.lock().unwrap().get(&key) {
            return found.clone();
        }
        let bricks = self.lyric_bricks.lock().unwrap().clone();
        let track = from_info(&track);
        let mut found = None;
        let mut failed = false;
        for brick in bricks {
            match self.runtime.block_on(brick.lyrics(&track)) {
                Ok(Some(lyrics)) => {
                    found = Some(LyricsInfo {
                        synced: lyrics.synced(),
                        instrumental: lyrics.instrumental,
                        source: lyrics.source,
                        lines: lyrics
                            .lines
                            .into_iter()
                            .map(|l| LyricLineInfo {
                                time_ms: l.time.map(|t| t.as_millis() as u64),
                                text: l.text,
                                words: l
                                    .words
                                    .into_iter()
                                    .map(|w| LyricWordInfo {
                                        time_ms: w.time.as_millis() as u64,
                                        text: w.text,
                                    })
                                    .collect(),
                            })
                            .collect(),
                    });
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    failed = true;
                    log::info!("lyrics from {}: {e}", brick.meta().name);
                }
            }
        }
        // "None found" is only certain when every brick answered; after an
        // error (offline, a timeout) ask again next time.
        if found.is_none() && failed {
            return None;
        }
        let mut cache = self.lyrics_cache.lock().unwrap();
        if cache.len() > 200 {
            cache.clear();
        }
        cache.insert(key, found.clone());
        found
    }

    pub fn plugins(&self) -> Vec<PluginInfo> {
        self.plugins.lock().unwrap().clone()
    }

    /// Search every catalog. Blocks; call off the UI thread.
    pub fn search(&self, query: String) -> Result<Vec<TrackInfo>, VeenaError> {
        self.library.record_search(&query);
        self.wait_for_plugins();
        let results = self.runtime.block_on(async {
            let mut all = Vec::new();
            let mut errors = Vec::new();
            for catalog in self.registry.catalogs() {
                match catalog.search(&query).await {
                    Ok(tracks) => {
                        all.extend(tracks.into_iter().map(|t| (catalog.name().to_owned(), t)))
                    }
                    Err(e) => errors.push(format!("{}: {e}", catalog.name())),
                }
            }
            (all, errors)
        });
        let (tracks, errors) = results;
        if tracks.is_empty() && !errors.is_empty() {
            return Err(VeenaError::new(errors.join("; ")));
        }
        let mut sources = self.sources.lock().unwrap();
        Ok(tracks
            .into_iter()
            .map(|(source, track)| {
                sources.insert((track.id.kind.clone(), track.id.id.clone()), source.clone());
                to_info(&track, source)
            })
            .collect())
    }

    /// Look for music files in these folders (a path may also be a single
    /// file) from now on. Returns how many songs were found. Blocks while
    /// the files are read; call off the UI thread.
    pub fn set_music_folders(&self, folders: Vec<String>) -> u32 {
        let roots = folders.iter().map(|f| f.trim()).filter(|f| !f.is_empty());
        self.local.set_roots(roots.map(PathBuf::from)) as u32
    }

    /// Every music file found in the folders given to
    /// [`Self::set_music_folders`], in folder order.
    pub fn local_tracks(&self) -> Vec<TrackInfo> {
        let name = veena_core::Catalog::name(self.local.as_ref()).to_owned();
        let mut sources = self.sources.lock().unwrap();
        self.local
            .tracks()
            .iter()
            .map(|track| {
                sources.insert((track.id.kind.clone(), track.id.id.clone()), name.clone());
                to_info(track, name.clone())
            })
            .collect()
    }

    /// Searches to suggest while `query` is typed: matching past searches
    /// first, then what the catalogs suggest. Blocks; call off the UI thread
    /// and drop answers for text that has since changed.
    pub fn search_suggestions(&self, query: String) -> Vec<SearchSuggestion> {
        const MOST: usize = 8;
        let typed = query.trim().to_lowercase();
        if typed.is_empty() {
            return Vec::new();
        }
        let mut past: Vec<String> = self
            .library
            .searches()
            .into_iter()
            .filter(|s| s.to_lowercase().contains(&typed) && s.to_lowercase() != typed)
            .collect();
        // Those that start with what was typed come first.
        past.sort_by_key(|s| !s.to_lowercase().starts_with(&typed));
        past.truncate(3);
        self.wait_for_plugins();
        let catalogs = self.registry.catalogs();
        let suggested = self.runtime.block_on(async {
            let mut all = Vec::new();
            for catalog in catalogs {
                match catalog.suggestions(query.trim()).await {
                    Ok(words) => all.extend(words),
                    Err(e) => {
                        log::debug!(target: "veena", "suggestions from {}: {e}", catalog.name())
                    }
                }
            }
            all
        });
        let mut seen = std::collections::HashSet::new();
        past.into_iter()
            .map(|text| (text, true))
            .chain(suggested.into_iter().map(|text| (text, false)))
            .filter(|(text, _)| !text.trim().is_empty() && seen.insert(text.trim().to_lowercase()))
            .take(MOST)
            .map(|(text, past)| SearchSuggestion { text, past })
            .collect()
    }

    /// An artist's songs, most popular first. `source` is the catalog that
    /// found the song the listener came from; it is asked first. Blocks.
    pub fn artist_tracks(
        &self,
        name: String,
        source: String,
    ) -> Result<Vec<TrackInfo>, VeenaError> {
        log::info!(target: "veena", "artist page: {name}");
        self.browse(&source, |catalog| {
            let name = name.clone();
            async move { catalog.artist(&name).await }
        })
    }

    /// The songs of an album, in order. Blocks.
    pub fn album_tracks(
        &self,
        title: String,
        artist: Option<String>,
        source: String,
    ) -> Result<Vec<TrackInfo>, VeenaError> {
        log::info!(target: "veena", "album page: {title}");
        self.browse(&source, |catalog| {
            let (title, artist) = (title.clone(), artist.clone());
            async move { catalog.album(&title, artist.as_deref()).await }
        })
    }

    /// Replace the queue with `tracks` and play from `start`.
    pub fn play(&self, tracks: Vec<TrackInfo>, start: u32) {
        self.wait_for_plugins();
        self.remember_sources(&tracks);
        *self.radio_seed.lock().unwrap() = None;
        self.player.clear();
        self.player.enqueue(tracks.iter().map(from_info).collect());
        self.player.play_at(start as usize);
    }

    /// Play a search result. With autoplay on, the song plays on its own and
    /// recommendations follow it, like a radio; otherwise the other results
    /// are queued after it.
    pub fn play_search_result(&self, results: Vec<TrackInfo>, index: u32) {
        let index = index as usize;
        if self.autoplay.load(Ordering::Relaxed) && index < results.len() {
            self.play(vec![results[index].clone()], 0);
        } else {
            self.play(results, index as u32);
        }
    }

    /// Recommend and add similar songs when the queue is about to run out.
    pub fn set_autoplay(&self, enabled: bool) {
        self.autoplay.store(enabled, Ordering::Relaxed);
    }

    pub fn autoplay(&self) -> bool {
        self.autoplay.load(Ordering::Relaxed)
    }

    /// Add tracks to the end of the queue.
    pub fn enqueue(&self, tracks: Vec<TrackInfo>) {
        self.remember_sources(&tracks);
        self.player.enqueue(tracks.iter().map(from_info).collect());
    }

    /// Play this track right after the current one.
    pub fn play_next(&self, track: TrackInfo) {
        self.remember_sources(std::slice::from_ref(&track));
        self.player.play_next(from_info(&track));
    }

    /// Remove a queue entry.
    pub fn remove(&self, index: u32) {
        self.player.remove(index as usize);
    }

    /// Move a queue entry; the current track keeps playing.
    pub fn move_track(&self, from: u32, to: u32) {
        self.player.move_track(from as usize, to as usize);
    }

    pub fn play_at(&self, index: u32) {
        self.player.play_at(index as usize);
    }

    pub fn toggle_pause(&self) {
        self.player.toggle_pause();
    }

    pub fn play_current(&self) {
        self.player.play();
    }

    pub fn pause(&self) {
        self.player.pause();
    }

    pub fn next(&self) {
        // Leaving a song in its first seconds says something about it.
        let (track, position) = self.playing.lock().unwrap().clone();
        if let Some(track) = track.filter(|_| position < SKIP_WINDOW) {
            let library = self.library.clone();
            self.runtime
                .spawn_blocking(move || library.record_skip(&track));
        }
        self.player.next();
    }

    pub fn previous(&self) {
        self.player.previous();
    }

    pub fn stop(&self) {
        self.player.stop();
    }

    pub fn seek(&self, position_ms: u64) {
        self.player.seek(Duration::from_millis(position_ms));
    }

    pub fn set_volume(&self, volume: f32) {
        self.player.set_volume(volume);
    }

    pub fn set_shuffle(&self, shuffle: bool) {
        self.player.set_shuffle(shuffle);
    }

    pub fn set_repeat(&self, repeat: RepeatMode) {
        self.player.set_repeat(match repeat {
            RepeatMode::Off => Repeat::Off,
            RepeatMode::All => Repeat::All,
            RepeatMode::One => Repeat::One,
        });
    }

    /// Sleep timer: pause when the current song ends (also with repeat-one).
    /// The next song is loaded, paused, ready to resume.
    pub fn set_pause_at_end(&self, on: bool) {
        self.player.set_pause_at_end(on);
    }

    pub fn state(&self) -> PlayerState {
        let snapshot = self.runtime.block_on(self.player.snapshot());
        self.to_state(snapshot)
    }

    /// Deliver every state change and error to `listener`.
    pub fn set_listener(self: Arc<Self>, listener: Box<dyn PlayerListener>) {
        let mut events = self.player.subscribe();
        let veena = self.clone();
        self.runtime.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(PlayerEvent::Error(message)) => listener.on_error(message),
                    Ok(_) => {
                        let snapshot = veena.player.snapshot().await;
                        listener.on_state(veena.to_state(snapshot));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // ------------------------------------------------------------ Offline cache

    /// Keep songs as they stream, to play them again without the internet.
    pub fn set_cache_enabled(&self, enabled: bool) {
        self.cache.set_enabled(enabled);
    }

    /// The most space kept songs may use; the oldest go first.
    pub fn set_cache_limit_mb(&self, megabytes: u32) {
        self.cache.set_limit(megabytes as u64 * 1024 * 1024);
    }

    /// Offline mode: play only songs that are kept on this device.
    pub fn set_offline(&self, offline: bool) {
        self.cache.set_offline(offline);
    }

    pub fn cache_usage_bytes(&self) -> u64 {
        self.cache.usage()
    }

    /// Songs kept on this device, most recently played first.
    pub fn cached_tracks(&self) -> Vec<TrackInfo> {
        let sources = self.sources.lock().unwrap();
        self.cache
            .entries()
            .iter()
            .map(|e| {
                let source = sources
                    .get(&(e.track.id.kind.clone(), e.track.id.id.clone()))
                    .cloned()
                    .unwrap_or_else(|| "Saved".into());
                to_info(&e.track, source)
            })
            .collect()
    }

    pub fn is_cached(&self, kind: String, id: String) -> bool {
        self.cache.contains(&Track::new(TrackId::new(kind, id), ""))
    }

    pub fn remove_from_cache(&self, track: TrackInfo) {
        self.cache.remove(&from_info(&track));
    }

    pub fn clear_cache(&self) {
        self.cache.clear();
    }

    // ------------------------------------------------------------ Library

    /// Liked songs, most recently liked first.
    pub fn liked(&self) -> Vec<TrackInfo> {
        self.library.liked().iter().map(entry_info).collect()
    }

    pub fn is_liked(&self, kind: String, id: String) -> bool {
        self.library.is_liked(&TrackId::new(kind, id))
    }

    pub fn set_liked(&self, track: TrackInfo, liked: bool) {
        self.library.set_liked(info_entry(&track), liked);
    }

    /// Recently played songs, newest first.
    pub fn history(&self) -> Vec<TrackInfo> {
        self.library
            .history()
            .iter()
            .map(|p| entry_info(&p.entry))
            .collect()
    }

    /// Take one song out of Recently played.
    pub fn remove_from_history(&self, track: TrackInfo) {
        self.library
            .remove_from_history(&TrackId::new(track.kind, track.id));
    }

    pub fn clear_history(&self) {
        self.library.clear_history();
    }

    /// Remember a search made without [`Self::search`] (offline search of
    /// kept songs).
    pub fn remember_search(&self, query: String) {
        self.library.record_search(&query);
    }

    /// Past searches, newest first (searching remembers them).
    pub fn search_history(&self) -> Vec<String> {
        self.library.searches()
    }

    pub fn remove_search(&self, query: String) {
        self.library.remove_search(&query);
    }

    pub fn clear_search_history(&self) {
        self.library.clear_searches();
    }

    // ------------------------------------------------------------ Wrapped

    /// A year of listening summed up ("Wrapped"), with the top 10 songs and
    /// top 5 artists and albums.
    pub fn wrapped(&self, year: i32) -> WrappedInfo {
        let w = self.library.wrapped(year, 10);
        let group = |g: veena_library::TopGroup| TopGroupInfo {
            name: g.name,
            artist: g.artist,
            artwork: g.artwork,
            plays: g.plays,
            minutes: g.minutes,
        };
        WrappedInfo {
            year: w.year,
            minutes: w.minutes,
            plays: w.plays,
            songs: w.songs,
            artists: w.artists,
            top_songs: w
                .top_songs
                .into_iter()
                .map(|s| TopSongInfo {
                    track: entry_info(&s.entry),
                    plays: s.plays,
                    minutes: s.minutes,
                })
                .collect(),
            top_artists: w.top_artists.into_iter().take(5).map(group).collect(),
            top_albums: w.top_albums.into_iter().take(5).map(group).collect(),
            months: w.months,
            times_of_day: w.times_of_day,
            since: w.since,
        }
    }

    /// Years with listening counted, newest first.
    pub fn wrapped_years(&self) -> Vec<i32> {
        self.library.wrapped_years()
    }

    /// The current year on this device.
    pub fn this_year(&self) -> i32 {
        veena_library::LocalTime::now().year
    }

    /// The whole library (liked songs, playlists, history, searches) as the
    /// text of a backup file.
    pub fn export_library(&self) -> String {
        self.library.export()
    }

    /// Add a backup file's contents to the library; nothing already here is
    /// removed. Returns a sentence saying what was added.
    pub fn import_library(&self, text: String) -> Result<String, VeenaError> {
        let r = self.library.import(&text).map_err(VeenaError::new)?;
        log::info!(target: "veena", "restored a backup: {r:?}");
        let count = |n: usize, one: &str, many: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {many}"),
        };
        let mut parts = Vec::new();
        if r.liked > 0 {
            parts.push(count(r.liked, "liked song", "liked songs"));
        }
        if r.playlists > 0 {
            parts.push(count(r.playlists, "playlist", "playlists"));
        }
        if r.playlist_songs > 0 {
            parts.push(count(
                r.playlist_songs,
                "song in your playlists",
                "songs in your playlists",
            ));
        }
        if r.plays > 0 {
            parts.push(count(
                r.plays,
                "song in Recently played",
                "songs in Recently played",
            ));
        }
        Ok(match parts.len() {
            0 => "Everything in this backup is already here.".to_string(),
            1 => format!("Added {}.", parts[0]),
            n => format!("Added {} and {}.", parts[..n - 1].join(", "), parts[n - 1]),
        })
    }

    pub fn playlists(&self) -> Vec<PlaylistInfo> {
        self.library
            .playlists()
            .into_iter()
            .map(|p| PlaylistInfo {
                artwork: p.tracks.iter().find_map(|e| e.track.artwork.clone()),
                count: p.tracks.len() as u32,
                id: p.id,
                name: p.name,
            })
            .collect()
    }

    /// The songs in a playlist; empty if it doesn't exist.
    pub fn playlist_tracks(&self, id: String) -> Vec<TrackInfo> {
        self.library
            .playlist(&id)
            .map(|p| p.tracks.iter().map(entry_info).collect())
            .unwrap_or_default()
    }

    /// Create a playlist; returns its id.
    pub fn create_playlist(&self, name: String) -> String {
        self.library.create_playlist(&name)
    }

    pub fn rename_playlist(&self, id: String, name: String) {
        self.library.rename_playlist(&id, &name);
    }

    pub fn delete_playlist(&self, id: String) {
        self.library.delete_playlist(&id);
    }

    pub fn add_to_playlist(&self, id: String, track: TrackInfo) {
        self.library.add_to_playlist(&id, info_entry(&track));
    }

    pub fn remove_from_playlist(&self, id: String, index: u32) {
        self.library.remove_from_playlist(&id, index as usize);
    }

    pub fn move_in_playlist(&self, id: String, from: u32, to: u32) {
        self.library
            .move_in_playlist(&id, from as usize, to as usize);
    }

    /// Install signed brick updates, then reload. Returns a summary.
    pub fn update_plugins(
        &self,
        manifest_url: String,
        public_key: String,
    ) -> Result<String, VeenaError> {
        let updater = veena_updater::Updater::new(&self.plugins_dir, &public_key, manifest_url)
            .map_err(VeenaError::new)?;
        // Let the first load finish (without holding up the app's start for
        // a download), then keep loads and other checks out until done.
        self.wait_for_plugins();
        let _busy = self.plugins_busy.lock().unwrap_or_else(|e| e.into_inner());
        let report = self
            .runtime
            .block_on(updater.check())
            .map_err(VeenaError::new)?;
        if !report.installed.is_empty() || !report.settings_changed.is_empty() {
            self.load_plugins();
        }
        let mut lines: Vec<String> = report
            .installed
            .iter()
            .map(|(id, _, to)| format!("{id} {to}"))
            .collect();
        lines.extend(
            report
                .failed
                .iter()
                .map(|(id, e)| format!("{id} failed: {e}")),
        );
        Ok(if lines.is_empty() {
            "Everything is up to date".into()
        } else {
            lines.join("\n")
        })
    }
}

impl Veena {
    /// Load every brick from the plugin folder. The caller holds
    /// `plugins_busy`.
    fn load_plugins(&self) {
        let loaded = self.runtime.block_on(veena_updater::load_installed(
            &self.plugins_dir,
            &Options::default(),
        ));
        let mut infos = Vec::new();
        let mut lyrics = Vec::new();
        for (path, plugin) in loaded.unwrap_or_default() {
            match plugin {
                Ok(plugin) => {
                    let meta = plugin.meta();
                    infos.push(PluginInfo {
                        id: meta.id.clone(),
                        name: meta.name.clone(),
                        version: meta.version.clone(),
                        search: plugin.is_catalog(),
                        audio_links: plugin.is_resolver(),
                        error: None,
                    });
                    let plugin = Arc::new(plugin);
                    if plugin.is_lyrics() {
                        lyrics.push(plugin.clone());
                    }
                    plugin.install(&self.registry);
                }
                Err(e) => infos.push(PluginInfo {
                    id: path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    name: String::new(),
                    version: String::new(),
                    search: false,
                    audio_links: false,
                    error: Some(e.to_string()),
                }),
            }
        }
        *self.plugins.lock().unwrap() = infos;
        lyrics.sort_by_key(|b| std::cmp::Reverse(b.meta().priority));
        *self.lyric_bricks.lock().unwrap() = lyrics;
    }

    /// Ask catalogs in turn, `source` first, for a page of songs; the first
    /// that finds any wins.
    fn browse<F, Fut>(&self, source: &str, ask: F) -> Result<Vec<TrackInfo>, VeenaError>
    where
        F: Fn(Arc<dyn Catalog>) -> Fut,
        Fut: std::future::Future<Output = veena_core::Result<Vec<Track>>>,
    {
        self.wait_for_plugins();
        let mut catalogs = self.registry.catalogs();
        catalogs.sort_by_key(|c| c.name() != source);
        let (found, errors) = self.runtime.block_on(async {
            let mut errors = Vec::new();
            for catalog in catalogs {
                let name = catalog.name().to_owned();
                match ask(catalog).await {
                    Ok(tracks) if !tracks.is_empty() => return (Some((name, tracks)), errors),
                    Ok(_) => {}
                    // A source without artist or album pages (or an old
                    // version of one) simply has nothing to add.
                    Err(veena_core::Error::Unsupported { .. }) => {}
                    Err(e) => {
                        log::warn!(target: "veena", "{name}: {e}");
                        errors.push(format!("{name}: {e}"));
                    }
                }
            }
            (None, errors)
        });
        let Some((name, tracks)) = found else {
            return if errors.is_empty() {
                Ok(Vec::new())
            } else {
                Err(VeenaError::new(errors.join("; ")))
            };
        };
        let mut sources = self.sources.lock().unwrap();
        Ok(tracks
            .into_iter()
            .map(|track| {
                sources.insert((track.id.kind.clone(), track.id.id.clone()), name.clone());
                to_info(&track, name.clone())
            })
            .collect())
    }

    /// Wait (at most 30 s) until the bricks have loaded after start-up.
    fn wait_for_plugins(&self) {
        let (lock, ready) = &self.plugins_ready;
        let loaded = lock.lock().unwrap();
        let _ = ready
            .wait_timeout_while(loaded, Duration::from_secs(30), |loaded| !*loaded)
            .unwrap();
    }

    /// Add each song to the history when it starts.
    /// Put back the queue saved when the app last closed, paused.
    fn restore_queue(&self) {
        let Some(saved) = saved_queue::SavedQueue::load(&self.queue_path) else {
            return;
        };
        if saved.tracks.is_empty() {
            return;
        }
        {
            let mut sources = self.sources.lock().unwrap();
            for e in saved.tracks.iter().filter(|e| !e.source.is_empty()) {
                sources.insert(
                    (e.track.id.kind.clone(), e.track.id.id.clone()),
                    e.source.clone(),
                );
            }
        }
        self.player.restore(
            saved.tracks.into_iter().map(|e| e.track).collect(),
            saved.current,
            Duration::from_millis(saved.position_ms),
            saved.duration_ms.map(Duration::from_millis),
            saved.repeat,
            saved.shuffle,
        );
        // Wait for the player to take it, so the app's first look at the
        // state (before it listens for changes) already shows the queue.
        self.runtime.block_on(self.player.snapshot());
    }

    /// Save the queue as it is now (see [`Self::restore_queue`]).
    async fn save_queue(&self) {
        let snapshot = self.player.snapshot().await;
        let saved = {
            let sources = self.sources.lock().unwrap();
            saved_queue::SavedQueue {
                format: 0,
                tracks: snapshot
                    .tracks
                    .into_iter()
                    .map(|track| {
                        let source = sources
                            .get(&(track.id.kind.clone(), track.id.id.clone()))
                            .cloned()
                            .unwrap_or_default();
                        veena_library::Entry { track, source }
                    })
                    .collect(),
                current: snapshot.current,
                position_ms: snapshot.position.as_millis() as u64,
                duration_ms: snapshot.duration.map(|d| d.as_millis() as u64),
                repeat: snapshot.repeat,
                shuffle: snapshot.shuffle,
            }
        };
        let path = self.queue_path.clone();
        // File writes stay off the async workers.
        let _ = tokio::task::spawn_blocking(move || saved.save(&path)).await;
    }

    fn record_history(self: &Arc<Self>) {
        let mut events = self.player.subscribe();
        let veena = Arc::downgrade(self);
        self.runtime.spawn(async move {
            // The position is saved now and then while playing, the rest of
            // the queue whenever it changes.
            let mut saved_at = std::time::Instant::now();
            let mut last_position = Duration::ZERO;
            let mut listening = listening::Listening::default();
            let count = |library: &Arc<veena_library::Library>, heard: Option<listening::Heard>| {
                if let Some((entry, ms, play)) = heard {
                    let library = library.clone();
                    // File writes stay off the async workers.
                    tokio::task::spawn_blocking(move || library.add_listening(&entry, ms, play));
                }
            };
            loop {
                let event = events.recv().await;
                let save = match &event {
                    Ok(PlayerEvent::QueueChanged | PlayerEvent::TrackChanged { .. }) => true,
                    Ok(PlayerEvent::StateChanged(
                        PlaybackState::Paused | PlaybackState::Stopped,
                    )) => true,
                    // Every 10 s while playing, and at once after a seek
                    // (a jump in position).
                    Ok(PlayerEvent::Position { position, .. }) => {
                        let jumped = position.abs_diff(last_position) > Duration::from_secs(3);
                        last_position = *position;
                        jumped || saved_at.elapsed() >= Duration::from_secs(10)
                    }
                    _ => false,
                };
                if save {
                    let Some(veena) = veena.upgrade() else { break };
                    saved_at = std::time::Instant::now();
                    veena.save_queue().await;
                }
                match event {
                    Ok(PlayerEvent::Position { position, duration }) => {
                        let Some(veena) = veena.upgrade() else { break };
                        veena.playing.lock().unwrap().1 = position;
                        listening.duration(duration);
                        count(&veena.library, listening.position(position));
                    }
                    Ok(PlayerEvent::StateChanged(
                        PlaybackState::Paused | PlaybackState::Stopped,
                    )) => {
                        let Some(veena) = veena.upgrade() else { break };
                        count(&veena.library, listening.take());
                    }
                    Ok(PlayerEvent::TrackChanged { track, index }) => {
                        let Some(veena) = veena.upgrade() else { break };
                        *veena.playing.lock().unwrap() = (Some(track.clone()), Duration::ZERO);
                        veena.top_up_queue(index, track.clone());
                        let source = veena
                            .sources
                            .lock()
                            .unwrap()
                            .get(&(track.id.kind.clone(), track.id.id.clone()))
                            .cloned()
                            .unwrap_or_default();
                        let library = veena.library.clone();
                        drop(veena);
                        let entry = veena_library::Entry { track, source };
                        count(&library, listening.start(entry.clone()));
                        // File writes stay off the async workers.
                        tokio::task::spawn_blocking(move || library.record_played(entry));
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// When the song at `index` is the last or next to last in the queue,
    /// fetch recommendations for it and add the best ones.
    fn top_up_queue(self: &Arc<Self>, index: usize, seed: Track) {
        if !self.autoplay.load(Ordering::Relaxed) || self.cache.offline() {
            return;
        }
        {
            let mut last = self.radio_seed.lock().unwrap();
            if last.as_ref() == Some(&seed.id) {
                return;
            }
            *last = Some(seed.id.clone());
        }
        let veena = Arc::downgrade(self);
        self.runtime.spawn(async move {
            let Some(this) = veena.upgrade() else { return };
            let snapshot = this.player.snapshot().await;
            if snapshot.repeat != Repeat::Off || index + 2 < snapshot.tracks.len() {
                return;
            }
            let catalogs = this.registry.catalogs();
            drop(this);
            let mut found = None;
            for catalog in catalogs {
                match catalog.related(&seed).await {
                    Ok(tracks) if !tracks.is_empty() => {
                        found = Some((catalog.name().to_owned(), tracks));
                        break;
                    }
                    Ok(_) | Err(veena_core::Error::Unsupported { .. }) => {}
                    Err(e) => log::warn!("recommendations from {}: {e}", catalog.name()),
                }
            }
            let (Some(this), Some((source, candidates))) = (veena.upgrade(), found) else {
                return;
            };
            let history = this.library.history();
            let liked = this.library.liked();
            let skips = this.library.skips();
            let taste = radio::Taste {
                history: &history,
                liked: &liked,
                skips: &skips,
            };
            // The queue may have changed while waiting.
            let queue = this.player.snapshot().await.tracks;
            let picks = radio::pick(candidates, &seed, &queue, &taste);
            if picks.is_empty() {
                return;
            }
            {
                let mut sources = this.sources.lock().unwrap();
                for t in &picks {
                    sources.insert((t.id.kind.clone(), t.id.id.clone()), source.clone());
                }
            }
            log::info!(
                "added {} recommended songs after {}",
                picks.len(),
                seed.title
            );
            this.player.enqueue(picks);
        });
    }

    fn remember_sources(&self, tracks: &[TrackInfo]) {
        let mut sources = self.sources.lock().unwrap();
        for t in tracks.iter().filter(|t| !t.source.is_empty()) {
            sources.insert((t.kind.clone(), t.id.clone()), t.source.clone());
        }
    }

    fn to_state(&self, snapshot: Snapshot) -> PlayerState {
        let sources = self.sources.lock().unwrap();
        PlayerState {
            state: match snapshot.state {
                PlaybackState::Stopped => PlayState::Stopped,
                PlaybackState::Loading => PlayState::Loading,
                PlaybackState::Playing => PlayState::Playing,
                PlaybackState::Paused => PlayState::Paused,
            },
            queue: snapshot
                .tracks
                .iter()
                .map(|t| {
                    let source = sources
                        .get(&(t.id.kind.clone(), t.id.id.clone()))
                        .cloned()
                        .unwrap_or_default();
                    to_info(t, source)
                })
                .collect(),
            current: snapshot.current.map(|i| i as u32),
            position_ms: snapshot.position.as_millis() as u64,
            duration_ms: snapshot.duration.map(|d| d.as_millis() as u64),
            volume: snapshot.volume,
            shuffle: snapshot.shuffle,
            repeat: match snapshot.repeat {
                Repeat::Off => RepeatMode::Off,
                Repeat::All => RepeatMode::All,
                Repeat::One => RepeatMode::One,
            },
            pause_at_end: snapshot.pause_at_end,
        }
    }
}

fn to_info(track: &Track, source: String) -> TrackInfo {
    TrackInfo {
        kind: track.id.kind.clone(),
        id: track.id.id.clone(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration_ms: track.duration.map(|d| d.as_millis() as u64),
        artwork: track.artwork.clone(),
        source,
    }
}

fn entry_info(entry: &veena_library::Entry) -> TrackInfo {
    to_info(&entry.track, entry.source.clone())
}

fn info_entry(info: &TrackInfo) -> veena_library::Entry {
    veena_library::Entry {
        track: from_info(info),
        source: info.source.clone(),
    }
}

fn from_info(info: &TrackInfo) -> Track {
    Track {
        id: TrackId::new(info.kind.clone(), info.id.clone()),
        title: info.title.clone(),
        artist: info.artist.clone(),
        album: info.album.clone(),
        duration: info.duration_ms.map(Duration::from_millis),
        artwork: info.artwork.clone(),
    }
}

/// Default size limit for songs kept for offline listening.
const DEFAULT_CACHE_BYTES: u64 = 1024 * 1024 * 1024;

/// Most recent log lines kept for the app's logs screen.
const LOG_LINES: usize = 500;
static LOGS: Mutex<std::collections::VecDeque<String>> =
    Mutex::new(std::collections::VecDeque::new());

fn remember_log(line: String) {
    let mut logs = LOGS.lock().unwrap_or_else(|e| e.into_inner());
    if logs.len() >= LOG_LINES {
        logs.pop_front();
    }
    logs.push_back(line);
}

/// Sends Veena's log messages to the system log (on Android) and keeps
/// the latest ones for the logs screen.
struct AppLogger {
    #[cfg(target_os = "android")]
    system: android_logger::AndroidLogger,
}

impl log::Log for AppLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // Veena's own messages, plus warnings and errors from the libraries
        // it uses (audio output, networking), which explain most failures.
        metadata.level() <= log::Level::Warn
            || (metadata.level() <= log::Level::Info && metadata.target().starts_with("veena"))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        remember_log(format!(
            "{:02}:{:02}:{:02} {} {}",
            secs / 3600 % 24,
            secs / 60 % 60,
            secs % 60,
            record.level(),
            record.args()
        ));
        #[cfg(target_os = "android")]
        self.system.log(record);
    }

    fn flush(&self) {}
}

fn init_logging() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let logger = AppLogger {
            #[cfg(target_os = "android")]
            system: android_logger::AndroidLogger::new(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Info)
                    .with_tag("veena"),
            ),
        };
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    });
}

// ---------------------------------------------------------------- Bricks

/// Where signed brick updates are published (a GitHub release).
const BRICK_UPDATE_URL: &str =
    "https://github.com/HarryL0L/Veena-music/releases/download/bricks/manifest.json";
/// The public key brick updates must be signed with (the matching secret is
/// the `VEENA_BRICK_KEY` repository secret). Also published as
/// `public-key.txt` in the bricks release.
const BRICK_UPDATE_KEY: &str = "P3fIAWB06dnkt3ciFLuTLKE6Y4wDaM+kgvcTMcbrtZk=";

/// The address apps check for brick updates.
#[uniffi::export]
pub fn brick_update_url() -> String {
    BRICK_UPDATE_URL.to_owned()
}

/// The public key brick updates are checked against; empty means updates
/// are off in this build.
#[uniffi::export]
pub fn brick_update_key() -> String {
    BRICK_UPDATE_KEY.to_owned()
}

/// A brick shipped inside the app.
#[derive(uniffi::Record)]
pub struct BundledBrick {
    /// File name, e.g. `youtube-music.js`.
    pub name: String,
    pub code: String,
}

/// Put the app's own bricks in the plugin folder before the core starts.
///
/// A brick is written unless a newer version of it was downloaded since:
/// whichever is newer wins, so a new app never runs an older downloaded
/// brick, and an old app never undoes a newer download. Bricks an earlier
/// app shipped but this one doesn't (and nothing downloaded) are removed.
#[uniffi::export]
pub fn install_bundled_bricks(dir: String, bricks: Vec<BundledBrick>) -> Result<(), VeenaError> {
    use veena_updater::{State, compare_versions};
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).map_err(VeenaError::new)?;
    let mut state = State::load(&dir).unwrap_or_default();
    let mut state_changed = false;
    for brick in &bricks {
        let id = brick.name.trim_end_matches(".js");
        let bundled = brick_version(&brick.code).unwrap_or_default();
        if let Some(installed) = state.plugins.get_mut(id) {
            if compare_versions(&bundled, &installed.version).is_le() {
                continue;
            }
            // The app ships a newer one: it becomes the installed version.
            // Settings delivered for the downloaded version, and the copy
            // kept to roll back to, belong to code that is now gone.
            *installed = veena_updater::InstalledPlugin {
                version: bundled,
                rejected: std::mem::take(&mut installed.rejected),
                ..Default::default()
            };
            let _ = std::fs::remove_file(dir.join(".previous").join(&brick.name));
            state_changed = true;
        } else if !bundled.is_empty() {
            // Recorded, so an update check never swaps it for an older one.
            state.plugins.insert(
                id.to_owned(),
                veena_updater::InstalledPlugin {
                    version: bundled,
                    ..Default::default()
                },
            );
            state_changed = true;
        }
        std::fs::write(dir.join(&brick.name), &brick.code).map_err(VeenaError::new)?;
    }
    if state_changed {
        state.save(&dir).map_err(VeenaError::new)?;
    }
    let shipped: Vec<&str> = bricks.iter().map(|b| b.name.as_str()).collect();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
            let (Some(name), Some(stem)) = (
                path.file_name().and_then(|n| n.to_str()),
                path.file_stem().and_then(|n| n.to_str()),
            ) else {
                continue;
            };
            if name.ends_with(".js")
                && !shipped.contains(&name)
                && !state.plugins.contains_key(stem)
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

/// The `version: "…"` in a brick's `meta`.
fn brick_version(code: &str) -> Option<String> {
    let start = code.find("version:")? + "version:".len();
    let rest = code[start..].trim_start();
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let rest = &rest[1..];
    Some(rest[..rest.find(quote)?].to_owned())
}

/// The latest log lines (times in UTC), oldest first.
#[uniffi::export]
pub fn recent_logs() -> Vec<String> {
    LOGS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect()
}

/// Add a line from the app itself to the logs.
#[uniffi::export]
pub fn app_log(message: String) {
    init_logging();
    log::info!(target: "veena_app", "{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// States as they arrive; `None` means the machine has no audio output.
    struct Collect(Mutex<mpsc::Sender<Option<PlayerState>>>);

    impl PlayerListener for Collect {
        fn on_state(&self, state: PlayerState) {
            let _ = self.0.lock().unwrap().send(Some(state));
        }
        fn on_error(&self, message: String) {
            if message.contains("no audio output") {
                let _ = self.0.lock().unwrap().send(None);
                return;
            }
            panic!("unexpected error: {message}");
        }
    }

    #[test]
    fn bundled_bricks_never_replace_a_newer_download() {
        let dir = std::env::temp_dir().join(format!("veena-bundled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let brick = |version: &str| BundledBrick {
            name: "music.js".into(),
            code: format!("export const meta = {{ id: \"music\", version: \"{version}\" }};"),
        };
        // A downloaded 1.2.0 is kept over a bundled 1.1.0...
        std::fs::write(
            dir.join("state.json"),
            r#"{"plugins":{"music":{"version":"1.2.0","previous":"1.0.0","config":{"a":1},"domains":["old.example"],"rejected":["1.1.5"]}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("music.js"), "downloaded").unwrap();
        std::fs::create_dir_all(dir.join(".previous")).unwrap();
        std::fs::write(dir.join(".previous/music.js"), "1.0.0").unwrap();
        std::fs::write(dir.join("old.js"), "gone").unwrap();
        let path = dir.display().to_string();
        install_bundled_bricks(path.clone(), vec![brick("1.1.0")]).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("music.js")).unwrap(),
            "downloaded"
        );
        assert!(!dir.join("old.js").exists());
        // ...but a bundled 1.3.0 replaces it.
        install_bundled_bricks(path, vec![brick("1.3.0")]).unwrap();
        assert!(
            std::fs::read_to_string(dir.join("music.js"))
                .unwrap()
                .contains("1.3.0")
        );
        let state = veena_updater::State::load(&dir).unwrap();
        assert_eq!(state.plugins["music"].version, "1.3.0");
        // Settings and the rollback copy of the download do not carry over
        // to the bundled code; versions that failed stay refused.
        let music = &state.plugins["music"];
        assert_eq!(music.settings, veena_updater::PluginSettings::default());
        assert_eq!(music.previous, None);
        assert_eq!(music.rejected, ["1.1.5"]);
        assert!(!dir.join(".previous/music.js").exists());
        // A brick new to this device is recorded too, so an update check
        // never replaces it with an older published one.
        let fresh = dir.join("fresh");
        install_bundled_bricks(fresh.display().to_string(), vec![brick("2.0.0")]).unwrap();
        let state = veena_updater::State::load(&fresh).unwrap();
        assert_eq!(state.plugins["music"].version, "2.0.0");
        // After a rollback to an unknown version ("previous"), the next
        // bundled brick still replaces it instead of being stuck forever.
        let stuck = dir.join("stuck");
        std::fs::create_dir_all(&stuck).unwrap();
        std::fs::write(
            stuck.join("state.json"),
            r#"{"plugins":{"music":{"version":"previous"}}}"#,
        )
        .unwrap();
        std::fs::write(stuck.join("music.js"), "old code").unwrap();
        install_bundled_bricks(stuck.display().to_string(), vec![brick("0.4.0")]).unwrap();
        assert!(
            std::fs::read_to_string(stuck.join("music.js"))
                .unwrap()
                .contains("0.4.0")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Half a second of silence as a WAV file.
    fn wav() -> Vec<u8> {
        wav_of(4000)
    }

    /// Silence, 8000 samples a second.
    fn wav_of(samples: u32) -> Vec<u8> {
        let rate = 8000u32;
        let mut out = b"RIFF".to_vec();
        out.extend((36 + samples * 2).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend((samples * 2).to_le_bytes());
        out.extend(vec![0u8; samples as usize * 2]);
        out
    }

    #[test]
    fn plays_a_file_and_reports_state() {
        let dir = std::env::temp_dir().join(format!("veena-ffi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("song.wav");
        // Two seconds: long enough to count as a play (half of it).
        std::fs::write(&file, wav_of(16_000)).unwrap();

        let veena = match Veena::new(
            dir.to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        ) {
            Ok(veena) => veena,
            // No audio device on this machine (e.g. CI without ALSA config).
            Err(e) => return eprintln!("skipping: {e}"),
        };
        assert!(veena.plugins().is_empty());
        assert_eq!(veena.state().state, PlayState::Stopped);
        assert!(veena.search("anything".into()).unwrap().is_empty());

        let (tx, rx) = mpsc::channel();
        veena
            .clone()
            .set_listener(Box::new(Collect(Mutex::new(tx))));
        let track = TrackInfo {
            kind: "file".into(),
            id: file.to_string_lossy().into(),
            title: "Song".into(),
            artist: None,
            album: None,
            duration_ms: None,
            artwork: None,
            source: "Local files".into(),
        };
        veena.play(vec![track.clone()], 0);

        let mut saw_playing = false;
        while let Ok(state) = rx.recv_timeout(Duration::from_secs(10)) {
            let Some(state) = state else {
                // No sound device here (e.g. CI without an ALSA setup).
                eprintln!("skipping: no audio output");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            };
            // A report from just before `play` can still show an empty queue.
            if state.queue.is_empty() {
                continue;
            }
            assert_eq!(state.queue, vec![track.clone()]);
            saw_playing |= state.state == PlayState::Playing;
            if saw_playing && state.state == PlayState::Stopped {
                break;
            }
        }
        assert!(saw_playing, "playback started");

        // Listening to it counted towards this year's Wrapped (saved off
        // the player's thread, so allow a moment).
        let year = veena.this_year();
        let mut wrapped = veena.wrapped(year);
        for _ in 0..20 {
            if wrapped.plays > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            wrapped = veena.wrapped(year);
        }
        assert_eq!(wrapped.plays, 1);
        assert_eq!(wrapped.top_songs[0].track.title, "Song");
        assert!(wrapped.since > 0);
        assert_eq!(veena.wrapped_years(), [year]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A test player: the player, its songs, its reports and its folder.
    type TestPlayer = (
        Arc<Veena>,
        Vec<TrackInfo>,
        mpsc::Receiver<Option<PlayerState>>,
        PathBuf,
    );

    /// A player with `n` short songs on disk, or None without an audio output.
    fn player_with_songs(name: &str, n: usize) -> Option<TestPlayer> {
        let dir = std::env::temp_dir().join(format!("veena-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let veena = match Veena::new(
            dir.to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        ) {
            Ok(veena) => veena,
            Err(e) => {
                eprintln!("skipping: {e}");
                return None;
            }
        };
        let tracks = (0..n)
            .map(|i| {
                let file = dir.join(format!("song{i}.wav"));
                std::fs::write(&file, wav()).unwrap();
                TrackInfo {
                    kind: "file".into(),
                    id: file.to_string_lossy().into(),
                    title: format!("Song {i}"),
                    artist: None,
                    album: None,
                    duration_ms: None,
                    artwork: None,
                    source: "Local files".into(),
                }
            })
            .collect();
        let (tx, rx) = mpsc::channel();
        veena
            .clone()
            .set_listener(Box::new(Collect(Mutex::new(tx))));
        Some((veena, tracks, rx, dir))
    }

    /// The states until `done` matches, or None if there is no audio output.
    fn wait_for(
        rx: &mpsc::Receiver<Option<PlayerState>>,
        mut seen: impl FnMut(&PlayerState),
        done: impl Fn(&PlayerState) -> bool,
    ) -> Option<PlayerState> {
        loop {
            let state = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("player kept reporting")?;
            seen(&state);
            if done(&state) {
                return Some(state);
            }
        }
    }

    #[test]
    fn artist_and_album_pages_ask_the_right_catalog() {
        let dir = std::env::temp_dir().join(format!("veena-pages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        // One catalog without artist pages, one with, one whose page is empty.
        let brick = |id: &str, priority: u32, body: &str| {
            format!(
                "export const meta = {{ id: \"{id}\", name: \"{id}\", version: \"1.0.0\", api: 1, kinds: [\"{id}\"], priority: {priority} }};\n\
                 export async function search(q) {{ return []; }}\n{body}"
            )
        };
        let write = |name: &str, code: String| {
            std::fs::write(dir.join("plugins").join(name), code).unwrap()
        };
        write("a.js", brick("plain", 9, ""));
        write(
            "b.js",
            brick(
                "empty",
                8,
                "export async function artist(name) { return []; }",
            ),
        );
        write(
            "c.js",
            brick(
                "pages",
                1,
                "export async function artist(name) { return [{ id: 'x', title: name + ' hit', artist: name }]; }\n\
                 export async function album(title, artist) { return [{ id: 'y', title: title + ' / ' + (artist ?? 'unknown') }]; }",
            ),
        );
        let Ok(veena) = Veena::new(
            dir.to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        ) else {
            return;
        };
        let songs = veena.artist_tracks("Band".into(), "plain".into()).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].title, "Band hit");
        assert_eq!(songs[0].source, "pages");
        let songs = veena
            .album_tracks("Hits".into(), Some("Band".into()), "pages".into())
            .unwrap();
        assert_eq!(songs[0].title, "Hits / Band");
        let songs = veena
            .album_tracks("Hits".into(), None, "nobody".into())
            .unwrap();
        assert_eq!(songs[0].title, "Hits / unknown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lyrics_after_an_error_are_asked_for_again() {
        let dir = std::env::temp_dir().join(format!("veena-lyrics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        // Fails the first time (as when offline), finds lyrics the second.
        std::fs::write(
            dir.join("plugins/words.js"),
            "export const meta = { id: \"words\", name: \"Words\", version: \"1.0.0\", api: 1 };\n\
             export function lyrics(track) {\n\
               if (!veena.cache.get(\"tried\")) { veena.cache.set(\"tried\", \"1\"); throw new Error(\"offline\"); }\n\
               return { lines: [{ text: \"la la\" }] };\n\
             }",
        )
        .unwrap();
        let Ok(veena) = Veena::new(
            dir.to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        ) else {
            return;
        };
        let song = TrackInfo {
            kind: "youtube".into(),
            id: "x".into(),
            title: "Song".into(),
            artist: None,
            album: None,
            duration_ms: None,
            artwork: None,
            source: String::new(),
        };
        assert!(veena.lyrics(song.clone()).is_none());
        let found = veena.lyrics(song).expect("asked again after the error");
        assert_eq!(found.lines[0].text, "la la");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn your_own_music_files() {
        let dir = std::env::temp_dir().join(format!("veena-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let music = dir.join("Music");
        std::fs::create_dir_all(music.join("Old")).unwrap();
        std::fs::write(music.join("Morning Raga.wav"), wav()).unwrap();
        std::fs::write(music.join("Old/Evening Raga.wav"), wav()).unwrap();
        std::fs::create_dir_all(dir.join("data/plugins")).unwrap();
        let Ok(veena) = Veena::new(
            dir.join("data").to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        ) else {
            return;
        };
        assert!(veena.local_tracks().is_empty());
        let folders = vec![music.to_string_lossy().into(), "  ".into()];
        assert_eq!(veena.set_music_folders(folders), 2);
        let titles: Vec<String> = veena.local_tracks().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, ["Morning Raga", "Evening Raga"]);
        assert!(
            veena
                .local_tracks()
                .iter()
                .all(|t| t.source == "Local files")
        );

        // Search finds them too, and they play from the file.
        let found = veena.search("evening".into()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, "file");
        assert!(found[0].id.ends_with("Old/Evening Raga.wav"));

        // A single file is fine as well; an empty list forgets them.
        let one = music.join("Morning Raga.wav").to_string_lossy().into();
        assert_eq!(veena.set_music_folders(vec![one]), 1);
        assert_eq!(veena.set_music_folders(Vec::new()), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backup_and_restore_between_devices() {
        let dir = std::env::temp_dir().join(format!("veena-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let open = |name: &str| {
            let d = dir.join(name);
            std::fs::create_dir_all(d.join("plugins")).unwrap();
            Veena::new(
                d.to_string_lossy().into(),
                d.join("cache").to_string_lossy().into(),
            )
        };
        let (Ok(old), Ok(new)) = (open("old"), open("new")) else {
            return;
        };
        let song = |id: &str| TrackInfo {
            kind: "test".into(),
            id: id.into(),
            title: id.into(),
            artist: None,
            album: None,
            duration_ms: None,
            artwork: None,
            source: "Test".into(),
        };
        old.set_liked(song("a"), true);
        old.set_liked(song("b"), true);
        let list = old.create_playlist("Road trip".into());
        old.add_to_playlist(list, song("c"));
        let backup = old.export_library();
        assert_eq!(
            new.import_library(backup.clone()).unwrap(),
            "Added 2 liked songs and 1 playlist."
        );
        assert_eq!(new.liked().len(), 2);
        assert_eq!(new.playlists()[0].name, "Road trip");
        assert_eq!(
            new.import_library(backup).unwrap(),
            "Everything in this backup is already here."
        );
        assert!(new.import_library("{}".into()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestions_put_past_searches_first() {
        let dir = std::env::temp_dir().join(format!("veena-suggest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::write(
            dir.join("plugins/a.js"),
            "export const meta = { id: \"a\", name: \"a\", version: \"1.0.0\", api: 1, kinds: [\"a\"] };\n\
             export async function search(q) { return []; }\n\
             export async function suggest(q) { return [q + ' remix', 'Raga Yaman', q + ' live']; }",
        )
        .unwrap();
        // A catalog without suggestions is fine too.
        std::fs::write(
            dir.join("plugins/b.js"),
            "export const meta = { id: \"b\", name: \"b\", version: \"1.0.0\", api: 1, kinds: [\"b\"] };\n\
             export async function search(q) { return []; }",
        )
        .unwrap();
        let Ok(veena) = Veena::new(
            dir.to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        ) else {
            return;
        };
        for past in ["evening raga", "raga yaman", "rock", "raga"] {
            veena.remember_search(past.into());
        }
        let found: Vec<(String, bool)> = veena
            .search_suggestions(" raga ".into())
            .into_iter()
            .map(|s| (s.text, s.past))
            .collect();
        // What was typed itself is not suggested; "Raga Yaman" appears once.
        assert_eq!(
            found,
            [
                ("raga yaman".to_string(), true),
                ("evening raga".to_string(), true),
                ("raga remix".to_string(), false),
                ("raga live".to_string(), false),
            ]
        );
        assert!(veena.search_suggestions("  ".into()).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_queue_comes_back_after_restarting() {
        let Some((veena, tracks, rx, dir)) = player_with_songs("restore", 3) else {
            return;
        };
        veena.set_repeat(RepeatMode::All);
        veena.play(tracks.clone(), 1);
        if wait_for(
            &rx,
            |_| {},
            |s| s.current == Some(1) && s.state == PlayState::Playing,
        )
        .is_none()
        {
            return eprintln!("skipping: no audio output");
        }
        veena.pause();
        // Saving happens in the background; wait for the file.
        let file = dir.join("queue.json");
        for _ in 0..50 {
            if std::fs::read_to_string(&file).is_ok_and(|t| t.contains("\"current\":1")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        // A new start on the same folder, as after closing the app.
        let again = Veena::new(
            dir.to_string_lossy().into(),
            dir.join("cache").to_string_lossy().into(),
        )
        .unwrap();
        // Right away: the app reads this before it listens for changes.
        let state = again.state();
        assert_eq!(state.queue, tracks, "same songs, same order");
        assert_eq!(state.current, Some(1));
        assert_eq!(state.state, PlayState::Stopped, "nothing plays by itself");
        assert_eq!(state.repeat, RepeatMode::All);

        let (tx, rx2) = mpsc::channel();
        again
            .clone()
            .set_listener(Box::new(Collect(Mutex::new(tx))));
        again.toggle_pause();
        let played = wait_for(&rx2, |_| {}, |s| s.state == PlayState::Playing).expect("plays");
        assert_eq!(played.current, Some(1), "the restored song plays");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn logs_say_how_a_song_loads() {
        let Some((veena, tracks, rx, dir)) = player_with_songs("logs", 1) else {
            return;
        };
        veena.play(tracks, 0);
        if wait_for(&rx, |_| {}, |s| s.state == PlayState::Playing).is_none() {
            return eprintln!("skipping: no audio output");
        }
        let logs = recent_logs().join("\n");
        for expected in [
            "loading Song 0",
            "audio found in",
            "audio opened in",
            "playing after",
        ] {
            assert!(logs.contains(expected), "missing {expected:?} in:\n{logs}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sleep_timer_pauses_at_the_end_of_the_song() {
        let Some((veena, tracks, rx, dir)) = player_with_songs("sleep", 2) else {
            return;
        };
        veena.set_pause_at_end(true);
        veena.play(tracks, 0);
        let mut second_played = false;
        let Some(end) = wait_for(
            &rx,
            |s| second_played |= s.current == Some(1) && s.state == PlayState::Playing,
            |s| s.current == Some(1) && s.state == PlayState::Paused,
        ) else {
            return eprintln!("skipping: no audio output");
        };
        assert!(!end.pause_at_end, "the timer is used up");
        // Nothing more happens: the next song stays paused.
        while let Ok(Some(s)) = rx.recv_timeout(Duration::from_millis(1500)) {
            second_played |= s.state == PlayState::Playing;
        }
        assert!(!second_played, "the next song waited, paused");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sleep_timer_works_with_repeat_one() {
        let Some((veena, tracks, rx, dir)) = player_with_songs("sleep-one", 1) else {
            return;
        };
        veena.set_repeat(RepeatMode::One);
        veena.set_pause_at_end(true);
        veena.play(tracks, 0);
        let played = std::cell::Cell::new(false);
        if wait_for(
            &rx,
            |s| played.set(played.get() || s.state == PlayState::Playing),
            |s| played.get() && s.state == PlayState::Paused,
        )
        .is_none()
        {
            return eprintln!("skipping: no audio output");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pause_while_loading_is_not_lost() {
        let Some((veena, tracks, rx, dir)) = player_with_songs("pause-loading", 1) else {
            return;
        };
        veena.play(tracks, 0);
        veena.pause();
        let mut played = false;
        if wait_for(
            &rx,
            |s| played |= s.state == PlayState::Playing,
            |s| s.state == PlayState::Paused,
        )
        .is_none()
        {
            return eprintln!("skipping: no audio output");
        }
        while let Ok(Some(s)) = rx.recv_timeout(Duration::from_millis(1500)) {
            played |= s.state == PlayState::Playing;
        }
        assert!(!played, "it never started playing");
        let _ = std::fs::remove_dir_all(dir);
    }
}
