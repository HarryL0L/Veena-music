//! The Veena player: queue, sources and audio engine working together.
//!
//! [`Player`] is the single entry point a user interface needs. Commands are
//! fire-and-forget; state changes arrive as [`PlayerEvent`]s.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc, oneshot};
use veena_audio::{AudioEngine, AudioEvent};
use veena_core::{Queue, Repeat, SourceRegistry, Stream, StreamLocation, Track};

pub use veena_audio::{AudioCache, AudioError, PlaybackState};

/// "Previous" restarts the current track if it has played longer than this.
const RESTART_THRESHOLD: Duration = Duration::from_secs(3);

/// Something the interface may want to show.
#[derive(Clone, Debug, PartialEq)]
pub enum PlayerEvent {
    /// A new track became current. `index` points into the queue.
    TrackChanged {
        index: usize,
        track: Track,
    },
    StateChanged(PlaybackState),
    Position {
        position: Duration,
        duration: Option<Duration>,
    },
    /// Tracks were added, removed or reordered, or shuffle/repeat changed.
    QueueChanged,
    /// Playback reached the end of the queue (repeat off), or no track in
    /// the queue could be played.
    QueueEnded,
    Error(String),
}

/// The full player state at one moment.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub tracks: Vec<Track>,
    pub current: Option<usize>,
    pub state: PlaybackState,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Playback pauses when the current track ends (a sleep timer).
    pub pause_at_end: bool,
}

enum Message {
    Enqueue(Vec<Track>),
    PlayNext(Track),
    Remove(usize),
    Move(usize, usize),
    Clear,
    PlayAt(usize),
    TogglePause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Seek(Duration),
    SeekBy(i64),
    SetVolume(f32),
    SetShuffle(bool),
    SetRepeat(Repeat),
    SetPauseAtEnd(bool),
    Restore {
        tracks: Vec<Track>,
        current: Option<usize>,
        position: Duration,
        duration: Option<Duration>,
        repeat: Repeat,
        shuffle: bool,
    },
    Snapshot(oneshot::Sender<Snapshot>),
    Shutdown,
    // Internal
    Resolved {
        generation: u64,
        result: Result<Stream, String>,
    },
    /// The watchdog: is the track started as `generation` still loading?
    StillLoading {
        generation: u64,
        seconds: u64,
    },
    Audio(AudioEvent),
}

/// Handle to a running player. Dropping it stops playback.
pub struct Player {
    messages: mpsc::UnboundedSender<Message>,
    events: broadcast::Sender<PlayerEvent>,
}

impl Player {
    /// Open the audio output and start the player.
    ///
    /// Must be called from within a Tokio runtime.
    pub fn new(registry: SourceRegistry) -> Result<Self, AudioError> {
        Self::with_cache(registry, None)
    }

    /// Like [`Player::new`], keeping songs in `cache` as they stream and
    /// playing from it when it has them.
    ///
    /// Must be called from within a Tokio runtime.
    pub fn with_cache(
        registry: SourceRegistry,
        cache: Option<Arc<AudioCache>>,
    ) -> Result<Self, AudioError> {
        let (messages, inbox) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(256);

        let audio_tx = messages.clone();
        let engine = AudioEngine::new(move |event| {
            let _ = audio_tx.send(Message::Audio(event));
        })?;

        let actor = Actor::new(registry, cache, engine, events.clone(), messages.clone());
        tokio::spawn(actor.run(inbox));
        Ok(Self { messages, events })
    }

    /// Receive player events. Slow receivers may miss position updates.
    pub fn subscribe(&self) -> broadcast::Receiver<PlayerEvent> {
        self.events.subscribe()
    }

    /// Add tracks to the end of the queue.
    pub fn enqueue(&self, tracks: Vec<Track>) {
        self.send(Message::Enqueue(tracks));
    }

    /// Insert a track right after the current one.
    pub fn play_next(&self, track: Track) {
        self.send(Message::PlayNext(track));
    }

    pub fn remove(&self, index: usize) {
        self.send(Message::Remove(index));
    }

