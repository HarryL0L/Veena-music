//! Local music files as a Veena source.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use lofty::prelude::*;
use veena_core::{Catalog, Error, Resolver, Result, Stream, Track, TrackId, async_trait};
use walkdir::WalkDir;

/// File extensions Veena can decode.
pub const EXTENSIONS: &[&str] = &[
    "aac", "aif", "aiff", "flac", "m4a", "m4b", "mka", "mp3", "mp4", "oga", "ogg", "wav",
];

/// Music files from folders on this device.
#[derive(Debug, Default)]
pub struct LocalSource {
    roots: RwLock<Vec<PathBuf>>,
    tracks: RwLock<Vec<Track>>,
    /// Where pictures embedded in files are saved, so apps can show them.
    covers: Option<PathBuf>,
}

impl LocalSource {
    /// Brick id.
    pub const ID: &'static str = "local";
    /// Content kind of local files; track ids are file paths.
    pub const KIND: &'static str = "file";

    /// Create a source over the given folders and scan them.
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let source = Self {
            roots: RwLock::new(roots.into_iter().collect()),
            ..Self::default()
        };
        source.rescan();
        source
    }

    /// A source with no folders yet that saves embedded cover pictures in
    /// `covers`.
    pub fn with_covers(covers: PathBuf) -> Self {
        Self {
            covers: Some(covers),
            ..Self::default()
        }
    }

    /// Look in these folders (or files) from now on. Returns the number of
    /// tracks found.
    pub fn set_roots(&self, roots: impl IntoIterator<Item = PathBuf>) -> usize {
        *self.roots.write().unwrap() = roots.into_iter().collect();
        self.rescan()
    }

    /// The folders (or files) being looked in.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.roots.read().unwrap().clone()
    }

    /// Re-read all folders. Returns the number of tracks found.
    pub fn rescan(&self) -> usize {
        let roots = self.roots();
        let mut tracks = scan(&roots);
        if let Some(covers) = &self.covers {
            for track in &mut tracks {
                track.artwork = cover_for(Path::new(&track.id.id), track, covers);
            }
        }
        let count = tracks.len();
        *self.tracks.write().unwrap() = tracks;
        count
    }

    /// All tracks found by the last scan.
    pub fn tracks(&self) -> Vec<Track> {
        self.tracks.read().unwrap().clone()
    }

    /// Read one file into a track, using its tags when present.
    pub fn track_from_path(path: &Path) -> Track {
        let id = TrackId::new(Self::KIND, path.to_string_lossy());
        let fallback_title = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let mut track = Track::new(id, fallback_title);

        let Ok(file) = lofty::read_from_path(path) else {
            return track;
        };
        let duration = file.properties().duration();
        if !duration.is_zero() {
            track.duration = Some(duration);
        }
        if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
            let clean = |s: Option<std::borrow::Cow<'_, str>>| {
                s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
            };
            if let Some(title) = clean(tag.title()) {
                track.title = title;
            }
            track.artist = clean(tag.artist());
            track.album = clean(tag.album());
        }
        track
    }

    /// Whether a path has a supported audio extension.
    pub fn is_audio(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
    }
}

/// Cover art for a file: a picture inside it (saved once per album folder
/// under `covers`, so songs of that album without one share it), else a
/// `cover.jpg`-style picture next to it.
fn cover_for(path: &Path, track: &Track, covers: &Path) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match &track.album {
        Some(album) => (album, path.parent()).hash(&mut hasher),
        None => path.hash(&mut hasher),
    }
    let saved = covers.join(format!("{:016x}.img", hasher.finish()));
    if saved.is_file() {
        return Some(saved.to_string_lossy().into_owned());
    }
    let embedded = lofty::read_from_path(path).ok().and_then(|file| {
        let tag = file.primary_tag().or_else(|| file.first_tag())?;
        let picture = tag
            .get_picture_type(lofty::picture::PictureType::CoverFront)
            .or_else(|| tag.pictures().first())?;
        Some(picture.data().to_vec())
    });
    if let Some(bytes) = embedded
        && std::fs::create_dir_all(covers).is_ok()
        && std::fs::write(&saved, bytes).is_ok()
    {
        return Some(saved.to_string_lossy().into_owned());
    }
    let folder = path.parent()?;
    [
        "cover", "folder", "front", "album", "Cover", "Folder", "Front", "Album",
    ]
    .iter()
    .flat_map(|name| ["jpg", "jpeg", "png"].map(|ext| folder.join(format!("{name}.{ext}"))))
    .find(|p| p.is_file())
    .map(|p| p.to_string_lossy().into_owned())
}

