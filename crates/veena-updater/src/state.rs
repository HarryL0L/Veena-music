use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::{PluginSettings, UpdateError};

/// What the updater has installed, kept in `state.json` in the plugin folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Highest manifest sequence applied.
    #[serde(default)]
    pub sequence: u64,
    /// Unix time of the last successful check.
    #[serde(default)]
    pub checked_at: u64,
    #[serde(default)]
    pub plugins: BTreeMap<String, InstalledPlugin>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InstalledPlugin {
    pub version: String,
    /// Version kept in `.previous/` for rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(flatten)]
    pub settings: PluginSettings,
    /// Versions that failed or were rolled back; never installed again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<String>,
}

impl State {
    pub const FILE: &'static str = "state.json";

    pub fn load(dir: &Path) -> Result<Self, UpdateError> {
        let path = dir.join(Self::FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                UpdateError::BadManifest(format!("unreadable {}: {e}", path.display()))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(UpdateError::io(path)(e)),
        }
    }

    /// Write atomically: a crash never leaves a half-written file.
    pub fn save(&self, dir: &Path) -> Result<(), UpdateError> {
        let json = serde_json::to_vec_pretty(self).expect("state serializes");
        write_atomic(&dir.join(Self::FILE), &json)
    }
}

/// Write to a temporary file in the same folder, then rename over the target.
/// Each write has its own temporary file, so two writers (say, two update
/// checks at once) never mix their bytes; the last rename wins.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), UpdateError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(UpdateError::io(dir))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{unique}.tmp", std::process::id()));
    let result = std::fs::write(&tmp, bytes)
        .map_err(UpdateError::io(&tmp))
        .and_then(|()| std::fs::rename(&tmp, path).map_err(UpdateError::io(path)));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_writes_never_mix() {
        let dir = std::env::temp_dir().join(format!("veena-write-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("state.json");
        let writers: Vec<_> = (0..8u8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let bytes = vec![b'a' + i; 64 * 1024];
                    for _ in 0..20 {
                        write_atomic(&path, &bytes).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 64 * 1024);
        assert!(bytes.iter().all(|&b| b == bytes[0]));
        // No temporary files are left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