    /// Move a queue entry; the current track keeps playing.
    pub fn move_track(&self, from: usize, to: usize) {
        self.send(Message::Move(from, to));
    }

    pub fn clear(&self) {
        self.send(Message::Clear);
    }

    /// Play the queue entry at `index`.
    pub fn play_at(&self, index: usize) {
        self.send(Message::PlayAt(index));
    }

    /// Pause if playing; otherwise play (starting the queue if needed).
    pub fn toggle_pause(&self) {
        self.send(Message::TogglePause);
    }

    /// Play (starting the queue if needed). No effect if already playing.
    pub fn play(&self) {
        self.send(Message::Play);
    }

    /// Pause. No effect unless playing or loading.
    pub fn pause(&self) {
        self.send(Message::Pause);
    }

    pub fn stop(&self) {
        self.send(Message::Stop);
    }

    pub fn next(&self) {
        self.send(Message::Next);
    }

    /// Restart the current track, or go to the previous one near its start.
    pub fn previous(&self) {
        self.send(Message::Previous);
    }

    pub fn seek(&self, position: Duration) {
        self.send(Message::Seek(position));
    }

    /// Seek relative to the current position, in milliseconds.
    pub fn seek_by(&self, delta_ms: i64) {
        self.send(Message::SeekBy(delta_ms));
    }

    /// Volume from 0.0 to 1.0.
    pub fn set_volume(&self, volume: f32) {
        self.send(Message::SetVolume(volume));
    }

    pub fn set_shuffle(&self, shuffle: bool) {
        self.send(Message::SetShuffle(shuffle));
    }

    pub fn set_repeat(&self, repeat: Repeat) {
        self.send(Message::SetRepeat(repeat));
    }

    /// Put back a queue saved earlier (after the app was closed): the
    /// tracks, the current one and where it was, without playing or loading
    /// anything. Playing resumes the current track from `position`.
    pub fn restore(
        &self,
        tracks: Vec<Track>,
        current: Option<usize>,
        position: Duration,
        duration: Option<Duration>,
        repeat: Repeat,
        shuffle: bool,
    ) {
        self.send(Message::Restore {
            tracks,
            current,
            position,
            duration,
            repeat,
            shuffle,
        });
    }

    /// Pause when the current track ends, as a sleep timer: the next track
    /// is loaded but waits, paused. Also works with repeat-one.
    pub fn set_pause_at_end(&self, on: bool) {
        self.send(Message::SetPauseAtEnd(on));
    }

    pub async fn snapshot(&self) -> Snapshot {
        let (tx, rx) = oneshot::channel();
        self.send(Message::Snapshot(tx));
        rx.await
            .expect("player task is running while the handle exists")
    }

    fn send(&self, message: Message) {
        let _ = self.messages.send(message);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.send(Message::Shutdown);
    }
}

/// Which audio engine events belong to the current track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioGate {
    /// Events still coming from the previous track (or from before a stop).
    Stale,
    /// The current track was handed to the engine; its events start with
    /// the engine's `Loading` (the engine is always stopped before a load,
    /// so it reports that change every time).
    Expect,
    /// Events are about the current track.
    Live,
}

/// Owns all player state; runs as a single task so no locking is needed.
struct Actor {
    cache: Option<Arc<AudioCache>>,
    registry: SourceRegistry,
    queue: Queue,
    engine: AudioEngine,
    events: broadcast::Sender<PlayerEvent>,
    loopback: mpsc::UnboundedSender<Message>,
    /// Bumped whenever a new track starts, to ignore stale resolve results.
    generation: u64,
    /// Waiting for a source to return a stream.
    resolving: bool,
    /// Waiting for the audio engine to open the stream.
    awaiting_audio: bool,
    /// Whether engine events are about the current track.
    audio: AudioGate,
    /// Whether the track being loaded should start playing.
    autoplay: bool,
    /// Pause when the current track ends.
    pause_at_end: bool,
    /// When the current track started loading, for the logs.
    load_started: Instant,
    /// A restored track and where to resume it, until it is played.
    resume_at: Option<(usize, Duration)>,
    /// Where to jump once the loading track can play.
    seek_on_ready: Option<Duration>,
    /// Consecutive tracks that failed to play, to avoid skipping forever.
    failures: usize,
    state: PlaybackState,
    position: Duration,
    duration: Option<Duration>,
    volume: f32,
}