/// The names in an artist credit like "A, B & C feat. D", lowercased.
fn credited(artist: &str) -> Vec<String> {
    let mut names = vec![artist.to_lowercase()];
    let mut rest = artist.to_lowercase();
    for sep in [
        " feat. ",
        " ft. ",
        " featuring ",
        " & ",
        " and ",
        " x ",
        ", ",
        "; ",
        " / ",
    ] {
        rest = rest.replace(sep, "\n");
    }
    names.extend(
        rest.split('\n')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
    );
    names
}

/// Find and read every audio file under `roots`, sorted by path.
/// A root may also be a single file.
pub fn scan(roots: &[PathBuf]) -> Vec<Track> {
    let mut paths: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| WalkDir::new(root).follow_links(true))
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file() && LocalSource::is_audio(entry.path()))
        // Track ids are paths as text: a name that is not valid UTF-8 would
        // be listed but could never be found again to play.
        .filter(|entry| entry.path().to_str().is_some())
        .map(|entry| entry.into_path())
        .collect();
    paths.sort();
    paths.dedup();
    paths
        .iter()
        .map(|p| (p, LocalSource::track_from_path(p)))
        .filter(|(p, track)| !looks_like_recording(p, track))
        .map(|(_, track)| track)
        .collect()
}

/// Folders phones and apps keep recordings and system sounds in, written
/// in lower case without spaces, dashes or underscores.
const NOT_MUSIC_FOLDERS: &[&str] = &[
    "recording",
    "recordings",
    "recorder",
    "voicerecorder",
    "voicerecordings",
    "soundrecorder",
    "soundrecord",
    "soundrecordings",
    "callrecord",
    "callrecorder",
    "callrecordings",
    "standardrecordings",
    "meetingrecordings",
    "voicenotes",
    "whatsappvoicenotes",
    "notifications",
    "ringtones",
    "alarms",
];

/// How recorder apps name their files.
const RECORDING_NAMES: &[&str] = &[
    "recording",
    "new recording",
    "standard recording",
    "meeting recording",
    "voice",
    "call",
    "rec_",
    "rec-",
    "rec ",
    "ptt-",
    "audio_record",
    "sound_record",
];

/// Whether a file looks like a voice recording (or a ringtone) rather than
/// music: it is in a recorder's folder, or it has no artist tag and a name
/// like "Recording 3" or "20261204_101522".
pub fn looks_like_recording(path: &Path, track: &Track) -> bool {
    let squash = |s: &str| -> String {
        s.chars()
            .filter(|c| !matches!(c, ' ' | '-' | '_' | '.'))
            .flat_map(char::to_lowercase)
            .collect()
    };
    let in_recorder_folder = path
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|c| c.as_os_str().to_str())
        .any(|folder| NOT_MUSIC_FOLDERS.contains(&squash(folder).as_str()));
    if in_recorder_folder {
        return true;
    }
    if track
        .artist
        .as_deref()
        .is_some_and(|a| !a.trim().is_empty())
    {
        return false;
    }
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let recorder_name = RECORDING_NAMES.iter().any(|start| name.starts_with(start));
    // A date and time and nothing else, as recorders name files.
    let digits = name.chars().filter(char::is_ascii_digit).count();
    let only_a_date = digits >= 8
        && name
            .chars()
            .all(|c| c.is_ascii_digit() || " -_.".contains(c));
    recorder_name || only_a_date
}

#[async_trait]
impl Catalog for LocalSource {
    fn id(&self) -> &str {
        Self::ID
    }

    fn name(&self) -> &str {
        "Local files"
    }

    /// Case-insensitive match on title, artist, album or file path.
    /// Every word of the query must match somewhere.
    async fn search(&self, query: &str) -> Result<Vec<Track>> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let tracks = self.tracks.read().unwrap();
        Ok(tracks
            .iter()
            .filter(|track| {
                let haystack = [
                    Some(track.title.as_str()),
                    track.artist.as_deref(),
                    track.album.as_deref(),
                    Some(track.id.id.as_str()),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
                words.iter().all(|word| haystack.contains(word))
            })
            .cloned()
            .collect())
    }

