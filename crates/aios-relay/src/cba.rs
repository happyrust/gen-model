//! CBA 增量归档：发布端把源 db 文件按内容定义分块（BuzHash）+ brotli 压成 `.cba`；接收端以本地旧版本为
//! 种子，只按 HTTP range 拉缺的块（dpcsync）。
//!
//! 归档参数（滚动窗口 8、块哈希 64 字节、brotli 6、头里的 `application_version`）与 `pdms_io::sync` 写出的
//! 归档逐字节相同——plant-model-gen 完整站点仍用 `pdms_io::sync` 收发，混跑时互相下载、互当种子都要成立。
//! [`tests::archive_digest_is_stable`] 守着这一点。

use std::collections::HashMap;
use std::io::{SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use blake2::{Blake2b512, Digest};
use dpcsync::archive_reader::{ArchiveReader, HttpReader, IoReader};
use dpcsync::{
    Archive, ChunkIndex, CloneOutput, Compression, HashSum, VerifiedChunk,
    chunk_dictionary as dict, chunker,
};
use futures_util::{StreamExt, future};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::task::spawn_blocking;
use url::Url;

/// 归档头的 `application_version`：必须与 `pdms_io::sync` 写的值一致，归档才逐字节相同。
const APPLICATION_VERSION: &str = "0.1.0";
/// 块哈希长度（字节）。
const HASH_LENGTH: usize = 64;
/// BuzHash 滚动窗口（字节）。
const ROLLING_WINDOW: usize = 8;
const BROTLI_LEVEL: u32 = 6;

/// 同时在飞的块数：单核 1，否则逻辑核数 × 2。
fn chunk_buffers() -> usize {
    match std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
    {
        0 | 1 => 1,
        n => n * 2,
    }
}

fn filter_config() -> chunker::FilterConfig {
    let mut filter = chunker::FilterConfig::default();
    filter.window_size = ROLLING_WINDOW;
    filter
}

/// 日志里的大小：`1.4 KiB (1457 bytes)`。仿真脚本按括号里的字节数解析 clone 统计行，格式不要改。
pub fn human_size(size: u64) -> String {
    if size > 1024 * 1024 {
        format!("{:.1} MiB ({} bytes)", size as f64 / 1048576.0, size)
    } else if size > 1024 {
        format!("{:.1} KiB ({} bytes)", size as f64 / 1024.0, size)
    } else {
        format!("{size} bytes")
    }
}

// ---------------------------------------------------------------------------
// 压缩
// ---------------------------------------------------------------------------

/// 把一个文件压成 `.cba`。
#[derive(Debug, Clone)]
pub struct CompressOptions {
    pub input: PathBuf,
    pub output: PathBuf,
    /// 压缩后的块先写到这里，最后接在归档头后面。
    pub temp_file: PathBuf,
}

impl CompressOptions {
    /// 临时文件放 `temp_dir/<输出文件名去掉最后一个扩展名>.tmp`。
    pub fn new(
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        temp_dir: impl AsRef<Path>,
    ) -> Self {
        let output = output.as_ref().to_path_buf();
        let stem = output
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".to_string());
        Self {
            input: input.as_ref().to_path_buf(),
            temp_file: temp_dir.as_ref().join(format!("{stem}.tmp")),
            output,
        }
    }
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 压缩；返回源文件的 Blake2b512（台账与消息里的 `file_hashes` 就是它）。
///
/// 放在独立任务里跑：分块流里的 panic 变成这里的错误，不会带倒调用方（中继轮询）。
/// 外部任务被取消时，Drop 自动 abort 子任务，不遗留孤儿任务。
pub async fn execute_compress(opts: CompressOptions) -> Result<HashSum> {
    let mut handle = AbortOnDrop(tokio::spawn(compress(opts)));
    (&mut handle.0)
        .await
        .map_err(|error| anyhow!("压缩任务异常退出: {error}"))?
}

async fn compress(opts: CompressOptions) -> Result<HashSum> {
    let started = Instant::now();
    let filter = filter_config();
    let chunker_params = dict::ChunkerParameters {
        chunk_filter_bits: filter.filter_bits.bits(),
        min_chunk_size: filter.min_chunk_size as u32,
        max_chunk_size: filter.max_chunk_size as u32,
        rolling_hash_window_size: filter.window_size as u32,
        chunk_hash_length: HASH_LENGTH as u32,
        chunking_algorithm: dict::chunker_parameters::ChunkingAlgorithm::Buzhash as i32,
    };
    let chunker_config = chunker::Config::BuzHash(filter);
    let compression = Some(
        Compression::brotli(BROTLI_LEVEL)
            .map_err(|error| anyhow!("brotli 压缩级别 {BROTLI_LEVEL}: {error}"))?,
    );

    let mut output_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&opts.output)
        .with_context(|| format!("打开归档 {} 失败", opts.output.display()))?;
    let input = File::open(&opts.input)
        .await
        .with_context(|| format!("打开源文件 {} 失败", opts.input.display()))?;
    let (source_hash, chunk_descriptors, source_size, chunk_order) = chunk_input(
        input,
        &chunker_config,
        compression,
        &opts.temp_file,
        HASH_LENGTH,
        chunk_buffers(),
    )
    .await?;

    let header = dict::ChunkDictionary {
        rebuild_order: chunk_order.iter().map(|&index| index as u32).collect(),
        application_version: APPLICATION_VERSION.to_string(),
        chunk_descriptors,
        source_checksum: source_hash.clone(),
        chunk_compression: Some(compression.into()),
        source_total_size: source_size,
        chunker_params: Some(chunker_params),
    };
    let header_buf = dpcsync::header::build(&header, None)?;
    output_file
        .write_all(&header_buf)
        .with_context(|| format!("写归档头 {} 失败", opts.output.display()))?;
    {
        let mut temp_file = std::fs::File::open(&opts.temp_file)
            .with_context(|| format!("打开临时文件 {} 失败", opts.temp_file.display()))?;
        std::io::copy(&mut temp_file, &mut output_file).with_context(|| {
            format!(
                "把 {} 接到归档 {} 后面失败",
                opts.temp_file.display(),
                opts.output.display()
            )
        })?;
    }
    drop(output_file);
    let _ = std::fs::remove_file(&opts.temp_file);
    log::info!(
        "Archive created {} in {:.3}s",
        opts.input.display(),
        started.elapsed().as_secs_f32()
    );
    Ok(HashSum::from(source_hash))
}

/// 分块 → 每块哈希 → 去重 → 压缩唯一块写进临时文件；返回 `(源文件 Blake2b512, 块描述, 源大小, 重建顺序)`。
async fn chunk_input<T>(
    mut input: T,
    chunker_config: &chunker::Config,
    compression: Option<Compression>,
    temp_file_path: &Path,
    hash_length: usize,
    num_chunk_buffers: usize,
) -> Result<(Vec<u8>, Vec<dict::ChunkDescriptor>, u64, Vec<usize>)>
where
    T: AsyncRead + Unpin + Send,
{
    let mut source_hasher = Blake2b512::new();
    let mut unique_chunks = HashMap::new();
    let mut source_size: u64 = 0;
    let mut chunk_order = Vec::new();
    let mut archive_offset: u64 = 0;
    let mut unique_chunk_index: usize = 0;
    let mut archive_chunks = Vec::new();

    let mut temp_file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(temp_file_path)
        .await
        .with_context(|| format!("打开临时文件 {} 失败", temp_file_path.display()))?;
    {
        let chunker = chunker_config.new_chunker(&mut input);
        let mut chunk_stream = chunker
            .map(|result| {
                let (offset, chunk) = result.expect("error while chunking");
                source_hasher.update(chunk.data());
                source_size += chunk.len() as u64;
                spawn_blocking(move || (offset, chunk.verify()))
            })
            .buffered(num_chunk_buffers)
            .filter_map(|result| {
                let (offset, verified) = result.expect("error while hashing chunk");
                let (unique, chunk_index) = match unique_chunks.get(verified.hash()) {
                    Some(&index) => (false, index),
                    None => {
                        let chunk_index = unique_chunk_index;
                        unique_chunks.insert(verified.hash().clone(), chunk_index);
                        unique_chunk_index += 1;
                        (true, chunk_index)
                    }
                };
                chunk_order.push(chunk_index);
                future::ready(if unique {
                    Some((chunk_index, offset, verified))
                } else {
                    None
                })
            })
            .map(|(chunk_index, offset, verified)| {
                spawn_blocking(move || {
                    let compressed = verified
                        .chunk()
                        .clone()
                        .compress(compression)
                        .expect("compress chunk");
                    (chunk_index, offset, verified, compressed)
                })
            })
            .buffered(num_chunk_buffers);

        while let Some(result) = chunk_stream.next().await {
            let (_, _, verified, compressed) = result.context("压缩块失败")?;
            let chunk_len = verified.len();
            let use_uncompressed = compressed.len() >= chunk_len;
            let (mut hash, chunk) = verified.into_parts();
            let use_data = if use_uncompressed {
                chunk.data()
            } else {
                compressed.data()
            };
            hash.truncate(hash_length);
            archive_chunks.push(dict::ChunkDescriptor {
                checksum: hash.to_vec(),
                source_size: chunk_len as u32,
                archive_offset,
                archive_size: use_data.len() as u32,
            });
            archive_offset += use_data.len() as u64;
            temp_file
                .write_all(use_data)
                .await
                .context("写临时文件失败")?;
        }
    }
    // tokio 的 File 写是后台进行的：不 flush 就关，紧接着用 std 读这个文件可能读不到最后一块
    temp_file.flush().await.context("刷临时文件失败")?;
    Ok((
        source_hasher.finalize().to_vec(),
        archive_chunks,
        source_size,
        chunk_order,
    ))
}

// ---------------------------------------------------------------------------
// 克隆
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RemoteInput {
    pub url: Url,
    pub retries: u32,
    pub retry_delay: Duration,
    pub receive_timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub enum InputArchive {
    Local(PathBuf),
    Remote(RemoteInput),
}

impl InputArchive {
    fn source(&self) -> String {
        match self {
            Self::Local(path) => path.display().to_string(),
            // 日志和错误上下文不带签名 query；真正的 HTTP 请求仍用完整 `url`。
            Self::Remote(input) => super::text::strip_url_query(input.url.as_str()),
        }
    }
}

/// 克隆进度。`bytes_done` 是已经复用或解压写回的源字节，`bytes_total` 是归档头里的源大小。
///
/// 回调在内部锁里执行，序列是单调的。回调不要再调用本结构的方法，否则会和这把锁死锁。
#[derive(Clone)]
pub struct CloneProgress {
    counters: Arc<(AtomicU64, AtomicU64)>,
    total_known: Arc<AtomicBool>,
    callback_lock: Arc<Mutex<()>>,
    on_progress: Option<Arc<dyn Fn(u64, Option<u64>) + Send + Sync>>,
}

impl Default for CloneProgress {
    fn default() -> Self {
        Self {
            counters: Arc::new((AtomicU64::new(0), AtomicU64::new(0))),
            total_known: Arc::new(AtomicBool::new(false)),
            callback_lock: Arc::new(Mutex::new(())),
            on_progress: None,
        }
    }
}

impl std::fmt::Debug for CloneProgress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CloneProgress")
            .field("bytes_done", &self.bytes_done())
            .field("bytes_total", &self.bytes_total())
            .finish_non_exhaustive()
    }
}