impl Actor {
    fn new(
        registry: SourceRegistry,
        cache: Option<Arc<AudioCache>>,
        engine: AudioEngine,
        events: broadcast::Sender<PlayerEvent>,
        loopback: mpsc::UnboundedSender<Message>,
    ) -> Self {
        Self {
            registry,
            cache,
            queue: Queue::new(),
            engine,
            events,
            loopback,
            generation: 0,
            resolving: false,
            awaiting_audio: false,
            audio: AudioGate::Stale,
            autoplay: true,
            pause_at_end: false,
            load_started: Instant::now(),
            resume_at: None,
            seek_on_ready: None,
            failures: 0,
            state: PlaybackState::Stopped,
            position: Duration::ZERO,
            duration: None,
            volume: 1.0,
        }
    }

    async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Message>) {
        while let Some(message) = inbox.recv().await {
            if matches!(message, Message::Shutdown) {
                break;
            }
            self.handle(message);
        }
        self.engine.stop();
    }

    fn handle(&mut self, message: Message) {
        match &message {
            Message::TogglePause => {
                log::info!(target: "veena_player", "play/pause pressed ({:?})", self.state)
            }
            Message::Pause => log::info!(target: "veena_player", "pause ({:?})", self.state),
            Message::Play => log::info!(target: "veena_player", "play ({:?})", self.state),
            _ => {}
        }
        match message {
            Message::Enqueue(tracks) => {
                self.queue.extend(tracks);
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::PlayNext(track) => {
                self.queue.insert_next(track);
                self.follow_current();
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::Move(from, to) => {
                self.queue.move_track(from, to);
                self.follow_current();
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::Remove(index) => {
                let was_current = self.queue.current_index() == Some(index);
                if self.queue.remove(index).is_some() {
                    self.emit(PlayerEvent::QueueChanged);
                    if !was_current {
                        self.follow_current();
                    } else if self.queue.current().is_none() {
                        self.halt();
                    } else {
                        // The next track takes its place, in the same state.
                        match self.state {
                            PlaybackState::Stopped => self.select_current(),
                            PlaybackState::Paused => {
                                self.autoplay = false;
                                self.start_current();
                            }
                            PlaybackState::Playing => {
                                self.autoplay = true;
                                self.start_current();
                            }
                            PlaybackState::Loading => self.start_current(),
                        }
                    }
                }
            }
            Message::Clear => {
                self.queue.clear();
                self.halt();
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::PlayAt(index) => {
                if self.queue.jump(index).is_some() {
                    self.autoplay = true;
                    self.start_current();
                }
            }
            Message::TogglePause => match self.state {
                PlaybackState::Playing => self.engine.pause(),
                PlaybackState::Paused => {
                    // Later tracks play on too (after the sleep timer).
                    self.autoplay = true;
                    self.engine.play();
                }
                PlaybackState::Loading => self.set_autoplay(!self.autoplay),
                PlaybackState::Stopped => {
                    self.autoplay = true;
                    if self.queue.current().is_some() {
                        self.start_current();
                    } else {
                        self.advance(false);
                    }
                }
            },
            Message::Play => match self.state {
                PlaybackState::Playing => {}
                PlaybackState::Paused => {
                    self.autoplay = true;
                    self.engine.play();
                }
                PlaybackState::Loading => self.set_autoplay(true),
                PlaybackState::Stopped => {
                    self.autoplay = true;
                    if self.queue.current().is_some() {
                        self.start_current();
                    } else {
                        self.advance(false);
                    }
                }
            },
            Message::Pause => match self.state {
                PlaybackState::Playing => self.engine.pause(),
                PlaybackState::Loading => self.set_autoplay(false),
                PlaybackState::Paused | PlaybackState::Stopped => {}
            },
            Message::Stop => self.halt(),
            Message::Next => {
                log::info!(target: "veena_player", "next");
                self.advance(true)
            }
            Message::Previous => {
                if self.position > RESTART_THRESHOLD && !self.resolving {
                    self.seek(Duration::ZERO);
                } else if self.queue.previous().is_some() {
                    self.start_current();
                }
            }
            Message::Seek(position) => self.seek(position),
            Message::SeekBy(delta_ms) => {
                let target = if delta_ms >= 0 {
                    self.position + Duration::from_millis(delta_ms as u64)
                } else {
                    self.position
                        .saturating_sub(Duration::from_millis(delta_ms.unsigned_abs()))
                };
                self.seek(target);
            }
            Message::SetVolume(volume) => {
                self.volume = volume.clamp(0.0, 1.0);
                self.engine.set_volume(self.volume);
            }
            Message::SetShuffle(shuffle) => {
                self.queue.set_shuffle(shuffle);
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::SetRepeat(repeat) => {
                self.queue.set_repeat(repeat);
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::Restore {
                tracks,
                current,
                position,
                duration,
                repeat,
                shuffle,
            } => {
                self.halt();
                self.queue.clear();
                self.queue.extend(tracks);
                if let Some(index) = current.filter(|&i| i < self.queue.len()) {
                    self.queue.jump(index);
                    self.resume_at = Some((index, position));
                    self.position = position;
                    self.duration =
                        duration.or_else(|| self.queue.current().and_then(|t| t.duration));
                }
                self.queue.set_repeat(repeat);
                self.queue.set_shuffle(shuffle);
                log::info!(
                    target: "veena_player",
                    "restored the queue: {} songs, at {} ({} s in)",
                    self.queue.len(),
                    current.map_or(0, |i| i + 1),
                    position.as_secs()
                );
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::SetPauseAtEnd(on) => {
                log::info!(target: "veena_player", "sleep timer: pause at the end of the song {}", if on { "on" } else { "off" });
                self.pause_at_end = on;
                self.emit(PlayerEvent::QueueChanged);
            }
            Message::Snapshot(reply) => {
                let _ = reply.send(Snapshot {
                    tracks: self.queue.tracks().to_vec(),
                    current: self.queue.current_index(),
                    state: self.state,
                    position: self.position,
                    duration: self.duration,
                    volume: self.volume,
                    shuffle: self.queue.shuffle(),
                    repeat: self.queue.repeat(),
                    pause_at_end: self.pause_at_end,
                });
            }
            Message::Resolved { generation, result } => {
                if generation != self.generation {
                    return;
                }
                self.resolving = false;
                let took = self.load_started.elapsed().as_millis();
                match result {
                    Ok(stream) => {
                        log::info!(target: "veena_player", "audio found in {took} ms: {}", describe(&stream));
                        self.awaiting_audio = true;
                        self.audio = AudioGate::Expect;
                        // Keep network songs for offline listening.
                        let writer = match (&self.cache, &stream.location, self.queue.current()) {
                            (Some(cache), StreamLocation::Http { .. }, Some(track)) => {
                                cache.writer(track, stream.mime.clone())
                            }
                            _ => None,
                        };
                        self.engine.load(stream, self.autoplay, writer);
                    }
                    Err(e) => {
                        log::warn!(target: "veena_player", "no audio after {took} ms: {e}");
                        self.track_failed(e)
                    }
                }
            }
            Message::StillLoading {
                generation,
                seconds,
            } => {
                if generation == self.generation && self.state == PlaybackState::Loading {
                    let waiting = if self.resolving {
                        "waiting for the bricks to find the audio"
                    } else {
                        "waiting for the audio to start downloading"
                    };
                    let title = self.queue.current().map_or("track", |t| t.title.as_str());
                    log::warn!(target: "veena_player", "still loading {title} after {seconds} s: {waiting}");
                }
            }
            Message::Audio(event) => self.on_audio(event),
            Message::Shutdown => {}
        }
    }

    fn on_audio(&mut self, event: AudioEvent) {
        match self.audio {
            AudioGate::Live => {}
            AudioGate::Expect if event == AudioEvent::StateChanged(PlaybackState::Loading) => {
                self.audio = AudioGate::Live;
                return;
            }
            // Leftovers from the previous track, such as its end arriving
            // just after the next one was picked.
            _ => return,
        }
        match event {
            AudioEvent::StateChanged(state @ (PlaybackState::Playing | PlaybackState::Paused)) => {
                if self.awaiting_audio {
                    self.awaiting_audio = false;
                    self.failures = 0;
                    if let Some(at) = self.seek_on_ready.take() {
                        log::info!(target: "veena_player", "resuming at {} s", at.as_secs());
                        self.engine.seek(at);
                        self.position = at;
                    }
                    log::info!(
                        target: "veena_player",
                        "{} after {} ms",
                        if state == PlaybackState::Playing { "playing" } else { "ready, paused" },
                        self.load_started.elapsed().as_millis()
                    );
                }
                self.set_state(state);
            }
            // Loading and stopping are driven by the player itself.
            AudioEvent::StateChanged(_) => {}
            AudioEvent::Position { position, duration } => {
                self.position = position;
                self.duration = duration.or(self.queue.current().and_then(|t| t.duration));
                self.emit(PlayerEvent::Position {
                    position,
                    duration: self.duration,
                });
            }
            AudioEvent::TrackEnded => {
                log::info!(target: "veena_player", "song finished");
                if self.pause_at_end {
                    log::info!(target: "veena_player", "sleep timer: pausing at the next song");
                    // The sleep timer: the next track loads, paused.
                    self.pause_at_end = false;
                    self.autoplay = false;
                }
                self.advance(false);
            }
            AudioEvent::Error(e) if self.awaiting_audio => {
                self.awaiting_audio = false;
                self.track_failed(e);
            }
            AudioEvent::Error(e) => self.emit(PlayerEvent::Error(e)),
        }
    }

    /// Move to the next track. At the end of the queue, automatic advances
    /// stop playback; a manual "next" is ignored.
    /// Whether the track being loaded should play when ready. Once it has
    /// been handed to the audio engine, the engine is told too, or a pause
    /// in those moments would be lost.
    fn set_autoplay(&mut self, play: bool) {
        self.autoplay = play;
        if self.awaiting_audio {
            if play {
                self.engine.play();
            } else {
                self.engine.pause();
            }
        }
    }

    /// Jump within the current track. Before it can play, remember where.
    fn seek(&mut self, at: Duration) {
        if self.restored_waiting() {
            // A restored track that has not loaded yet: move where it resumes.
            self.set_resume(at);
        } else if self.state == PlaybackState::Loading {
            // The engine has nothing to seek in yet.
            self.seek_on_ready = Some(at);
            self.position = at;
            self.emit(PlayerEvent::Position {
                position: at,
                duration: self.duration,
            });
        } else {
            self.engine.seek(at);
        }
    }

    /// The queue changed around the current track: a restored track keeps
    /// its resume position at its new index.
    fn follow_current(&mut self) {
        if let Some((_, at)) = self.resume_at {
            self.resume_at = self.queue.current_index().map(|index| (index, at));
        }
    }

    /// Show the queue's current track without loading it (while stopped).
    fn select_current(&mut self) {
        let (Some(index), Some(track)) =
            (self.queue.current_index(), self.queue.current().cloned())
        else {
            return;
        };
        self.resume_at = None;
        self.position = Duration::ZERO;
        self.duration = track.duration;
        self.emit(PlayerEvent::TrackChanged { index, track });
    }

    /// A restored track is current but has not been loaded yet.
    fn restored_waiting(&self) -> bool {
        self.state == PlaybackState::Stopped && self.resume_at.is_some()
    }

    fn set_resume(&mut self, at: Duration) {
        if let Some((index, _)) = self.resume_at {
            self.resume_at = Some((index, at));
            self.position = at;
            self.emit(PlayerEvent::Position {
                position: at,
                duration: self.duration,
            });
        }
    }

    fn advance(&mut self, manual: bool) {
        if self.queue.next(manual).is_some() {
            self.start_current();
        } else if !manual {
            self.halt();
            self.emit(PlayerEvent::QueueEnded);
        }
    }

    /// Resolve and load the queue's current track.
    fn start_current(&mut self) {
        let (Some(index), Some(track)) =
            (self.queue.current_index(), self.queue.current().cloned())
        else {
            return;
        };
        self.generation += 1;
        self.resolving = true;
        self.awaiting_audio = false;
        self.audio = AudioGate::Stale;
        self.position = Duration::ZERO;
        self.duration = track.duration;
        self.load_started = Instant::now();
        // A restored track continues where it was.
        self.seek_on_ready = match self.resume_at.take() {
            Some((resume, at)) if resume == index && !at.is_zero() => Some(at),
            _ => None,
        };
        log::info!(
            target: "veena_player",
            "loading {} · {} ({} of {}, {})",
            track.title,
            track.artist.as_deref().unwrap_or("unknown artist"),
            index + 1,
            self.queue.len(),
            track.id.kind
        );
        self.engine.stop();
        self.emit(PlayerEvent::TrackChanged {
            index,
            track: track.clone(),
        });
        self.set_state(PlaybackState::Loading);

        let loopback = self.loopback.clone();
        let generation = self.generation;
        // Report a track that keeps loading, saying what it waits for.
        let watchdog = loopback.clone();
        tokio::spawn(async move {
            let mut waited = 0;
            for step in [15, 15, 30] {
                tokio::time::sleep(Duration::from_secs(step)).await;
                waited += step;
                if watchdog
                    .send(Message::StillLoading {
                        generation,
                        seconds: waited,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        if let Some(cache) = &self.cache {
            // Saved songs play from the cache, with or without the internet.
            if let Some(stream) = cache.lookup(&track) {
                log::info!(target: "veena_player", "playing from kept songs");
                let _ = loopback.send(Message::Resolved {
                    generation,
                    result: Ok(stream),
                });
                return;
            }
            if cache.offline() {
                let _ = loopback.send(Message::Resolved {
                    generation,
                    result: Err("not saved for offline listening".into()),
                });
                return;
            }
        }
        let registry = self.registry.clone();
        tokio::spawn(async move {
            let result = registry
                .resolve(&track)
                .await
                .map(|mut streams| streams.swap_remove(0))
                .map_err(|e| e.to_string());
            let _ = loopback.send(Message::Resolved { generation, result });
        });
    }

    /// Report a track that could not be played and skip to the next one,
    /// unless every track in the queue has failed in a row.
    fn track_failed(&mut self, error: String) {
        let title = self.queue.current().map_or("track", |t| t.title.as_str());
        self.emit(PlayerEvent::Error(format!("cannot play {title}: {error}")));
        self.failures += 1;
        if self.failures >= self.queue.len() {
            // Nothing in the queue is playable.
            self.failures = 0;
            self.halt();
            self.emit(PlayerEvent::QueueEnded);
        } else {
            self.advance(false);
        }
    }

    /// Stop playback and cancel any pending load.
    fn halt(&mut self) {
        self.resume_at = None;
        self.seek_on_ready = None;
        self.generation += 1;
        self.resolving = false;
        self.awaiting_audio = false;
        self.audio = AudioGate::Stale;
        self.position = Duration::ZERO;
        self.engine.stop();
        self.set_state(PlaybackState::Stopped);
    }

    fn set_state(&mut self, state: PlaybackState) {
        if state != self.state {
            self.state = state;
            self.emit(PlayerEvent::StateChanged(state));
        }
    }

    fn emit(&self, event: PlayerEvent) {
        let _ = self.events.send(event);
    }
}

/// Where a stream comes from, for the logs: the server's name only, never
/// the full address, which carries access tokens.
fn describe(stream: &Stream) -> String {
    let what = match &stream.location {
        StreamLocation::File(_) => "a file on this device".to_string(),
        StreamLocation::Cached(_) => "kept songs".to_string(),
        StreamLocation::Http { url, .. } => {
            let host = url
                .split("://")
                .nth(1)
                .unwrap_or(url)
                .split(['/', '?'])
                .next()
                .unwrap_or("");
            format!("streaming from {host}")
        }
    };
    match (&stream.mime, stream.bitrate) {
        (Some(mime), Some(rate)) => format!("{what} ({mime}, {} kbit/s)", rate / 1000),
        (Some(mime), None) => format!("{what} ({mime})"),
        _ => what,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veena_core::TrackId;

    fn track(id: &str) -> Track {
        Track::new(TrackId::new("test", id), id)
    }

    /// An actor driven by hand, with a real engine (which starts without a
    /// sound device). Background tasks are spawned but never run.
    fn with_actor(test: impl FnOnce(&mut Actor)) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let _guard = runtime.enter();
        let (loopback, _inbox) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(256);
        let engine = AudioEngine::new(|_| {}).unwrap();
        let mut actor = Actor::new(SourceRegistry::new(), None, engine, events, loopback);
        test(&mut actor);
    }

    fn restore(actor: &mut Actor, current: usize, at: u64) {
        actor.handle(Message::Restore {
            tracks: ["a", "b", "c", "d"].map(track).to_vec(),
            current: Some(current),
            position: Duration::from_secs(at),
            duration: None,
            repeat: Repeat::Off,
            shuffle: false,
        });
    }

    #[test]
    fn removing_the_current_track_while_stopped_does_not_play() {
        with_actor(|actor| {
            restore(actor, 1, 30);
            actor.handle(Message::Remove(1));
            assert_eq!(actor.state, PlaybackState::Stopped);
            assert_eq!(actor.queue.current().map(|t| t.title.as_str()), Some("c"));
            // The resume position belonged to the removed track.
            assert_eq!(actor.resume_at, None);
            assert_eq!(actor.position, Duration::ZERO);
        });
    }

    #[test]
    fn removing_the_current_track_while_paused_loads_the_next_paused() {
        with_actor(|actor| {
            restore(actor, 1, 0);
            actor.state = PlaybackState::Paused;
            actor.handle(Message::Remove(1));
            assert_eq!(actor.state, PlaybackState::Loading);
            assert!(!actor.autoplay);
        });
    }

    #[test]
    fn restored_position_follows_the_track_through_queue_edits() {
        with_actor(|actor| {
            restore(actor, 2, 30);
            actor.handle(Message::Remove(0)); // "c" is now at 1
            actor.handle(Message::Move(1, 3)); // and now at 2
            actor.handle(Message::PlayNext(track("e")));
            actor.handle(Message::Play);
            assert_eq!(actor.queue.current().map(|t| t.title.as_str()), Some("c"));
            assert_eq!(actor.seek_on_ready, Some(Duration::from_secs(30)));
        });
    }

    #[test]
    fn seeks_before_the_track_can_play_are_kept() {
        with_actor(|actor| {
            restore(actor, 0, 30);
            actor.handle(Message::SeekBy(-10_000));
            assert_eq!(actor.resume_at, Some((0, Duration::from_secs(20))));
            actor.handle(Message::Play);
            assert_eq!(actor.state, PlaybackState::Loading);
            actor.handle(Message::Seek(Duration::from_secs(50)));
            actor.handle(Message::SeekBy(5_000));
            assert_eq!(actor.seek_on_ready, Some(Duration::from_secs(55)));
        });
    }

    #[test]
    fn events_from_the_previous_track_are_ignored() {
        with_actor(|actor| {
            actor.handle(Message::Enqueue(["a", "b"].map(track).to_vec()));
            actor.handle(Message::PlayAt(0));
            actor.handle(Message::Resolved {
                generation: actor.generation,
                result: Ok(Stream::file("/nonexistent/a.mp3")),
            });
            // The previous song ending, reported before the engine took the
            // new one, must not skip it.
            actor.handle(Message::Audio(AudioEvent::TrackEnded));
            assert_eq!(actor.queue.current_index(), Some(0));
            assert_eq!(actor.state, PlaybackState::Loading);
            actor.handle(Message::Audio(AudioEvent::StateChanged(
                PlaybackState::Loading,
            )));
            actor.handle(Message::Audio(AudioEvent::StateChanged(
                PlaybackState::Playing,
            )));
            assert_eq!(actor.state, PlaybackState::Playing);
        });
    }
}
