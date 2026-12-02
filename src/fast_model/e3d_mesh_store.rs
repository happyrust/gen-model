//! `e3d-model` 生产持久化使用的稳定身份和内容寻址 mesh 文件存储。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::{Context, bail};
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use e3d_model::primitive_instance::PrimitiveMeshKey;
use sha2::{Digest, Sha256};

const BAKED_MESH_DOMAIN: &[u8] = b"e3d-model/baked-mesh/v2\0";
const TESSELLATION_POLICY_VERSION: &[u8] = b"e3d-model-tessellation/v1\0";
static TEMP_MESH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshWrite {
    Written,
    Reused,
    /// 盘上已有同名文件，但读不出或与这份网格不符，已原子重写（ADR-087 D3）。
    Repaired,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct E3dPersistReport {
    pub generation_report: serde_json::Value,
    pub upserted: usize,
    pub removed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub shared_instances: usize,
    pub baked_instances: usize,
    pub unique_meshes: usize,
    pub mesh_reused: usize,
    pub mesh_written: usize,
    /// 盘上内容与身份不符、本次原子重写了的 mesh 数；每一个都另有一行 warn 点名。
    pub mesh_repaired: usize,
    /// 显示用粗网格（`mesh_lod1`，`AIOS_MESH_LOD1`）的账：新写 / 盘上已有 / 不值得（含此前判过的）/
    /// 粗精度快照里对不上 / 失败。关着时全零。只是显示增强的账，不参与任何成败判定。
    pub lod1_written: usize,
    pub lod1_reused: usize,
    pub lod1_skipped: usize,
    pub lod1_unmatched: usize,
    pub lod1_failed: usize,
    #[serde(skip)]
    pub(crate) mesh_ids: std::collections::BTreeSet<String>,
    /// 本次生成读的是哪一版设计文件（一次调用一个 dbnum、一个会话）。读透写行时钉的
    /// 就是它——写透与生成必须看同一版文件。
    pub source_sesno: Option<u32>,
    /// 这一跑被两道门（共轴 / 通径）或缺件判**不画**的隐式管身，点名一行；没有就 `None`。
    ///
    /// 它不是失败：E3D 自己在同一份数据上也不画（2026-09-18 原生 RVM 对拍）。但少一根管
    /// 在 `failed=0 failures=[]` 的账面上完全看不出来，下游只看得见模型少了一节——
    /// 这一行就是给日志与任务回执用的线索，来源是 e3d-model 的
    /// `ImpliedTubes::not_drawn_line()`。
    pub tubes_not_drawn: Option<String>,
    /// 失败根的稳定身份与原因。`failed` 保留历史的元素/根计数，这一格让上层只扣真正失败的根，
    /// 不把同批所有兄弟一起判死。
    #[serde(skip)]
    pub failed_roots: Vec<(RefNo, String)>,
    /// **部分发布**的根：有元素没算出来，但这个根此前什么都没发布过，所以能画的那些照发。
    /// 它不是失败——模型行已经落库、回执已经盖上；`failed` 里那几笔仍按元素数计。上层靠它
    /// 把「这一批的失败已经落到具体的根上了」与「失败没有归属、只能整批判死」区分开。
    #[serde(skip)]
    pub partial_roots: Vec<(RefNo, String)>,
    /// 每个**新生成**（非缓存命中）的根：e3d-model DFS 访问到的子树元素名单
    /// （`GenerationOutcome::visited`）。生成服务只报名单、不写库（ADR-057）；把它们写透进
    /// `pe` / `ATT_*` 是编排层 `model_refresh::generate_roots_report` 在发布模型行之前做的事。
    #[serde(skip)]
    pub visited_by_root: std::collections::HashMap<RefNo, Vec<RefNo>>,
}

impl E3dPersistReport {
    /// 把一根的粗网格账并进来。`known_skipped`（此前判过不值得）与 `skipped`（这次判的）对报表
    /// 读者是同一件事——这个键没有粗网格——所以合成一格。
    pub(crate) fn note_lod1(&mut self, bake: crate::fast_model::mesh_lod1::Lod1Bake) {
        self.lod1_written += bake.written;
        self.lod1_reused += bake.reused;
        self.lod1_skipped += bake.skipped + bake.known_skipped;
        self.lod1_unmatched += bake.unmatched;
        self.lod1_failed += bake.failed;
    }
}

/// 网格键（`geo_hash`）的合法字符集：内容寻址键只由数字、字母与下划线组成，长度有上限。
///
/// 这道门同时挡目录穿越——键要用来拼 `.mesh` 路径，只放行这一个字符集，`..`、`/`、`\`
/// 连门都进不了。写（[`ensure_mesh_file`] 的调用方算出来的键）、读
/// （`/api/v1/meshes/{geo_hash}`，那里叫 `is_valid_geo_hash`）、删
/// （清理模型的「一并删网格文件」）三条路共用这一份，不许各写一份。
pub fn is_valid_mesh_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub fn baked_mesh_id(mesh: &PlantMesh) -> String {
    let mut hash = Sha256::new();
    hash.update(BAKED_MESH_DOMAIN);
    hash.update(TESSELLATION_POLICY_VERSION);
    update_mesh_digest(&mut hash, mesh);
    format!("e3d_baked_v2_{}", hex::encode(hash.finalize()))
}

pub fn canonical_mesh_id(key: PrimitiveMeshKey, mesh: &PlantMesh) -> String {
    let mut hash = Sha256::new();
    hash.update(b"e3d-model/primitive-inst-geo/v1\0");
    hash.update(serde_json::to_vec(&key).expect("PrimitiveMeshKey JSON"));
    update_mesh_digest(&mut hash, mesh);
    let bytes: [u8; 8] = hash.finalize()[..8].try_into().expect("sha256 prefix");
    u64::from_be_bytes(bytes).max(1).to_string()
}

/// 一件几何在库里的记录 id：真实元素用它自己的 refno，运行时派生的隐式管身没有 refno，
/// 用身份的 SHA-256。
///
/// 两种形状天生分得开——refno 是 `<十进制>_<十进制>`，摘要是 64 位纯十六进制，不含下划线，
/// 所以摘要不需要再戴前缀来自证身份。（2026-09-04 之前戴的是 `derived_`。它当年的理由是
/// 「按根删除时普通行能靠 refno 猜到 id，派生行猜不到」，而删除路径早就改走 `geometry_id`
/// 清单、更新一律先删后插，猜 id 这件事本身没有了。）
pub fn geometry_record_id(geometry_id: &GeometryId, source_refno: RefNo) -> String {
    match geometry_id {
        GeometryId::Element { .. } => format!("{}_{}", source_refno.word0, source_refno.word1),
        GeometryId::ImpliedTube { .. } => hex::encode(Sha256::digest(
            serde_json::to_vec(geometry_id).expect("GeometryId JSON"),
        )),
    }
}

pub fn ensure_mesh_file(path: &Path, mesh: &PlantMesh) -> anyhow::Result<MeshWrite> {
    if path.exists() {
        let _probe = crate::bench_probe::span("mesh.verify_existing");
        return match verify_mesh_file(path, mesh) {
            Ok(()) => Ok(MeshWrite::Reused),
            Err(mismatch) => repair_mesh_file(path, mesh, &mismatch),
        };
    }

    let parent = path.parent().context("mesh 路径没有父目录")?;
    std::fs::create_dir_all(parent)?;
    let temp = stage_mesh_file(parent, path, mesh)?;
    let _publish_probe = crate::bench_probe::span("mesh.publish");
    match publish_staged_file(&temp, path) {
        Ok(published) => {
            if published == Published::Linked {
                std::fs::remove_file(&temp)?;
            }
            // POSIX 下文件 fsync 不带上它的目录项：不刷目录，掉电后可能只剩一个
            // 「有内容但没有名字」的 inode。Windows 没有这一层。
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            Ok(MeshWrite::Written)
        }
        Err(error) if path.exists() => {
            let _ = std::fs::remove_file(&temp);
            match verify_mesh_file(path, mesh) {
                Ok(()) => Ok(MeshWrite::Reused),
                Err(mismatch) => repair_mesh_file(
                    path,
                    mesh,
                    &mismatch.context(format!("并发写入胜者校验失败: {error}")),
                ),
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error).with_context(|| format!("发布 {}", path.display()))
        }
    }
}

/// 把一个写好、刷过盘的临时文件发布成**同目录下**的正式名。目标已经存在就失败，不顶掉并发的胜者；
/// 失败时临时文件原样留着，由调用方收。成功时回它是怎么挂上去的（[`Published`]）。
///
/// 要的是「不存在才建」：名字就是内容摘要，两个线程同时烘焙同一份网格是常事，后到的那个必须认先到的。
/// 标准库的 `rename` 在 Windows 上会覆盖已有目标，所以这里不用它。
///
/// - **Windows：不覆盖的改名**（[`rename_without_replacing`]）。此前是同目录硬链接再删临时名，语义相同，但 NTFS
///   上往同一个目录建硬链接是一个一个来的，16 条生成线程一起写时等于串行（2026-12-01 实测，16 线程各写 8 KB 的
///   文件、每个都刷盘：硬链接每个文件 0.93 ms，与单线程一样快；不覆盖的改名 0.39 ms。AMS 7997 整库初始化里
///   硬链接这一步累计 193 s，占生成线程总时间的三分之二）。改名被拒、而目标又确实不存在时（别的文件系统、
///   临时文件被别的进程占着），退回硬链接那条老路，结果不会比原来差。
/// - **其它平台：硬链接**，与原来相同；临时名由调用方接着删（[`Published::Linked`]）。
fn publish_staged_file(temp: &Path, path: &Path) -> std::io::Result<Published> {
    #[cfg(windows)]
    match rename_without_replacing(temp, path) {
        Ok(()) => return Ok(Published::Renamed),
        Err(error) if path.exists() => return Err(error),
        Err(error) => log::debug!(
            "[mesh] 不覆盖的改名没成，退回硬链接发布 {}: {error}",
            path.display()
        ),
    }
    // 同目录硬链接把一个已经关闭、内容完整的文件原子地挂到正式名上，不替换已有目标；
    // 调用方再删掉临时名，剩下的正好是要的那一个文件。
    std::fs::hard_link(temp, path)?;
    Ok(Published::Linked)
}

/// [`publish_staged_file`] 是用哪种办法把临时文件挂到正式名上的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Published {
    /// 改名：临时名已经不在了。
    Renamed,
    /// 硬链接：临时名还在，调用方接着删。
    Linked,
}

