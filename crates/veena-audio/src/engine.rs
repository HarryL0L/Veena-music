use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink, Source};
use veena_core::Stream;

use crate::decode::{self, Input};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{AudioError, CacheWriter};

/// How often the engine checks for the end of a track.
const TICK: Duration = Duration::from_millis(50);
/// How often position updates are reported while playing.
const POSITION_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Loading,
    Playing,
    Paused,
}

/// Notifications from the engine. Delivered on the engine's thread, so the
/// handler should be quick (typically: forward into a channel).
#[derive(Clone, Debug, PartialEq)]
pub enum AudioEvent {
    StateChanged(PlaybackState),
    Position {
        position: Duration,
        duration: Option<Duration>,
    },
    /// The current track played to the end.
    TrackEnded,
    Error(String),
}

enum Command {
    Load {
        stream: Stream,
        autoplay: bool,
        cache: Option<Box<CacheWriter>>,
    },
    Loaded {
        generation: u64,
        result: Result<Decoder<Input>, AudioError>,
    },
    /// The current stream, opened again after the output was replaced.
    Reopened {
        generation: u64,
        result: Result<Decoder<Input>, AudioError>,
    },
    Play,
    Pause,
    Stop,
    Seek(Duration),
    SetVolume(f32),
    Shutdown,
}

/// Plays one stream at a time on the default audio output.
///
/// Controls are non-blocking: each method sends a command to a dedicated
/// audio thread, and results come back as [`AudioEvent`]s.
pub struct AudioEngine {
    commands: mpsc::Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// Start the engine and open the default output device. Without a
    /// working output (no sound device yet, or the sound server still
    /// starting) the engine starts anyway and tries again at each song.
    pub fn new(on_event: impl Fn(AudioEvent) + Send + 'static) -> Result<Self, AudioError> {
        let (commands, receiver) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let loopback = commands.clone();

        // The output stream must stay on the thread that created it.
        let thread = thread::Builder::new()
            .name("veena-audio".into())
            .spawn(move || {
                let broken = Arc::new(AtomicBool::new(false));
                let output = match open_output(broken.clone()) {
                    Ok(mut output) => {
                        output.log_on_drop(false);
                        Some(output)
                    }
                    Err(e) => {
                        log::warn!(target: "veena_audio", "no audio output yet: {e}");
                        None
                    }
                };
                let _ = ready_tx.send(Ok::<(), AudioError>(()));
                Worker::new(output, broken, loopback, Box::new(on_event)).run(receiver);
            })?;

        ready_rx
            .recv()
            .map_err(|_| AudioError::Output("audio thread exited".into()))??;
        Ok(Self {
            commands,
            thread: Some(thread),
        })
    }

    /// Start loading a stream, replacing whatever is playing.
    /// Play `stream`. `cache`, if given, keeps a network stream for offline
    /// listening once it has downloaded in full.
    pub fn load(&self, stream: Stream, autoplay: bool, cache: Option<CacheWriter>) {
        self.send(Command::Load {
            stream,
            autoplay,
            cache: cache.map(Box::new),
        });
    }

