//! 新网格的组提交日志：单文件写到一半崩溃时，靠它在下次启动重放。
//!
//! 盘上布局 `{meshes_dir}/{id}.mesh` 是对外冻结的契约（plant-ui 桌面端 `meshes://` 直接 `std::fs::read`，
//! 服务端按名取文件），所以单文件照写，并且票据放行前必须已经发布：
//!
//! 1. 盘上还没有的网格，序列化后追加进 `{meshes_dir}/.journal/` 下的当前段（内存缓冲，只是 memcpy）；
//! 2. [`MeshJournal::wait_durable`] 做组提交：一次 write + fsync 覆盖到目前为止的全部追加；
//! 3. 写盘池照旧用 `ensure_mesh_file` 把单文件写好、刷盘、发布（语义不变），每份完成后报回
//!    [`MeshJournal::materialized`]，票据等到这一步才放行；一段里的全部记录都展开、缓冲也已落段时，整段删掉。
//!
//! 掉电或崩溃时，段里有、单文件还没展开的网格在下次打开同一目录时由 [`recover`] 重放。活着的进程
//! 持有当前段的独占文件锁，别的进程重放时跳过它。进程启动时 [`recover_at_startup`] 主动重放一次。
//!
//! 2026-12-12 同盘微基准（19,071 × 5 KB）：一文件一 fsync 约 5.2 s，按段组提交 0.17 s。

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use aios_core::shape::pdms_shape::PlantMesh;
use dashmap::DashMap;

/// 日志段所在的子目录名；`.` 开头，按 `.mesh` 扩展名枚举网格的读取方不会把它当网格。
pub(crate) const JOURNAL_DIR: &str = ".journal";
const SEGMENT_EXT: &str = "mpk";
const MAGIC: &[u8; 8] = b"AIOSMJ01";

pub(crate) struct MeshJournal {
    mesh_dir: PathBuf,
    /// 打开时盘上已有的 `.mesh` 名。烘焙线程靠它判“新网格”，不对目录 stat：目录上的任何请求都排在写盘池
    /// 的创建与改名后面（实测烘焙 CPU 从 8.8 s 涨到 14.5 s）。只会旧不会错得危险：被删掉的仍按“已有”
    /// 走校验，校验发现没了就同步写回。
    listed: std::collections::HashSet<Box<str>>,
    state: Mutex<State>,
    durable: Condvar,
}

#[derive(Default)]
struct State {
    segment: Option<Arc<Segment>>,
    /// 已追加、还没写进段的记录。
    buffer: Vec<u8>,
    appended: u64,
    durable: u64,
    syncing: bool,
    /// 当前段里（含缓冲）还没展开成单文件的记录数。
    pending: usize,
    /// 当前段有记录展开失败：这一段不删，留给下次启动重放。
    keep: bool,
    /// 当前段写盘失败：之后对它的等待一律失败，直到它被换掉。
    broken: Option<Arc<str>>,
    opened: u64,
}

struct Segment {
    path: PathBuf,
    file: File,
}