/// 不覆盖的改名：`MoveFileExW` 不带 `MOVEFILE_REPLACE_EXISTING`，目标已存在时以 `ERROR_ALREADY_EXISTS` 失败。
/// 同一个卷内的改名是原子的。
#[cfg(windows)]
fn rename_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    /// 原生调用不像标准库那样替长路径补 `\\?\` 前缀，接近 `MAX_PATH` 的要自己补。
    fn wide(path: &Path) -> std::io::Result<Vec<u16>> {
        let absolute = std::path::absolute(path)?;
        let text = absolute.as_os_str();
        let mut wide = Vec::with_capacity(text.len() + 8);
        if text.len() >= 240 && !text.to_string_lossy().starts_with(r"\\") {
            wide.extend(r"\\?\".encode_utf16());
        }
        wide.extend(text.encode_wide());
        wide.push(0);
        Ok(wide)
    }
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: 两个指针各指向一段以 NUL 结尾、在这次调用期间一直活着的 UTF-16 缓冲区；flags = 0。
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// 在目标同目录写一份校验过、刷过盘的临时文件，返回它的路径。
fn stage_mesh_file(
    parent: &Path,
    path: &Path,
    mesh: &PlantMesh,
) -> anyhow::Result<std::path::PathBuf> {
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("mesh"),
        std::process::id(),
        TEMP_MESH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let write_probe = crate::bench_probe::span("mesh.stage_write");
    let written = mesh.ser_to_file(&temp);
    drop(write_probe);
    let staged = written
        .and_then(|()| {
            let _probe = crate::bench_probe::span("mesh.stage_verify");
            verify_mesh_file(&temp, mesh)
        })
        // 校验过的是页缓存里的字节，不落盘等于没写：发布队列的 Result 帧 fsync 过、引用着
        // 这个 mesh id，掉电后帧还在而文件缺了半截，那条结果就只能作废重生成。所以先把临时
        // 文件本身刷下去，再发布到目标名上。
        .and_then(|()| {
            let _probe = crate::bench_probe::span("mesh.stage_sync");
            std::fs::OpenOptions::new()
                .write(true)
                .open(&temp)?
                .sync_all()
                .with_context(|| format!("落盘 {}", temp.display()))
        });
    if let Err(error) = staged {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

/// 盘上的同名文件读不出、或与这份网格逐位不符：原子重写（ADR-087 D3）。
///
/// 名字就是内容摘要，这个名字下只可能该是这一份内容，所以覆盖永远安全——别的引用者指着同一个
/// id，拿到的正是它们本该拿到的那份。这里要的正是覆盖，与新建时「不顶掉并发胜者」相反：
/// `rename` 在 Windows 上覆盖已有目标、在 POSIX 上原子替换。
fn repair_mesh_file(
    path: &Path,
    mesh: &PlantMesh,
    mismatch: &anyhow::Error,
) -> anyhow::Result<MeshWrite> {
    // 一份共享网格常被同一批里的许多元素同时烘焙：进程内的重写排成一队，后到的先复核，
    // 前面那个已经修好了就直接复用——多个 rename 抢同一个目标在 Windows 上会互相拒绝。
    static REPAIRS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = REPAIRS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if verify_mesh_file(path, mesh).is_ok() {
        return Ok(MeshWrite::Reused);
    }
    log::warn!(
        "[mesh] {} 与它的身份不符，原子重写: {mismatch:#}",
        path.display()
    );
    let parent = path.parent().context("mesh 路径没有父目录")?;
    let temp = stage_mesh_file(parent, path, mesh)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        // 另一个进程抢先把它修好了。
        if verify_mesh_file(path, mesh).is_ok() {
            return Ok(MeshWrite::Reused);
        }
        return Err(error)
            .with_context(|| format!("重写 {}（原文件: {mismatch:#}）", path.display()));
    }
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    verify_mesh_file(path, mesh).with_context(|| format!("{} 重写后校验失败", path.display()))?;
    Ok(MeshWrite::Repaired)
}

fn update_mesh_digest(hash: &mut Sha256, mesh: &PlantMesh) {
    hash.update((mesh.vertices.len() as u64).to_le_bytes());
    for vertex in &mesh.vertices {
        for value in vertex.to_array() {
            hash.update(value.to_le_bytes());
        }
    }
    hash.update((mesh.normals.len() as u64).to_le_bytes());
    for normal in &mesh.normals {
        for value in normal.to_array() {
            hash.update(value.to_le_bytes());
        }
    }
    hash.update((mesh.indices.len() as u64).to_le_bytes());
    for index in &mesh.indices {
        hash.update(index.to_le_bytes());
    }
}

/// 读回一份落盘的 mesh。老的 rkyv 读取器在某些截断输入上会 panic：损坏的缓存文件是普通的
/// 读取失败，不是让进程停下的理由，所以在这里把 panic 接成错误。刚体前移含旋转时重算盒
/// （`e3d_model_service::rigid_motion_mesh_bounds`）走这条路读记录自己的网格。
pub(crate) fn read_mesh_file(path: &Path) -> anyhow::Result<PlantMesh> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PlantMesh::des_mesh_file(&path)
    }))
    .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))?
    .with_context(|| format!("read mesh {}", path.display()))
}