    pub fn play(&self) {
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    pub fn seek(&self, position: Duration) {
        self.send(Command::Seek(position));
    }

    /// Volume from 0.0 (silent) to 1.0 (full).
    pub fn set_volume(&self, volume: f32) {
        self.send(Command::SetVolume(volume));
    }

    fn send(&self, command: Command) {
        // Only fails if the audio thread is gone, which is reported on start.
        let _ = self.commands.send(command);
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Open the default audio output.
/// Open the audio output. `broken` is set if the system later stops the
/// stream, for example when headphones or a Bluetooth device connect or
/// disconnect on Android; the engine then opens a new one.
fn open_output(broken: Arc<AtomicBool>) -> Result<OutputStream, AudioError> {
    let on_error = move |e: rodio::cpal::StreamError| {
        log::warn!(target: "veena_audio", "audio output stopped: {e}");
        broken.store(true, Ordering::Relaxed);
    };
    // Some platform audio code panics instead of returning an error; report
    // that as an error too.
    std::panic::catch_unwind(move || open_platform_output(on_error)).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".into());
        Err(AudioError::Output(format!(
            "audio system failed: {message}"
        )))
    })
}

#[cfg(not(target_os = "android"))]
fn open_platform_output(
    on_error: impl FnMut(rodio::cpal::StreamError) + Send + Clone + 'static,
) -> Result<OutputStream, AudioError> {
    OutputStreamBuilder::from_default_device()
        .and_then(|builder| {
            builder
                .with_error_callback(on_error)
                .open_stream_or_fallback()
        })
        .map_err(|e| AudioError::Output(e.to_string()))
}

/// On Android, asking the device for its preferred format goes through
/// Java, which needs an app context (missing in Termux, and only set up
/// later in the app). Playback itself does not, so open the output with a
/// standard format; AAudio converts it for the device.
#[cfg(target_os = "android")]
fn open_platform_output(
    on_error: impl FnMut(rodio::cpal::StreamError) + Send + Clone + 'static,
) -> Result<OutputStream, AudioError> {
    use rodio::cpal::traits::HostTrait;

    let device = rodio::cpal::default_host()
        .default_output_device()
        .ok_or_else(|| AudioError::Output("no audio output device".into()))?;
    OutputStreamBuilder::default()
        .with_device(device)
        .with_sample_rate(48_000)
        .with_channels(2)
        .with_error_callback(on_error)
        .open_stream()
        .map_err(|e| AudioError::Output(e.to_string()))
}

/// Where to carry on once the stream is open on a new output.
struct Reopening {
    position: Duration,
    playing: bool,
}

/// State owned by the audio thread.
struct Worker {
    /// None until an output could be opened.
    output: Option<OutputStream>,
    /// Set when the system stops the output stream.
    broken: Arc<AtomicBool>,
    /// What is loaded, to start it again on a new output.
    current: Option<Stream>,
    loopback: mpsc::Sender<Command>,
    on_event: Box<dyn Fn(AudioEvent) + Send>,
    sink: Option<Sink>,
    /// Bumped on every load or stop so stale background loads are ignored.
    generation: u64,
    /// Whether the stream being opened should play once it is ready; play
    /// and pause while it opens change this.
    play_when_loaded: bool,
    /// Set while the stream is opened again on a new output: where to carry
    /// on and whether to play. Play, pause and seek in the meantime change
    /// it, or they would be lost.
    reopening: Option<Reopening>,
    state: PlaybackState,
    duration: Option<Duration>,
    volume: f32,
    last_position: Instant,
}

impl Worker {
    fn new(
        output: Option<OutputStream>,
        broken: Arc<AtomicBool>,
        loopback: mpsc::Sender<Command>,
        on_event: Box<dyn Fn(AudioEvent) + Send>,
    ) -> Self {
        Self {
            output,
            broken,
            current: None,
            loopback,
            on_event,
            sink: None,
            generation: 0,
            play_when_loaded: true,
            reopening: None,
            state: PlaybackState::Stopped,
            duration: None,
            volume: 1.0,
            last_position: Instant::now(),
        }
    }

