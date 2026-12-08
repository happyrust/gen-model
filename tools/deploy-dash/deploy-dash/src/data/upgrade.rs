//! 自动升级的数据层（设计 7.1、7.2、7.6）：读来源包、算差、流式分块并发上传、逐台应用、回滚、代理升级、自动监听。
//!
//! 和 `remote.rs` 的关系：那边是「面板一直连着、后台轮询快照」的长连接客户端；这里是「一轮升级，
//! 做完就走」的一次性调用。两者用同一个 `http` 模块和同一套令牌，但互不干扰——升级不占面板的连接池，
//! 也不会被面板的重连退避拖住。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use deploy_dash_proto as proto;
use sha2::{Digest, Sha256};

use crate::http;

/// 一次调用的超时：预览要算 600 MB 的 sha，给足。
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(90);
const SHORT_TIMEOUT: Duration = Duration::from_secs(15);
/// 传一块的写/读超时（最大 8 MiB，慢链路上放宽）。
const CHUNK_IO_TIMEOUT: Duration = Duration::from_secs(180);
/// 应用一台最多等多久（停 + 换 + 起 + 检查，另叠加 wait_idle_secs）。
const APPLY_TIMEOUT: Duration = Duration::from_secs(2400);
/// 初始块大小 1 MiB、最小退让 256 KiB。
const INITIAL_CHUNK_BYTES: u64 = 1024 * 1024;
const MIN_CHUNK_BYTES: u64 = 256 * 1024;
/// 422 hash_mismatch 最大重传次数。
const MAX_HASH_RETRIES: u32 = 3;
/// 块超时/网络抖动单块重试次数。
const MAX_CHUNK_RETRIES: u32 = 3;
/// U6：盯 `release.json` 轮询间隔、稳定期去抖、忙时退避与最长重试窗口。
pub const WATCH_POLL_SECS: u64 = 5;
pub const WATCH_STABLE_SECS: u64 = 30;
pub const WATCH_BUSY_RETRY_SECS: u64 = 120;
pub const WATCH_BUSY_MAX_SECS: u64 = 1800;

/// 来源包（本机的一个目录，里面有 `release.json`；也可以是本机运行根扫出来的合成包）。
#[derive(Clone, Debug)]
pub struct Source {
    pub dir: PathBuf,
    pub release: proto::UpgradeReleaseId,
    pub components: Vec<proto::UpgradeComponent>,
    pub files: Vec<proto::UpgradeFile>,
    /// `release.json` 文件本身（装好以后原样放到 `<根>\release.json`）。
    pub release_json: proto::UpgradeReleaseJson,
    /// 清单文件的实际位置。`None` = `<dir>\release.json`；本机运行根扫出来的合成清单放在
    /// `<根>\run\gui\upgrade\local-release.json`（不覆盖服务器上真有的那份）。
    pub release_json_file: Option<PathBuf>,
}

/// 本机运行根里算「包内容」的顶层项（目录或文件）。其余（`run/`、`logs/`、`data/`……）不推。
pub const LOCAL_WHITELIST: [&str; 9] = ["bin", "www", "web", "schema", "config", "resource", "rs-server", "stack.ps1", "stack.default.toml"];
/// 本机运行根里明确不推的顶层项（白名单之外的常见目录，写出来是为了文档和单测）。
pub const LOCAL_EXCLUDED: [&str; 7] = ["run", "logs", "data", "work", "tmp", "stack.toml", "release.json"];