/// 把落盘的 mesh 拿回它自己的内容 id 上对一遍：`e3d_baked_v2_<sha256>` 的那一档，id
/// 就是内容摘要，重算一遍就知道文件是不是还是当初那份。
///
/// **只有烘焙 mesh 认得出来。** [`canonical_mesh_id`] 那一档是 `PrimitiveMeshKey` 加内容
/// 一起摘要后取前 8 字节，key 不在文件里、也没别处存着，光看文件复原不出来——那些 id
/// 直接放行，队列侧仍靠字节摘要盯着它「入册之后有没有变过」。
///
/// 用在重启后重建 mesh 账本的路上：那时候「当前文件」本身就是待证的东西，不能拿它自己
/// 当基准。生成期的写入路径不需要它——[`ensure_mesh_file`] 写的时候已经对着内存里的
/// mesh 逐字节校验过了。
pub fn verify_content_addressed_mesh(path: &Path, mesh_id: &str) -> anyhow::Result<()> {
    let Some(expected) = mesh_id.strip_prefix("e3d_baked_v2_") else {
        return Ok(());
    };
    let mesh = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PlantMesh::des_mesh_file(&path)
    }))
    .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))??;
    let actual = baked_mesh_id(&mesh);
    if actual.strip_prefix("e3d_baked_v2_") != Some(expected) {
        bail!(
            "{} 的内容摘要与它的 id 不符（算出来是 {actual}）",
            path.display()
        );
    }
    Ok(())
}