    /// Every file credited to this artist.
    async fn artist(&self, name: &str) -> Result<Vec<Track>> {
        let wanted = name.trim().to_lowercase();
        let tracks = self.tracks.read().unwrap();
        Ok(tracks
            .iter()
            .filter(|t| {
                t.artist
                    .as_deref()
                    .is_some_and(|a| credited(a).contains(&wanted))
            })
            .cloned()
            .collect())
    }

    /// The files of one album, in folder order.
    async fn album(&self, title: &str, artist: Option<&str>) -> Result<Vec<Track>> {
        let wanted = title.trim().to_lowercase();
        let by = artist.map(|a| a.trim().to_lowercase());
        let tracks = self.tracks.read().unwrap();
        let same_album = |t: &&Track| {
            t.album
                .as_deref()
                .is_some_and(|a| a.trim().to_lowercase() == wanted)
        };
        let found: Vec<Track> = tracks
            .iter()
            .filter(same_album)
            .filter(|t| match (&by, t.artist.as_deref()) {
                (Some(by), Some(a)) => credited(a).contains(by),
                _ => true,
            })
            .cloned()
            .collect();
        // A compilation credits each song to someone else: then the
        // album title alone decides.
        Ok(if found.is_empty() {
            tracks.iter().filter(same_album).cloned().collect()
        } else {
            found
        })
    }
}

#[async_trait]
impl Resolver for LocalSource {
    fn id(&self) -> &str {
        Self::ID
    }

    fn name(&self) -> &str {
        "Local files"
    }

    fn kinds(&self) -> Vec<String> {
        vec![Self::KIND.to_owned()]
    }