impl Source {
    /// 读一个来源包目录。缺 `release.json`、字段不全、文件对不上都是错误（带原因）。
    pub fn load(dir: impl Into<PathBuf>) -> Result<Source, String> {
        let dir = dir.into();
        let path = dir.join("release.json");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("读不了 {}：{e}", path.display()))?;
        let value: proto::serde_json::Value = proto::serde_json::from_str(&text).map_err(|e| format!("{} 不是 JSON：{e}", path.display()))?;
        let get = |k: &str| value.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let release = proto::UpgradeReleaseId {
            name: get("name"),
            version: get("version"),
            channel: get("channel"),
            created_at: get("created_at"),
        };
        if release.version.is_empty() {
            return Err(format!("{} 里没有 version：不像发布包的清单", path.display()));
        }
        let components: Vec<proto::UpgradeComponent> = value
            .get("components")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        Some(proto::UpgradeComponent {
                            id: c.get("id")?.as_str()?.to_string(),
                            title: c.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            version: c.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            path: c.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            sha256: c.get("sha256").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            dirty: c.get("dirty").and_then(|v| v.as_bool()).unwrap_or(false),
                            bytes: c.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let files: Vec<proto::UpgradeFile> = value
            .get("files")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| {
                        Some(proto::UpgradeFile {
                            path: f.get("path")?.as_str()?.to_string(),
                            bytes: f.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                            sha256: f.get("sha256").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if files.is_empty() {
            return Err(format!("{} 里的 files 是空的：这个包没有文件清单", path.display()));
        }
        let release_json = proto::UpgradeReleaseJson { bytes: text.len() as u64, sha256: sha256_hex(text.as_bytes()) };
        Ok(Source { dir, release, components, files, release_json, release_json_file: None })
    }

    /// 扫本机正在跑的那套目录，合成一份来源包（`channel = "local"`）。
    ///
    /// 白名单顶层项见 [`LOCAL_WHITELIST`]；`run/`、`logs/`、`data/` 这些运行时目录不推。
    /// 合成清单写到 `<根>\run\gui\upgrade\local-release.json`（不动 `<根>\release.json`），
    /// 由它替换服务器上那份 `release.json`，让 `installed_manifest` 拿到新基线、不反复重推。
    pub fn scan_local(root: impl Into<PathBuf>) -> Result<Source, String> {
        let root = root.into();
        if !root.is_dir() {
            return Err(format!("本机运行根不存在：{}", root.display()));
        }
        let mut files: Vec<proto::UpgradeFile> = Vec::new();
        // 顶层项 -> (字节数合计, 该顶层下所有 (路径, sha256) 排序后拼起来再算的 sha256 依据)
        let mut groups: Vec<(String, u64, Vec<(String, String)>)> = Vec::new();
        for top in LOCAL_WHITELIST {
            let base = root.join(top);
            if !base.exists() {
                continue;
            }
            let mut group_files: Vec<(String, String)> = Vec::new();
            let mut bytes_total = 0u64;
            if base.is_file() {
                let sha = sha256_file(&base).ok_or_else(|| format!("读不了 {}", base.display()))?;
                let len = std::fs::metadata(&base).map(|m| m.len()).unwrap_or(0);
                files.push(proto::UpgradeFile { path: top.to_string(), bytes: len, sha256: sha.clone() });
                group_files.push((top.to_string(), sha));
                bytes_total += len;
            } else {
                for entry in walk_files(&base)? {
                    let rel = rel_path_of(&root, &entry)?;
                    let sha = sha256_file(&entry).ok_or_else(|| format!("读不了 {}", entry.display()))?;
                    let len = std::fs::metadata(&entry).map(|m| m.len()).unwrap_or(0);
                    files.push(proto::UpgradeFile { path: rel.clone(), bytes: len, sha256: sha.clone() });
                    group_files.push((rel, sha));
                    bytes_total += len;
                }
            }
            group_files.sort();
            groups.push(((*top).to_string(), bytes_total, group_files));
        }
        if files.is_empty() {
            return Err(format!("{} 里没有可推的内容（白名单：{}）", root.display(), LOCAL_WHITELIST.join("、")));
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let components: Vec<proto::UpgradeComponent> = groups
            .iter()
            .map(|(id, bytes, group_files)| {
                let mut hasher = Sha256::new();
                for (path, sha) in group_files {
                    hasher.update(path.as_bytes());
                    hasher.update(b"\0");
                    hasher.update(sha.as_bytes());
                    hasher.update(b"\n");
                }
                let sha256: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
                proto::UpgradeComponent {
                    id: id.clone(),
                    title: id.clone(),
                    // 本机目录没有发布版本号：留空，方向判定退回 sha256 差异（同内容 = 同版本）
                    version: String::new(),
                    path: id.clone(),
                    sha256,
                    dirty: true,
                    bytes: *bytes,
                }
            })
            .collect();
        let release = proto::UpgradeReleaseId {
            name: "本机运行包".into(),
            version: "local".into(),
            channel: "local".into(),
            created_at: local_now_iso(),
        };
        let text = local_release_json(&release, &components, &files);
        let json_path = local_release_path(&root);
        if let Some(dir) = json_path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
        }
        std::fs::write(&json_path, &text).map_err(|e| format!("写不了 {}：{e}", json_path.display()))?;
        let release_json = proto::UpgradeReleaseJson { bytes: text.len() as u64, sha256: sha256_hex(text.as_bytes()) };
        Ok(Source { dir: root, release, components, files, release_json, release_json_file: Some(json_path) })
    }

    /// 清单文件的实际位置（普通来源包是 `<dir>\release.json`，合成包是 `run\gui\upgrade\local-release.json`）。
    pub fn release_json_path(&self) -> PathBuf {
        self.release_json_file.clone().unwrap_or_else(|| self.dir.join("release.json"))
    }

    /// 一个文件在来源包里的绝对路径（`path` 是相对路径，用 `/` 分隔）。
    pub fn file_path(&self, rel: &str) -> PathBuf {
        let mut p = self.dir.clone();
        for seg in rel.split('/') {
            p.push(seg);
        }
        p
    }

    /// 清单里所有内容（按 sha256 去重）和字节数：`release.json` 和代理 exe 也算。
    pub fn wanted(&self, agent: Option<&proto::UpgradeAgentExe>) -> BTreeMap<String, u64> {
        let mut out: BTreeMap<String, u64> = BTreeMap::new();
        for f in &self.files {
            out.insert(f.sha256.clone(), f.bytes);
        }
        out.insert(self.release_json.sha256.clone(), self.release_json.bytes);
        if let Some(a) = agent {
            out.insert(a.sha256.clone(), a.bytes);
        }
        out
    }

    /// 清单里每个文件都在、字节数都对得上（设计 7.6「清单里的文件都在并且大小都对」）。
    pub fn verify(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for f in &self.files {
            let p = self.file_path(&f.path);
            match std::fs::metadata(&p) {
                Ok(md) if md.len() == f.bytes => {}
                Ok(md) => problems.push(format!("{}：清单说 {} 字节，实际 {}", f.path, f.bytes, md.len())),
                Err(_) => problems.push(format!("{}：来源包里没有这个文件", f.path)),
            }
        }
        problems
    }
}

/// 一台服务器在面板这边怎么连（地址、端口、令牌、升级密钥）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub token: String,
    /// 升级密钥的明文（64 位十六进制）；没有就是这台没配升级。
    pub upgrade_key: String,
    pub auto_upgrade: bool,
}

impl Target {
    fn headers<'a>(&self, extra: &'a [(&'a str, String)]) -> Vec<(&'a str, String)> {
        let mut out: Vec<(&'a str, String)> = vec![(proto::HEADER_CLIENT, client_id()), ("Authorization", format!("Bearer {}", self.token))];
        out.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
        out
    }
}

fn client_id() -> String {
    let pick = |k: &str| std::env::var(k).unwrap_or_default();
    format!("{}\\{}", pick("COMPUTERNAME"), pick("USERNAME")).chars().filter(|c| !c.is_control()).collect()
}

/// 一次请求的结果（升级这边的简化版）。
#[derive(Debug)]
pub enum Reply {
    Ok(String),
    /// 401。
    Denied,
    /// 别的状态码 + 代理给的错误码、话、以及原始应答体（供 409 解析 `UpgradeBlobAck`）。
    Refused { status: u16, code: String, message: String, raw_body: String },
    /// 连不上、超时。
    Down(String),
}

impl Reply {
    fn refusal(r: &http::Resp) -> Reply {
        match proto::decode::<proto::ErrorBody>(&r.body) {
            Ok(e) => Reply::Refused { status: r.status, code: e.error, message: e.message, raw_body: r.body.clone() },
            Err(_) => Reply::Refused {
                status: r.status,
                code: String::new(),
                message: r.body.trim().chars().take(200).collect(),
                raw_body: r.body.clone(),
            },
        }
    }

    fn text(&self) -> String {
        match self {
            Reply::Ok(_) => "ok".into(),
            Reply::Denied => "令牌不对（401）".into(),
            Reply::Refused { status, code, message, .. } => {
                if code.is_empty() { format!("HTTP {status}：{message}") } else { format!("HTTP {status} {code}：{message}") }
            }
            Reply::Down(why) => why.clone(),
        }
    }
}

fn call_bytes_io(
    t: &Target,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    headers: &[(&str, String)],
    write_timeout: Duration,
    read_timeout: Duration,
) -> Reply {
    let h = t.headers(headers);
    match http::request_bytes_to_io(method, &t.host, t.port, path, body, &h, write_timeout, read_timeout) {
        Ok(r) if r.status == 401 => Reply::Denied,
        Ok(r) if r.ok() => Reply::Ok(r.body),
        Ok(r) => Reply::refusal(&r),
        Err(e) => Reply::Down(format!("{e:#}")),
    }
}

fn call(t: &Target, method: &str, path: &str, body: Option<&str>, headers: &[(&str, String)], timeout: Duration) -> Reply {
    call_bytes_io(t, method, path, body.map(str::as_bytes), headers, timeout, timeout)
}

fn get_json<T: proto::serde::de::DeserializeOwned>(t: &Target, path: &str) -> Result<T, String> {
    match call(t, "GET", path, None, &[], PREVIEW_TIMEOUT) {
        Reply::Ok(body) => proto::decode::<T>(&body),
        other => Err(other.text()),
    }
}

/// 一台怎么发（设计 7.2「只传这台没有的」）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SendMode {
    /// 交整份清单，传这台说缺的内容。
    #[default]
    Full,
    /// 文件没有要换的，只是代理 exe 不一样：只发代理 exe。
    AgentOnly,
    /// 这台的代理是老版本——清单里的内容它全都要，不管盘上有没有。先只发代理 exe 把它换成新的，
    /// 换好再交清单，这时只用传有变化的文件。
    AgentFirst,
    /// 文件没有要换的，代理也不用换：什么都不发。
    Nothing,
}

/// 一台的预览结果（设计 7.2「预览」）。
#[derive(Clone, Debug)]
pub struct Preview {
    pub target: Target,
    pub inventory: proto::UpgradeInventory,
    /// 要换的部件。
    pub components: Vec<String>,
    /// 本机算出来的计划（字段与 `/manifest` 回的 `UpgradePlan` 一致）。
    pub plan: proto::UpgradePlan,
    /// 要传的字节数（按内容去重）。
    pub upload_bytes: u64,
    pub needs_stop: bool,
    /// 本机改过的文件。
    pub modified: Vec<String>,
    /// 只有目标 `kind == "headless"` 且 sha256 不同时才有值；`panel` 时为 `None` 并写入 `agent_note`。
    pub effective_agent: Option<proto::UpgradeAgentExe>,
    /// 关于代理升级的提示（如 `panel` 自动跳过）。
    pub agent_note: Option<String>,
    /// 来源包相对这台已装包的方向（组件 semver 为主，同版本看 sha256）。
    pub order: proto::ReleaseOrder,
    /// 不勾选的原因（空 = 可以升）。
    pub blocked: Vec<String>,
    /// 怎么发（见 [`SendMode`]）。
    pub send: SendMode,
    /// 这台的代理是不是「盘上已经有的内容不要」（`/v1/info` 的 `caps` 里有 `upgrade.skip_installed`）。
    /// 老代理不是：交了整份清单，里面的内容它全都要。
    pub skips_installed: bool,
    /// 整份清单的内容（按内容去重）一共多少字节：老代理照整份清单发时要传这么多。
    pub full_bytes: u64,
}

impl Preview {
    pub fn can_upgrade(&self) -> bool {
        self.blocked.is_empty()
    }

    /// 「怎么发」的一句说明；照常交清单、没有要特别交代的时候是 `None`。
    pub fn send_note(&self) -> Option<String> {
        let mb = |bytes: u64| format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0));
        match self.send {
            SendMode::AgentOnly => Some("文件没有要换的，只发代理程序".into()),
            SendMode::AgentFirst => Some(format!(
                "这台的代理是老版本，照整份清单发要传 {}；先只发新代理把它换上，再传有变化的文件",
                mb(self.full_bytes)
            )),
            SendMode::Nothing => Some("文件和代理都没有要换的，什么都不用发".into()),
            SendMode::Full if !self.skips_installed && self.upload_bytes > 0 => Some("这台的代理是老版本，清单里的内容它全都要（盘上已经有的也要传）".into()),
            SendMode::Full => None,
        }
    }
}

/// 预览里不碰网络的那一半：来源包对着这台的现状，要换什么、怎么发、要传多少。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Diff {
    add: u32,
    replace: u32,
    delete: u32,
    kept_modified: Vec<String>,
    conflicts: Vec<String>,
    /// 本机改过的文件（不管包改没改它）。
    modified: Vec<String>,
    needs_stop: bool,
    send: SendMode,
    upload_bytes: u64,
    full_bytes: u64,
}

/// 照 deploy-agent 的 5.2 判定表算差，再定怎么发、要传多少（设计 7.2）。
///
/// - `agent`：这次要给这台换的代理 exe；不用换就是 `None`。
/// - `skips_installed`：这台的代理会不会只要它盘上没有的内容（[`proto::CAP_UPGRADE_SKIP_INSTALLED`]）。
///
/// 要传多少是估的（代理内容库里以前传过的这边看不到），只会估多；实际以交清单时代理回的 `missing_bytes` 为准。
fn diff_against(src: &Source, inventory: &proto::UpgradeInventory, agent: Option<&proto::UpgradeAgentExe>, skips_installed: bool) -> Diff {
    let installed: BTreeMap<&str, &proto::UpgradeInventoryFile> = inventory.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let new_paths: HashSet<&str> = src.files.iter().map(|f| f.path.as_str()).collect();
    // 盘上（已装清单的那些路径）现在有的内容：要的内容盘上别处正好有，新代理自己复制，不用传
    let on_disk: HashSet<&str> = inventory
        .files
        .iter()
        .filter(|f| f.state != proto::UpgradeFileState::Missing && !f.sha256.is_empty())
        .map(|f| f.sha256.as_str())
        .collect();

    let mut d = Diff::default();
    // 要换上去（或者另存一份）的内容，按内容去重
    let mut changed: BTreeMap<&str, u64> = BTreeMap::new();
    for f in &src.files {
        match installed.get(f.path.as_str()) {
            // 不在已装清单里：放上去
            None => {
                d.add += 1;
                changed.insert(&f.sha256, f.bytes);
                d.needs_stop |= !lower_web(&f.path);
            }
            Some(cur) => match cur.state {
                // 已装清单里有、盘上没了：放回去
                proto::UpgradeFileState::Missing => {
                    d.add += 1;
                    changed.insert(&f.sha256, f.bytes);
                    d.needs_stop |= !lower_web(&f.path);
                }
                // 盘上已经是这份内容
                _ if cur.sha256 == f.sha256 => {}
                proto::UpgradeFileState::Modified => {
                    // 本机改过。包没改它（新旧清单里是同一份）就留着不动，什么都不用传；包也改了才算冲突（新版另存一份，要传）。
                    // 老代理不报已装清单里记的是什么（`installed_sha256` 是空串）：分不清，按冲突算。
                    d.modified.push(f.path.clone());
                    if !cur.installed_sha256.is_empty() && cur.installed_sha256 == f.sha256 {
                        d.kept_modified.push(f.path.clone());
                    } else {
                        d.conflicts.push(f.path.clone());
                        changed.insert(&f.sha256, f.bytes);
                    }
                }
                _ => {
                    d.replace += 1;
                    changed.insert(&f.sha256, f.bytes);
                    d.needs_stop |= !lower_web(&f.path);
                }
            },
        }
    }
    for f in &inventory.files {
        if f.state == proto::UpgradeFileState::Modified && !d.modified.contains(&f.path) {
            d.modified.push(f.path.clone());
        }
        if !new_paths.contains(f.path.as_str()) {
            match f.state {
                proto::UpgradeFileState::Same => {
                    d.delete += 1;
                    d.needs_stop |= !lower_web(&f.path);
                }
                proto::UpgradeFileState::Modified => d.kept_modified.push(f.path.clone()),
                _ => {}
            }
        }
    }
    d.kept_modified.sort();
    d.conflicts.sort();

    let nothing_to_swap = d.add + d.replace + d.delete == 0;
    d.send = if nothing_to_swap {
        if agent.is_some() {
            SendMode::AgentOnly
        } else if skips_installed {
            // 交清单不花上传量，让代理自己判一遍（它回 `nothing_to_do`）
            SendMode::Full
        } else {
            SendMode::Nothing
        }
    } else if skips_installed || agent.is_none() {
        SendMode::Full
    } else {
        SendMode::AgentFirst
    };

    // 带 `upgrade.skip_installed` 的代理收到整份清单后会要的：有变化的内容，加上 `release.json`（盘上那份不是它时；
    // 老代理不报它的 sha256，当作要传），去掉盘上别处已经有的
    let mut wanted: BTreeMap<&str, u64> = changed;
    if inventory.release_json_sha256 != src.release_json.sha256 {
        wanted.insert(&src.release_json.sha256, src.release_json.bytes);
    }
    let agent_sha = agent.map(|a| a.sha256.as_str()).unwrap_or("");
    let agent_bytes = agent.map(|a| a.bytes).unwrap_or(0);
    let files_bytes: u64 = wanted.iter().filter(|(sha, _)| !on_disk.contains(*sha) && **sha != agent_sha).map(|(_, bytes)| *bytes).sum();
    d.full_bytes = src.wanted(agent).values().sum();
    d.upload_bytes = match d.send {
        SendMode::Nothing => 0,
        // 只含代理 exe 的会话：新代理发现盘上有同一份就自己复制，老代理要传
        SendMode::AgentOnly if skips_installed && on_disk.contains(agent_sha) => 0,
        SendMode::AgentOnly => agent_bytes,
        // 先发代理 exe（老代理，照传），换好以后交清单只传有变化的
        SendMode::AgentFirst => agent_bytes + files_bytes,
        SendMode::Full if skips_installed => files_bytes + if on_disk.contains(agent_sha) { 0 } else { agent_bytes },
        // 老代理、这次又不换代理：清单里的内容它全都要
        SendMode::Full => d.full_bytes,
    };
    d
}

/// 预览一台：先核对 `/v1/info` `caps` 含 `upgrade.v1`，再问现状并按 5.2 算差。
pub fn preview(t: &Target, src: &Source, agent: Option<&proto::UpgradeAgentExe>) -> Preview {
    let empty_preview = |blocked: Vec<String>| Preview {
        target: t.clone(),
        inventory: proto::UpgradeInventory::default(),
        components: Vec::new(),
        plan: proto::UpgradePlan::default(),
        upload_bytes: 0,
        needs_stop: false,
        modified: Vec::new(),
        effective_agent: None,
        agent_note: None,
        order: proto::ReleaseOrder::Newer,
        blocked,
        send: SendMode::Full,
        skips_installed: false,
        full_bytes: 0,
    };

    let info: proto::AgentInfo = match get_json(t, proto::paths::INFO) {
        Ok(i) => i,
        Err(e) => return empty_preview(vec![format!("连不上：{e}")]),
    };
    if !info.caps.iter().any(|c| c == proto::CAP_UPGRADE) {
        return empty_preview(vec!["这台的代理不支持升级（缺少 upgrade.v1 能力）".into()]);
    }
    let skips_installed = info.caps.iter().any(|c| c == proto::CAP_UPGRADE_SKIP_INSTALLED);

    let inventory: proto::UpgradeInventory = match get_json(t, "/v1/upgrade/inventory?files=1") {
        Ok(v) => v,
        Err(e) => return empty_preview(vec![format!("连不上：{e}")]),
    };

    let mut blocked = Vec::new();
    // 免密钥是缺省：只有「这台要求密钥而面板没填」或者「填了但对不上」才拦
    if !t.upgrade_key.trim().is_empty() && !inventory.key_id.is_empty() && !inventory.key_id.eq_ignore_ascii_case(&key_id_of(&t.upgrade_key)) {
        blocked.push(format!("升级密钥对不上（这台是 {}）", inventory.key_id));
    }
    if !inventory.managed {
        blocked.push("不是发布包装出来的部署".into());
    }
    if !inventory.accept_channels.is_empty() && !inventory.accept_channels.iter().any(|c| c == &src.release.channel) {
        let ch = if src.release.channel.is_empty() { "（未标渠道）" } else { src.release.channel.as_str() };
        blocked.push(format!("这台只收这些渠道的包：{}（来源是 {ch}）", inventory.accept_channels.join("、")));
    }
    if !inventory.accept_dirty && src.components.iter().any(|c| c.dirty) {
        blocked.push("这台不收带 dirty 的包（有部件是用没提交的代码编的）".into());
    }
    if inventory.busy.job_id.is_some() {
        blocked.push("在忙（有任务在跑）".into());
    }
    // 方向判定：组件 semver 为主，同版本看 sha256（`created_at` 只进文案，不挡升级）
    let order = match &inventory.release {
        Some(cur) => proto::compare_release(&src.release, &src.components, cur, &inventory.components),
        // 这台还没有已装清单（不是发布包的情况前面已经拦下）：当作要装新的
        None => proto::ReleaseOrder::Newer,
    };
    match order {
        proto::ReleaseOrder::Newer => {}
        // 同版本、同内容：不拦，照推；代理会回 `nothing_to_do` 且不动服务（e2e 的「再推同版本」就走这条）
        proto::ReleaseOrder::Same => {}
        proto::ReleaseOrder::Older => blocked.push(format!(
            "来源包比这台装的旧（这台是 {}，来源是 {}）",
            inventory.release.as_ref().map(|r| r.version.clone()).unwrap_or_default(),
            src.release.version
        )),
    }

    // 仅当目标 agent_exe.kind == "headless" 时才携带升级代理 exe
    let (effective_agent, agent_note) = match (agent, &inventory.agent_exe) {
        (Some(pkg_a), Some(cur_a)) if cur_a.kind == proto::agent_kind::HEADLESS => {
            if cur_a.sha256 != pkg_a.sha256 {
                (Some(pkg_a.clone()), None)
            } else {
                (None, None)
            }
        }
        (Some(_), Some(cur_a)) if cur_a.kind == proto::agent_kind::PANEL => (
            None,
            Some("目标代理为 panel 身份（跟面板 exe 一起更新），自动跳过代理升级".into()),
        ),
        (Some(_), Some(cur_a)) => (
            None,
            Some(format!("目标代理类型为 {}（不是 headless），跳过代理升级", cur_a.kind)),
        ),
        _ => (None, None),
    };

    // 算差（与 deploy-agent 5.2 判定表一致），定怎么发、要传多少
    let diff = diff_against(src, &inventory, effective_agent.as_ref(), skips_installed);

    let components: Vec<String> = src
        .components
        .iter()
        .filter(|c| {
            let old = inventory.components.iter().find(|o| o.id == c.id);
            !old.is_some_and(|o| o.sha256 == c.sha256 && o.version == c.version)
        })
        .map(|c| c.id.clone())
        .collect();
    let plan = proto::UpgradePlan {
        add: diff.add,
        replace: diff.replace,
        delete: diff.delete,
        kept_modified: diff.kept_modified,
        conflicts: diff.conflicts,
        components_changed: components.clone(),
        needs_stop: diff.needs_stop,
        agent_changes: effective_agent.is_some(),
        disk_needed_bytes: diff.upload_bytes.saturating_mul(2),
        disk_free_bytes: inventory.disk_free_bytes,
    };
    Preview {
        target: t.clone(),
        inventory,
        components,
        plan,
        upload_bytes: diff.upload_bytes,
        needs_stop: diff.needs_stop,
        modified: diff.modified,
        effective_agent,
        agent_note,
        order,
        blocked,
        send: diff.send,
        skips_installed,
        full_bytes: diff.full_bytes,
    }
}

fn lower_web(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("web/") || lower.starts_with("www/") || (!lower.contains('/') && (lower.ends_with(".md") || lower.ends_with(".txt")))
}

/// 升级密钥的指纹（32 字节的 sha256 前 8 位十六进制），和代理算的一样。
pub fn key_id_of(hex_key: &str) -> String {
    match decode_hex(hex_key) {
        Some(bytes) => {
            let h = Sha256::digest(&bytes);
            h.iter().take(4).map(|b| format!("{b:02x}")).collect()
        }
        None => String::new(),
    }
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    if t.len() % 2 != 0 || t.len() != 64 {
        return None;
    }
    let mut out = Vec::with_capacity(t.len() / 2);
    for chunk in t.as_bytes().chunks(2) {
        out.push(u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?);
    }
    Some(out)
}

/// 算一段内容的 sha256。
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// 算一个文件的 sha256（流式读取，不把几百 MB 全读进内存）。
pub fn sha256_file(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// 递归列出一个目录下的所有文件（不跟符号链接、跳过读不了的项）。
fn walk_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("列不了 {}：{e}", d.display()))?;
        for entry in entries.flatten() {
            let p = entry.path();
            let md = match std::fs::symlink_metadata(&p) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if md.file_type().is_symlink() {
                continue;
            }
            if md.is_dir() {
                stack.push(p);
            } else if md.is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// `root` 下的相对路径，用 `/` 分隔（和 `release.json` 里的写法一致）。
fn rel_path_of(root: &Path, full: &Path) -> Result<String, String> {
    let rel = full.strip_prefix(root).map_err(|_| format!("{} 不在 {} 下面", full.display(), root.display()))?;
    Ok(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
}

/// 合成清单的 JSON（和发布包同一个形状，`channel = "local"`、`dirty = true`）。
fn local_release_json(rel: &proto::UpgradeReleaseId, comps: &[proto::UpgradeComponent], files: &[proto::UpgradeFile]) -> String {
    let comps_json: Vec<String> = comps
        .iter()
        .map(|c| {
            format!(
                r#"{{"id":{},"title":{},"version":{},"path":{},"sha256":{},"dirty":{},"bytes":{}}}"#,
                json_str(&c.id),
                json_str(&c.title),
                json_str(&c.version),
                json_str(&c.path),
                json_str(&c.sha256),
                c.dirty,
                c.bytes
            )
        })
        .collect();
    let files_json: Vec<String> = files
        .iter()
        .map(|f| format!(r#"{{"path":{},"bytes":{},"sha256":{}}}"#, json_str(&f.path), f.bytes, json_str(&f.sha256)))
        .collect();
    format!(
        r#"{{"name":{},"version":{},"channel":{},"created_at":{},"components":[{}],"files":[{}]}}"#,
        json_str(&rel.name),
        json_str(&rel.version),
        json_str(&rel.channel),
        json_str(&rel.created_at),
        comps_json.join(","),
        files_json.join(",")
    )
}

/// JSON 字符串字面量（只处理本模块会写的值：路径、版本、时间）。
fn json_str(s: &str) -> String {
    proto::serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// 现在的时间，ISO 8601 带本地时区（`2026-11-16T10:00:00+08:00`）。拿不到时区就写 UTC。
fn local_now_iso() -> String {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => {
            let secs = d.as_secs() as i64;
            let (y, mo, da, h, mi, se) = civil_from_secs(secs);
            format!("{y:04}-{mo:02}-{da:02}T{h:02}:{mi:02}:{se:02}Z")
        }
        Err(_) => "1970-01-01T00:00:00Z".to_string(),
    }
}

/// Unix 秒 → UTC 年月日时分秒。
fn civil_from_secs(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, se) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, h, mi, se)
}

/// 面板 exe 旁边那份配套代理（`deploy-dash-agent.exe`）。没有就不升代理。
pub fn agent_exe_beside_panel() -> Option<proto::UpgradeAgentExe> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let path = dir.join("deploy-dash-agent.exe");
    let bytes = std::fs::metadata(&path).ok()?.len();
    let sha = sha256_file(&path)?;
    Some(proto::UpgradeAgentExe {
        kind: proto::agent_kind::HEADLESS.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        sha256: sha,
        bytes,
    })
}

/// 从 exe 往上最多找几层 `stack.ps1`。
const LOCAL_ROOT_UPWARD_LEVELS: usize = 6;

/// 定「本机正在运行的那套目录」，三级：
///
/// 1. `--stack-root` / 调用方给的参数（`stack_root_arg`）；
/// 2. exe 旁边的 `deploy-dash.real.toml` 里的 `stack_root = "…"`（`real_toml` 给了才读）；
/// 3. 从 `exe_dir` 向上最多 [`LOCAL_ROOT_UPWARD_LEVELS`] 层找 `stack.ps1`。
///
/// 都找不到就是 `None`（调用方据此报「要给 --source」）。
pub fn resolve_local_root(exe_dir: &Path, stack_root_arg: Option<&Path>, real_toml: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = stack_root_arg.filter(|p| !p.as_os_str().is_empty()) {
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(toml) = real_toml {
        if let Some(p) = stack_root_from_real_toml(toml) {
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    let mut dir = Some(exe_dir);
    for _ in 0..LOCAL_ROOT_UPWARD_LEVELS {
        let Some(d) = dir else { break };
        if d.join("stack.ps1").is_file() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// 读 `deploy-dash.real.toml` 的 `stack_root = "…"`（和 `main.rs` 同一套最简解析）。
fn stack_root_from_real_toml(path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().find_map(|l| {
        let l = l.split('#').next()?.trim();
        let (k, v) = l.split_once('=')?;
        (k.trim() == "stack_root").then(|| PathBuf::from(v.trim().trim_matches('"').trim_matches('\'')))
    })
}

/// 合成清单放在 `<根>\run\gui\upgrade\local-release.json`。
pub fn local_release_path(root: &Path) -> PathBuf {
    root.join("run").join("gui").join("upgrade").join("local-release.json")
}

/// 解析来源包，三级：`source_dir`（填了就用它）→ 本机运行根（扫出来合成一份）→ 报错。
///
/// `exe_dir` 是面板 exe 所在目录，用来定本机运行根（见 [`resolve_local_root`]）。
pub fn resolve_source(source_dir: Option<&Path>, exe_dir: &Path, stack_root_arg: Option<&Path>) -> Result<Source, String> {
    if let Some(dir) = source_dir.filter(|d| !d.as_os_str().is_empty()) {
        return Source::load(dir);
    }
    let real_toml = exe_dir.join("deploy-dash.real.toml");
    let real_toml = real_toml.is_file().then_some(real_toml);
    let root = resolve_local_root(exe_dir, stack_root_arg, real_toml.as_deref()).ok_or_else(|| {
        format!("没给来源包目录，也没找到本机运行根（exe 往上 {LOCAL_ROOT_UPWARD_LEVELS} 层没有 stack.ps1）：填一个来源包目录，或用 --stack-root 指定")
    })?;
    Source::scan_local(&root)
}

/// HMAC-SHA256 签名（和代理 `upgrade_key::UpgradeKey::sign` 同一套文本）。
pub fn sign(hex_key: &str, use_: &str, nonce: &str, body_sha256: &str) -> Result<String, String> {
    use hmac::Mac;
    let key = decode_hex(hex_key).ok_or("升级密钥要是 64 位十六进制")?;
    let text = proto::sign_text(use_, nonce, body_sha256);
    let mut mac = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&key).map_err(|e| format!("{e}"))?;
    mac.update(text.as_bytes());
    Ok(mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect())
}

// ───────────────────────── 传内容 ─────────────────────────

/// 一台的传输状态。
#[derive(Clone, Debug, Default)]
pub struct Transfer {
    pub sent_bytes: u64,
    pub total_bytes: u64,
    /// 出错原因（空 = 进行中或成功）。
    pub error: String,
    pub done: bool,
    pub plan: Option<proto::UpgradePlan>,
}

/// 开会话 + 交清单 + 传内容（流式读取分块、自适应块大小、409 回退 `sent_bytes`、422 最多重传 3 次）。
pub fn transfer(
    t: &Target,
    src: &Source,
    agent: Option<&proto::UpgradeAgentExe>,
    on_progress: impl FnMut(&Transfer),
) -> Result<(String, Transfer), String> {
    let manifest = proto::UpgradeManifest {
        release: Some(src.release.clone()),
        components: src.components.clone(),
        files: src.files.clone(),
        release_json: Some(src.release_json.clone()),
        agent: agent.cloned(),
    };
    transfer_manifest(t, Some(src), agent, &manifest, on_progress)
}

/// 仅上传代理 exe（不换发布包）。
pub fn transfer_agent_only(
    t: &Target,
    agent: &proto::UpgradeAgentExe,
    on_progress: impl FnMut(&Transfer),
) -> Result<(String, Transfer), String> {
    let manifest = proto::UpgradeManifest {
        release: None,
        components: Vec::new(),
        files: Vec::new(),
        release_json: None,
        agent: Some(agent.clone()),
    };
    transfer_manifest(t, None, Some(agent), &manifest, on_progress)
}

fn transfer_manifest(
    t: &Target,
    src: Option<&Source>,
    agent: Option<&proto::UpgradeAgentExe>,
    manifest: &proto::UpgradeManifest,
    mut on_progress: impl FnMut(&Transfer),
) -> Result<(String, Transfer), String> {
    let mut st = Transfer::default();

    // 1. 开会话
    let created: proto::UpgradeSessionCreated = match call(t, "POST", "/v1/upgrade/sessions", None, &[], SHORT_TIMEOUT) {
        Reply::Ok(body) => proto::decode(&body)?,
        other => {
            st.error = other.text();
            return Err(st.error.clone());
        }
    };
    let session = created.session.clone();

    // 2. 交清单（有密钥就签名；没密钥且这台不要求时直接交）
    let body = proto::encode(manifest);
    let headers = sign_headers(t, &format!("{}:{session}", proto::SIGN_USE_MANIFEST), &body)?;
    let st_after: proto::UpgradeSession = match call(t, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), Some(&body), &headers, PREVIEW_TIMEOUT) {
        Reply::Ok(b) => proto::decode(&b)?,
        other => {
            st.error = other.text();
            return Err(st.error.clone());
        }
    };
    st.total_bytes = st_after.missing_bytes;
    st.plan = st_after.plan.clone();
    on_progress(&st);

    // 3. 只传缺的（流式定长读取到小缓冲区 + 自适应分块 + 409 回退 + 422 重传）
    let mut wanted: BTreeMap<String, u64> = BTreeMap::new();
    if let Some(s) = src {
        wanted = s.wanted(agent);
    } else if let Some(a) = agent {
        wanted.insert(a.sha256.clone(), a.bytes);
    }

    let max_chunk = created.max_chunk_bytes.clamp(MIN_CHUNK_BYTES, proto::MAX_CHUNK_BYTES);
    let mut chunk_size = INITIAL_CHUNK_BYTES.min(max_chunk);
    let mut buf = vec![0u8; max_chunk as usize];
    let mut completed_bytes: u64 = 0;

    for m in &st_after.missing {
        let Some(&bytes) = wanted.get(&m.sha256) else { continue };
        let path_on_disk = resolve_content_path(src, agent, &m.sha256)?;
        let mut file = std::fs::File::open(&path_on_disk).map_err(|e| format!("打不开 {}：{e}", path_on_disk.display()))?;
        let actual_len = file.metadata().map_err(|e| format!("读 {} 属性失败：{e}", path_on_disk.display()))?.len();
        if actual_len != bytes {
            return Err(format!("{} 在来源包里是 {} 字节，清单说 {bytes}", m.sha256, actual_len));
        }

        let mut initial_have = m.have.min(bytes);
        let mut offset = initial_have;
        let mut hash_retries = 0u32;
        let mut net_retries = 0u32;

        while offset < bytes {
            let len = chunk_size.min(bytes - offset).min(max_chunk) as usize;
            file.seek(SeekFrom::Start(offset)).map_err(|e| format!("定位 {} 失败：{e}", path_on_disk.display()))?;
            file.read_exact(&mut buf[..len]).map_err(|e| format!("读取 {} 失败：{e}", path_on_disk.display()))?;

            let req_path = format!("/v1/upgrade/sessions/{session}/blobs/{}?offset={offset}", m.sha256);
            let h = [("Content-Type", "application/octet-stream".to_string())];
            let t_chunk = Instant::now();
            match call_bytes_io(t, "PUT", &req_path, Some(&buf[..len]), &h, CHUNK_IO_TIMEOUT, CHUNK_IO_TIMEOUT) {
                Reply::Ok(b) => {
                    net_retries = 0;
                    let ack: proto::UpgradeBlobAck = proto::decode(&b)?;
                    let end = offset + len as u64;
                    if ack.have != end {
                        return Err(format!("代理说收到 {} 字节，期望 {end}", ack.have));
                    }
                    offset = end;
                    st.sent_bytes = completed_bytes + offset.saturating_sub(initial_have);
                    on_progress(&st);
                    if t_chunk.elapsed() < Duration::from_secs(1) {
                        chunk_size = (chunk_size * 2).min(max_chunk);
                    }
                }
                Reply::Refused { status: 409, raw_body, .. } => {
                    // 偏移对不上：优先从 409 的 UpgradeBlobAck 取 `have`，否则问会话状态，正确回减 st.sent_bytes
                    let have = proto::decode::<proto::UpgradeBlobAck>(&raw_body)
                        .map(|ack| ack.have)
                        .ok()
                        .unwrap_or_else(|| {
                            get_json::<proto::UpgradeSession>(t, &format!("/v1/upgrade/sessions/{session}"))
                                .ok()
                                .and_then(|cur| cur.missing.iter().find(|x| x.sha256 == m.sha256).map(|x| x.have))
                                .unwrap_or(offset)
                        })
                        .min(bytes);
                    if have < offset {
                        let rollback_delta = offset - have;
                        st.sent_bytes = st.sent_bytes.saturating_sub(rollback_delta);
                    }
                    if have < initial_have {
                        st.total_bytes = st.total_bytes.saturating_add(initial_have - have);
                        initial_have = have;
                    }
                    offset = have;
                    st.sent_bytes = completed_bytes + offset.saturating_sub(initial_have);
                    on_progress(&st);
                }
                Reply::Refused { status: 422, .. } => {
                    hash_retries += 1;
                    if hash_retries >= MAX_HASH_RETRIES {
                        st.error = format!("跳过：内容校验不过（{} 连续 {MAX_HASH_RETRIES} 次 sha256 不对）", m.sha256);
                        return Err(st.error.clone());
                    }
                    // 代理已删掉损坏的 .part，从 0 重传并扣回已计的字节
                    if initial_have > 0 {
                        st.total_bytes = st.total_bytes.saturating_add(initial_have);
                        initial_have = 0;
                    }
                    offset = 0;
                    st.sent_bytes = completed_bytes;
                    chunk_size = (chunk_size / 2).max(MIN_CHUNK_BYTES);
                    on_progress(&st);
                }
                Reply::Down(why) => {
                    net_retries += 1;
                    chunk_size = (chunk_size / 2).max(MIN_CHUNK_BYTES);
                    if net_retries >= MAX_CHUNK_RETRIES {
                        st.error = why;
                        return Err(st.error.clone());
                    }
                    if let Ok(cur) = get_json::<proto::UpgradeSession>(t, &format!("/v1/upgrade/sessions/{session}")) {
                        if let Some(item) = cur.missing.iter().find(|x| x.sha256 == m.sha256) {
                            let have = item.have.min(bytes);
                            if have < initial_have {
                                st.total_bytes = st.total_bytes.saturating_add(initial_have - have);
                                initial_have = have;
                            }
                            offset = have;
                            st.sent_bytes = completed_bytes + offset.saturating_sub(initial_have);
                            on_progress(&st);
                        } else {
                            // 这份已经在服务端收齐
                            offset = bytes;
                            st.sent_bytes = completed_bytes + bytes.saturating_sub(initial_have);
                            on_progress(&st);
                        }
                    }
                }
                other => {
                    st.error = other.text();
                    return Err(st.error.clone());
                }
            }
        }
        completed_bytes += bytes.saturating_sub(initial_have);
        wanted.remove(&m.sha256);
    }

    // 内容齐了？再问一次
    let final_state: proto::UpgradeSession = get_json(t, &format!("/v1/upgrade/sessions/{session}"))?;
    if final_state.state != proto::UpgradeSessionState::Ready {
        return Err(format!("内容没齐：还缺 {} 字节（状态 {:?}）", final_state.missing_bytes, final_state.state));
    }
    st.done = true;
    on_progress(&st);
    Ok((session, st))
}

fn nonce_of(t: &Target) -> Result<String, String> {
    match call(t, "POST", "/v1/upgrade/nonce", None, &[], SHORT_TIMEOUT) {
        Reply::Ok(body) => {
            let n: proto::UpgradeNonce = proto::decode(&body)?;
            Ok(n.nonce)
        }
        other => Err(other.text()),
    }
}

/// 三个签名头：填了密钥就领随机数、签名；没填就返回空（代理在免密钥时本来就不验）。
fn sign_headers(t: &Target, use_: &str, body: &str) -> Result<Vec<(&'static str, String)>, String> {
    if t.upgrade_key.trim().is_empty() {
        return Ok(Vec::new());
    }
    let nonce = nonce_of(t)?;
    let sig = sign(&t.upgrade_key, use_, &nonce, &sha256_hex(body.as_bytes()))?;
    Ok(vec![
        (proto::header::KEY_ID, key_id_of(&t.upgrade_key)),
        (proto::header::NONCE, nonce),
        (proto::header::SIGNATURE, sig),
    ])
}

/// 定位一份内容在磁盘上的路径（不一次全读进内存）。
fn resolve_content_path(src: Option<&Source>, agent: Option<&proto::UpgradeAgentExe>, sha: &str) -> Result<PathBuf, String> {
    if let Some(s) = src {
        if sha == s.release_json.sha256 {
            return Ok(s.release_json_path());
        }
        for f in &s.files {
            if f.sha256 == sha {
                return Ok(s.file_path(&f.path));
            }
        }
    }
    if let Some(a) = agent
        && sha == a.sha256
    {
        let exe = std::env::current_exe().map_err(|e| format!("找不到自己：{e}"))?;
        let dir = exe.parent().ok_or("面板 exe 没有上级目录")?;
        return Ok(dir.join("deploy-dash-agent.exe"));
    }
    Err(format!("来源包里没有 {sha} 这份内容"))
}

// ───────────────────────── 应用、回滚、历史、代理升级 ─────────────────────────

/// 一台的升级结果。
#[derive(Clone, Debug)]
pub struct Applied {
    pub name: String,
    /// 空 = 成功（含 `Ok` 与 `NothingToDo`）；否则是「跳过 / 已换回 / 失败」的一句话。
    pub outcome: String,
    pub report: Option<proto::UpgradeReport>,
    /// 没升的原因（被跳过时）。
    pub skipped: bool,
    /// 代理升级附带说明（不记入失败）。
    pub agent_note: Option<String>,
}

fn submit_signed_job(t: &Target, req: &proto::JobRequest) -> Result<proto::JobAccepted, String> {
    let body = proto::encode(req);
    let headers = sign_headers(t, proto::SIGN_USE_JOB, &body)?;
    match call(t, "POST", "/v1/jobs", Some(&body), &headers, SHORT_TIMEOUT) {
        Reply::Ok(b) => proto::decode(&b),
        other => Err(other.text()),
    }
}

fn apply_poll_timeout(wait_idle_secs: u32) -> Duration {
    APPLY_TIMEOUT.saturating_add(Duration::from_secs(u64::from(wait_idle_secs)))
}

fn poll_upgrade_job(t: &Target, job_id: u64, wait_idle_secs: u32, mut on_step: impl FnMut(&str)) -> Applied {
    let timeout = apply_poll_timeout(wait_idle_secs);
    let deadline = Instant::now() + timeout;
    loop {
        let detail: proto::JobDetail = match get_json(t, &format!("/v1/jobs/{job_id}")) {
            Ok(d) => d,
            Err(e) => {
                if Instant::now() >= deadline {
                    return Applied { name: t.name.clone(), outcome: format!("等任务时连不上：{e}"), report: None, skipped: false, agent_note: None };
                }
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if let Some(p) = &detail.job.progress {
            on_step(&format!("{}{}", p.step, if p.total > 0 { format!("（{}/{}）", p.done, p.total) } else { String::new() }));
        }
        if !detail.job.state.is_active() {
            let report = detail.job.result.as_ref().and_then(|r| r.upgrade.clone());
            let outcome = match &report {
                Some(r) if matches!(r.outcome, proto::UpgradeOutcome::Ok | proto::UpgradeOutcome::NothingToDo) => String::new(),
                Some(r) => r.message.clone(),
                None if detail.job.exit_code == Some(0) => String::new(),
                None => detail.job.message.clone(),
            };
            return Applied { name: t.name.clone(), outcome, report, skipped: false, agent_note: None };
        }
        if Instant::now() >= deadline {
            return Applied { name: t.name.clone(), outcome: format!("{} 秒内没做完", timeout.as_secs()), report: None, skipped: false, agent_note: None };
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// 下 `upgrade` 任务并等它结束（设计 7.2「应用」）。
pub fn apply(t: &Target, session: &str, opts: &ApplyOptions, mut on_step: impl FnMut(&str)) -> Applied {
    let args = proto::UpgradeJobArgs {
        session: Some(session.to_string()),
        wait_idle_secs: Some(opts.wait_idle_secs),
        allow_storage_rebuild: opts.allow_storage_rebuild,
        ignore_unhealthy: opts.ignore_unhealthy,
        overwrite_modified: opts.overwrite_modified.clone(),
    };
    let req = proto::JobRequest {
        kind: proto::JobKindName::Upgrade,
        args: proto::JobArgs { upgrade: Some(args), ..Default::default() },
        confirm: true,
        note: String::new(),
    };
    let accepted = match submit_signed_job(t, &req) {
        Ok(v) => v,
        Err(e) => return Applied { name: t.name.clone(), outcome: e, report: None, skipped: true, agent_note: None },
    };
    on_step("已下任务，等它做完");
    poll_upgrade_job(t, accepted.job_id, opts.wait_idle_secs, on_step)
}

/// 触发回滚任务（`JobKindName::Rollback`）并等它结束。
pub fn rollback(t: &Target, wait_idle_secs: u32, mut on_step: impl FnMut(&str)) -> Applied {
    let args = proto::UpgradeJobArgs {
        session: None,
        wait_idle_secs: Some(wait_idle_secs),
        allow_storage_rebuild: false,
        ignore_unhealthy: false,
        overwrite_modified: Vec::new(),
    };
    let req = proto::JobRequest {
        kind: proto::JobKindName::Rollback,
        args: proto::JobArgs { upgrade: Some(args), ..Default::default() },
        confirm: true,
        note: String::new(),
    };
    let accepted = match submit_signed_job(t, &req) {
        Ok(v) => v,
        Err(e) => return Applied { name: t.name.clone(), outcome: e, report: None, skipped: true, agent_note: None },
    };
    on_step("已下回滚任务，等它恢复");
    poll_upgrade_job(t, accepted.job_id, wait_idle_secs, on_step)
}

/// 下 `upgrade_agent` 任务：代理自更新时可能重启并短暂失联，之后等 `/v1/ping` 回来并查结果。
pub fn apply_agent(t: &Target, session: &str, mut on_step: impl FnMut(&str)) -> Result<String, String> {
    let args = proto::UpgradeJobArgs {
        session: Some(session.to_string()),
        wait_idle_secs: Some(60),
        allow_storage_rebuild: false,
        ignore_unhealthy: false,
        overwrite_modified: Vec::new(),
    };
    let req = proto::JobRequest {
        kind: proto::JobKindName::UpgradeAgent,
        args: proto::JobArgs { upgrade: Some(args), ..Default::default() },
        confirm: true,
        note: String::new(),
    };
    let accepted = submit_signed_job(t, &req)?;
    on_step("正在切换代理程序…");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match get_json::<proto::JobDetail>(t, &format!("/v1/jobs/{}", accepted.job_id)) {
            Ok(detail) if !detail.job.state.is_active() => {
                if detail.job.exit_code == Some(0) {
                    return Ok(if detail.job.message.is_empty() { "代理已升级".into() } else { detail.job.message });
                }
                return Err(if detail.job.message.is_empty() {
                    format!("代理升级退出码 {:?}", detail.job.exit_code)
                } else {
                    detail.job.message
                });
            }
            Ok(detail) => {
                if let Some(p) = &detail.job.progress {
                    on_step(&p.step);
                }
            }
            Err(_) => {
                if let Ok(p) = get_json::<proto::Ping>(t, proto::paths::PING)
                    && p.agent == proto::AGENT_NAME
                {
                    if let Ok(items) = history(t, 3)
                        && let Some(r) = items.first()
                        && r.kind == proto::JobKindName::UpgradeAgent
                    {
                        return if matches!(r.outcome, proto::UpgradeOutcome::Ok | proto::UpgradeOutcome::NothingToDo) {
                            Ok(r.message.clone())
                        } else {
                            Err(r.message.clone())
                        };
                    }
                    return Ok(format!("代理已重连（{}）", p.agent_version));
                }
            }
        }
        if Instant::now() >= deadline {
            return Err("60 秒内没等到代理自更新完成".into());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// 查最近升级历史（`GET /v1/upgrade/history?limit=N`）。
pub fn history(t: &Target, limit: usize) -> Result<Vec<proto::UpgradeReport>, String> {
    let h: proto::UpgradeHistory = get_json(t, &format!("{}?limit={}", proto::paths::UPGRADE_HISTORY, limit.clamp(1, 50)))?;
    Ok(h.items)
}

/// 灰度探活：确认这台目标状态健康（所有启用服务均 `Ok`，后端自报健康为 `ok`）。
pub fn probe_canary_health(t: &Target, expect_services_running: bool) -> Result<(), String> {
    let snap: proto::StatusSnapshot = get_json(t, proto::paths::STATUS)?;
    if expect_services_running {
        let bad: Vec<String> = snap
            .services
            .iter()
            .filter(|s| s.enabled && s.state != proto::SvcState::Ok)
            .map(|s| format!("{}（{:?}）", s.title, s.state))
            .collect();
        if !bad.is_empty() {
            return Err(format!("灰度观察未通过：{} 不正常", bad.join("、")));
        }
        if let Some(be) = &snap.backend
            && be.status != "ok"
        {
            return Err(format!("灰度观察未通过：后端健康为 {}", be.status));
        }
    }
    Ok(())
}

/// 应用选项（命令行和界面共用的那几个开关）。
#[derive(Clone, Debug)]
pub struct ApplyOptions {
    /// 等后端空下来最多多久（秒）。
    pub wait_idle_secs: u32,
    /// 新版要重建库也照装。
    pub allow_storage_rebuild: bool,
    /// 升级前有启用的服务不正常也照升。
    pub ignore_unhealthy: bool,
    /// 点名要覆盖的本机修改路径。
    pub overwrite_modified: Vec<String>,
    /// 不升代理 exe。
    pub no_agent: bool,
    /// 升完第一台停下来等观察/确认。
    pub canary: bool,
    /// 同时传几台（`run_round` 并发上传）。
    pub parallel_uploads: usize,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl ApplyOptions {
    /// 缺省值（设计 7.5 里没写的那些）。
    pub fn with_defaults() -> Self {
        ApplyOptions {
            wait_idle_secs: 300,
            allow_storage_rebuild: false,
            ignore_unhealthy: false,
            overwrite_modified: Vec::new(),
            no_agent: false,
            canary: false,
            parallel_uploads: 2,
        }
    }
}

/// 一轮升级的总结（命令行 `--json` 就输出它）。
#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub previews: Vec<Preview>,
    pub results: Vec<Applied>,
}

impl Summary {
    /// 有没有没成功的（含已换回、失败）。`NothingToDo` 已按成功把 `outcome` 置空，不算失败。
    pub fn any_failed(&self) -> bool {
        self.results.iter().any(|r| !r.skipped && !r.outcome.is_empty())
    }

    /// 有没有被跳过的。
    pub fn any_skipped(&self) -> bool {
        self.results.iter().any(|r| r.skipped)
    }

    /// 命令行退出码（设计 7.5）：0 都成功或没有要升的；1 有没成功的；3 没有失败但有跳过的。
    pub fn exit_code(&self) -> i32 {
        if self.any_failed() {
            1
        } else if self.any_skipped() {
            3
        } else {
            0
        }
    }

    /// `--json` 的输出。
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"servers\":[");
        for (i, r) in self.results.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let report = r.report.as_ref().map(proto::encode).unwrap_or_else(|| "null".into());
            out += &format!(
                "{{\"name\":{},\"skipped\":{},\"outcome\":{},\"report\":{report}}}",
                proto::serde_json::to_string(&r.name).unwrap_or_else(|_| "\"\"".into()),
                r.skipped,
                proto::serde_json::to_string(&r.outcome).unwrap_or_else(|_| "\"\"".into())
            );
        }
        out.push_str("]}");
        out
    }
}

/// 一轮升级：预览 → 并发传（`opts.parallel_uploads`）→ 一台一台应用（设计 7.2）。
///
/// `NothingToDo` 视为成功（不阻断后续服务器）；若目标代理为 `panel`，自动跳过 `agent` 部分并提示。
pub fn run_round(
    src: &Source,
    picked: &[Target],
    agent: Option<&proto::UpgradeAgentExe>,
    opts: &ApplyOptions,
    mut on_progress: impl FnMut(Event),
) -> Summary {
    let mut summary = Summary::default();
    let effective_agent_arg = if opts.no_agent { None } else { agent };

    // 1. 预览
    let mut previews = Vec::with_capacity(picked.len());
    for t in picked {
        let p = preview(t, src, effective_agent_arg);
        if let Some(note) = &p.agent_note {
            on_progress(Event::Note { name: p.target.name.clone(), text: note.clone() });
        }
        on_progress(Event::Preview(p.clone()));
        previews.push(p);
    }
    summary.previews = previews.clone();

    // 2. 并发上传（最多 `opts.parallel_uploads` 台同时传）
    let upload_indices: Vec<usize> = previews.iter().enumerate().filter(|(_, p)| p.can_upgrade()).map(|(i, _)| i).collect();
    let slots: Vec<Mutex<Option<Result<String, String>>>> = (0..previews.len()).map(|_| Mutex::new(None)).collect();
    if !upload_indices.is_empty() {
        let workers = opts.parallel_uploads.clamp(1, upload_indices.len());
        let queue = Mutex::new(VecDeque::from(upload_indices));
        let upload_aborted = AtomicBool::new(false);
        let (ev_tx, ev_rx) = std::sync::mpsc::channel::<Event>();
        let queue_ref = &queue;
        let slots_ref = &slots;
        let previews_ref = &previews;
        let aborted_ref = &upload_aborted;
        std::thread::scope(|s| {
            for _ in 0..workers {
                let tx = ev_tx.clone();
                s.spawn(move || {
                    let _tx = tx;
                    loop {
                        if aborted_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        let next_ix = queue_ref.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                        let Some(i) = next_ix else { return };
                        let p = &previews_ref[i];
                        let name = p.target.name.clone();
                        let res = upload_for(src, p, |sent, total| {
                            let _ = _tx.send(Event::Uploading { name: name.clone(), sent, total });
                        });
                        if res.is_err() {
                            aborted_ref.store(true, Ordering::Relaxed);
                        }
                        *slots_ref[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                    }
                });
            }
            drop(ev_tx);
            while let Ok(ev) = ev_rx.recv() {
                on_progress(ev);
            }
        });
    }

    // 3. 应用：按列表顺序一台一台来；某台失败/传不上后，后续的不再动手
    let mut stopped = false;
    let mut applied_ok_count = 0usize;
    let upgradable_total = previews.iter().filter(|p| p.can_upgrade()).count();
    for (i, p) in previews.iter().enumerate() {
        if !p.can_upgrade() {
            summary.results.push(Applied {
                name: p.target.name.clone(),
                outcome: p.blocked.join("；"),
                report: None,
                skipped: true,
                agent_note: p.agent_note.clone(),
            });
            continue;
        }
        if stopped {
            summary.results.push(Applied {
                name: p.target.name.clone(),
                outcome: "跳过：前面那台没成".into(),
                report: None,
                skipped: true,
                agent_note: p.agent_note.clone(),
            });
            continue;
        }
        let upload_res = slots[i].lock().unwrap_or_else(|e| e.into_inner()).take();
        let session = match upload_res {
            Some(Ok(sess)) => sess,
            Some(Err(e)) => {
                stopped = true;
                summary.results.push(Applied {
                    name: p.target.name.clone(),
                    outcome: format!("传不上去：{e}"),
                    report: None,
                    skipped: true,
                    agent_note: p.agent_note.clone(),
                });
                continue;
            }
            None => {
                stopped = true;
                summary.results.push(Applied {
                    name: p.target.name.clone(),
                    outcome: "跳过：前面那台没成".into(),
                    report: None,
                    skipped: true,
                    agent_note: p.agent_note.clone(),
                });
                continue;
            }
        };

        on_progress(Event::Applying { name: p.target.name.clone(), step: "开始".into() });
        let r = apply_one(src, p, &session, opts, &mut on_progress);
        let ok = !r.skipped && r.outcome.is_empty();

        on_progress(Event::Applied(r.clone()));
        summary.results.push(r);
        if !ok {
            stopped = true;
        } else {
            applied_ok_count += 1;
            if opts.canary && applied_ok_count == 1 && upgradable_total > 1 {
                on_progress(Event::CanaryReached { name: p.target.name.clone() });
                return summary;
            }
        }
    }
    summary
}

/// 上传阶段给一台发的东西（设计 7.2）：照整份清单发、只发代理 exe（`AgentOnly`，以及 `AgentFirst` 的第一步）、或者什么都不发。
/// 返回会话号；什么都不发时是空串。`on_bytes(已传, 总共)`。
fn upload_for(src: &Source, p: &Preview, mut on_bytes: impl FnMut(u64, u64)) -> Result<String, String> {
    match (p.send, p.effective_agent.as_ref()) {
        (SendMode::Nothing, _) => Ok(String::new()),
        (SendMode::AgentOnly | SendMode::AgentFirst, Some(a)) => {
            on_bytes(0, a.bytes);
            transfer_agent_only(&p.target, a, |st| on_bytes(st.sent_bytes, st.total_bytes)).map(|(session, _)| session)
        }
        (SendMode::AgentOnly | SendMode::AgentFirst, None) => Err("预览说要换代理，却没有代理程序可发".into()),
        (SendMode::Full, agent) => {
            on_bytes(0, p.upload_bytes);
            transfer(&p.target, src, agent, |st| on_bytes(st.sent_bytes, st.total_bytes)).map(|(session, _)| session)
        }
    }
}

/// 这台现在跑的代理 exe 是不是 `agent` 这一份（看现状里的 `agent_exe.sha256`）。问不到就是 `None`。
fn running_agent_is(t: &Target, agent: &proto::UpgradeAgentExe) -> Option<bool> {
    let inv: proto::UpgradeInventory = get_json(t, "/v1/upgrade/inventory").ok()?;
    Some(inv.agent_exe.is_some_and(|cur| cur.sha256 == agent.sha256))
}

/// 等这台跑的代理变成 `agent` 这一份：刚换完会短暂连不上，最多等 `secs` 秒。
fn wait_agent_is(t: &Target, agent: &proto::UpgradeAgentExe, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if running_agent_is(t, agent) == Some(true) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// 换代理 exe 并核对：下 `upgrade_agent`（`session` 的清单里要有这份代理 exe），再确认这台跑的确实是新的那份。
///
/// 只信核对结果：任务说成了但跑的还是旧的，算没换成；等任务时断了线但跑的已经是新的，算换成。
fn switch_agent(t: &Target, session: &str, agent: &proto::UpgradeAgentExe, on_step: impl FnMut(&str)) -> Result<String, String> {
    match apply_agent(t, session, on_step) {
        Ok(msg) if wait_agent_is(t, agent, 30) => Ok(msg),
        Ok(msg) => Err(format!("换代理的任务说做完了（{msg}），但这台跑的还不是新的那份")),
        Err(_) if wait_agent_is(t, agent, 5) => Ok(format!("代理已换成这一版（{}）", agent.version)),
        Err(e) => Err(e),
    }
}

/// 应用一台（上传阶段已经做完，`session` 是 [`upload_for`] 给的）：按 `p.send` 走（设计 7.2）。
fn apply_one(src: &Source, p: &Preview, session: &str, opts: &ApplyOptions, on_progress: &mut dyn FnMut(Event)) -> Applied {
    let t = &p.target;
    let name = t.name.clone();
    let failed = |outcome: String, agent_note: Option<String>| Applied { name: name.clone(), outcome, report: None, skipped: false, agent_note };

    match (p.send, p.effective_agent.as_ref()) {
        (SendMode::Nothing, _) => Applied {
            name: name.clone(),
            outcome: String::new(),
            // 这台什么都没做，报告是这边照预览写的：和代理回 `nothing_to_do` 时一个样，界面和 `--json` 不用分两种
            report: Some(proto::UpgradeReport {
                kind: proto::JobKindName::Upgrade,
                outcome: proto::UpgradeOutcome::NothingToDo,
                message: "没有要换的文件：这一版和装的一样".into(),
                from: p.inventory.release.clone(),
                to: Some(src.release.clone()),
                ..Default::default()
            }),
            skipped: false,
            agent_note: p.agent_note.clone(),
        },
        (SendMode::AgentOnly, Some(a)) => {
            match switch_agent(t, session, a, |s| on_progress(Event::Applying { name: name.clone(), step: format!("升级代理：{s}") })) {
                Ok(msg) => {
                    on_progress(Event::Note { name: name.clone(), text: msg.clone() });
                    Applied { name: name.clone(), outcome: String::new(), report: None, skipped: false, agent_note: Some(msg) }
                }
                Err(e) => failed(format!("代理没换成：{e}"), None),
            }
        }
        (SendMode::AgentFirst, Some(a)) => {
            // 1. 先换代理
            let agent_msg = match switch_agent(t, session, a, |s| on_progress(Event::Applying { name: name.clone(), step: format!("升级代理：{s}") })) {
                Ok(msg) => msg,
                Err(e) => {
                    return failed(format!("代理没换成：{e}。升级包没有动；想不换代理、照整份清单传，就选「不升代理」（--no-agent）再来一次"), None);
                }
            };
            on_progress(Event::Note { name: name.clone(), text: agent_msg.clone() });
            // 2. 换上的代理得是「只要盘上没有的内容」的版本，不然交了清单又是整包
            match get_json::<proto::AgentInfo>(t, proto::paths::INFO) {
                Ok(info) if info.caps.iter().any(|c| c == proto::CAP_UPGRADE_SKIP_INSTALLED) => {}
                Ok(_) => {
                    return failed(
                        "代理换上了，但换上的这一版还是整份清单的内容都要；升级包没有动。想照整份清单传，就选「不升代理」（--no-agent）再来一次".into(),
                        Some(agent_msg),
                    );
                }
                Err(e) => return failed(format!("代理换上了，之后却连不上：{e}。升级包没有动"), Some(agent_msg)),
            }
            // 3. 交清单，只传有变化的（代理已经换好，清单里不再带它）
            on_progress(Event::Applying { name: name.clone(), step: "代理换好了，交清单、传有变化的文件".into() });
            let session = match transfer(t, src, None, |st| on_progress(Event::Uploading { name: name.clone(), sent: st.sent_bytes, total: st.total_bytes })) {
                Ok((session, _)) => session,
                Err(e) => return Applied { name: name.clone(), outcome: format!("传不上去：{e}"), report: None, skipped: true, agent_note: Some(agent_msg) },
            };
            // 4. 应用
            let mut r = apply(t, &session, opts, |s| on_progress(Event::Applying { name: name.clone(), step: s.to_string() }));
            r.agent_note = Some(agent_msg);
            r
        }
        (SendMode::AgentOnly | SendMode::AgentFirst, None) => failed("预览说要换代理，却没有代理程序可发".into(), None),
        (SendMode::Full, agent) => {
            let mut r = apply(t, session, opts, |s| on_progress(Event::Applying { name: name.clone(), step: s.to_string() }));
            let ok = !r.skipped && r.outcome.is_empty();
            match agent {
                // 清单里带着代理 exe 时，升级任务做完代理会自己换掉自己，这里只核对。没换上才单独再换一次：
                // 这个会话已经用掉了，要另开一个只含代理 exe 的（它的内容库里已经有，不用再传）。代理没换成不算这次升级失败。
                Some(a) if ok && !opts.no_agent => {
                    let note = if wait_agent_is(t, a, 10) {
                        format!("代理已换成这一版（{}）", a.version)
                    } else {
                        let swapped = transfer_agent_only(t, a, |_| {}).and_then(|(agent_session, _)| {
                            switch_agent(t, &agent_session, a, |s| on_progress(Event::Applying { name: name.clone(), step: format!("升级代理：{s}") }))
                        });
                        match swapped {
                            Ok(msg) => msg,
                            Err(err) => format!("包已升，代理未切换：{err}"),
                        }
                    };
                    on_progress(Event::Note { name: name.clone(), text: note.clone() });
                    r.agent_note = Some(note);
                }
                _ => {
                    if let Some(n) = &p.agent_note {
                        r.agent_note = Some(n.clone());
                    }
                }
            }
            r
        }
    }
}

/// 一轮升级的进展（界面和命令行都靠它）。
#[derive(Clone, Debug)]
pub enum Event {
    Preview(Preview),
    Note { name: String, text: String },
    Uploading { name: String, sent: u64, total: u64 },
    Applying { name: String, step: String },
    Applied(Applied),
    CanaryReached { name: String },
}

// ───────────────────────── 一键摆包（设计 7.1） ─────────────────────────

/// 找 `scripts\stack\New-StackRelease.ps1`：优先从 `source_dir`、`spec`、当前工作目录、`exe` 向上翻仓库根。
pub fn find_stage_script(hints: &[&Path]) -> Option<PathBuf> {
    let rel = Path::new("scripts").join("stack").join("New-StackRelease.ps1");
    for base in hints {
        let mut cur = Some(*base);
        while let Some(d) = cur {
            let cand = d.join(&rel);
            if cand.is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cur = Some(cwd.as_path());
        while let Some(d) = cur {
            let cand = d.join(&rel);
            if cand.is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        while let Some(d) = cur {
            let cand = d.join(&rel);
            if cand.is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    None
}

/// 执行 `pre_command`（若有）并调用 `New-StackRelease.ps1 -Spec <spec> -Stage <source_dir> -OutDir <parent> -NoZip -Force`。
pub fn stage_release(
    source_dir: &Path,
    stage_spec: &Path,
    pre_command: &str,
    mut on_line: impl FnMut(&str),
) -> Result<(), String> {
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    #[cfg(not(windows))]
    use crate::winsys::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let workdir = stage_spec.parent().unwrap_or(source_dir);
    let pre = pre_command.trim();
    if !pre.is_empty() {
        on_line(&format!("执行前置命令：{pre}"));
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/C", pre])
            .current_dir(workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        let code = run_captured(cmd, &mut on_line)?;
        if code != 0 {
            return Err(format!("前置命令退出码 {code}"));
        }
    }

    if !stage_spec.is_file() {
        return Err(format!("找不到摆包说明文件：{}", stage_spec.display()));
    }
    let script = find_stage_script(&[stage_spec, source_dir])
        .ok_or_else(|| "找不到 scripts\\stack\\New-StackRelease.ps1".to_string())?;
    let out_dir = source_dir.parent().unwrap_or(source_dir);
    let ps = if which_pwsh() { "pwsh.exe" } else { "powershell.exe" };
    on_line(&format!("运行摆包：{} -Spec {} -Stage {} -NoZip -Force", script.display(), stage_spec.display(), source_dir.display()));

    let mut cmd = Command::new(ps);
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-Spec")
        .arg(stage_spec)
        .arg("-Stage")
        .arg(source_dir)
        .arg("-OutDir")
        .arg(out_dir)
        .arg("-NoZip")
        .arg("-Force")
        .current_dir(script.parent().unwrap_or(workdir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let code = run_captured(cmd, &mut on_line)?;
    if code != 0 {
        return Err(format!("摆包脚本退出码 {code}"));
    }
    Ok(())
}

fn which_pwsh() -> bool {
    std::process::Command::new("pwsh.exe")
        .arg("-Version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_captured(mut cmd: std::process::Command, on_line: &mut impl FnMut(&str)) -> Result<i32, String> {
    let mut child = cmd.spawn().map_err(|e| format!("启动子进程失败：{e}"))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let mut readers = Vec::new();
    for (pipe, prefix) in [
        (child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), ""),
        (child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>), "（stderr）"),
    ] {
        let Some(pipe) = pipe else { continue };
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let s = String::from_utf8_lossy(&buf);
                        let line = if s.contains('\u{FFFD}') { crate::winsys::decode_oem(&buf) } else { s.into_owned() };
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if !trimmed.trim().is_empty() {
                            let _ = tx.send(format!("{prefix}{trimmed}"));
                        }
                    }
                }
            }
        }));
    }
    drop(tx);
    while let Ok(line) = rx.recv() {
        on_line(&line);
    }
    for r in readers {
        let _ = r.join();
    }
    Ok(child.wait().ok().and_then(|s| s.code()).unwrap_or(1))
}

// ───────────────────────── U6 自动监听状态机 ─────────────────────────

#[derive(Clone, Debug)]
struct BusyRetry {
    first_busy: Instant,
    next_retry: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchOutcome {
    Done,
    Failed(String),
}

/// U6 自动监听状态机：盯 `release.json` 30 秒稳定期去抖、记住失败包指纹不重复死推、忙时跳过并在空闲后自动重试。
#[derive(Debug)]
pub struct AutoWatchState {
    last_poll: Option<Instant>,
    seen_hash: Option<String>,
    changed_at: Option<Instant>,
    /// 本轮稳定好的包指纹（`release_json` 的 sha256）。
    active_pkg: Option<String>,
    /// 每台服务器对当前（或历史）包的记住结果：`(server_name, pkg_sha) -> WatchOutcome`。
    remembered: HashMap<(String, String), WatchOutcome>,
    /// 这一版在某台失败后不再自动推后面的服务器（设计 7.6）。
    aborted_pkgs: HashSet<String>,
    /// 忙时跳过的重试窗口：`server_name -> BusyRetry`。
    busy_retries: HashMap<String, BusyRetry>,
    /// 稳定期 / 校验失败时限流提示。
    last_verify_err: Option<String>,
}

impl Default for AutoWatchState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub enum WatchTick {
    Idle,
    WaitingStability { secs_left: u64 },
    InvalidSource(String),
    Ready { pkg_sha: String, source: Source },
}

impl AutoWatchState {
    pub fn new() -> Self {
        Self {
            last_poll: None,
            seen_hash: None,
            changed_at: None,
            active_pkg: None,
            remembered: HashMap::new(),
            aborted_pkgs: HashSet::new(),
            busy_retries: HashMap::new(),
            last_verify_err: None,
        }
    }

    pub fn poll_source(&mut self, source_dir: &Path, now: Instant) -> WatchTick {
        if self.last_poll.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(WATCH_POLL_SECS)) {
            return WatchTick::Idle;
        }
        self.last_poll = Some(now);
        // 普通来源包看 `<dir>\release.json`；本机运行根看扫出来的那份合成清单
        let rel_path = if source_dir.join("release.json").is_file() {
            source_dir.join("release.json")
        } else {
            local_release_path(source_dir)
        };
        let Ok(bytes) = std::fs::read(&rel_path) else {
            return WatchTick::Idle;
        };
        let hash = sha256_hex(&bytes);
        if self.seen_hash.as_ref() != Some(&hash) {
            self.seen_hash = Some(hash.clone());
            self.changed_at = Some(now);
            self.last_verify_err = None;
            // 来了一包新的：重置忙时退避状态
            self.busy_retries.clear();
            return WatchTick::WaitingStability { secs_left: WATCH_STABLE_SECS };
        }
        let Some(since) = self.changed_at else {
            return WatchTick::Idle;
        };
        let elapsed = now.saturating_duration_since(since);
        let need = Duration::from_secs(WATCH_STABLE_SECS);
        if elapsed < need {
            return WatchTick::WaitingStability { secs_left: (need - elapsed).as_secs().max(1) };
        }
        // 本机运行根：每次重新扫一遍（内容可能变了）；普通来源包：读 release.json
        let src = match if rel_path == source_dir.join("release.json") {
            Source::load(source_dir)
        } else {
            Source::scan_local(source_dir)
        } {
            Ok(s) => s,
            Err(e) => {
                if self.last_verify_err.as_ref() != Some(&e) {
                    self.last_verify_err = Some(e.clone());
                    return WatchTick::InvalidSource(e);
                }
                return WatchTick::Idle;
            }
        };
        let problems = src.verify();
        if !problems.is_empty() {
            let msg = format!("来源包不完整：{}", problems[0]);
            // 等文件拷齐，继续保持去抖检测
            self.changed_at = Some(now);
            if self.last_verify_err.as_ref() != Some(&msg) {
                self.last_verify_err = Some(msg.clone());
                return WatchTick::InvalidSource(msg);
            }
            return WatchTick::Idle;
        }
        self.last_verify_err = None;
        self.active_pkg = Some(hash.clone());
        WatchTick::Ready { pkg_sha: hash, source: src }
    }

    /// 选出对 `pkg_sha` 当前应该尝试自动升级的目标（过滤掉已成功、已失败、整版中止、还在忙时退避窗口内的）。
    pub fn eligible_targets(&mut self, pkg_sha: &str, candidates: &[Target], now: Instant) -> Vec<Target> {
        if self.aborted_pkgs.contains(pkg_sha) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for t in candidates {
            // 免密钥是缺省：只看令牌；要密钥的服务器会在预览里被拦下
            if t.token.trim().is_empty() {
                continue;
            }
            if self.remembered.contains_key(&(t.name.clone(), pkg_sha.to_string())) {
                continue;
            }
            if let Some(br) = self.busy_retries.get(&t.name) {
                if now.saturating_duration_since(br.first_busy) >= Duration::from_secs(WATCH_BUSY_MAX_SECS) {
                    self.remembered.insert((t.name.clone(), pkg_sha.to_string()), WatchOutcome::Failed("忙超过 30 分钟，本版跳过".into()));
                    self.busy_retries.remove(&t.name);
                    continue;
                }
                if now < br.next_retry {
                    continue;
                }
            }
            out.push(t.clone());
        }
        out
    }

    /// 记下一轮结果：成功/无需更换记为 Done；忙时跳过安排 2 分钟后重试；真实升级失败记住失败包指纹并不再对后续服务器自动推这版。
    pub fn record_round(&mut self, pkg_sha: &str, summary: &Summary, now: Instant) -> Vec<String> {
        let mut notes = Vec::new();
        for r in &summary.results {
            if r.skipped {
                let busy_skip = summary
                    .previews
                    .iter()
                    .find(|p| p.target.name == r.name)
                    .is_some_and(|p| p.inventory.busy.job_id.is_some() || p.blocked.iter().any(|b| b.contains("在忙")))
                    || r.outcome.contains("在忙")
                    || r.outcome.contains("busy");
                if busy_skip {
                    let entry = self.busy_retries.entry(r.name.clone()).or_insert(BusyRetry {
                        first_busy: now,
                        next_retry: now + Duration::from_secs(WATCH_BUSY_RETRY_SECS),
                    });
                    entry.next_retry = now + Duration::from_secs(WATCH_BUSY_RETRY_SECS);
                    if now.saturating_duration_since(entry.first_busy) >= Duration::from_secs(WATCH_BUSY_MAX_SECS) {
                        self.remembered.insert((r.name.clone(), pkg_sha.to_string()), WatchOutcome::Failed("连续在忙超过 30 分钟".into()));
                        self.busy_retries.remove(&r.name);
                        notes.push(format!("{} 超过 30 分钟仍在忙，本版不再自动尝试", r.name));
                    } else {
                        notes.push(format!("{} 在忙，2 分钟后再自动试", r.name));
                    }
                    continue;
                }
                let permanent_block = r.outcome.contains("渠道")
                    || r.outcome.contains("dirty")
                    || r.outcome.contains("密钥")
                    || r.outcome.contains("还旧")
                    || r.outcome.contains("发布包")
                    || r.outcome.contains("不支持");
                if permanent_block {
                    self.remembered.insert((r.name.clone(), pkg_sha.to_string()), WatchOutcome::Failed(r.outcome.clone()));
                } else if r.outcome.contains("传不上去") {
                    // 传输失败（如 hash_mismatch 或网络）：如果是 422 校验不过记住指纹；若是临时断网 2 分钟后再试
                    if r.outcome.contains("校验不过") {
                        self.remembered.insert((r.name.clone(), pkg_sha.to_string()), WatchOutcome::Failed(r.outcome.clone()));
                        self.aborted_pkgs.insert(pkg_sha.to_string());
                    } else {
                        let entry = self.busy_retries.entry(r.name.clone()).or_insert(BusyRetry {
                            first_busy: now,
                            next_retry: now + Duration::from_secs(WATCH_BUSY_RETRY_SECS),
                        });
                        entry.next_retry = now + Duration::from_secs(WATCH_BUSY_RETRY_SECS);
                    }
                }
                continue;
            }
            self.busy_retries.remove(&r.name);
            if r.outcome.is_empty() {
                self.remembered.insert((r.name.clone(), pkg_sha.to_string()), WatchOutcome::Done);
                let kind = if r.report.as_ref().is_some_and(|rep| rep.outcome == proto::UpgradeOutcome::NothingToDo) {
                    "无需更新（已是最新）"
                } else {
                    "自动升级成功"
                };
                notes.push(format!("{}：{kind}", r.name));
            } else {
                self.remembered.insert((r.name.clone(), pkg_sha.to_string()), WatchOutcome::Failed(r.outcome.clone()));
                self.aborted_pkgs.insert(pkg_sha.to_string());
                notes.push(format!("{} 自动升级失败（已记下本版不再重复推）：{}", r.name, r.outcome));
            }
        }
        notes
    }

    #[cfg(test)]
    pub fn last_outcome(&self, server_name: &str, pkg_sha: &str) -> Option<&WatchOutcome> {
        self.remembered.get(&(server_name.to_string(), pkg_sha.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("upgrade-data-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_src(dir: &Path, files: &[(&str, &[u8])]) -> PathBuf {
        let mut list = Vec::new();
        for (rel, bytes) in files {
            let p = dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
            list.push(format!(r#"{{"path":"{rel}","bytes":{},"sha256":"{}"}}"#, bytes.len(), sha256_hex(bytes)));
        }
        let text = format!(
            r#"{{"name":"pkg-test","version":"v2","channel":"rc","created_at":"2026-11-13T09:00:00+08:00",
"components":[{{"id":"backend","title":"后端","version":"0.1.45","path":"bin/a.exe","sha256":"{}","dirty":false,"bytes":3}}],
"files":[{}]}}"#,
            sha256_hex(files[0].1),
            list.join(",")
        );
        std::fs::write(dir.join("release.json"), &text).unwrap();
        dir.to_path_buf()
    }

    #[test]
    fn source_loads_and_verifies() {
        let dir = temp_dir("src");
        write_src(&dir, &[("bin/a.exe", b"abc"), ("www/i.html", b"<html>")]);
        let s = Source::load(&dir).unwrap();
        assert_eq!(s.release.version, "v2");
        assert_eq!(s.files.len(), 2);
        assert_eq!(s.components.len(), 1);
        assert!(s.release_json.bytes > 0);
        assert!(s.verify().is_empty(), "{:?}", s.verify());
        let wanted = s.wanted(None);
        assert_eq!(wanted.len(), 3, "两个文件 + release.json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_reports_missing_and_wrong_size() {
        let dir = temp_dir("src-bad");
        write_src(&dir, &[("bin/a.exe", b"abc")]);
        std::fs::remove_file(dir.join("bin").join("a.exe")).unwrap();
        let s = Source::load(&dir).unwrap();
        let problems = s.verify();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("来源包里没有"), "{problems:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_refuses_a_dir_without_release_json() {
        let dir = temp_dir("src-none");
        let e = Source::load(&dir).unwrap_err();
        assert!(e.contains("release.json"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_local_takes_whitelisted_tops_and_skips_runtime_dirs() {
        let root = temp_dir("local-root");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("www")).unwrap();
        std::fs::create_dir_all(root.join("run").join("gui")).unwrap();
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("bin").join("aios-database.exe"), b"backend").unwrap();
        std::fs::write(root.join("www").join("index.html"), b"<html>").unwrap();
        std::fs::write(root.join("run").join("gui").join("agent.toml"), b"listen = ''").unwrap();
        std::fs::write(root.join("logs").join("a.log"), b"noise").unwrap();
        std::fs::write(root.join("data").join("db.bin"), b"data").unwrap();
        std::fs::write(root.join("stack.ps1"), b"# stack").unwrap();
        std::fs::write(root.join("stack.toml"), b"[project]").unwrap();
        std::fs::write(root.join("release.json"), b"{}").unwrap();

        let s = Source::scan_local(&root).unwrap();
        let paths: Vec<&str> = s.files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"bin/aios-database.exe"), "{paths:?}");
        assert!(paths.contains(&"www/index.html"), "{paths:?}");
        assert!(paths.contains(&"stack.ps1"), "白名单里的顶层文件也要收：{paths:?}");
        for bad in ["run/gui/agent.toml", "logs/a.log", "data/db.bin", "stack.toml", "release.json"] {
            assert!(!paths.contains(&bad), "{bad} 不该进清单：{paths:?}");
        }
        assert_eq!(s.release.channel, "local");
        assert!(!s.release.created_at.is_empty(), "合成清单要带 created_at");
        assert!(s.components.iter().all(|c| c.dirty), "本机扫出来的都是 dirty");
        assert!(s.verify().is_empty(), "{:?}", s.verify());
        // 合成清单写在 run/gui/upgrade 下，不碰根上的 release.json
        let json = local_release_path(&root);
        assert!(json.is_file(), "合成清单要落盘：{}", json.display());
        assert_eq!(s.release_json_path(), json);
        assert_eq!(std::fs::read(root.join("release.json")).unwrap(), b"{}", "根上的 release.json 不许动");
        let text = std::fs::read_to_string(&json).unwrap();
        assert!(text.contains("\"channel\":\"local\""), "{text}");
        assert!(text.contains("bin/aios-database.exe"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_local_refuses_an_empty_root() {
        let root = temp_dir("local-empty");
        let e = Source::scan_local(&root).unwrap_err();
        assert!(e.contains("白名单"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_local_root_prefers_arg_then_real_toml_then_upward() {
        let root = temp_dir("resolve-root");
        let inner = root.join("a").join("b");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(root.join("stack.ps1"), b"# stack").unwrap();
        let arg = temp_dir("resolve-arg");
        std::fs::write(arg.join("stack.ps1"), b"# stack").unwrap();

        // 1. 参数优先
        assert_eq!(resolve_local_root(&inner, Some(&arg), None), Some(arg.clone()));
        // 2. 没有参数时看 real.toml
        let toml = root.join("deploy-dash.real.toml");
        std::fs::write(&toml, format!("stack_root = \"{}\"\n", arg.display())).unwrap();
        assert_eq!(resolve_local_root(&inner, None, Some(&toml)), Some(arg.clone()));
        // 3. 都没有时从 exe 往上找 stack.ps1
        assert_eq!(resolve_local_root(&inner, None, None), Some(root.clone()));
        // 4. 找不到就是 None
        let nowhere = temp_dir("resolve-none");
        assert_eq!(resolve_local_root(&nowhere, None, None), None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&arg);
        let _ = std::fs::remove_dir_all(&nowhere);
    }

    #[test]
    fn key_id_matches_the_agent_rule() {
        assert_eq!(key_id_of(&"0".repeat(64)), "66687aad");
        assert_eq!(key_id_of("nope"), "");
        assert_eq!(key_id_of(&"z".repeat(64)), "");
    }

    #[test]
    fn signature_is_stable_and_depends_on_all_three_parts() {
        let k = "0b".repeat(32);
        let a = sign(&k, "job", "n", "h").unwrap();
        assert_eq!(a.len(), 64);
        assert_eq!(sign(&k, "job", "n", "h").unwrap(), a);
        assert_ne!(sign(&k, "job", "n2", "h").unwrap(), a);
        assert_ne!(sign(&k, "manifest:s", "n", "h").unwrap(), a);
        assert_ne!(sign(&"0c".repeat(32), "job", "n", "h").unwrap(), a);
        assert!(sign("short", "job", "n", "h").unwrap_err().contains("64 位"));
    }

    #[test]
    fn preview_blocks_on_missing_caps_channels_and_dirty() {
        let dir = temp_dir("preview-caps");
        write_src(&dir, &[("bin/a.exe", b"abc")]);
        let mut src = Source::load(&dir).unwrap();
        src.components[0].dirty = true;

        // 无 upgrade.v1 能力
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                }
                let body = if idx == 0 {
                    proto::encode(&proto::AgentInfo {
                        schema: proto::SCHEMA,
                        agent_version: "0.0.1".into(),
                        agent: proto::AGENT_NAME.into(),
                        caps: vec!["status.long_poll".into()],
                        ..Default::default()
                    })
                } else {
                    "{}".into()
                };
                write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                if idx == 0 {
                    break;
                }
            }
        });
        let t = Target { name: "x".into(), host: "127.0.0.1".into(), port, token: "t".into(), upgrade_key: "0".repeat(64), auto_upgrade: false };
        let p = preview(&t, &src, None);
        server.join().unwrap();
        assert!(p.blocked.iter().any(|b| b.contains("upgrade.v1")), "{:?}", p.blocked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_blocks_on_unreachable() {
        let dir = temp_dir("preview");
        write_src(&dir, &[("bin/a.exe", b"abc")]);
        let src = Source::load(&dir).unwrap();
        let t = Target { name: "x".into(), host: "127.0.0.1".into(), port: 1, token: "t".into(), upgrade_key: "0".repeat(64), auto_upgrade: false };
        let p = preview(&t, &src, None);
        assert!(!p.can_upgrade());
        assert!(p.blocked[0].contains("连不上"), "{:?}", p.blocked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_exit_codes_treat_nothing_to_do_as_ok() {
        let mut s = Summary::default();
        assert_eq!(s.exit_code(), 0);
        let noop_report = proto::UpgradeReport { outcome: proto::UpgradeOutcome::NothingToDo, message: "没有要换的文件".into(), ..Default::default() };
        s.results.push(Applied { name: "a".into(), outcome: String::new(), report: Some(noop_report), skipped: false, agent_note: None });
        assert_eq!(s.exit_code(), 0, "NothingToDo 视为成功");
        s.results.push(Applied { name: "b".into(), outcome: "跳过：前面那台没成".into(), report: None, skipped: true, agent_note: None });
        assert_eq!(s.exit_code(), 3, "有跳过但没失败");
        s.results.push(Applied { name: "c".into(), outcome: "已换回：up 退出码 4".into(), report: None, skipped: false, agent_note: None });
        assert_eq!(s.exit_code(), 1, "有失败");
        assert!(s.any_failed());
        assert!(s.any_skipped());
    }

    #[test]
    fn summary_json_is_valid() {
        let mut s = Summary::default();
        s.results.push(Applied { name: "a".into(), outcome: String::new(), report: None, skipped: false, agent_note: None });
        s.results.push(Applied { name: "b".into(), outcome: "没开升级".into(), report: None, skipped: true, agent_note: None });
        let text = s.to_json();
        let v: proto::serde_json::Value = proto::serde_json::from_str(&text).unwrap();
        let arr = v.get("servers").unwrap().as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[1].get("skipped").unwrap().as_bool(), Some(true));
        assert!(arr[0].get("report").unwrap().is_null());
    }

    #[test]
    fn auto_watch_debounce_blacklist_and_busy_retry() {
        let dir = temp_dir("autowatch");
        write_src(&dir, &[("bin/a.exe", b"abc")]);
        let mut w = AutoWatchState::new();
        let t0 = Instant::now();
        assert!(matches!(w.poll_source(&dir, t0), WatchTick::WaitingStability { .. }));
        assert!(matches!(w.poll_source(&dir, t0 + Duration::from_secs(10)), WatchTick::WaitingStability { .. }));
        let ready = w.poll_source(&dir, t0 + Duration::from_secs(31));
        let WatchTick::Ready { pkg_sha, .. } = ready else { panic!("30 秒稳定后应 Ready") };

        let t1 = Target { name: "甲".into(), host: "127.0.0.1".into(), port: 8600, token: "t".into(), upgrade_key: "0".repeat(64), auto_upgrade: true };
        let t2 = Target { name: "乙".into(), host: "127.0.0.1".into(), port: 8601, token: "t".into(), upgrade_key: "0".repeat(64), auto_upgrade: true };
        assert_eq!(w.eligible_targets(&pkg_sha, &[t1.clone(), t2.clone()], t0 + Duration::from_secs(31)).len(), 2);

        // 甲在忙（跳过），乙失败 -> 乙记住失败指纹、本版中止；甲记住忙并 2 分钟后重试
        let sum = Summary {
            previews: vec![Preview {
                target: t1.clone(),
                inventory: proto::UpgradeInventory { busy: proto::UpgradeBusy { job_id: Some(1), ..Default::default() }, ..Default::default() },
                components: vec![],
                plan: Default::default(),
                upload_bytes: 0,
                needs_stop: false,
                modified: vec![],
                effective_agent: None,
                agent_note: None,
                order: proto::ReleaseOrder::Newer,
                blocked: vec!["在忙（有任务在跑）".into()],
                send: SendMode::Full,
                skips_installed: false,
                full_bytes: 0,
            }],
            results: vec![
                Applied { name: "甲".into(), outcome: "在忙（有任务在跑）".into(), report: None, skipped: true, agent_note: None },
            ],
        };
        w.record_round(&pkg_sha, &sum, t0 + Duration::from_secs(32));
        // 1 分钟内还在忙退避期，不重推
        assert!(w.eligible_targets(&pkg_sha, &[t1.clone()], t0 + Duration::from_secs(90)).is_empty());
        // 超过 2 分钟空闲后允许再试
        assert_eq!(w.eligible_targets(&pkg_sha, &[t1.clone()], t0 + Duration::from_secs(160)).len(), 1);

        // 若某台升级失败，记住指纹不再死推
        let fail_sum = Summary {
            previews: vec![],
            results: vec![Applied { name: "乙".into(), outcome: "已换回：up 退出码 4".into(), report: None, skipped: false, agent_note: None }],
        };
        w.record_round(&pkg_sha, &fail_sum, t0 + Duration::from_secs(165));
        assert!(matches!(w.last_outcome("乙", &pkg_sha), Some(WatchOutcome::Failed(_))));
        assert!(w.eligible_targets(&pkg_sha, &[t1, t2], t0 + Duration::from_secs(300)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn inv_file(path: &str, on_disk: &[u8], state: proto::UpgradeFileState, installed: Option<&[u8]>) -> proto::UpgradeInventoryFile {
        let missing = state == proto::UpgradeFileState::Missing;
        proto::UpgradeInventoryFile {
            path: path.into(),
            bytes: if missing { 0 } else { on_disk.len() as u64 },
            sha256: if missing { String::new() } else { sha256_hex(on_disk) },
            state,
            installed_sha256: installed.map(sha256_hex).unwrap_or_default(),
        }
    }

    fn agent_of(content: &[u8]) -> proto::UpgradeAgentExe {
        proto::UpgradeAgentExe { kind: proto::agent_kind::HEADLESS.into(), version: "9.9.9".into(), sha256: sha256_hex(content), bytes: content.len() as u64 }
    }

    #[test]
    fn same_package_with_a_new_agent_sends_only_the_agent() {
        use proto::UpgradeFileState::{Modified, Same};
        let dir = temp_dir("diff-agent-only");
        write_src(&dir, &[("bin/a.exe", b"abc"), ("config/x.toml", b"template")]);
        let src = Source::load(&dir).unwrap();
        // 这台装的就是这一版，config/x.toml 本机改过；代理是老版本（不报已装清单里记的 sha256，也不报 release.json 的）
        let old_agent_inventory = proto::UpgradeInventory {
            files: vec![inv_file("bin/a.exe", b"abc", Same, None), inv_file("config/x.toml", b"edited", Modified, None)],
            ..Default::default()
        };
        let agent = agent_of(b"new-agent-exe");

        let d = diff_against(&src, &old_agent_inventory, Some(&agent), false);
        assert_eq!((d.add, d.replace, d.delete), (0, 0, 0));
        assert_eq!(d.send, SendMode::AgentOnly);
        assert_eq!(d.upload_bytes, agent.bytes, "只传代理 exe");
        assert!(d.full_bytes > agent.bytes, "照整份清单发要多传：{}", d.full_bytes);
        assert_eq!(d.conflicts, vec!["config/x.toml"], "老代理分不清包改没改它，按冲突算");
        assert_eq!(d.modified, vec!["config/x.toml"]);
        assert!(!d.needs_stop);

        // 不换代理（--no-agent，或者它已经是这一份）：老代理什么都不发
        let d = diff_against(&src, &old_agent_inventory, None, false);
        assert_eq!((d.send, d.upload_bytes), (SendMode::Nothing, 0));

        // 新代理：交清单不花上传量，让它自己判；它报了已装清单里的 sha256，看得出包没改 config/x.toml
        let new_agent_inventory = proto::UpgradeInventory {
            files: vec![inv_file("bin/a.exe", b"abc", Same, None), inv_file("config/x.toml", b"edited", Modified, Some(b"template"))],
            release_json_sha256: src.release_json.sha256.clone(),
            ..Default::default()
        };
        let d = diff_against(&src, &new_agent_inventory, None, true);
        assert_eq!((d.send, d.upload_bytes), (SendMode::Full, 0));
        assert_eq!(d.kept_modified, vec!["config/x.toml"]);
        assert!(d.conflicts.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_agent_is_sent_only_what_changed() {
        use proto::UpgradeFileState::{Missing, Modified, Same};
        let dir = temp_dir("diff-changed");
        write_src(
            &dir,
            &[("bin/a.exe", b"new-backend"), ("bin/b.dll", b"same-dll"), ("www/copy.dll", b"same-dll"), ("www/lost.js", b"lost"), ("config/x.toml", b"template")],
        );
        let src = Source::load(&dir).unwrap();
        let inventory = proto::UpgradeInventory {
            files: vec![
                inv_file("bin/a.exe", b"old-backend", Same, None),
                inv_file("bin/b.dll", b"same-dll", Same, None),
                inv_file("www/lost.js", b"", Missing, Some(b"lost")),
                inv_file("config/x.toml", b"edited", Modified, Some(b"template")),
                inv_file("bin/gone.exe", b"x", Same, None),
            ],
            release_json_sha256: "0".repeat(64),
            ..Default::default()
        };

        let d = diff_against(&src, &inventory, None, true);
        // a.exe 换；www/copy.dll 新加（内容盘上别处已经有）；www/lost.js 盘上没了、放回去；gone.exe 删；
        // config/x.toml 包没改、本机改过，留着
        assert_eq!((d.add, d.replace, d.delete), (2, 1, 1));
        assert_eq!(d.kept_modified, vec!["config/x.toml"]);
        assert!(d.conflicts.is_empty());
        assert!(d.needs_stop, "换 bin/ 下的文件要停服务");
        assert_eq!(d.send, SendMode::Full);
        assert_eq!(d.upload_bytes, (b"new-backend".len() + b"lost".len()) as u64 + src.release_json.bytes, "只传盘上没有的内容和新的 release.json");

        // 连代理一起换：多传一个代理 exe；代理 exe 要是盘上就有（包里带着同一份），不用传
        let agent = agent_of(b"new-agent-exe");
        assert_eq!(diff_against(&src, &inventory, Some(&agent), true).upload_bytes, d.upload_bytes + agent.bytes);
        let shipped = agent_of(b"same-dll");
        assert_eq!(diff_against(&src, &inventory, Some(&shipped), true).upload_bytes, d.upload_bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_agent_gets_the_new_agent_first_and_then_only_what_changed() {
        use proto::UpgradeFileState::{Modified, Same};
        let dir = temp_dir("diff-agent-first");
        write_src(&dir, &[("bin/a.exe", b"new-backend"), ("bin/b.dll", b"same-dll"), ("www/copy.dll", b"same-dll"), ("config/x.toml", b"template")]);
        let src = Source::load(&dir).unwrap();
        let inventory = proto::UpgradeInventory {
            files: vec![
                inv_file("bin/a.exe", b"old-backend", Same, None),
                inv_file("bin/b.dll", b"same-dll", Same, None),
                inv_file("config/x.toml", b"edited", Modified, None),
            ],
            ..Default::default()
        };
        let agent = agent_of(b"new-agent-exe");
        let whole_manifest = (b"new-backend".len() + b"same-dll".len() + b"template".len()) as u64 + src.release_json.bytes;

        let d = diff_against(&src, &inventory, Some(&agent), false);
        assert_eq!(d.send, SendMode::AgentFirst);
        assert_eq!(d.full_bytes, whole_manifest + agent.bytes);
        // 代理 exe + 换了的 a.exe + 另存一份的 config/x.toml（老代理分不清，按冲突估）+ release.json；same-dll 盘上有，不传
        assert_eq!(d.upload_bytes, agent.bytes + (b"new-backend".len() + b"template".len()) as u64 + src.release_json.bytes);
        assert!(d.upload_bytes < d.full_bytes);

        // 不换代理：老代理照整份清单发，里面的内容（按内容去重）它全都要
        let d = diff_against(&src, &inventory, None, false);
        assert_eq!(d.send, SendMode::Full);
        assert_eq!((d.upload_bytes, d.full_bytes), (whole_manifest, whole_manifest));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_note_says_how_it_will_be_sent() {
        let preview_with = |send: SendMode, skips_installed: bool, upload_bytes: u64| Preview {
            target: Target::default(),
            inventory: Default::default(),
            components: vec![],
            plan: Default::default(),
            upload_bytes,
            needs_stop: false,
            modified: vec![],
            effective_agent: None,
            agent_note: None,
            order: proto::ReleaseOrder::Newer,
            blocked: vec![],
            send,
            skips_installed,
            full_bytes: 415 * 1024 * 1024,
        };
        assert_eq!(preview_with(SendMode::Full, true, 1024).send_note(), None, "新代理照常交清单，没什么要交代的");
        assert!(preview_with(SendMode::AgentOnly, false, 1024).send_note().unwrap().contains("只发代理程序"));
        let first = preview_with(SendMode::AgentFirst, false, 1024).send_note().unwrap();
        assert!(first.contains("415.0 MB") && first.contains("先只发新代理"), "{first}");
        assert!(preview_with(SendMode::Nothing, false, 0).send_note().unwrap().contains("什么都不用发"));
        assert!(preview_with(SendMode::Full, false, 1024).send_note().unwrap().contains("全都要"), "老代理照整份清单发要提醒");
    }

    #[test]
    fn web_only_change_does_not_need_a_stop() {
        assert!(lower_web("www/index.html"));
        assert!(lower_web("web/pkg/a.wasm"));
        assert!(lower_web("README.txt"));
        assert!(!lower_web("bin/aios-database.exe"));
        assert!(!lower_web("schema/e3d31/x.json"));
        assert!(!lower_web("stack.ps1"));
    }

    #[test]
    fn target_headers_carry_the_token_but_nothing_else() {
        let t = Target { name: "x".into(), host: "h".into(), port: 1, token: "secret-token".into(), upgrade_key: String::new(), auto_upgrade: false };
        let h = t.headers(&[]);
        let auth = h.iter().find(|(k, _)| *k == "Authorization").unwrap();
        assert_eq!(auth.1, "Bearer secret-token");
        assert!(h.iter().any(|(k, _)| *k == proto::HEADER_CLIENT));
    }

    #[test]
    fn apply_poll_timeout_adds_wait_idle_budget() {
        assert_eq!(apply_poll_timeout(0), Duration::from_secs(2400));
        assert_eq!(apply_poll_timeout(300), Duration::from_secs(2700));
    }
}