impl CloneProgress {
    pub fn with_callback(on_progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync>) -> Self {
        Self {
            on_progress: Some(on_progress),
            ..Self::default()
        }
    }

    pub fn bytes_done(&self) -> u64 {
        self.counters.0.load(Ordering::Relaxed)
    }

    pub fn bytes_total(&self) -> Option<u64> {
        if self.total_known.load(Ordering::Relaxed) {
            Some(self.counters.1.load(Ordering::Relaxed))
        } else {
            None
        }
    }

    /// 把已完成字节抬到 `done`（不回退），并在给出总量时记下 `bytes_total`。
    pub fn set(&self, done: u64, total: Option<u64>) {
        if let Some(total) = total {
            self.counters.1.store(total, Ordering::Relaxed);
            self.total_known.store(true, Ordering::Relaxed);
        }
        let done = match self.bytes_total() {
            Some(total) => done.min(total),
            None => done,
        };
        self.counters.0.fetch_max(done, Ordering::Relaxed);
        self.emit();
    }

    /// 累加一块已经解压的源字节。超过总量时停在总量上。
    pub fn add_done(&self, bytes: u64) {
        if bytes > 0 {
            self.counters.0.fetch_add(bytes, Ordering::Relaxed);
            if let Some(total) = self.bytes_total() {
                self.counters.0.fetch_min(total, Ordering::Relaxed);
            }
        }
        self.emit();
    }

