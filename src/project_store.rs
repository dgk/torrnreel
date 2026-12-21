use crate::model::{AppSettings, TorrentEntry, TorrentState};
use serde::{Serialize, de::DeserializeOwned};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use thiserror::Error;
use uuid::Uuid;

const INVALID_HASH_SENTINEL: &str = "__invalid_info_hash__";

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("could not determine application data directory")]
    MissingProjectDirs,
    #[error("invalid info hash: {0:?}")]
    InvalidInfoHash(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct ProjectStore {
    root: PathBuf,
    io_lock: Arc<Mutex<()>>,
}

impl ProjectStore {
    pub fn new() -> Result<Self, StoreError> {
        let dirs = directories::ProjectDirs::from("com", "torrnreel", "TorrNReel")
            .ok_or(StoreError::MissingProjectDirs)?;
        Self::with_root(dirs.data_local_dir().to_path_buf())
    }

    pub fn with_root(root: PathBuf) -> Result<Self, StoreError> {
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            io_lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn settings(&self) -> Result<AppSettings, StoreError> {
        let _guard = self.lock_io();
        self.settings_unlocked()
    }

    pub fn update_settings(&self, settings: &AppSettings) -> Result<(), StoreError> {
        let _guard = self.lock_io();
        write_json_atomic(&self.settings_path(), settings)
    }

    pub fn torrents_root(&self) -> PathBuf {
        let _guard = self.lock_io();
        self.torrents_root_unlocked()
    }

    pub fn torrent_dir(&self, info_hash: &str) -> PathBuf {
        let _guard = self.lock_io();
        let dir_name = normalize_and_validate_hash(info_hash)
            .unwrap_or_else(|_| INVALID_HASH_SENTINEL.to_string());
        self.torrents_root_unlocked().join(dir_name)
    }

    pub fn torrent_data_dir(&self, info_hash: &str) -> PathBuf {
        self.torrent_dir(info_hash).join("data")
    }

    pub fn segments_dir(&self, info_hash: &str) -> PathBuf {
        self.torrent_dir(info_hash).join("segments")
    }

    pub fn clips_dir(&self) -> PathBuf {
        let _guard = self.lock_io();
        self.settings_unlocked()
            .ok()
            .and_then(|s| s.export_dir_override)
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| self.root.join("clips"))
    }

    pub fn clipboard_cache_dir(&self) -> PathBuf {
        self.root.join("clipboard_cache")
    }

    pub fn clipboard_clip_path(&self, clip_id: &str) -> PathBuf {
        let sanitized: String = clip_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stem = if sanitized.is_empty() {
            "clip"
        } else {
            sanitized.as_str()
        };
        self.clipboard_cache_dir().join(format!("{stem}.mp4"))
    }

    pub fn remove_clipboard_clip(&self, clip_id: &str) {
        let path = self.clipboard_clip_path(clip_id);
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), "failed removing clipboard clip: {err}");
        }
    }

    pub fn load_library(&self) -> Result<Vec<TorrentEntry>, StoreError> {
        let _guard = self.lock_io();
        self.load_library_unlocked()
    }

    pub fn upsert_torrent_entry(&self, mut entry: TorrentEntry) -> Result<(), StoreError> {
        entry.info_hash = normalize_and_validate_hash(&entry.info_hash)?;
        let _guard = self.lock_io();
        let mut entries = self.load_library_unlocked()?;
        if let Some(existing) = entries
            .iter_mut()
            .find(|e| e.info_hash.eq_ignore_ascii_case(&entry.info_hash))
        {
            *existing = entry;
        } else {
            entries.push(entry);
        }
        write_json_atomic(&self.library_path(), &entries)
    }

    pub fn find_torrent_by_hash(
        &self,
        info_hash: &str,
    ) -> Result<Option<TorrentEntry>, StoreError> {
        let normalized = normalize_and_validate_hash(info_hash)?;
        let _guard = self.lock_io();
        let entries = self.load_library_unlocked()?;
        Ok(entries
            .into_iter()
            .find(|e| e.info_hash.eq_ignore_ascii_case(&normalized)))
    }

    pub fn remove_torrent(&self, info_hash: &str, delete_cache: bool) -> Result<(), StoreError> {
        let normalized = normalize_and_validate_hash(info_hash)?;
        let _guard = self.lock_io();
        let mut entries = self.load_library_unlocked()?;
        entries.retain(|e| !e.info_hash.eq_ignore_ascii_case(&normalized));
        write_json_atomic(&self.library_path(), &entries)?;

        if delete_cache {
            let state_path = self.torrent_state_path_unlocked(&normalized);
            if let Ok(bytes) = fs::read(&state_path)
                && let Ok(state) = serde_json::from_slice::<TorrentState>(&bytes)
            {
                for video in &state.videos {
                    for clip in &video.clips {
                        self.remove_clipboard_clip(&clip.id);
                    }
                }
            }
            let dir = self.torrent_dir_unlocked(&normalized);
            if dir.exists() {
                remove_dir_all_with_retry(&dir)?;
            }
        }
        Ok(())
    }

    pub fn copy_torrent_file(&self, info_hash: &str, src: &Path) -> Result<PathBuf, StoreError> {
        let normalized = normalize_and_validate_hash(info_hash)?;
        let _guard = self.lock_io();
        let dir = self.torrent_dir_unlocked(&normalized);
        fs::create_dir_all(&dir)?;
        let dst = dir.join("source.torrent");
        fs::copy(src, &dst)?;
        Ok(dst)
    }

    pub fn save_torrent_bytes(&self, info_hash: &str, bytes: &[u8]) -> Result<PathBuf, StoreError> {
        let normalized = normalize_and_validate_hash(info_hash)?;
        let _guard = self.lock_io();
        let dst = self.torrent_dir_unlocked(&normalized).join("source.torrent");
        write_bytes_atomic(&dst, bytes)?;
        Ok(dst)
    }

    pub fn load_torrent_state(&self, info_hash: &str) -> Result<TorrentState, StoreError> {
        let normalized = normalize_and_validate_hash(info_hash)?;
        let _guard = self.lock_io();
        let path = self.torrent_state_path_unlocked(&normalized);
        match fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(TorrentState {
                info_hash: normalized,
                videos: Vec::new(),
            }),
            Err(err) => Err(err.into()),
        }
    }

    pub fn save_torrent_state(&self, state: &TorrentState) -> Result<(), StoreError> {
        let mut normalized = state.clone();
        normalized.info_hash = normalize_and_validate_hash(&state.info_hash)?;
        let _guard = self.lock_io();
        let path = self.torrent_state_path_unlocked(&normalized.info_hash);
        write_json_atomic(&path, &normalized)
    }

    pub fn cleanup_orphaned_tmp_segments(&self, info_hash: &str) -> Result<usize, StoreError> {
        let normalized = normalize_and_validate_hash(info_hash)?;
        let _guard = self.lock_io();
        let seg_dir = self.torrent_dir_unlocked(&normalized).join("segments");
        cleanup_tmp_files_in_dir(&seg_dir, ".tmp.mkv")
    }

    pub fn cleanup_orphaned_tmp_clipboard_clips(&self) -> Result<usize, StoreError> {
        let _guard = self.lock_io();
        cleanup_tmp_files_in_dir(&self.clipboard_cache_dir(), ".tmp.mp4")
    }

    pub fn compute_torrent_cache_bytes(&self, info_hash: &str) -> u64 {
        let Ok(normalized) = normalize_and_validate_hash(info_hash) else {
            return 0;
        };
        let dir = {
            let _guard = self.lock_io();
            self.torrent_dir_unlocked(&normalized)
        };
        dir_size_bytes(&dir)
    }

    fn lock_io(&self) -> MutexGuard<'_, ()> {
        self.io_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn settings_unlocked(&self) -> Result<AppSettings, StoreError> {
        read_json_or_default(&self.settings_path())
    }

    fn load_library_unlocked(&self) -> Result<Vec<TorrentEntry>, StoreError> {
        read_json_or_default(&self.library_path())
    }

    fn torrents_root_unlocked(&self) -> PathBuf {
        self.settings_unlocked()
            .ok()
            .and_then(|s| s.cache_dir_override)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join("torrents"))
            .unwrap_or_else(|| self.root.join("torrents"))
    }

    fn torrent_dir_unlocked(&self, normalized_hash: &str) -> PathBuf {
        self.torrents_root_unlocked().join(normalized_hash)
    }

    fn torrent_state_path_unlocked(&self, normalized_hash: &str) -> PathBuf {
        self.torrent_dir_unlocked(normalized_hash).join("state.json")
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    fn library_path(&self) -> PathBuf {
        self.root.join("library.json")
    }
}