fn verify_mesh_file(path: &Path, expected: &PlantMesh) -> anyhow::Result<()> {
    // The legacy rkyv reader panics on some truncated inputs. A damaged cache
    // entry is ordinary validation failure, not a reason to abort the process.
    let actual = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PlantMesh::des_mesh_file(&path)
    }))
    .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))??;
    if !vec3_buffers_bit_equal(&actual.vertices, &expected.vertices)
        || !vec3_buffers_bit_equal(&actual.normals, &expected.normals)
        || actual.indices != expected.indices
    {
        bail!(
            "{} 内容 ID 对应文件的 vertices/normals/indices 不一致",
            path.display()
        );
    }
    Ok(())
}

fn vec3_buffers_bit_equal(actual: &[glam::Vec3], expected: &[glam::Vec3]) -> bool {
    actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(left, right)| {
            left.to_array().map(f32::to_bits) == right.to_array().map(f32::to_bits)
        })
}

const BAKED_LINES_DOMAIN: &[u8] = b"e3d-model/baked-lines/v1\0";
const LINES_FILE_MAGIC: &[u8; 4] = b"E3DL";
const LINES_FILE_VERSION: u16 = 1;
const LINES_HEADER_BYTES: usize = 16;

/// 3D 线框的语义图层分类（与 2026-11-27 全链路线框规范 D1 及 `e3d-sdk::LineKind` 逐码一致）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// 参考网格线与圆弧（`REFGLN` / `REFGAR`）。
    Grid,
    /// 制图辅助线框（`AIDLIN` / `AIDCIR` / `AIDARC`）。
    DraftingAid,
    /// 地形等高线（`TRNCUR`）。
    Terrain,
    /// 结构/路由/控制节点记号（`SNOD` / `RNODE` / `CNODE`）。
    Node,
    /// 目录 `LINE`/`SLINE` 及无规格中心线（`CABLE`/`SCTN`/`GENSEC`/`STRFLT` 等）。
    Centreline,
}

impl LineKind {
    pub const ALL: [Self; 5] = [
        Self::Grid,
        Self::DraftingAid,
        Self::Terrain,
        Self::Node,
        Self::Centreline,
    ];

    pub fn from_noun(noun: &str) -> Self {
        match noun.trim().to_ascii_uppercase().as_str() {
            "REFGLN" | "REFGAR" => Self::Grid,
            "AIDLIN" | "AIDCIR" | "AIDARC" => Self::DraftingAid,
            "TRNCUR" => Self::Terrain,
            "SNOD" | "RNODE" | "CNODE" => Self::Node,
            _ => Self::Centreline,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::DraftingAid => "drafting_aid",
            Self::Terrain => "terrain",
            Self::Node => "node",
            Self::Centreline => "centreline",
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Grid => 0,
            Self::DraftingAid => 1,
            Self::Terrain => 2,
            Self::Node => 3,
            Self::Centreline => 4,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Grid),
            1 => Some(Self::DraftingAid),
            2 => Some(Self::Terrain),
            3 => Some(Self::Node),
            4 => Some(Self::Centreline),
            _ => None,
        }
    }

    pub fn from_str_name(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "grid" => Some(Self::Grid),
            "drafting_aid" => Some(Self::DraftingAid),
            "terrain" => Some(Self::Terrain),
            "node" => Some(Self::Node),
            "centreline" => Some(Self::Centreline),
            _ => None,
        }
    }
}

/// 线框二进制文件内容寻址键：覆盖独立域标签、`LineKind` 与全部端点浮点位模式。
pub fn baked_lines_id(kind: LineKind, points: &[f32]) -> String {
    let mut hash = Sha256::new();
    hash.update(BAKED_LINES_DOMAIN);
    hash.update([kind.code()]);
    hash.update((points.len() as u64).to_le_bytes());
    for value in points {
        hash.update(value.to_bits().to_le_bytes());
    }
    format!("e3d_lines_v1_{}", hex::encode(hash.finalize()))
}