    fn emit(&self) {
        let Some(callback) = &self.on_progress else {
            return;
        };
        let _guard = self
            .callback_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        callback(self.bytes_done(), self.bytes_total());
    }
}

/// 从归档还原一个文件。
#[derive(Debug, Clone)]
pub struct CloneOptions {
    pub input_archive: InputArchive,
    pub output: PathBuf,
    /// 按块复用的本地文件（中继用本站旧版本）。
    pub seed_files: Vec<PathBuf>,
    /// 把输出文件本身也当种子（原地更新）。
    pub seed_output: bool,
    /// 写完对着归档头里的源 checksum 核一遍。
    pub verify_output: bool,
    /// 输出文件已存在时覆盖（否则要求是新文件）。
    pub force_create: bool,
    pub num_chunk_buffers: usize,
    /// 下载 / 复用过程中的源字节进度。缺省不回调。
    pub progress: CloneProgress,
}

impl CloneOptions {
    pub fn new_local(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Self {
        Self::new(InputArchive::Local(input.as_ref().to_path_buf()), output)
    }

    pub fn new_remote(url: &str, output: impl AsRef<Path>) -> Result<Self> {
        let url = url
            .parse::<Url>()
            .with_context(|| format!("归档地址不合法: {}", super::text::strip_url_query(url)))?;
        Ok(Self::new(
            InputArchive::Remote(RemoteInput {
                url,
                retries: 3,
                retry_delay: Duration::from_secs(10),
                receive_timeout: None,
            }),
            output,
        ))
    }

    fn new(input_archive: InputArchive, output: impl AsRef<Path>) -> Self {
        Self {
            input_archive,
            output: output.as_ref().to_path_buf(),
            seed_files: Vec::new(),
            seed_output: true,
            verify_output: true,
            force_create: true,
            num_chunk_buffers: chunk_buffers(),
            progress: CloneProgress::default(),
        }
    }
}

/// 克隆；成功返回 `true`。和压缩一样放在独立任务里跑，不让 dpcsync 里的 panic 带倒收件箱 worker。
/// 外部任务被取消时，Drop 自动 abort 子任务，不遗留孤儿任务。
pub async fn execute_clone(opts: CloneOptions) -> Result<bool> {
    let mut handle = AbortOnDrop(tokio::spawn(clone(opts)));
    (&mut handle.0)
        .await
        .map_err(|error| anyhow!("克隆任务异常退出: {error}"))?
}

async fn clone(opts: CloneOptions) -> Result<bool> {
    match opts.input_archive.clone() {
        InputArchive::Local(path) => {
            let file = File::open(&path)
                .await
                .with_context(|| format!("打开归档 {} 失败", path.display()))?;
            clone_archive(opts, IoReader::new(file)).await
        }
        InputArchive::Remote(input) => {
            let mut request = reqwest::Client::new().get(input.url.clone());
            if let Some(timeout) = input.receive_timeout {
                request = request.timeout(timeout);
            }
            let reader = HttpReader::from_request(request)
                .retries(input.retries)
                .retry_delay(input.retry_delay);
            clone_archive(opts, reader).await
        }
    }
}

async fn clone_archive<R>(opts: CloneOptions, reader: R) -> Result<bool>
where
    R: ArchiveReader,
    R::Error: std::error::Error + Send + Sync + 'static,
{
    let source = opts.input_archive.source();
    let mut archive = Archive::try_init(reader)
        .await
        .with_context(|| format!("Failed to read archive at {source}"))?;
    let total = archive.total_source_size();
    opts.progress.set(0, Some(total));
    let clone_index = archive.build_source_index();
    let mut total_read_from_seed = 0u64;

    let mut output_file = OpenOptions::new()
        .write(true)
        .read(opts.verify_output || opts.seed_output)
        .create(opts.force_create || opts.seed_output)
        .create_new(!opts.force_create && !opts.seed_output)
        .open(&opts.output)
        .await
        .with_context(|| format!("Failed to open {}", opts.output.display()))?;

    log::info!("Cloning archive {source} to {}...", opts.output.display());

    // 块设备要先核大小；普通文件最后 set_len 到源大小
    let output_is_block_dev = is_block_dev(&output_file).await?;
    if output_is_block_dev {
        let size = file_size(&mut output_file).await?;
        if size < archive.total_source_size() {
            return Err(anyhow!(
                "Size of output device ({}) is less than archive target file ({})",
                human_size(size),
                human_size(archive.total_source_size())
            ));
        }
    }

    let output_index = if opts.seed_output {
        log::info!("Building chunk index of {}...", opts.output.display());
        Some(
            chunk_index_from_readable(
                archive.chunk_hash_length(),
                archive.chunker_config(),
                opts.num_chunk_buffers,
                &mut output_file,
            )
            .await?,
        )
    } else {
        None
    };

    let mut output = CloneOutput::new(output_file, clone_index);
    if let Some(output_index) = output_index {
        log::info!("Re-ordering chunks of {}...", opts.output.display());
        let used_from_self = output
            .reorder_in_place(output_index)
            .await
            .context("Failed to clone in place")?;
        log::info!(
            "Used {} from {}",
            human_size(used_from_self),
            opts.output.display()
        );
        total_read_from_seed += used_from_self;
        opts.progress.set(total_read_from_seed, Some(total));
    }

    for seed_path in &opts.seed_files {
        let file = File::open(seed_path)
            .await
            .with_context(|| format!("Failed to open seed file {}", seed_path.display()))?;
        log::info!(
            "Scanning {} for chunks ({} left to find)...",
            seed_path.display(),
            output.len()
        );
        let bytes_to_output = clone_from_readable(
            opts.num_chunk_buffers,
            archive.chunker_config(),
            file,
            &mut output,
        )
        .await
        .with_context(|| format!("Failed to clone from {}", seed_path.display()))?;
        log::info!(
            "Used {} bytes from {}",
            human_size(bytes_to_output),
            seed_path.display()
        );
        total_read_from_seed += bytes_to_output;
        opts.progress.set(total_read_from_seed, Some(total));
    }

    log::info!("Fetching {} chunks from {source}...", output.len());
    let total_read_from_remote = clone_from_archive(
        opts.num_chunk_buffers,
        &mut archive,
        &mut output,
        opts.progress.clone(),
    )
    .await
    .with_context(|| format!("Failed to clone from archive at {source}"))?;

    let mut output_file = output.into_inner();
    if !output_is_block_dev {
        output_file
            .set_len(archive.total_source_size())
            .await
            .with_context(|| format!("Failed to resize {}", opts.output.display()))?;
    }

    opts.progress.set(total, Some(total));

    if opts.verify_output {
        log::info!("Verifying checksum of {}...", opts.output.display());
        let sum = file_checksum(&mut output_file)
            .await
            .with_context(|| format!("Failed to create checksum of {}", opts.output.display()))?;
        let expected_checksum = archive.source_checksum();
        if sum == *expected_checksum {
            log::info!("Checksum verified Ok");
        } else {
            return Err(anyhow!(
                "Checksum mismatch ({}: {}, {}: {})",
                opts.output.display(),
                sum,
                source,
                expected_checksum
            ));
        }
    }

    log::info!(
        "Successfully cloned archive using {} from archive and {} from seeds.",
        human_size(total_read_from_remote),
        human_size(total_read_from_seed)
    );
    Ok(true)
}

async fn file_size(file: &mut File) -> std::io::Result<u64> {
    file.seek(SeekFrom::Start(0)).await?;
    file.seek(SeekFrom::End(0)).await
}

async fn file_checksum(file: &mut File) -> std::io::Result<HashSum> {
    file.seek(SeekFrom::Start(0)).await?;
    let mut hasher = Blake2b512::new();
    let mut buffer: Vec<u8> = vec![0; 4 * 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(HashSum::from(&hasher.finalize()[..]))
}

#[cfg(unix)]
async fn is_block_dev(file: &File) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    use std::os::linux::fs::MetadataExt;
    #[cfg(target_os = "macos")]
    use std::os::macos::fs::MetadataExt;
    let meta = file.metadata().await?;
    Ok(meta.st_mode() & 0x6000 == 0x6000)
}

#[cfg(not(unix))]
async fn is_block_dev(_file: &File) -> std::io::Result<bool> {
    Ok(false)
}

async fn feed_output<S, C>(output: &mut CloneOutput<C>, mut chunk_stream: S) -> Result<u64>
where
    S: StreamExt<Item = Result<VerifiedChunk>> + Unpin,
    C: AsyncWrite + AsyncSeek + Unpin + Send,
{
    let mut output_bytes = 0;
    while let Some(result) = chunk_stream.next().await {
        let verified = result?;
        let written = output.feed(&verified).await?;
        if written > 0 {
            log::debug!("Chunk '{}', size {} used", verified.hash(), verified.len());
        }
        output_bytes += written as u64;
    }
    Ok(output_bytes)
}

async fn clone_from_readable<I, C>(
    max_buffered_chunks: usize,
    config: &chunker::Config,
    input: I,
    output: &mut CloneOutput<C>,
) -> Result<u64>
where
    I: AsyncRead + Unpin + Send,
    C: AsyncWrite + AsyncSeek + Unpin + Send,
{
    let chunk_stream = config
        .new_chunker(input)
        .map(|r| spawn_blocking(|| r.map(|(_, chunk)| chunk.verify())))
        .buffered(max_buffered_chunks)
        .map(|r| match r {
            Ok(inner) => Ok(inner?),
            Err(error) => Err(anyhow!(error)),
        });
    feed_output(output, chunk_stream).await
}

async fn clone_from_archive<R, C>(
    max_buffered_chunks: usize,
    archive: &mut Archive<R>,
    output: &mut CloneOutput<C>,
    progress: CloneProgress,
) -> Result<u64>
where
    R: ArchiveReader,
    R::Error: std::error::Error + Sync + Send + 'static,
    C: AsyncWrite + AsyncSeek + Unpin + Send,
{
    let mut total_fetched = 0u64;
    let chunk_stream = archive
        .chunk_stream(output.chunks())
        .map(|r| {
            if let Ok(compressed) = &r {
                total_fetched += compressed.len() as u64;
            }
            spawn_blocking(move || -> Result<VerifiedChunk> {
                let compressed = r.context("read archive")?;
                compressed
                    .decompress()
                    .context("decompress chunk")?
                    .verify()
                    .context("verify chunk")
            })
        })
        .buffered(max_buffered_chunks)
        .map(move |r| {
            let verified = match r {
                Ok(inner) => inner,
                Err(error) => Err(anyhow!(error)),
            };
            if let Ok(chunk) = &verified {
                progress.add_done(chunk.len() as u64);
            }
            verified
        });
    let total_written = feed_output(output, chunk_stream).await?;
    log::info!(
        "Fetched {} from archive and decompressed to {}.",
        human_size(total_fetched),
        human_size(total_written)
    );
    Ok(total_fetched)
}

async fn chunk_index_from_readable<R>(
    hash_length: usize,
    config: &chunker::Config,
    max_buffered_chunks: usize,
    readable: &mut R,
) -> Result<ChunkIndex>
where
    R: AsyncRead + Unpin + Send,
{
    let mut chunk_stream = config
        .new_chunker(readable)
        .map(|r| spawn_blocking(|| r.map(|(offset, chunk)| (offset, chunk.verify()))))
        .buffered(max_buffered_chunks);
    let mut index = ChunkIndex::new_empty(hash_length);
    while let Some(r) = chunk_stream.next().await {
        let (chunk_offset, verified) = r??;
        let (hash, chunk) = verified.into_parts();
        index.add_chunk(hash, chunk.len(), &[chunk_offset]);
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Sha256;

    /// xorshift64：可复现的伪随机字节。
    fn synthetic(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed;
        let mut out = Vec::with_capacity(len + 8);
        while out.len() < len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            out.extend_from_slice(&x.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    /// 随机段 + 一段重复（走块去重）+ 一段全零（走压缩）。
    fn sample() -> Vec<u8> {
        let mut data = synthetic(1_500_000, 0x5eed_cba);
        let repeated = data[200_000..500_000].to_vec();
        data.extend_from_slice(&repeated);
        data.extend(std::iter::repeat_n(0u8, 300_000));
        data
    }

    /// `pdms_io::sync::compress` 对 [`sample`] 写出的归档（SHA-256 与长度）。
    const PDMS_IO_SAMPLE_ARCHIVE_SHA256: &str =
        "7a48ebd0c210c1d3be64e33385f98db4d588a9b84349d0e73264b9ac887ae48f";
    const PDMS_IO_SAMPLE_ARCHIVE_LEN: usize = 1_532_005;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn archive_digest_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("sample_0001");
        let data = sample();
        std::fs::write(&input, &data).unwrap();
        let output = dir.path().join("sample_0001.cba");
        let source_hash = execute_compress(CompressOptions::new(&input, &output, dir.path()))
            .await
            .unwrap();
        assert_eq!(
            source_hash.to_string(),
            hex::encode(Blake2b512::digest(&data))
        );
        assert!(!dir.path().join("sample_0001.tmp").exists(), "临时文件已删");

        let archive = std::fs::read(&output).unwrap();
        assert_eq!(archive.len(), PDMS_IO_SAMPLE_ARCHIVE_LEN);
        assert_eq!(
            hex::encode(Sha256::digest(&archive)),
            PDMS_IO_SAMPLE_ARCHIVE_SHA256
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clone_with_seed_restores_new_version() {
        let dir = tempfile::tempdir().unwrap();
        let old = synthetic(1_500_000, 1);
        let mut new = old.clone();
        new[600_000..620_000].copy_from_slice(&synthetic(20_000, 2));
        new.extend_from_slice(&synthetic(50_000, 3));

        let seed = dir.path().join("seed_0001");
        let source = dir.path().join("source_0001");
        let archive = dir.path().join("source_0001.cba");
        std::fs::write(&seed, &old).unwrap();
        std::fs::write(&source, &new).unwrap();
        execute_compress(CompressOptions::new(&source, &archive, dir.path()))
            .await
            .unwrap();

        let output = dir.path().join("out_0001");
        let mut opts = CloneOptions::new_local(&archive, &output);
        opts.seed_output = false;
        opts.seed_files.push(seed);
        assert!(execute_clone(opts).await.unwrap());
        assert!(
            std::fs::read(&output).unwrap() == new,
            "克隆结果与新版本逐字节一致"
        );
    }

    /// 规范 SC-7 / T302：三种大小各压一次，空种子克隆、再用上一份输出做种子各还原一次。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn round_trip_three_sizes_empty_seed_and_prior_output() {
        let cases = [
            ("small", 4 * 1024usize, 0x11u64),
            ("kib64", 64 * 1024, 0x22),
            ("mib1", 1024 * 1024, 0x33),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (name, len, seed) in cases {
            let data = synthetic(len, seed);
            let input = dir.path().join(name);
            std::fs::write(&input, &data).unwrap();
            let archive = dir.path().join(format!("{name}.cba"));
            execute_compress(CompressOptions::new(&input, &archive, dir.path()))
                .await
                .unwrap();

            let plain = dir.path().join(format!("{name}.plain"));
            let mut bare = CloneOptions::new_local(&archive, &plain);
            bare.seed_output = false;
            bare.seed_files.clear();
            assert!(execute_clone(bare).await.unwrap(), "{name} 空种子克隆失败");
            assert_eq!(
                std::fs::read(&plain).unwrap(),
                data,
                "{name} 空种子克隆与原文件不一致"
            );

            let seeded_path = dir.path().join(format!("{name}.seeded"));
            let mut seeded = CloneOptions::new_local(&archive, &seeded_path);
            seeded.seed_output = false;
            seeded.seed_files.push(plain);
            assert!(execute_clone(seeded).await.unwrap(), "{name} 种子克隆失败");
            assert_eq!(
                std::fs::read(&seeded_path).unwrap(),
                data,
                "{name} 用上一份输出做种子后与原文件不一致"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clone_rejects_garbage_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("bad.cba");
        std::fs::write(&archive, synthetic(4096, 9)).unwrap();
        let error = execute_clone(CloneOptions::new_local(&archive, dir.path().join("out")))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("Failed to read archive"),
            "{error:#}"
        );
    }

    #[test]
    fn human_size_matches_clone_log_format() {
        assert_eq!(human_size(512), "512 bytes");
        assert_eq!(human_size(1457), "1.4 KiB (1457 bytes)");
        assert_eq!(human_size(3 * 1048576), "3.0 MiB (3145728 bytes)");
    }

    #[test]
    fn clone_progress_counts_are_monotonic_and_capped() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let collect = std::sync::Arc::clone(&seen);
        let progress = CloneProgress::with_callback(std::sync::Arc::new(move |done, total| {
            collect.lock().unwrap().push((done, total));
        }));
        progress.set(0, Some(30));
        progress.add_done(10);
        progress.add_done(25);
        progress.set(5, Some(30));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (0, Some(30)),
                (10, Some(30)),
                (30, Some(30)),
                (30, Some(30))
            ]
        );
        assert_eq!(progress.bytes_done(), 30);
        assert_eq!(progress.bytes_total(), Some(30));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clone_reports_source_progress_up_to_the_archive_size() {
        let dir = tempfile::tempdir().unwrap();
        let data = synthetic(96 * 1024, 0x47);
        let input = dir.path().join("src");
        std::fs::write(&input, &data).unwrap();
        let archive = dir.path().join("src.cba");
        execute_compress(CompressOptions::new(&input, &archive, dir.path()))
            .await
            .unwrap();

        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let collect = std::sync::Arc::clone(&seen);
        let progress = CloneProgress::with_callback(std::sync::Arc::new(move |done, total| {
            collect.lock().unwrap().push((done, total));
        }));
        let output = dir.path().join("out");
        let mut opts = CloneOptions::new_local(&archive, &output);
        opts.seed_output = false;
        opts.progress = progress.clone();
        assert!(execute_clone(opts).await.unwrap());
        assert_eq!(std::fs::read(&output).unwrap(), data);

        let seen = seen.lock().unwrap().clone();
        let total = data.len() as u64;
        assert!(!seen.is_empty(), "{seen:?}");
        let mut max_done = 0u64;
        for (done, reported_total) in &seen {
            assert_eq!(*reported_total, Some(total), "{seen:?}");
            assert!(*done <= total, "{seen:?}");
            assert!(*done >= max_done, "进度回退: {seen:?}");
            max_done = *done;
        }
        assert_eq!(seen.first().unwrap().0, 0);
        assert_eq!(max_done, total);
        assert_eq!(progress.bytes_done(), total);
        assert_eq!(progress.bytes_total(), Some(total));
    }
}