impl MeshJournal {
    fn new(mesh_dir: PathBuf) -> Self {
        let listed = std::fs::read_dir(&mesh_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".mesh"))
            .map(String::into_boxed_str)
            .collect();
        Self {
            mesh_dir,
            listed,
            state: Mutex::new(State::default()),
            durable: Condvar::new(),
        }
    }

    /// 打开日志时这个名字已经在盘上了。
    pub(crate) fn was_listed(&self, file_name: &str) -> bool {
        self.listed.contains(file_name)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 追加一条记录，返回它的序号。只动内存；落盘在 [`Self::wait_durable`]。
    pub(crate) fn append(&self, file_name: &str, payload: &[u8]) -> u64 {
        let mut state = self.lock();
        encode_record(&mut state.buffer, file_name, payload);
        state.appended += 1;
        state.pending += 1;
        state.appended
    }

    /// 等到序号 `seq` 及之前的记录都已写进段并 fsync。同一时刻只有一个线程在刷，其余的搭它的车。
    pub(crate) fn wait_durable(&self, seq: u64) -> anyhow::Result<()> {
        let mut state = self.lock();
        loop {
            if state.durable >= seq {
                return Ok(());
            }
            if let Some(error) = &state.broken {
                anyhow::bail!("网格日志落盘失败: {error}");
            }
            if state.syncing {
                state = self.durable.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            state.syncing = true;
            let target = state.appended;
            let bytes = std::mem::take(&mut state.buffer);
            let segment = match &state.segment {
                Some(segment) => Ok(segment.clone()),
                None => {
                    state.opened += 1;
                    let opened = state.opened;
                    drop(state);
                    let segment = self.open_segment(opened).map(Arc::new);
                    state = self.lock();
                    if let Ok(segment) = &segment {
                        state.segment = Some(segment.clone());
                    }
                    segment
                }
            };
            drop(state);
            let written = segment.and_then(|segment| {
                let _probe = crate::bench_probe::span("mesh.journal_sync");
                (&segment.file).write_all(&bytes)?;
                segment.file.sync_data()?;
                Ok(())
            });
            state = self.lock();
            state.syncing = false;
            match written {
                Ok(()) => state.durable = state.durable.max(target),
                Err(error) => {
                    state.broken = Some(Arc::from(format!("{error:#}")));
                    // 没进段的记录不会再有人去刷了；它们的单文件仍由写盘池照常写。
                    log::error!("[mesh-journal] {} 落盘失败: {error:#}", self.mesh_dir.display());
                }
            }
            self.maybe_retire(&mut state);
            self.durable.notify_all();
        }
    }

    /// 写盘池报回一条记录的单文件已经刷盘发布（`ok`），或展开失败（这一段留给重放）。
    pub(crate) fn materialized(&self, ok: bool) {
        let mut state = self.lock();
        state.pending = state.pending.saturating_sub(1);
        state.keep |= !ok;
        self.maybe_retire(&mut state);
    }

    /// 当前段里的东西都已经在单文件里了（没有待展开、没有未落段的缓冲、没人在刷）就换掉它：
    /// 全部成功则删掉；有失败或写坏了则只关掉、留在盘上等重放。
    fn maybe_retire(&self, state: &mut State) {
        if state.pending != 0 || !state.buffer.is_empty() || state.syncing {
            return;
        }
        let keep = std::mem::take(&mut state.keep) || state.broken.take().is_some();
        let Some(segment) = state.segment.take() else {
            return;
        };
        let path = segment.path.clone();
        // 段只在 `state` 与正在刷它的线程手里；刷的线程已经放手（`syncing == false`）。
        drop(segment);
        if !keep && let Err(error) = std::fs::remove_file(&path) {
            log::warn!("[mesh-journal] 删除已展开的段 {} 失败: {error}", path.display());
        }
    }

    fn open_segment(&self, opened: u64) -> anyhow::Result<Segment> {
        let dir = self.mesh_dir.join(JOURNAL_DIR);
        std::fs::create_dir_all(&dir)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = dir.join(format!("{}-{nanos}-{opened}.{SEGMENT_EXT}", std::process::id()));
        let mut file = File::options().write(true).create_new(true).open(&path)?;
        // 活着的段由本进程独占，别的进程的重放见锁就跳过。
        file.lock()?;
        file.write_all(MAGIC)?;
        Ok(Segment { path, file })
    }
}

/// 这个网格目录的日志；进程内第一次打开时先重放残留的段。
pub(crate) fn journal_for(mesh_dir: &Path) -> Arc<MeshJournal> {
    type Slot = Arc<OnceLock<Arc<MeshJournal>>>;
    static JOURNALS: OnceLock<DashMap<PathBuf, Slot>> = OnceLock::new();
    let journals = JOURNALS.get_or_init(DashMap::new);
    let slot = match journals.get(mesh_dir) {
        Some(slot) => slot.clone(),
        None => journals.entry(mesh_dir.to_path_buf()).or_default().clone(),
    };
    // 重放可能要写上万个文件：放在分片锁外做，否则同一分片上的别的目录都得陪着等。
    slot.get_or_init(|| {
        recover(mesh_dir);
        Arc::new(MeshJournal::new(mesh_dir.to_path_buf()))
    })
    .clone()
}

/// 进程启动时调用：重放上次崩溃留下的段，不等下一次生成碰到这个目录。
pub(crate) fn recover_at_startup(mesh_dir: &Path) {
    let _ = journal_for(mesh_dir);
}

/// 重放 `{mesh_dir}/.journal` 里没人持锁的段：逐条按原名补写单文件（已在且相符就是复用），
/// 全部成功后删段。读到截断或校验不符的尾巴就停在那里——那之后的记录从没被确认过。
pub(crate) fn recover(mesh_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(mesh_dir.join(JOURNAL_DIR)) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != SEGMENT_EXT) {
            continue;
        }
        match replay_segment(mesh_dir, &path) {
            Ok(Some(count)) => {
                log::info!("[mesh-journal] 重放 {}：{count} 份网格", path.display());
                if let Err(error) = std::fs::remove_file(&path) {
                    log::warn!("[mesh-journal] 删除已重放的段 {} 失败: {error}", path.display());
                }
            }
            Ok(None) => {}
            Err(error) => log::warn!("[mesh-journal] 重放 {} 没有完成，段留着: {error:#}", path.display()),
        }
    }
}

