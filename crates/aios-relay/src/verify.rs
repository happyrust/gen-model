//! 文件哈希、消息指纹与收包端 e3d-io 校验。从存储层剥离，不持有任何 SQLite 逻辑。

use std::path::{Path, PathBuf};

use blake2::{Blake2b512, Digest};

use super::store::{RelayStore, VerifyStatus};
use super::text::truncate_detail;

/// 一段字节的 Blake2b512，小写 hex（与 CBA 压缩输出、消息 `file_hashes` 同算法同编码）。
pub fn blake2b512_hex(bytes: &[u8]) -> String {
    let mut hasher = Blake2b512::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// 整个文件的 Blake2b512，小写 hex（4 MiB 缓冲流式读）。
pub fn blake2b512_file_hex(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Blake2b512::new();
    let mut buffer = vec![0u8; 4 * 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 消息分组键：payload 字节的 Blake2b512 前 16 字节 hex（32 个字符）。
pub fn msg_id_from_bytes(payload: &[u8]) -> String {
    let mut hasher = Blake2b512::new();
    hasher.update(payload);
    hex::encode(&hasher.finalize()[..16])
}

/// 盘上这份库的 latest sesno（只读页 0 指向的最新会话页，不走会话链；打不开返回 None）。
pub fn latest_sesno_of(path: &Path) -> Option<u32> {
    e3d_io::ReadOnlyEngine::open(path)
        .ok()
        .map(|engine| engine.session().sesno)
}

/// 接收端本地副本的 Blake2b512，按 `mtime:size` 指纹经 [`RelayStore`] 缓存。文件不存在返回 `Err(NotFound)`。
pub fn cached_copy_hash_blocking_at(
    sqlite_path: &Path,
    path: &Path,
    file_name: &str,
) -> std::io::Result<String> {
    let metadata = std::fs::metadata(path)?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let fingerprint = format!("{mtime}:{}", metadata.len());
    let store = RelayStore::new(sqlite_path);
    if let Some(hash) = store.get_copy_hash_cache(file_name, &fingerprint) {
        return Ok(hash);
    }
    let hash = blake2b512_file_hex(path)?;
    let _ = store.put_copy_hash_cache(file_name, &path.to_string_lossy(), &fingerprint, &hash);
    Ok(hash)
}

#[derive(Debug, Clone)]
pub struct InboundVerdict {
    pub verify_status: VerifyStatus,
    pub verify_detail: Option<String>,
    pub sesno_seen: Option<u32>,
    pub actual_hash: Option<String>,
}

impl InboundVerdict {
    /// 文件是能打开的 E3D 库且无硬性不一致，可拿 `sesno_seen` 当水位。
    pub fn file_is_trustworthy(&self) -> bool {
        self.sesno_seen.is_some()
            && matches!(self.verify_status, VerifyStatus::Ok | VerifyStatus::Skipped)
    }
}

enum E3dProbe {
    Opened { latest_sesno: Option<u32> },
    Failed(String),
}

fn probe_e3d(path: &Path) -> E3dProbe {
    let mut engine = match e3d_io::ReadOnlyEngine::open(path) {
        Ok(engine) => engine,
        Err(error) => return E3dProbe::Failed(format!("open: {error}")),
    };
    match engine.sessions() {
        Ok(sessions) => E3dProbe::Opened {
            latest_sesno: sessions.iter().map(|session| session.session_id).max(),
        },
        Err(error) => E3dProbe::Failed(format!("sessions: {error}")),
    }
}

fn short_hash(hash: &str) -> &str { &hash[..hash.len().min(16)] }

pub fn verify_cloned_file_blocking(
    path: &Path,
    expected_hash: Option<&str>,
    declared_sesno: Option<u32>,
) -> InboundVerdict {
    let actual_hash = match blake2b512_file_hex(path) {
        Ok(hash) => Some(hash),
        Err(error) => {
            return InboundVerdict {
                verify_status: VerifyStatus::OpenFailed,
                verify_detail: Some(truncate_detail(format!("read_failed: {error} ({})", path.display()))),
                sesno_seen: None,
                actual_hash: None,
            };
        }
    };
    if let (Some(expected), Some(actual)) = (expected_hash, actual_hash.as_deref()) {
        let expected_norm = expected.trim().to_ascii_lowercase();
        if !expected_norm.is_empty() && actual != expected_norm {
            return InboundVerdict {
                verify_status: VerifyStatus::HashMismatch,
                verify_detail: Some(format!(
                    "hash_mismatch: expected={} actual={}",
                    short_hash(&expected_norm),
                    short_hash(actual)
                )),
                sesno_seen: None,
                actual_hash,
            };
        }
    }
    let hash_note = match expected_hash {
        Some(expected) if !expected.trim().is_empty() => "hash=ok",
        _ => "hash=absent",
    };

    match probe_e3d(path) {
        E3dProbe::Failed(why) => InboundVerdict {
            verify_status: VerifyStatus::OpenFailed,
            verify_detail: Some(format!("{why}; {hash_note}")),
            sesno_seen: None,
            actual_hash,
        },
        E3dProbe::Opened { latest_sesno: None } => InboundVerdict {
            verify_status: VerifyStatus::OpenFailed,
            verify_detail: Some(format!("e3d-io 会话链为空; {hash_note}")),
            sesno_seen: None,
            actual_hash,
        },
        E3dProbe::Opened {
            latest_sesno: Some(seen),
        } => match declared_sesno {
            Some(declared) if declared != seen => InboundVerdict {
                verify_status: VerifyStatus::SesnoMismatch,
                verify_detail: Some(format!("sesno_mismatch: declared={declared} seen={seen}; {hash_note}")),
                sesno_seen: Some(seen),
                actual_hash,
            },
            Some(_) => InboundVerdict {
                verify_status: VerifyStatus::Ok,
                verify_detail: (expected_hash.is_none()).then(|| hash_note.to_string()),
                sesno_seen: Some(seen),
                actual_hash,
            },
            None => InboundVerdict {
                verify_status: VerifyStatus::Skipped,
                verify_detail: Some(format!("file_sesnos 缺失（旧发送端）; {hash_note}; open=ok sesno_seen={seen}")),
                sesno_seen: Some(seen),
                actual_hash,
            },
        },
    }
}

pub async fn verify_cloned_file(
    path: PathBuf,
    expected_hash: Option<String>,
    declared_sesno: Option<u32>,
) -> InboundVerdict {
    match tokio::task::spawn_blocking(move || {
        verify_cloned_file_blocking(&path, expected_hash.as_deref(), declared_sesno)
    })
    .await
    {
        Ok(verdict) => verdict,
        Err(error) => InboundVerdict {
            verify_status: VerifyStatus::Skipped,
            verify_detail: Some(format!("verify task panicked: {error}")),
            sesno_seen: None,
            actual_hash: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blake2b512_matches_known_vectors() {
        assert_eq!(
            blake2b512_hex(b""),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            blake2b512_hex(b"abc"),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        assert_eq!(msg_id_from_bytes(b"abc"), "ba80a53f981c4d0d6a2797b69f12f6e9");
        assert_eq!(msg_id_from_bytes(b"abc").len(), 32);
    }

    #[test]
    fn file_hash_equals_bytes_hash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.bin");
        let payload: Vec<u8> = (0..(5 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file, &payload).unwrap();
        assert_eq!(blake2b512_file_hex(&file).unwrap(), blake2b512_hex(&payload));
    }

    #[test]
    fn verdict_for_non_e3d_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not_a_db_0001");
        std::fs::write(&file, b"definitely not an e3d database").unwrap();
        let good_hash = blake2b512_hex(b"definitely not an e3d database");
        let v = verify_cloned_file_blocking(&file, Some("00ff"), Some(3));
        assert_eq!(v.verify_status, VerifyStatus::HashMismatch);
        assert_eq!(v.actual_hash.as_deref(), Some(good_hash.as_str()));

        let v = verify_cloned_file_blocking(&file, Some(&good_hash.to_uppercase()), Some(3));
        assert_eq!(v.verify_status, VerifyStatus::OpenFailed);
        assert!(v.verify_detail.as_deref().unwrap().contains("hash=ok"));

        let v = verify_cloned_file_blocking(&dir.path().join("missing"), Some(&good_hash), None);
        assert_eq!(v.verify_status, VerifyStatus::OpenFailed);
        assert!(v.verify_detail.as_deref().unwrap().starts_with("read_failed"));
    }
}