    async fn resolve(&self, track: &Track) -> Result<Vec<Stream>> {
        let path = PathBuf::from(&track.id.id);
        if !path.is_file() {
            return Err(Error::NoStream(track.id.to_string()));
        }
        Ok(vec![Stream::file(path)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_recordings() {
        let song = |artist: Option<&str>| {
            let mut t = Track::new(TrackId::new("file", "x"), "x");
            t.artist = artist.map(str::to_owned);
            t
        };
        let recording =
            |path: &str, artist: Option<&str>| looks_like_recording(Path::new(path), &song(artist));
        // Recorder folders, whatever the tags say.
        assert!(recording(
            "/sdcard/Music/Recordings/Standard Recordings/Standard recording 1.mp3",
            None
        ));
        assert!(recording(
            "/sdcard/Recordings/Voice Recorder/Lecture.m4a",
            Some("Me")
        ));
        assert!(recording(
            "/sdcard/MIUI/sound_recorder/call_rec/x.mp3",
            None
        ));
        assert!(recording(
            "/sdcard/Android/media/com.whatsapp/WhatsApp/Media/WhatsApp Voice Notes/1/PTT-1.opus",
            None
        ));
        assert!(recording("/sdcard/Notifications/ding.ogg", None));
        // Recorder names, when there is no artist.
        assert!(recording("/sdcard/Music/Meeting recording 1.m4a", None));
        assert!(recording("/sdcard/Music/20261204_101522.m4a", None));
        assert!(recording("/sdcard/Download/Voice 004.m4a", None));
        // Music stays, even with words like these in it.
        assert!(!recording(
            "/sdcard/Music/Voice of the Night.mp3",
            Some("Aria Vale")
        ));
        assert!(!recording(
            "/sdcard/Music/Live Recordings Tour/01 Intro.mp3",
            None
        ));
        assert!(!recording("/sdcard/Music/Records/Song.flac", None));
        assert!(!recording("/sdcard/Music/Night/Stars.wav", None));
        assert!(!recording("/sdcard/Music/1999.mp3", None));
    }

    #[test]
    fn scans_and_searches_by_file_name() {
        let dir = std::env::temp_dir().join(format!("veena-local-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("Morning Raga.mp3"), b"").unwrap();
        std::fs::write(dir.join("sub/Evening.FLAC"), b"").unwrap();
        std::fs::write(dir.join("notes.txt"), b"").unwrap();

        let source = LocalSource::new([dir.clone()]);
        let titles: Vec<String> = source.tracks().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, ["Morning Raga", "Evening"]);

        let found = block_on(source.search("raga morn"));
        assert_eq!(found.unwrap().len(), 1);
        let all = block_on(source.search(""));
        assert_eq!(all.unwrap().len(), 2);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn leaves_out_files_whose_names_are_not_text() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("veena-local-utf8-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Fine.mp3"), b"").unwrap();
        let odd = dir.join(std::ffi::OsStr::from_bytes(b"Caf\xe9.mp3"));
        if std::fs::write(&odd, b"").is_err() {
            // Some file systems refuse such names outright.
            return std::fs::remove_dir_all(dir).unwrap();
        }
        let tracks = scan(std::slice::from_ref(&dir));
        let titles: Vec<&str> = tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Fine"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A short silent WAV with tags and, optionally, a cover picture.
    fn tagged(path: &Path, title: &str, artist: &str, album: &str, cover: Option<&[u8]>) {
        use lofty::config::WriteOptions;
        use lofty::picture::{MimeType, Picture, PictureType};
        use lofty::tag::{Tag, TagType};
        let samples = 800u32;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + samples * 2).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // PCM
        wav.extend(1u16.to_le_bytes()); // mono
        wav.extend(8000u32.to_le_bytes());
        wav.extend(16000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((samples * 2).to_le_bytes());
        wav.extend(vec![0u8; samples as usize * 2]);
        std::fs::write(path, wav).unwrap();

        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title(title.into());
        tag.set_artist(artist.into());
        tag.set_album(album.into());
        if let Some(bytes) = cover {
            tag.push_picture(
                Picture::unchecked(bytes.to_vec())
                    .pic_type(PictureType::CoverFront)
                    .mime_type(MimeType::Png)
                    .build(),
            );
        }
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }

    #[test]
    fn artist_and_album_pages_with_covers() {
        let dir = std::env::temp_dir().join(format!("veena-local-pages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("music/b")).unwrap();
        let music = dir.join("music");
        let png = b"\x89PNG fake picture";
        tagged(&music.join("1.wav"), "Dawn", "Asha", "Ragas", Some(png));
        tagged(&music.join("2.wav"), "Dusk", "Asha", "Ragas", None);
        tagged(&music.join("3.wav"), "Duet", "Ravi & Asha", "Duets", None);
        tagged(&music.join("b/4.wav"), "Solo", "Ravi", "Solos", None);
        std::fs::write(music.join("b/cover.jpg"), b"jpeg").unwrap();

        let source = LocalSource::with_covers(dir.join("covers"));
        assert_eq!(source.tracks().len(), 0, "no folders yet");
        assert_eq!(source.set_roots([music.clone()]), 4);

        let titles = |tracks: Vec<Track>| tracks.into_iter().map(|t| t.title).collect::<Vec<_>>();
        let asha = block_on(source.artist("asha")).unwrap();
        assert_eq!(titles(asha), ["Dawn", "Dusk", "Duet"]);
        let ragas = block_on(source.album("Ragas", Some("Asha"))).unwrap();
        assert_eq!(titles(ragas.clone()), ["Dawn", "Dusk"]);
        // Credited to someone else: the album title alone decides.
        let duets = block_on(source.album("duets", Some("Someone"))).unwrap();
        assert_eq!(titles(duets), ["Duet"]);

        // The picture inside the first file is saved once for the album.
        let cover = ragas[0].artwork.clone().expect("embedded cover");
        assert_eq!(std::fs::read(&cover).unwrap(), png);
        assert_eq!(ragas[1].artwork.as_deref(), Some(cover.as_str()));
        tagged(
            &music.join("5.wav"),
            "Duet two",
            "Ravi & Asha",
            "Ragas",
            None,
        );
        source.rescan();
        let with_duet = block_on(source.album("Ragas", None)).unwrap();
        assert_eq!(with_duet.len(), 3);
        assert!(
            with_duet
                .iter()
                .all(|t| t.artwork.as_deref() == Some(cover.as_str()))
        );
        // A cover.jpg next to the file.
        let solo = block_on(source.artist("Ravi")).unwrap();
        assert!(
            solo.last()
                .unwrap()
                .artwork
                .as_deref()
                .unwrap()
                .ends_with("b/cover.jpg")
        );
        assert_eq!(solo[0].artwork, None);

        assert_eq!(
            source.set_roots([music.join("b/4.wav")]),
            1,
            "a single file"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Minimal executor: these futures never actually wait.
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut future = std::pin::pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
        }
    }
}