/// `Ok(None)`：段被活着的进程锁着，跳过。
fn replay_segment(mesh_dir: &Path, path: &Path) -> anyhow::Result<Option<usize>> {
    let mut file = File::options().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    // Windows 的文件锁是强制的：只能经持锁的这个句柄读。
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    let mut records = 0;
    let mut failures = Vec::new();
    let (decoded, stop) = decode_records(&bytes);
    if let Some(error) = corrupted_in_middle(&bytes[stop..]) {
        drop(file);
        log::warn!("[mesh-journal] {} 在偏移 {stop} 处损坏，不是截断的尾巴: {error}", path.display());
        anyhow::bail!("段在偏移 {stop} 处损坏: {error}");
    }
    for (name, payload) in decoded {
        records += 1;
        let target = mesh_dir.join(name);
        let outcome = std::panic::catch_unwind(|| PlantMesh::des_from_bytes(payload))
            .map_err(|_| anyhow::anyhow!("解码 panic"))
            .and_then(|decoded| decoded.map_err(|error| anyhow::anyhow!("{error}")))
            .and_then(|mesh| crate::model::mesh_store::ensure_mesh_file(&target, &mesh));
        if let Err(error) = outcome {
            failures.push(format!("{name}: {error:#}"));
        }
    }
    drop(file);
    if failures.is_empty() {
        Ok(Some(records))
    } else {
        anyhow::bail!("{} 份失败：{}", failures.len(), failures.join("；"))
    }
}

/// 记录：`u16` 名长、名、`u32` 载荷长、载荷、`u64` FNV-1a（名 + 载荷）。
fn encode_record(buffer: &mut Vec<u8>, file_name: &str, payload: &[u8]) {
    let name = file_name.as_bytes();
    buffer.extend_from_slice(&(name.len() as u16).to_le_bytes());
    buffer.extend_from_slice(name);
    buffer.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buffer.extend_from_slice(payload);
    buffer.extend_from_slice(&fnv1a(name, payload).to_le_bytes());
}

/// 按序解出完整、校验相符、名字合法的记录；第一条不合格的就是被截断的尾巴，到此为止。
/// 同时返回停下的字节偏移。
fn decode_records(bytes: &[u8]) -> (Vec<(&str, &[u8])>, usize) {
    let mut records = Vec::new();
    let Some(mut rest) = bytes.strip_prefix(MAGIC.as_slice()) else {
        return (records, bytes.len());
    };
    loop {
        let Some((name_len, tail)) = take_le::<2>(rest) else { break };
        let name_len = u16::from_le_bytes(name_len) as usize;
        let Some((name, tail)) = tail.split_at_checked(name_len) else { break };
        let Some((payload_len, tail)) = take_le::<4>(tail) else { break };
        let payload_len = u32::from_le_bytes(payload_len) as usize;
        let Some((payload, tail)) = tail.split_at_checked(payload_len) else { break };
        let Some((check, tail)) = take_le::<8>(tail) else { break };
        if u64::from_le_bytes(check) != fnv1a(name, payload) {
            break;
        }
        let Ok(name) = std::str::from_utf8(name) else { break };
        let valid = name
            .strip_suffix(".mesh")
            .is_some_and(crate::model::mesh_store::is_valid_mesh_key);
        if !valid {
            break;
        }
        records.push((name, payload));
        rest = tail;
    }
    let stop = bytes.len() - rest.len();
    (records, stop)
}