fn cleanup_tmp_files_in_dir(dir: &Path, suffix: &str) -> Result<usize, StoreError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };

    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(name) = entry.file_name().to_str()
            && name.ends_with(suffix)
        {
            fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn normalize_and_validate_hash(info_hash: &str) -> Result<String, StoreError> {
    let trimmed = info_hash.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(StoreError::InvalidInfoHash(info_hash.to_string()));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(err.into()),
    }
}

fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, val: &T) -> Result<(), StoreError> {
    let json = serde_json::to_vec_pretty(val)?;
    write_bytes_atomic(path, &json)
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data.bin");
    let tmp_path = path.with_file_name(format!("{file_name}.{}.tmp", Uuid::new_v4()));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn remove_dir_all_with_retry(dir: &Path) -> Result<(), std::io::Error> {
    let mut last_err = None;
    for attempt in 0..20 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(());
            }
            Err(err)
                if (err.raw_os_error() == Some(32) || err.kind() == ErrorKind::PermissionDenied)
                    && attempt < 19 =>
            {
                last_err = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.expect("retry loop captured error"))
}

fn dir_size_bytes(path: &Path) -> u64 {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        } else if ft.is_dir() {
            total = total.saturating_add(dir_size_bytes(&entry.path()));
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TorrentSource, VideoFileState};
    use chrono::Utc;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn deduplicates_torrent_by_info_hash_and_persists_atomically() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let now = Utc::now();

        let entry1 = TorrentEntry {
            info_hash: "abc123".into(),
            name: "First Name".into(),
            source: TorrentSource::Magnet {
                uri: "magnet:?xt=urn:btih:abc123".into(),
            },
            added_at: now,
            last_opened_at: now,
            video_count: 1,
            clip_count: 0,
        };
        store.upsert_torrent_entry(entry1).unwrap();

        let entry2 = TorrentEntry {
            info_hash: "ABC123".into(),
            name: "Updated Name".into(),
            source: TorrentSource::Magnet {
                uri: "magnet:?xt=urn:btih:abc123".into(),
            },
            added_at: now,
            last_opened_at: now,
            video_count: 2,
            clip_count: 1,
        };
        store.upsert_torrent_entry(entry2).unwrap();

        let lib = store.load_library().unwrap();
        assert_eq!(lib.len(), 1);
        assert_eq!(lib[0].info_hash, "abc123");
        assert_eq!(lib[0].video_count, 2);
        assert!(store.find_torrent_by_hash("ABC123").unwrap().is_some());
    }

    #[test]
    fn copies_source_torrent_and_cleans_orphaned_tmp_segments() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();

        let src_torrent = dir.path().join("movie.torrent");
        std::fs::write(&src_torrent, b"d4:infod4:name5:movieee").unwrap();
        let copied = store.copy_torrent_file("deadbeef", &src_torrent).unwrap();
        assert!(copied.exists());
        assert_eq!(std::fs::read(&copied).unwrap(), b"d4:infod4:name5:movieee");

        let seg_dir = store.segments_dir("deadbeef");
        std::fs::create_dir_all(&seg_dir).unwrap();
        let tmp_seg = seg_dir.join("file_0_100_200.tmp.mkv");
        let ready_seg = seg_dir.join("file_0_0_100.mkv");
        std::fs::write(&tmp_seg, b"partial").unwrap();
        std::fs::write(&ready_seg, b"complete").unwrap();

        let removed = store.cleanup_orphaned_tmp_segments("deadbeef").unwrap();
        assert_eq!(removed, 1);
        assert!(!tmp_seg.exists());
        assert!(ready_seg.exists());
    }

    #[test]
    fn saves_and_loads_torrent_state_and_removes_cache() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let state = TorrentState {
            info_hash: "feedface".into(),
            videos: vec![VideoFileState {
                file_id: 0,
                relative_path: PathBuf::from("movie.mkv"),
                size_bytes: 1024,
                probe: None,
                selected_subtitle_file_id: Some(1),
                selected_embedded_subtitle_index: None,
                is_fully_downloaded: false,
                segments: vec![],
                clips: vec![],
            }],
        };
        store.save_torrent_state(&state).unwrap();
        let loaded = store.load_torrent_state("feedface").unwrap();
        assert_eq!(loaded, state);

        let bytes = store.compute_torrent_cache_bytes("feedface");
        assert!(bytes > 0);
        store.remove_torrent("feedface", true).unwrap();
        assert!(!store.torrent_dir("feedface").exists());
    }

    #[test]
    fn persists_settings_and_respects_directory_overrides() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();

        assert_eq!(store.settings().unwrap(), AppSettings::default());
        assert_eq!(store.clips_dir(), dir.path().join("clips"));
        assert_eq!(store.torrents_root(), dir.path().join("torrents"));

        let custom_cache = dir.path().join("custom_cache");
        let custom_exports = dir.path().join("custom_exports");
        let updated = AppSettings {
            cache_dir_override: Some(custom_cache.clone()),
            export_dir_override: Some(custom_exports.clone()),
            initial_chunk_before_ms: 10_000,
            initial_chunk_after_ms: 45_000,
            expand_delta_ms: 20_000,
            show_subtitles_in_player: true,
            ..AppSettings::default()
        };
        store.update_settings(&updated).unwrap();

        assert_eq!(store.settings().unwrap(), updated);
        assert_eq!(store.clips_dir(), custom_exports);
        assert_eq!(store.torrents_root(), custom_cache.join("torrents"));
        assert_eq!(
            store.torrent_data_dir("ABCD"),
            custom_cache.join("torrents").join("abcd").join("data")
        );
    }

    #[test]
    fn remove_torrent_can_preserve_cache_and_missing_state_returns_default() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let now = Utc::now();

        let state = store.load_torrent_state("CAFEBABE").unwrap();
        assert_eq!(state.info_hash, "cafebabe");
        assert!(state.videos.is_empty());
        assert_eq!(store.cleanup_orphaned_tmp_segments("cafebabe").unwrap(), 0);

        store
            .upsert_torrent_entry(TorrentEntry {
                info_hash: "CAFEBABE".into(),
                name: "Test".into(),
                source: TorrentSource::Magnet {
                    uri: "magnet:?xt=urn:btih:cafebabe".into(),
                },
                added_at: now,
                last_opened_at: now,
                video_count: 0,
                clip_count: 0,
            })
            .unwrap();
        store.save_torrent_state(&state).unwrap();

        store.remove_torrent("cafebabe", false).unwrap();
        assert!(store.find_torrent_by_hash("cafebabe").unwrap().is_none());
        assert!(store.torrent_dir("cafebabe").exists());
    }

    #[test]
    fn rejects_invalid_info_hashes_and_prevents_path_escape() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let now = Utc::now();

        let src_torrent = dir.path().join("dummy.torrent");
        std::fs::write(&src_torrent, b"dummy").unwrap();

        let torrents_root = store.torrents_root();
        let invalid_hashes = ["", "   ", "..", ".", "a/b", "a\\b", "urn:btih:abc", "abc.def", "abc def"];

        for bad in invalid_hashes {
            let entry = TorrentEntry {
                info_hash: bad.into(),
                name: "Bad".into(),
                source: TorrentSource::Magnet {
                    uri: "magnet:?xt=urn:btih:bad".into(),
                },
                added_at: now,
                last_opened_at: now,
                video_count: 0,
                clip_count: 0,
            };
            assert!(
                matches!(store.upsert_torrent_entry(entry), Err(StoreError::InvalidInfoHash(_))),
                "upsert should reject {bad:?}"
            );
            assert!(
                matches!(store.find_torrent_by_hash(bad), Err(StoreError::InvalidInfoHash(_))),
                "find should reject {bad:?}"
            );
            assert!(
                matches!(store.remove_torrent(bad, true), Err(StoreError::InvalidInfoHash(_))),
                "remove should reject {bad:?}"
            );
            assert!(
                matches!(store.copy_torrent_file(bad, &src_torrent), Err(StoreError::InvalidInfoHash(_))),
                "copy should reject {bad:?}"
            );
            assert!(
                matches!(store.load_torrent_state(bad), Err(StoreError::InvalidInfoHash(_))),
                "load_state should reject {bad:?}"
            );
            let bad_state = TorrentState {
                info_hash: bad.into(),
                videos: vec![],
            };
            assert!(
                matches!(store.save_torrent_state(&bad_state), Err(StoreError::InvalidInfoHash(_))),
                "save_state should reject {bad:?}"
            );
            assert!(
                matches!(store.cleanup_orphaned_tmp_segments(bad), Err(StoreError::InvalidInfoHash(_))),
                "cleanup should reject {bad:?}"
            );

            let t_dir = store.torrent_dir(bad);
            assert_ne!(t_dir, torrents_root);
            assert!(t_dir.starts_with(&torrents_root));
            assert!(store.torrent_data_dir(bad).starts_with(&torrents_root));
            assert!(store.segments_dir(bad).starts_with(&torrents_root));
            assert_eq!(store.compute_torrent_cache_bytes(bad), 0);
        }
    }

    #[test]
    fn concurrent_upserts_and_state_saves_do_not_lose_updates_or_collide() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let now = Utc::now();

        std::thread::scope(|scope| {
            for i in 0..8usize {
                let cloned = store.clone();
                scope.spawn(move || {
                    for j in 0..5usize {
                        let hash = format!("hash{i:02}{j:02}");
                        cloned
                            .upsert_torrent_entry(TorrentEntry {
                                info_hash: hash.clone(),
                                name: format!("Item {i}-{j}"),
                                source: TorrentSource::Magnet {
                                    uri: format!("magnet:?xt=urn:btih:{hash}"),
                                },
                                added_at: now,
                                last_opened_at: now,
                                video_count: j,
                                clip_count: i,
                            })
                            .unwrap();

                        cloned
                            .save_torrent_state(&TorrentState {
                                info_hash: hash,
                                videos: vec![],
                            })
                            .unwrap();
                    }
                });
            }
        });

        let lib = store.load_library().unwrap();
        assert_eq!(lib.len(), 40);

        for entry in std::fs::read_dir(store.root()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".tmp"), "leftover temp file: {name}");
        }
    }

    #[test]
    fn clipboard_cache_paths_and_tmp_cleanup_preserve_ready_clips() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::with_root(tmp.path().to_path_buf()).unwrap();
        let cache_dir = store.clipboard_cache_dir();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let ready = store.clipboard_clip_path("clip-1");
        let orphan_tmp = cache_dir.join("clip-2.tmp.mp4");
        std::fs::write(&ready, b"mp4").unwrap();
        std::fs::write(&orphan_tmp, b"partial").unwrap();

        let removed = store.cleanup_orphaned_tmp_clipboard_clips().unwrap();
        assert_eq!(removed, 1);
        assert!(ready.exists());
        assert!(!orphan_tmp.exists());

        store.remove_clipboard_clip("clip-1");
        assert!(!ready.exists());
    }

    #[test]
    fn remove_torrent_with_delete_cache_cleans_clipboard_cache_clips() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();

        let state = TorrentState {
            info_hash: "deadbeef".to_string(),
            videos: vec![VideoFileState {
                file_id: 0,
                relative_path: PathBuf::from("movie.mkv"),
                size_bytes: 2048,
                probe: None,
                selected_subtitle_file_id: None,
                selected_embedded_subtitle_index: None,
                is_fully_downloaded: false,
                segments: vec![],
                clips: vec![
                    crate::model::ClipRecord {
                        id: "clip-dead-1".to_string(),
                        title: "One".to_string(),
                        start_ms: 0,
                        end_ms: 1_000,
                        audio_stream_index: 0,
                        exported_mp4_path: None,
                        export_outdated: false,
                        copied_to_clipboard: true,
                        updated_at: Utc::now(),
                    },
                    crate::model::ClipRecord {
                        id: "clip-dead-2".to_string(),
                        title: "Two".to_string(),
                        start_ms: 2_000,
                        end_ms: 3_000,
                        audio_stream_index: 0,
                        exported_mp4_path: None,
                        export_outdated: false,
                        copied_to_clipboard: true,
                        updated_at: Utc::now(),
                    },
                ],
            }],
        };
        store.save_torrent_state(&state).unwrap();

        fs::create_dir_all(store.clipboard_cache_dir()).unwrap();
        let c1 = store.clipboard_clip_path("clip-dead-1");
        let c2 = store.clipboard_clip_path("clip-dead-2");
        let unrelated = store.clipboard_clip_path("clip-other-torrent");
        fs::write(&c1, b"mp4-1").unwrap();
        fs::write(&c2, b"mp4-2").unwrap();
        fs::write(&unrelated, b"mp4-other").unwrap();

        // Removing with delete_cache=false preserves clipboard cache files.
        store.remove_torrent("deadbeef", false).unwrap();
        assert!(c1.is_file());
        assert!(c2.is_file());

        // Removing with delete_cache=true cleans that torrent's clipboard cache files only.
        store.remove_torrent("deadbeef", true).unwrap();
        assert!(!c1.exists());
        assert!(!c2.exists());
        assert!(unrelated.is_file());
    }
}