/// 编码 `.lines` 二进制内容：16 字节定长头（`E3DL` + v1 + kind + segment_count + reserved）+ `segment_count * 6` 小端 `f32`。
pub fn encode_lines_bytes(kind: LineKind, points: &[f32]) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        points.len() % 6 == 0,
        "线段端点浮点长度 {} 不是 6 的倍数",
        points.len()
    );
    let segment_count = u32::try_from(points.len() / 6).context("线段数超出 u32 上限")?;
    let mut bytes = Vec::with_capacity(LINES_HEADER_BYTES + points.len() * 4);
    bytes.extend_from_slice(LINES_FILE_MAGIC);
    bytes.extend_from_slice(&LINES_FILE_VERSION.to_le_bytes());
    bytes.push(kind.code());
    bytes.push(0);
    bytes.extend_from_slice(&segment_count.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for value in points {
        bytes.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    Ok(bytes)
}

/// 解码 `.lines` 二进制内容，严格校验魔数、版本、分类码与字节长度。
pub fn decode_lines_bytes(bytes: &[u8]) -> anyhow::Result<(LineKind, Vec<f32>)> {
    if bytes.len() < LINES_HEADER_BYTES {
        bail!("lines 文件头不完整（仅 {} 字节）", bytes.len());
    }
    if &bytes[0..4] != LINES_FILE_MAGIC {
        bail!("lines 文件魔数非法");
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != LINES_FILE_VERSION {
        bail!("不支持的 lines 文件版本 {version}");
    }
    let kind = LineKind::from_code(bytes[6])
        .ok_or_else(|| anyhow::anyhow!("lines 文件 LineKind 码 {} 非法", bytes[6]))?;
    let segment_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let expected_payload = segment_count.checked_mul(24).context("lines 线段数溢出")?;
    let expected_len = LINES_HEADER_BYTES
        .checked_add(expected_payload)
        .context("lines 文件长度溢出")?;
    if bytes.len() != expected_len {
        bail!(
            "lines 文件字节数不符：实际 {}，期望 {}（{} 段）",
            bytes.len(),
            expected_len,
            segment_count
        );
    }
    let mut points = Vec::with_capacity(segment_count * 6);
    for chunk in bytes[LINES_HEADER_BYTES..].chunks_exact(4) {
        points.push(f32::from_bits(u32::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3],
        ])));
    }
    Ok((kind, points))
}

pub fn read_lines_file(path: &Path) -> anyhow::Result<(LineKind, Vec<f32>)> {
    let bytes = std::fs::read(path).with_context(|| format!("read lines {}", path.display()))?;
    decode_lines_bytes(&bytes).with_context(|| format!("decode lines {}", path.display()))
}

pub fn verify_content_addressed_lines(path: &Path, line_id: &str) -> anyhow::Result<()> {
    let Some(expected) = line_id.strip_prefix("e3d_lines_v1_") else {
        bail!("非法内容寻址 line_id: {line_id}");
    };
    let (kind, points) = read_lines_file(path)?;
    let actual = baked_lines_id(kind, &points);
    if actual.strip_prefix("e3d_lines_v1_") != Some(expected) {
        bail!(
            "{} 的内容摘要与它的 id 不符（算出来是 {actual}）",
            path.display()
        );
    }
    Ok(())
}

/// 原子写-校-修 `<meshes_dir>/<line_id>.lines`，与 [`ensure_mesh_file`] 同一条并发与损坏自愈纪律。
pub fn ensure_lines_file(
    path: &Path,
    kind: LineKind,
    points: &[f32],
) -> anyhow::Result<MeshWrite> {
    let expected_bytes = encode_lines_bytes(kind, points)?;
    if path.exists() {
        return match verify_lines_file(path, &expected_bytes) {
            Ok(()) => Ok(MeshWrite::Reused),
            Err(mismatch) => repair_lines_file(path, &expected_bytes, &mismatch),
        };
    }
    let parent = path.parent().context("lines 路径没有父目录")?;
    std::fs::create_dir_all(parent)?;
    let temp = stage_lines_file(parent, path, &expected_bytes)?;
    match publish_staged_file(&temp, path) {
        Ok(published) => {
            if published == Published::Linked {
                std::fs::remove_file(&temp)?;
            }
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            Ok(MeshWrite::Written)
        }
        Err(error) if path.exists() => {
            let _ = std::fs::remove_file(&temp);
            match verify_lines_file(path, &expected_bytes) {
                Ok(()) => Ok(MeshWrite::Reused),
                Err(mismatch) => repair_lines_file(
                    path,
                    &expected_bytes,
                    &mismatch.context(format!("并发写入胜者校验失败: {error}")),
                ),
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error).with_context(|| format!("发布 {}", path.display()))
        }
    }
}

fn verify_lines_file(path: &Path, expected_bytes: &[u8]) -> anyhow::Result<()> {
    let actual = std::fs::read(path).with_context(|| format!("read lines {}", path.display()))?;
    if actual != expected_bytes {
        bail!("{} 内容字节与内容寻址载荷不一致", path.display());
    }
    Ok(())
}