/// 解码停下之后剩下的字节：够装下记录头声明的整条记录，就不是写一半被截断，而是中间坏了。
fn corrupted_in_middle(rest: &[u8]) -> Option<String> {
    let (name_len, tail) = take_le::<2>(rest)?;
    let name_len = u16::from_le_bytes(name_len) as usize;
    let (_, tail) = tail.split_at_checked(name_len)?;
    let (payload_len, _) = take_le::<4>(tail)?;
    let full = 2 + name_len + 4 + u32::from_le_bytes(payload_len) as usize + 8;
    (rest.len() >= full).then(|| format!("剩余 {} 字节，记录声明 {full} 字节", rest.len()))
}

fn take_le<const N: usize>(bytes: &[u8]) -> Option<([u8; N], &[u8])> {
    let (head, tail) = bytes.split_first_chunk::<N>()?;
    Some((*head, tail))
}

fn fnv1a(name: &[u8], payload: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.iter().chain(payload) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 摆一份“崩溃进程留下的”段：没人持锁，末尾可以带一截被截断的记录。
#[cfg(test)]
pub(crate) fn write_abandoned_segment(mesh_dir: &Path, records: &[(&str, &[u8])], torn_tail: bool) -> PathBuf {
    let dir = mesh_dir.join(JOURNAL_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = MAGIC.to_vec();
    for (name, payload) in records {
        encode_record(&mut bytes, name, payload);
    }
    if torn_tail {
        let mut torn = Vec::new();
        encode_record(&mut torn, "torn.mesh", b"never confirmed");
        bytes.extend_from_slice(&torn[..torn.len() / 2]);
    }
    let path = dir.join(format!("0-0-0.{SEGMENT_EXT}"));
    std::fs::write(&path, bytes).unwrap();
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_torn_tail_stops_decoding_at_the_last_whole_record() {
        let mut bytes = MAGIC.to_vec();
        encode_record(&mut bytes, "1.mesh", b"first");
        encode_record(&mut bytes, "2.mesh", b"second");
        let (whole, end) = decode_records(&bytes);
        assert_eq!(end, bytes.len());
        assert_eq!(whole, vec![("1.mesh", b"first".as_slice()), ("2.mesh", b"second".as_slice())]);
        for cut in MAGIC.len()..bytes.len() {
            let (torn, stop) = decode_records(&bytes[..cut]);
            assert!(torn.len() < 2, "cut={cut}");
            assert!(corrupted_in_middle(&bytes[stop..cut]).is_none(), "cut={cut}");
            assert!(torn.iter().all(|record| whole.contains(record)), "cut={cut}");
        }
    }

    #[test]
    fn a_record_naming_a_path_outside_the_mesh_dir_is_not_replayed() {
        let mut bytes = MAGIC.to_vec();
        encode_record(&mut bytes, "../evil.mesh", b"x");
        assert!(decode_records(&bytes).0.is_empty());
    }

    #[test]
    fn a_flipped_byte_ends_the_journal_there() {
        let mut bytes = MAGIC.to_vec();
        encode_record(&mut bytes, "1.mesh", b"first");
        let keep = bytes.len();
        encode_record(&mut bytes, "2.mesh", b"second");
        let mut length_flipped = bytes.clone();
        length_flipped[keep + 10] ^= 0xff;
        let (records, stop) = decode_records(&length_flipped);
        assert_eq!(records, vec![("1.mesh", b"first".as_slice())]);
        // 长度字段本身坏了时，声明的长度超出剩余字节，与截断无从区分，只能按截断处理。
        assert!(corrupted_in_middle(&length_flipped[stop..]).is_none());
        bytes[keep + 14] ^= 0xff;
        let (records, stop) = decode_records(&bytes);
        assert_eq!(records, vec![("1.mesh", b"first".as_slice())]);
        assert!(corrupted_in_middle(&bytes[stop..]).is_some());
    }

    #[test]
    fn a_segment_corrupted_in_the_middle_is_kept_for_inspection() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_abandoned_segment(dir.path(), &[], false);
        let mut bytes = std::fs::read(&path).unwrap();
        encode_record(&mut bytes, "1.mesh", b"first");
        let at = bytes.len() - 3;
        bytes[at] ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();
        recover(dir.path());
        assert!(path.exists());
        assert!(!dir.path().join("1.mesh").exists());
    }
}