    fn run(mut self, commands: mpsc::Receiver<Command>) {
        loop {
            match commands.recv_timeout(TICK) {
                Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
        if let Some(sink) = self.sink.take() {
            sink.stop();
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Load {
                stream,
                autoplay,
                cache,
            } => {
                self.clear();
                self.current = Some(stream.clone());
                self.play_when_loaded = autoplay;
                self.set_state(PlaybackState::Loading);
                let generation = self.generation;
                let loopback = self.loopback.clone();
                thread::spawn(move || {
                    let started = Instant::now();
                    let result = decode::open(&stream, cache.map(|c| *c));
                    match &result {
                        Ok(_) => {
                            log::info!(target: "veena_audio", "audio opened in {} ms", started.elapsed().as_millis())
                        }
                        Err(e) => {
                            log::warn!(target: "veena_audio", "audio could not be opened after {} ms: {e}", started.elapsed().as_millis())
                        }
                    }
                    let _ = loopback.send(Command::Loaded { generation, result });
                });
            }
            Command::Loaded { generation, result } => {
                if generation != self.generation {
                    return; // superseded by a newer load or a stop
                }
                let autoplay = self.play_when_loaded;
                match result {
                    Ok(decoder) => {
                        self.duration = decoder.total_duration();
                        let Some(mixer) = self.mixer() else {
                            self.emit(AudioEvent::Error(
                                "no audio output: check that a speaker or headphones are available"
                                    .into(),
                            ));
                            self.set_state(PlaybackState::Stopped);
                            return;
                        };
                        let sink = Sink::connect_new(&mixer);
                        sink.set_volume(self.volume);
                        if !autoplay {
                            sink.pause();
                        }
                        sink.append(decoder);
                        self.sink = Some(sink);
                        self.set_state(if autoplay {
                            PlaybackState::Playing
                        } else {
                            PlaybackState::Paused
                        });
                        self.emit_position();
                    }
                    Err(e) => {
                        self.emit(AudioEvent::Error(e.to_string()));
                        self.set_state(PlaybackState::Stopped);
                    }
                }
            }
            Command::Reopened { generation, result } => {
                if generation != self.generation {
                    return;
                }
                let Some(Reopening { position, playing }) = self.reopening.take() else {
                    return;
                };
                match result {
                    Ok(decoder) => {
                        let Some(mixer) = self.mixer() else { return };
                        let sink = Sink::connect_new(&mixer);
                        sink.set_volume(self.volume);
                        sink.append(decoder);
                        if let Err(e) = sink.try_seek(position) {
                            log::warn!(target: "veena_audio", "could not return to {position:?}: {e}");
                        }
                        if !playing {
                            sink.pause();
                        }
                        self.sink = Some(sink);
                        log::info!(target: "veena_audio", "resumed on the new audio output");
                        self.emit_position();
                    }
                    Err(e) => {
                        self.emit(AudioEvent::Error(e.to_string()));
                        self.set_state(PlaybackState::Stopped);
                    }
                }
            }
            Command::Play => {
                if let Some(sink) = &self.sink {
                    sink.play();
                    self.set_state(PlaybackState::Playing);
                } else if let Some(reopening) = &mut self.reopening {
                    reopening.playing = true;
                    self.set_state(PlaybackState::Playing);
                } else if self.state == PlaybackState::Loading {
                    self.play_when_loaded = true;
                }
            }
            Command::Pause => {
                if let Some(sink) = &self.sink {
                    sink.pause();
                    self.set_state(PlaybackState::Paused);
                } else if let Some(reopening) = &mut self.reopening {
                    // Headphones unplugged: the pause that follows must hold.
                    reopening.playing = false;
                    self.set_state(PlaybackState::Paused);
                } else if self.state == PlaybackState::Loading {
                    // Still opening: start paused when it is ready.
                    log::info!(target: "veena_audio", "paused while opening: will start paused");
                    self.play_when_loaded = false;
                }
            }
            Command::Stop => {
                self.clear();
                self.set_state(PlaybackState::Stopped);
            }
            Command::Seek(position) => {
                if let Some(sink) = &self.sink {
                    if let Err(e) = sink.try_seek(position) {
                        self.emit(AudioEvent::Error(format!("seek failed: {e}")));
                    }
                    self.emit_position();
                } else if let Some(reopening) = &mut self.reopening {
                    reopening.position = position;
                }
            }
            Command::SetVolume(volume) => {
                self.volume = volume.clamp(0.0, 1.0);
                if let Some(sink) = &self.sink {
                    sink.set_volume(self.volume);
                }
            }
            Command::Shutdown => unreachable!("handled in run"),
        }
    }

    /// The output's mixer, opening an output first if there is none yet.
    fn mixer(&mut self) -> Option<rodio::mixer::Mixer> {
        if self.output.is_none() {
            match open_output(self.broken.clone()) {
                Ok(mut output) => {
                    output.log_on_drop(false);
                    log::info!(target: "veena_audio", "opened the audio output");
                    self.output = Some(output);
                }
                Err(e) => log::warn!(target: "veena_audio", "still no audio output: {e}"),
            }
        }
        self.output.as_ref().map(|o| o.mixer().clone())
    }

    /// The system stopped the output (a device was connected or removed):
    /// open a new one and carry on from the same place.
    fn reopen_output(&mut self) {
        let mut output = match open_output(self.broken.clone()) {
            Ok(output) => output,
            Err(e) => {
                log::warn!(target: "veena_audio", "could not open a new audio output: {e}");
                return;
            }
        };
        output.log_on_drop(false);
        log::info!(target: "veena_audio", "opened a new audio output");
        let old = self.sink.take();
        self.output = Some(output);
        let (Some(old), Some(stream)) = (old, self.current.clone()) else {
            return;
        };
        self.reopening = Some(Reopening {
            position: old.get_pos(),
            playing: !old.is_paused(),
        });
        old.stop();
        let generation = self.generation;
        let loopback = self.loopback.clone();
        thread::spawn(move || {
            let result = decode::open(&stream, None);
            let _ = loopback.send(Command::Reopened { generation, result });
        });
    }

    fn tick(&mut self) {
        if self.broken.swap(false, Ordering::Relaxed) {
            self.reopen_output();
        }
        let Some(sink) = &self.sink else { return };
        if sink.empty() {
            self.sink = None;
            self.duration = None;
            self.set_state(PlaybackState::Stopped);
            self.emit(AudioEvent::TrackEnded);
        } else if self.state == PlaybackState::Playing
            && self.last_position.elapsed() >= POSITION_INTERVAL
        {
            self.emit_position();
        }
    }

    /// Drop the current track and cancel any pending load.
    fn clear(&mut self) {
        self.current = None;
        self.reopening = None;
        self.generation += 1;
        self.duration = None;
        if let Some(sink) = self.sink.take() {
            sink.stop();
        }
    }

    fn set_state(&mut self, state: PlaybackState) {
        if state != self.state {
            self.state = state;
            self.emit(AudioEvent::StateChanged(state));
        }
    }

    fn emit_position(&mut self) {
        if let Some(sink) = &self.sink {
            self.last_position = Instant::now();
            let event = AudioEvent::Position {
                position: sink.get_pos(),
                duration: self.duration,
            };
            self.emit(event);
        }
    }

    fn emit(&self, event: AudioEvent) {
        (self.on_event)(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second of silence as a WAV file.
    fn wav(path: &std::path::Path) {
        let (rate, samples) = (8000u32, 8000u32);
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
        std::fs::write(path, out).unwrap();
    }

    /// Play, pause and seek while the stream is being opened again on a new
    /// output (headphones unplugged) must apply once it is open.
    #[test]
    fn controls_while_reopening_are_kept() {
        let (tx, rx) = mpsc::channel();
        let (loopback, _commands) = mpsc::channel();
        let mut worker = Worker::new(
            None,
            Arc::new(AtomicBool::new(false)),
            loopback,
            Box::new(move |e| {
                let _ = tx.send(e);
            }),
        );
        worker.state = PlaybackState::Playing;
        worker.reopening = Some(Reopening {
            position: Duration::from_secs(5),
            playing: true,
        });
        worker.handle(Command::Pause);
        worker.handle(Command::Seek(Duration::from_secs(42)));
        let reopening = worker.reopening.as_ref().unwrap();
        assert!(!reopening.playing);
        assert_eq!(reopening.position, Duration::from_secs(42));
        assert_eq!(worker.state, PlaybackState::Paused);
        assert_eq!(
            rx.try_recv(),
            Ok(AudioEvent::StateChanged(PlaybackState::Paused))
        );
        worker.handle(Command::Play);
        assert!(worker.reopening.as_ref().unwrap().playing);
        assert_eq!(worker.state, PlaybackState::Playing);
        // A new song replaces the reopening one.
        worker.handle(Command::Stop);
        assert!(worker.reopening.is_none());
    }

    /// Pausing while a stream is still opening must hold once it opens; the
    /// sleep timer relies on this when it pauses as the next song loads.
    #[test]
    fn pause_while_opening_is_kept() {
        let path = std::env::temp_dir().join(format!("veena-engine-{}.wav", std::process::id()));
        wav(&path);
        let (tx, rx) = mpsc::channel();
        let engine = AudioEngine::new(move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        engine.load(Stream::file(&path), true, None);
        engine.pause();
        let mut states = Vec::new();
        while let Ok(event) = rx.recv_timeout(Duration::from_millis(1500)) {
            match event {
                AudioEvent::StateChanged(s) => states.push(s),
                AudioEvent::Error(e) if e.contains("no audio output") => {
                    let _ = std::fs::remove_file(&path);
                    return eprintln!("skipping: {e}");
                }
                _ => {}
            }
        }
        let _ = std::fs::remove_file(&path);
        assert!(
            !states.contains(&PlaybackState::Playing),
            "it played anyway: {states:?}"
        );
        assert_eq!(states.last(), Some(&PlaybackState::Paused), "{states:?}");
    }
}