fn stage_lines_file(
    parent: &Path,
    path: &Path,
    bytes: &[u8],
) -> anyhow::Result<std::path::PathBuf> {
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("lines"),
        std::process::id(),
        TEMP_MESH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let write_res = (|| -> anyhow::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()
            .with_context(|| format!("落盘 {}", temp.display()))?;
        verify_lines_file(&temp, bytes)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

fn repair_lines_file(
    path: &Path,
    expected_bytes: &[u8],
    mismatch: &anyhow::Error,
) -> anyhow::Result<MeshWrite> {
    static LINE_REPAIRS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = LINE_REPAIRS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if verify_lines_file(path, expected_bytes).is_ok() {
        return Ok(MeshWrite::Reused);
    }
    log::warn!(
        "[lines] {} 与它的身份不符，原子重写: {mismatch:#}",
        path.display()
    );
    let parent = path.parent().context("lines 路径没有父目录")?;
    let temp = stage_lines_file(parent, path, expected_bytes)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        if verify_lines_file(path, expected_bytes).is_ok() {
            return Ok(MeshWrite::Reused);
        }
        return Err(error)
            .with_context(|| format!("重写 {}（原文件: {mismatch:#}）", path.display()));
    }
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    verify_lines_file(path, expected_bytes)
        .with_context(|| format!("{} 重写后校验失败", path.display()))?;
    Ok(MeshWrite::Repaired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_mesh_reader_preserves_legacy_archive_bytes_and_rejects_corruption() {
        // 旧格式里顶点是 glam 0.29 自带的 rkyv 实现归档的，归档类型就是 `Vec3` 本身：三个 f32、4 字节对齐。
        // glam 0.30 起那份实现换成了 rkyv 0.8，这里改用同布局的 `[f32; 3]` 来代表旧格式；「与 glam 派生的
        // 那份字节相同」这一层证据由 `tests/rkyv_layout_golden.rs` 的金标准接着守（升级前录的）。
        #[derive(rkyv::Archive, rkyv::Serialize)]
        struct LegacyMesh {
            indices: Vec<u32>,
            vertices: Vec<[f32; 3]>,
            normals: Vec<[f32; 3]>,
            wire_vertices: Vec<Vec<[f32; 3]>>,
            aabb: Option<parry3d::bounding_volume::Aabb>,
        }
        let arrays = |points: &[glam::Vec3]| -> Vec<[f32; 3]> {
            points.iter().map(|point| point.to_array()).collect()
        };
        let mut mesh = box_mesh();
        mesh.wire_vertices = vec![vec![glam::Vec3::new(-0.0, 2.5, -3.0)], vec![]];
        for with_aabb in [false, true] {
            let legacy = LegacyMesh {
                indices: mesh.indices.clone(),
                vertices: arrays(&mesh.vertices),
                normals: arrays(&mesh.normals),
                wire_vertices: mesh.wire_vertices.iter().map(|wire| arrays(wire)).collect(),
                aabb: if with_aabb { mesh.aabb.clone() } else { None },
            };
            let mut current = mesh.clone();
            current.aabb = legacy.aabb.clone();
            let bytes = rkyv::to_bytes::<_, 1024>(&legacy).unwrap();
            assert_eq!(
                bytes.as_slice(),
                current.ser_to_bytes(),
                "existing .mesh byte format must not change"
            );
            let loaded = PlantMesh::des_from_bytes(&bytes).unwrap();
            assert_eq!(loaded.indices, current.indices);
            assert!(vec3_buffers_bit_equal(&loaded.vertices, &current.vertices));
            assert_eq!(loaded.wire_vertices, current.wire_vertices);
            for end in 0..bytes.len() {
                // A prefix may accidentally form a different valid archive;
                // validation may accept it, but must never read outside input.
                let _ = PlantMesh::des_from_bytes(&bytes[..end]);
            }
            let mut unaligned = vec![0u8];
            unaligned.extend_from_slice(&bytes);
            assert_eq!(
                PlantMesh::des_from_bytes(&unaligned[1..]).unwrap().indices,
                current.indices
            );
        }
        for bytes in [b"".as_slice(), b"damaged", &[255u8; 256]] {
            assert!(PlantMesh::des_from_bytes(bytes).is_err());
        }
        let mut invalid_index = mesh.clone();
        invalid_index.indices[0] = u32::MAX;
        assert!(PlantMesh::des_from_bytes(&invalid_index.ser_to_bytes()).is_err());
        let mut invalid_offsets = mesh.ser_to_bytes();
        let root_start = invalid_offsets.len()
            - std::mem::size_of::<aios_core::shape::pdms_shape::ArchivedPlantMesh>();
        invalid_offsets[root_start..].fill(255);
        assert!(PlantMesh::des_from_bytes(&invalid_offsets).is_err());
    }

    fn box_mesh() -> PlantMesh {
        let solid =
            e3d_model::primitive_instance::canonical_primitive_mesh(PrimitiveMeshKey::BoxV1)
                .unwrap();
        crate::fast_model::manifold_csg::manifold_to_plant_mesh(&*solid)
    }

    #[test]
    fn baked_id_covers_vertices_normals_and_indices_exactly() {
        let mesh = box_mesh();
        let original = baked_mesh_id(&mesh);

        let mut vertex = mesh.clone();
        vertex.vertices[0].x = f32::from_bits(vertex.vertices[0].x.to_bits() ^ 1);
        assert_ne!(original, baked_mesh_id(&vertex));

        let mut normal = mesh.clone();
        normal.normals[0].x = f32::from_bits(normal.normals[0].x.to_bits() ^ 1);
        assert_ne!(original, baked_mesh_id(&normal));

        let mut index = mesh.clone();
        index.indices.swap(0, 1);
        assert_ne!(original, baked_mesh_id(&index));
    }

    /// 重启后重建队列的 mesh 账本走的就是这一条：文件得对着它自己的内容 id 站得住，
    /// 而不是拿「当前文件」当新基准——进程不在的时候文件才是最可能被改坏的。
    #[test]
    fn a_baked_mesh_must_still_hash_to_its_own_id() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let id = baked_mesh_id(&mesh);
        let path = dir.path().join(format!("{id}.mesh"));
        assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Written);
        verify_content_addressed_mesh(&path, &id).unwrap();

        let mut tampered = mesh.clone();
        tampered.vertices[0].x = f32::from_bits(tampered.vertices[0].x.to_bits() ^ 1);
        std::fs::remove_file(&path).unwrap();
        tampered.ser_to_file(&path).unwrap();
        let error = format!(
            "{:#}",
            verify_content_addressed_mesh(&path, &id).unwrap_err()
        );
        assert!(error.contains("内容摘要与它的 id 不符"), "{error}");

        // 图元那一档的短 id 从文件复原不出 PrimitiveMeshKey，只能放行。这是明写的边界，
        // 不是漏网：那些 id 由队列侧的字节摘要盯着「入册之后有没有变过」。
        verify_content_addressed_mesh(&path, &canonical_mesh_id(PrimitiveMeshKey::BoxV1, &mesh))
            .unwrap();
    }

    #[test]
    fn concurrent_publish_writes_once_and_every_writer_verifies_the_winner() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let path = path.clone();
                let mesh = mesh.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_mesh_file(&path, &mesh).unwrap()
                })
            })
            .collect::<Vec<_>>();
        let outcomes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == MeshWrite::Written)
                .count(),
            1
        );
        assert_eq!(
            PlantMesh::des_mesh_file(&path).unwrap().indices,
            mesh.indices
        );
        assert!(dir.path().read_dir().unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    /// 发布是「不存在才建」：目标已经在了就失败、不动它，临时文件留给调用方收；目标不在时临时名变成正式名。
    /// Windows 上走不覆盖的改名，其它平台走硬链接，两条路同一个约定。
    #[test]
    fn publishing_a_staged_file_never_replaces_an_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("winner.mesh");
        let temp = dir.path().join(".winner.mesh.1.0.tmp");

        std::fs::write(&temp, b"first").unwrap();
        let published = publish_staged_file(&temp, &target).unwrap();
        // Windows 上是改名，临时名随之消失；别的平台是硬链接，临时名留给调用方删。
        assert_eq!(
            published,
            if cfg!(windows) {
                Published::Renamed
            } else {
                Published::Linked
            }
        );
        assert_eq!(temp.exists(), published == Published::Linked);
        assert_eq!(std::fs::read(&target).unwrap(), b"first");

        let late = dir.path().join(".winner.mesh.1.1.tmp");
        std::fs::write(&late, b"second").unwrap();
        publish_staged_file(&late, &target).expect_err("目标已存在，发布必须失败");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"first",
            "先到的那一份原样留着"
        );
        assert_eq!(
            std::fs::read(&late).unwrap(),
            b"second",
            "后到的临时文件没被动过，留给调用方删"
        );
    }

    /// 许多线程同时烘焙：不同的网格各写各的、同一份网格只写一次，谁也不失败，目录里不留临时文件。
    /// 这是生成线程的真实形状（一个库几千到上万个网格文件，十几条线程一起往同一个目录写）。
    #[test]
    fn many_threads_publishing_distinct_and_shared_meshes_all_succeed() {
        const THREADS: usize = 16;
        const DISTINCT: usize = 24;
        let dir = tempfile::tempdir().unwrap();
        let meshes = (0..DISTINCT)
            .map(|index| {
                let mut mesh = box_mesh();
                mesh.vertices[0].x += index as f32;
                mesh
            })
            .collect::<Vec<_>>();
        let meshes = std::sync::Arc::new(meshes);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let handles = (0..THREADS)
            .map(|_| {
                let (barrier, meshes) = (barrier.clone(), meshes.clone());
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    barrier.wait();
                    meshes
                        .iter()
                        .map(|mesh| {
                            let path = dir.join(format!("{}.mesh", baked_mesh_id(mesh)));
                            ensure_mesh_file(&path, mesh).unwrap()
                        })
                        .filter(|outcome| *outcome == MeshWrite::Written)
                        .count()
                })
            })
            .collect::<Vec<_>>();
        let written = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .sum::<usize>();
        assert_eq!(written, DISTINCT, "每份网格恰好被写一次");
        let mut names = dir
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names.len(), DISTINCT, "目录里只有正式文件: {names:?}");
        for mesh in meshes.iter() {
            let path = dir.path().join(format!("{}.mesh", baked_mesh_id(mesh)));
            verify_content_addressed_mesh(&path, &baked_mesh_id(mesh)).unwrap();
        }
    }

    /// 名字就是内容：同名文件读不出、被截断、或换成了另一份合法网格，都原样重写回这一份，
    /// 之后就是普通复用（ADR-087 D3）。此前这三种都让这件几何报错失败、文件一直坏着。
    #[test]
    fn a_damaged_content_addressed_file_is_rewritten_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Written);
        let good = std::fs::read(&path).unwrap();

        let mut other = mesh.clone();
        other.vertices[0].x += 1.0;
        let damages: [(&str, Vec<u8>); 3] = [
            ("garbage", b"damaged".to_vec()),
            ("truncated", good[..good.len() / 2].to_vec()),
            ("another valid mesh", other.ser_to_bytes().to_vec()),
        ];
        for (label, bytes) in damages {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(
                ensure_mesh_file(&path, &mesh).unwrap(),
                MeshWrite::Repaired,
                "{label}"
            );
            verify_mesh_file(&path, &mesh).unwrap();
            assert_eq!(
                ensure_mesh_file(&path, &mesh).unwrap(),
                MeshWrite::Reused,
                "{label}: 修好之后就是普通复用"
            );
        }
        assert!(dir.path().read_dir().unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    /// 一批里许多元素共用一份坏掉的网格、同时烘焙：恰好一个重写，其余复核后复用，没人失败。
    #[test]
    fn concurrent_repairs_rewrite_once_and_nobody_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        std::fs::write(&path, b"damaged").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let outcomes = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let path = path.clone();
                let mesh = mesh.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_mesh_file(&path, &mesh).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == MeshWrite::Repaired)
                .count(),
            1,
            "{outcomes:?}"
        );
        verify_mesh_file(&path, &mesh).unwrap();
    }

    #[test]
    fn cache_verification_uses_the_same_float_bit_identity_as_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let mut expected = box_mesh();
        expected.vertices[0].x = -0.0;
        let mut wrong_zero = expected.clone();
        wrong_zero.vertices[0].x = 0.0;
        let path = dir
            .path()
            .join(format!("{}.mesh", baked_mesh_id(&expected)));
        wrong_zero.ser_to_file(&path).unwrap();
        assert_eq!(
            ensure_mesh_file(&path, &expected).unwrap(),
            MeshWrite::Repaired,
            "+0.0 与 -0.0 按位不同，不能当同一份复用"
        );
        assert_eq!(
            PlantMesh::des_mesh_file(&path).unwrap().vertices[0]
                .x
                .to_bits(),
            (-0.0f32).to_bits()
        );

        let mut nan_mesh = box_mesh();
        nan_mesh.normals[0].x = f32::from_bits(0x7fc0_0123);
        let nan_path = dir
            .path()
            .join(format!("{}.mesh", baked_mesh_id(&nan_mesh)));
        assert_eq!(
            ensure_mesh_file(&nan_path, &nan_mesh).unwrap(),
            MeshWrite::Written
        );
        assert_eq!(
            ensure_mesh_file(&nan_path, &nan_mesh).unwrap(),
            MeshWrite::Reused
        );
    }

    #[test]
    fn line_kind_classification_and_wire_codes_round_trip() {
        assert_eq!(LineKind::from_noun("REFGLN"), LineKind::Grid);
        assert_eq!(LineKind::from_noun("REFGAR"), LineKind::Grid);
        assert_eq!(LineKind::from_noun("AIDLIN"), LineKind::DraftingAid);
        assert_eq!(LineKind::from_noun("AIDCIR"), LineKind::DraftingAid);
        assert_eq!(LineKind::from_noun("AIDARC"), LineKind::DraftingAid);
        assert_eq!(LineKind::from_noun("TRNCUR"), LineKind::Terrain);
        assert_eq!(LineKind::from_noun("SNOD"), LineKind::Node);
        assert_eq!(LineKind::from_noun("RNODE"), LineKind::Node);
        assert_eq!(LineKind::from_noun("CNODE"), LineKind::Node);
        assert_eq!(LineKind::from_noun("ELBO"), LineKind::Centreline);
        for kind in LineKind::ALL {
            assert_eq!(LineKind::from_code(kind.code()), Some(kind));
            assert_eq!(LineKind::from_str_name(kind.as_str()), Some(kind));
        }
        assert_eq!(LineKind::from_code(99), None);
    }

    #[test]
    fn lines_file_round_trips_repairs_corruption_and_handles_concurrent_writes() {
        let dir = tempfile::tempdir().unwrap();
        let pts = vec![
            0.0f32, 1.0, 2.0, 100.0, 200.0, 300.0, -5.0, 0.0, 0.0, 5.0, 0.0, 0.0,
        ];
        let id_grid = baked_lines_id(LineKind::Grid, &pts);
        let id_terrain = baked_lines_id(LineKind::Terrain, &pts);
        assert!(is_valid_mesh_key(&id_grid));
        assert_ne!(id_grid, id_terrain, "摘要必须覆盖 LineKind");

        let path = dir.path().join(format!("{id_grid}.lines"));
        assert_eq!(
            ensure_lines_file(&path, LineKind::Grid, &pts).unwrap(),
            MeshWrite::Written
        );
        assert_eq!(
            ensure_lines_file(&path, LineKind::Grid, &pts).unwrap(),
            MeshWrite::Reused
        );
        verify_content_addressed_lines(&path, &id_grid).unwrap();
        let (kind, decoded) = read_lines_file(&path).unwrap();
        assert_eq!(kind, LineKind::Grid);
        assert_eq!(decoded, pts);

        // 损坏原地原子修复
        std::fs::write(&path, b"corrupted").unwrap();
        assert!(verify_content_addressed_lines(&path, &id_grid).is_err());
        assert_eq!(
            ensure_lines_file(&path, LineKind::Grid, &pts).unwrap(),
            MeshWrite::Repaired
        );
        verify_content_addressed_lines(&path, &id_grid).unwrap();

        // 并发发布只写一次
        let c_pts = vec![1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0];
        let c_id = baked_lines_id(LineKind::DraftingAid, &c_pts);
        let c_path = dir.path().join(format!("{c_id}.lines"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let outcomes: Vec<_> = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let c_path = c_path.clone();
                let c_pts = c_pts.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_lines_file(&c_path, LineKind::DraftingAid, &c_pts).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect();
        assert_eq!(
            outcomes.iter().filter(|o| **o == MeshWrite::Written).count(),
            1
        );
        verify_content_addressed_lines(&c_path, &c_id).unwrap();
    }
}
