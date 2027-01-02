//! 升级的 HTTP 端点（设计 4.2–4.7）：现状、随机数、会话与清单、分块传内容、历史。
//!
//! U1 只做传输：**应用**（停-换-起-检查-换回）是 U2，`POST /v1/jobs` 的三个升级类 kind 现在回 400。
//!
//! 鉴权分工（设计 4.3）：
//! - 现状、随机数、开会话、看会话、传内容、历史：**只要令牌**。
//! - 交清单：令牌 + 签名（用途 `manifest:<会话号>`）。
//! - 下升级任务：令牌 + 签名（用途 `job`），由 `server::submit_job` 那一层判。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use deploy_dash_proto as proto;

use crate::http::Request;
use crate::server::{Shared, Site};
use crate::upgrade_key::{self, Nonces, SignError, SignHeaders};
use crate::upgrade_store::{self as store, SessionState};
use crate::{AGENT_VERSION, http::Response, token};

/// 短名：`err_upgrade` / `busy` 都在 `server` 里。
use crate::server::{busy, err_upgrade};

/// 会话最多活多久没动静（设计 4.4：24 小时）。
const SESSION_TTL_SECS: i64 = 24 * 3600;

/// 代理这头升级相关的东西（跟着 `Shared` 走）。
pub struct UpgradeHub {
    pub nonces: Mutex<Nonces>,
    session_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    blob_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl UpgradeHub {
    pub fn new() -> UpgradeHub {
        UpgradeHub {
            nonces: Mutex::new(Nonces::new()),
            session_locks: Mutex::new(HashMap::new()),
            blob_locks: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn lock_session(&self, id: &str) -> Arc<Mutex<()>> {
        let mut map = self.session_locks.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 256 {
            map.retain(|_, v| Arc::strong_count(v) > 1);
        }
        map.entry(id.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    pub(crate) fn lock_blob(&self, sha: &str) -> Arc<Mutex<()>> {
        let mut map = self.blob_locks.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 256 {
            map.retain(|_, v| Arc::strong_count(v) > 1);
        }
        map.entry(sha.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }
}

/// 代理自更新交接单（`<根>\run\gui\upgrade\handover.json`）。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AgentHandover {
    pub job_id: u64,
    pub session: String,
    pub kind: proto::JobKindName,
    pub from_version: String,
    pub from_sha256: String,
    pub to_version: String,
    pub to_sha256: String,
    pub listen: String,
    pub started_at: String,
    pub by: String,
    pub from_ip: String,
    pub key_id: String,
    pub old_pid: u32,
    pub files_report: Option<proto::UpgradeReport>,
}

pub fn handover_path(root: &Path) -> PathBuf {
    store::upgrade_dir(root).join("handover.json")
}

/// 现在有没有开升级：只看密钥文件在不在（设计 5.9）。每次现读，换了密钥立刻生效。
pub fn key_of(root: &std::path::Path) -> anyhow::Result<Option<upgrade_key::UpgradeKey>> {
    upgrade_key::read_key(root)
}

/// 取密钥，顺便判「没有密钥时该不该放行」。
///
/// - `Ok(Some(k))`：有密钥，请求要带三个 `X-Upgrade-*` 头。
/// - `Ok(None)`：这台没密钥且 `require_key = false`，放行（只要有令牌）。
/// - `Err(resp)`：要求密钥却没有（403 `upgrade_disabled`），或者密钥文件读不懂（500）。
fn key_gate(sh: &Shared) -> Result<Option<upgrade_key::UpgradeKey>, Response> {
    match key_of(&sh.cfg.root) {
        Ok(Some(k)) => Ok(Some(k)),
        Ok(None) => {
            if sh.cfg.upgrade.require_key {
                Err(err_upgrade(403, proto::upgrade_error_code::UPGRADE_DISABLED, SignError::Disabled.message()))
            } else {
                Ok(None)
            }
        }
        Err(e) => Err(err_upgrade(500, "internal", format!("{e:#}"))),
    }
}

fn now_iso() -> String {
    crate::timefmt::now_iso()
}

/// 会话号：`u<日期>-<时分秒>-<4 位随机>`（设计 4.4 的形状）。
fn new_session_id() -> String {
    let stamp = crate::timefmt::stamp(std::time::SystemTime::now());
    let mut b = [0u8; 2];
    let _ = getrandom::getrandom(&mut b);
    format!("u{stamp}-{:02x}{:02x}", b[0], b[1])
}

pub(crate) fn session_of(sh: &Shared, id: &str) -> Option<SessionState> {
    if !store::valid_session_id(id) {
        return None;
    }
    let mut s = SessionState::load(&sh.cfg.root, id)?;
    // 24 小时没动静就过期（设计 4.4）
    if is_expired(&s) {
        if matches!(s.state, proto::UpgradeSessionState::Open | proto::UpgradeSessionState::Ready) {
            s.state = proto::UpgradeSessionState::Expired;
            let _ = s.save(&sh.cfg.root);
        }
        return None;
    }
    Some(s)
}

pub(crate) fn is_expired(s: &SessionState) -> bool {
    if s.state == proto::UpgradeSessionState::Expired {
        return true;
    }
    if s.state == proto::UpgradeSessionState::Applying {
        return false;
    }
    // 时刻是 ISO 8601 带时区；解析失败就当没过期（宁可多留，不误删）。
    match parse_iso(&s.updated_at) {
        Some(t) => {
            let age = std::time::SystemTime::now().duration_since(t).map(|d| d.as_secs() as i64).unwrap_or(0);
            age > SESSION_TTL_SECS
        }
        None => false,
    }
}

fn parse_iso(text: &str) -> Option<std::time::SystemTime> {
    // 认 2026-11-13T03:12:00+08:00、-05:00、Z（带或不带小数秒）
    let t = text.trim();
    let (date, rest) = t.split_once('T')?;
    let (time_part, offset_secs): (&str, i64) = if let Some(stripped) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
        (stripped, 0)
    } else {
        let tz_pos = rest.rfind(['+', '-'])?;
        let time_part = &rest[..tz_pos];
        let tz_str = &rest[tz_pos..];
        let sign: i64 = if tz_str.starts_with('-') { -1 } else { 1 };
        let tz_digits = &tz_str[1..];
        let (tz_h, tz_m): (i64, i64) = if let Some((h, m)) = tz_digits.split_once(':') {
            (h.parse().ok()?, m.parse().ok()?)
        } else if tz_digits.len() == 4 {
            (tz_digits[..2].parse().ok()?, tz_digits[2..].parse().ok()?)
        } else if tz_digits.len() == 2 {
            (tz_digits.parse().ok()?, 0)
        } else {
            return None;
        };
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        (time_part, sign * (tz_h * 3600 + tz_m * 60))
    };
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: i64 = d.next()?.parse().ok()?;
    let da: i64 = d.next()?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    let mut hms = time_part.split(':');
    let h: i64 = hms.next()?.parse().ok()?;
    let mi: i64 = hms.next()?.parse().ok()?;
    let s: i64 = hms.next()?.split('.').next()?.parse().ok()?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&mi) || !(0..=60).contains(&s) {
        return None;
    }
    let days = days_from_civil(y, mo, da);
    let secs = days * 86400 + h * 3600 + mi * 60 + s - offset_secs;
    if secs < 0 {
        return None;
    }
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64))
}

/// Howard Hinnant 的 days_from_civil。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `GET /v1/upgrade/inventory?files=0|1`
pub(crate) fn inventory(sh: &Shared, want_files: bool) -> Response {
    let root = &sh.cfg.root;
    let key = match key_of(root) {
        Ok(k) => k,
        Err(e) => return err_upgrade(500, proto::upgrade_error_code::UPGRADE_DISABLED, format!("{e:#}")),
    };
    let installed = store::installed_manifest(root);
    let managed = installed.is_some();
    let mut files_out = Vec::new();
    let mut digest = String::new();
    if let Some(m) = &installed {
        let disk = store::disk_hashes(root, &m.files);
        digest = store::digest_of(&disk);
        if want_files {
            for f in &m.files {
                let actual = disk.get(&f.path).cloned().flatten();
                let state = match &actual {
                    None => proto::UpgradeFileState::Missing,
                    Some(h) if h == &f.sha256 => proto::UpgradeFileState::Same,
                    Some(_) => proto::UpgradeFileState::Modified,
                };
                files_out.push(proto::UpgradeInventoryFile {
                    path: f.path.clone(),
                    bytes: actual.as_ref().map(|_| std::fs::metadata(store::safe_join(root, &f.path).unwrap_or_default()).map(|md| md.len()).unwrap_or(0)).unwrap_or(0),
                    sha256: actual.unwrap_or_default(),
                    state,
                    // 和已装清单一样时不用再给一遍；不一样时面板要靠它分清「包改没改这个文件」
                    installed_sha256: if state == proto::UpgradeFileState::Same { String::new() } else { f.sha256.clone() },
                });
            }
        }
    }
    let agent_exe = agent_exe_info(sh);
    let site = sh.default_site();
    let (running, queued) = site.backend_load();
    let stack = site.stack();
    let busy = proto::UpgradeBusy {
        job_id: site.active_job_id(),
        backend_running: running,
        backend_queued: queued,
        stack_lock: stack.as_ref().map(|s| if s.lock.held { s.lock.command.clone() } else { String::new() }).unwrap_or_default(),
    };
    let services_running = stack.as_ref().map(|s| s.services.iter().any(|sv| sv.state == proto::SvcState::Ok || sv.pid != 0)).unwrap_or(false);
    let can_rollback = crate::upgrade_apply::last_committed_upgrade(root).is_some();
    let last = read_last_history(root);
    json_ok(
        200,
        &proto::UpgradeInventory {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            enabled: managed && (!sh.cfg.upgrade.require_key || key.is_some()),
            key_id: key.as_ref().map(|k| k.key_id()).unwrap_or_default(),
            accept_channels: sh.cfg.upgrade.accept_channels.clone(),
            accept_dirty: sh.cfg.upgrade.accept_dirty,
            managed,
            release: installed.as_ref().and_then(|m| m.release.clone()),
            components: installed.as_ref().map(|m| m.components.clone()).unwrap_or_default(),
            agent_exe: Some(agent_exe),
            files: files_out,
            digest,
            disk_free_bytes: store::disk_free_bytes(root),
            busy,
            services_running,
            can_rollback,
            last,
            release_json_sha256: store::release_json_sha256(root).unwrap_or_default(),
        },
    )
}

/// 最近一条历史。只看最后一行就够：同一次升级写了两行的，留的也是后写的那行（见 `upgrade_apply::read_history`）。
fn read_last_history(root: &Path) -> Option<proto::UpgradeReport> {
    let path = store::upgrade_dir(root).join("history.jsonl");
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().rev().find_map(|l| serde_json::from_str::<proto::UpgradeReport>(l.trim()).ok())
}

/// 正在运行的代理 exe 若位于安装根内，返回其相对于安装根的 `/` 分隔路径（如 `"deploy-dash-agent.exe"`）。
pub(crate) fn running_agent_rel_path(sh: &Shared) -> Option<String> {
    let exe = sh.startup_exe_path.as_ref()?;
    let root_canon = std::fs::canonicalize(&sh.cfg.root).unwrap_or_else(|_| sh.cfg.root.clone());
    let exe_canon = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.clone());
    let rel = exe_canon.strip_prefix(&root_canon).ok()?;
    let joined = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    (!joined.is_empty()).then_some(joined)
}

/// 代理自己的 exe：种类（headless / panel）、版本、sha256、字节数（优先取启动时缓存，避免换文件后读到新文件误判已升级）。
pub(crate) fn agent_exe_info(sh: &Shared) -> proto::UpgradeAgentExe {
    let kind = if sh.cfg.headless { proto::agent_kind::HEADLESS } else { proto::agent_kind::PANEL };
    let (sha256, bytes) = if !sh.startup_exe_sha256.is_empty() {
        (sh.startup_exe_sha256.clone(), sh.startup_exe_bytes)
    } else {
        std::env::current_exe()
            .ok()
            .map(|p| (store::file_sha256(&p).unwrap_or_default(), std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0)))
            .unwrap_or_default()
    };
    proto::UpgradeAgentExe { kind: kind.to_string(), version: AGENT_VERSION.to_string(), sha256, bytes }
}

/// `POST /v1/upgrade/nonce`
pub(crate) fn nonce(sh: &Shared) -> Response {
    // 要密钥却没有密钥：403；不要密钥时也照发（面板可能仍然想签名，规则留给交清单那一步）
    if let Err(resp) = key_gate(sh) {
        return resp;
    }
    let n = match sh.upgrade.nonces.lock() {
        Ok(mut m) => m.issue(),
        Err(_) => return err_upgrade(500, "internal", "随机数池拿不到"),
    };
    let expires = std::time::SystemTime::now() + upgrade_key::NONCE_TTL;
    json_ok(
        200,
        &proto::UpgradeNonce { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), nonce: n, expires_at: crate::timefmt::iso(expires) },
    )
}

/// `POST /v1/upgrade/sessions`
pub(crate) fn open_session(sh: &Shared, req: &Request) -> Response {
    let root = &sh.cfg.root;
    if let Err(resp) = key_gate(sh) {
        return resp;
    }
    if store::installed_manifest(root).is_none() {
        return err_upgrade(409, proto::upgrade_error_code::NOT_MANAGED, "这台不是发布包装出来的部署（根下没有读得懂的 release.json），升不了");
    }
    if let Some(id) = sh.default_site().active_job_id() {
        return busy(id);
    }
    let id = new_session_id();
    // 之前还没应用的会话作废（已传的内容留着）
    supersede_open_sessions(sh, &id);
    let state = SessionState {
        id: id.clone(),
        state: proto::UpgradeSessionState::Open,
        manifest: None,
        have: HashMap::new(),
        plan: None,
        problems: Vec::new(),
        created_at: now_iso(),
        updated_at: now_iso(),
        not_needed: Default::default(),
    };
    let s_lock = sh.upgrade.lock_session(&id);
    let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = state.save(root) {
        return err_upgrade(500, "internal", format!("建会话目录失败：{e}"));
    }
    sh.audit_upgrade(req, "upgrade.session_open", serde_json::json!({ "session": id }), "ok");
    let expires = std::time::SystemTime::now() + std::time::Duration::from_secs(SESSION_TTL_SECS as u64);
    json_ok(
        201,
        &proto::UpgradeSessionCreated {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            session: id,
            max_chunk_bytes: proto::MAX_CHUNK_BYTES,
            expires_at: crate::timefmt::iso(expires),
        },
    )
}

fn supersede_open_sessions(sh: &Shared, keep: &str) {
    let dir = store::sessions_dir(&sh.cfg.root);
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for e in entries.flatten() {
        let id = e.file_name().to_string_lossy().to_string();
        if id == keep || !store::valid_session_id(&id) {
            continue;
        }
        let s_lock = sh.upgrade.lock_session(&id);
        let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut s) = SessionState::load(&sh.cfg.root, &id) {
            if matches!(s.state, proto::UpgradeSessionState::Open | proto::UpgradeSessionState::Ready) {
                s.state = proto::UpgradeSessionState::Superseded;
                s.updated_at = now_iso();
                let _ = s.save(&sh.cfg.root);
            }
        }
    }
}

/// `GET /v1/upgrade/sessions/<id>`
pub(crate) fn get_session(sh: &Shared, id: &str) -> Response {
    if !store::valid_session_id(id) {
        return err_upgrade(400, proto::error_code::BAD_REQUEST, format!("会话号不合法：{id}"));
    }
    let s_lock = sh.upgrade.lock_session(id);
    let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
    match session_of(sh, id) {
        Some(s) => json_ok(200, &session_view(sh, &s)),
        None => err_upgrade(404, proto::upgrade_error_code::SESSION_STATE, format!("没有这个会话，或者它已经过期：{id}")),
    }
}

fn session_view(_sh: &Shared, s: &SessionState) -> proto::UpgradeSession {
    let (missing, bytes) = s.missing();
    proto::UpgradeSession {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        session: s.id.clone(),
        state: s.state,
        missing,
        missing_bytes: bytes,
        plan: s.plan.clone(),
        problems: s.problems.clone(),
    }
}

/// `PUT /v1/upgrade/sessions/<id>/manifest`（要签名）
pub(crate) fn put_manifest(sh: &Shared, req: &Request, headers: Option<&SignHeaders>, id: &str, body: &[u8]) -> Response {
    if !store::valid_session_id(id) {
        sh.audit_upgrade(req, "upgrade.manifest", serde_json::json!({ "session": id }), "bad_request");
        return err_upgrade(400, proto::error_code::BAD_REQUEST, format!("会话号不合法：{id}"));
    }
    let root = &sh.cfg.root;
    let key = match key_gate(sh) {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let use_ = format!("{}:{id}", proto::SIGN_USE_MANIFEST);
    let hash = upgrade_key::body_sha256(body);
    // 有密钥就验（缺省不要求密钥、又没有密钥时跳过）
    if key.is_some() {
        let mut nonces = match sh.upgrade.nonces.lock() {
            Ok(n) => n,
            Err(_) => return err_upgrade(500, "internal", "随机数池拿不到"),
        };
        if let Err(e) = upgrade_key::verify_request(key.as_ref(), &mut nonces, headers, &use_, &hash) {
            sh.audit_upgrade(req, "upgrade.manifest", serde_json::json!({ "session": id }), e.code());
            return err_upgrade(403, e.code(), e.message());
        }
    }
    let s_lock = sh.upgrade.lock_session(id);
    let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = match session_of(sh, id) {
        Some(s) => s,
        None => return err_upgrade(404, proto::upgrade_error_code::SESSION_STATE, format!("没有这个会话，或者它已经过期：{id}")),
    };
    if !matches!(state.state, proto::UpgradeSessionState::Open) {
        return err_upgrade(409, proto::upgrade_error_code::SESSION_STATE, format!("会话现在是 {}，不能再交清单", state_label(state.state)));
    }
    let manifest: proto::UpgradeManifest = match serde_json::from_slice(body) {
        Ok(m) => m,
        Err(e) => return err_upgrade(400, proto::upgrade_error_code::BAD_MANIFEST, format!("清单认不出来：{e}")),
    };
    // 路径与哈希把关（设计 5.1）：整份拒绝
    if let Err(e) = store::check_manifest_paths(&manifest)
        .and_then(|_| crate::upgrade_archive::check_package(root, &manifest))
    {
        sh.audit_upgrade(req, "upgrade.manifest", serde_json::json!({ "session": id }), "bad_manifest");
        return err_upgrade(400, proto::upgrade_error_code::BAD_MANIFEST, e);
    }
    // 渠道和 dirty（设计 5.9）
    if let Some(rel) = &manifest.release {
        if !sh.cfg.upgrade.accept_channels.is_empty() && !sh.cfg.upgrade.accept_channels.iter().any(|c| c == &rel.channel) {
            sh.audit_upgrade(req, "upgrade.manifest", serde_json::json!({ "session": id }), proto::upgrade_error_code::CHANNEL_REFUSED);
            return err_upgrade(
                403,
                proto::upgrade_error_code::CHANNEL_REFUSED,
                format!("这台只收这些渠道的包：{}（来的是 {}）", sh.cfg.upgrade.accept_channels.join("、"), rel.channel),
            );
        }
    }
    if !sh.cfg.upgrade.accept_dirty && manifest.components.iter().any(|c| c.dirty) {
        sh.audit_upgrade(req, "upgrade.manifest", serde_json::json!({ "session": id }), proto::upgrade_error_code::CHANNEL_REFUSED);
        return err_upgrade(403, proto::upgrade_error_code::CHANNEL_REFUSED, "这台不收带 dirty 的包（有部件是用没提交的代码编的）");
    }
    // 代理 exe 种类要对（设计 4.8）
    if let Some(a) = &manifest.agent {
        let mine = agent_exe_info(sh);
        if a.kind != mine.kind {
            return err_upgrade(
                409,
                proto::upgrade_error_code::AGENT_KIND_MISMATCH,
                format!("清单里代理是 {}，这台跑的是 {}（面板 exe 的 --agent 身份不单独升）", a.kind, mine.kind),
            );
        }
    }
    // 判一遍，算 plan（设计 4.4）
    let installed = store::installed_manifest(root);
    // 方向判定（设计 4.4）：来源比已装的旧就直接拒；同版本同内容放行，由 `upgrade_run` 回 `nothing_to_do`
    if let (Some(new_rel), Some(cur)) = (&manifest.release, installed.as_ref().and_then(|m| m.release.as_ref())) {
        let order = proto::compare_release(new_rel, &manifest.components, cur, &installed.as_ref().map(|m| m.components.clone()).unwrap_or_default());
        if order == proto::ReleaseOrder::Older {
            sh.audit_upgrade(req, "upgrade.manifest", serde_json::json!({ "session": id }), proto::upgrade_error_code::SESSION_STATE);
            return err_upgrade(
                409,
                proto::upgrade_error_code::SESSION_STATE,
                format!("来源包比这台装的旧（这台是 {}，来源是 {}）", cur.version, new_rel.version),
            );
        }
    }
    let self_rel = running_agent_rel_path(sh);
    let not_self = |path: &str| self_rel.as_deref().is_none_or(|s| !path.eq_ignore_ascii_case(s));
    let inst_files: Vec<proto::UpgradeFile> = installed
        .as_ref()
        .map(|m| m.files.iter().filter(|f| not_self(&f.path)).cloned().collect())
        .unwrap_or_default();
    let new_files: Vec<proto::UpgradeFile> = manifest.files.iter().filter(|f| not_self(&f.path)).cloned().collect();
    let disk = store::disk_hashes(root, &inst_files);
    let decision = store::decide(
        &inst_files,
        &new_files,
        &disk,
        &[],
    );
    let needs_stop = store::needs_stop(&decision);
    // 只要「这次真要换、服务器上又没有」的内容（设计 4.4）：
    // - 盘上已经是这份内容的文件、本机改过而包没改的文件，这次不动，内容不用收；
    // - 要的内容盘上别的路径正好有，就在本机复制进内容库；
    // - 剩下的才算缺（以前传过、还留在内容库里的也不算缺）。
    let release_json_on_disk = store::release_json_sha256(root);
    let mut stageable = store::swap_blobs(&manifest, &decision, release_json_on_disk.as_deref());
    if let Some(a) = &manifest.agent {
        // 代理 exe 也一样：盘上（包里带的那份）正好是它，就不用传
        stageable.insert(a.sha256.clone(), a.bytes);
    }
    let staged = store::stage_from_disk(root, &stageable, &disk);
    let not_needed = store::unneeded_blobs(&manifest, &decision, release_json_on_disk.as_deref());
    let (_, missing_bytes) = {
        let mut probe = state.clone();
        probe.manifest = Some(manifest.clone());
        probe.not_needed = not_needed.clone();
        probe.have = blob_have(root, &probe);
        probe.missing()
    };
    let disk_free = store::disk_free_bytes(root);
    let disk_needed = missing_bytes + missing_bytes; // 收的内容 + 备份一份
    if disk_free > 0 && disk_free < disk_needed {
        return err_upgrade(
            507,
            proto::upgrade_error_code::DISK_FULL,
            format!("磁盘不够：还要 {:.0} MB，只剩 {:.0} MB", disk_needed as f64 / 1e6, disk_free as f64 / 1e6),
        );
    }
    let components_changed = components_changed(installed.as_ref(), &manifest);
    let plan = proto::UpgradePlan {
        add: decision.add.len() as u32,
        replace: decision.replace.len() as u32,
        delete: decision.delete.len() as u32,
        kept_modified: decision.kept_modified.clone(),
        conflicts: decision.conflicts.clone(),
        components_changed,
        needs_stop,
        agent_changes: manifest.agent.is_some(),
        disk_needed_bytes: disk_needed,
        disk_free_bytes: disk_free,
    };
    state.manifest = Some(manifest.clone());
    state.plan = Some(plan);
    state.not_needed = not_needed;
    state.have = blob_have(root, &state);
    state.updated_at = now_iso();
    state.refresh_ready();
    if let Err(e) = state.save(root) {
        return err_upgrade(500, "internal", format!("存会话失败：{e}"));
    }
    if let Ok(text) = serde_json::to_string_pretty(&manifest)
        && let Ok(sdir) = store::session_dir(root, id)
    {
        let tmp = sdir.join("manifest.json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, sdir.join("manifest.json"));
        }
    }
    sh.audit_upgrade(
        req,
        "upgrade.manifest",
        serde_json::json!({
            "session": id,
            "files": manifest.files.len(),
            "not_needed": state.not_needed.len(),
            "staged_from_disk": staged.len(),
            "missing_bytes": missing_bytes,
        }),
        "accepted",
    );
    json_ok(200, &session_view(sh, &state))
}

fn components_changed(installed: Option<&proto::UpgradeManifest>, new: &proto::UpgradeManifest) -> Vec<String> {
    let mut out = Vec::new();
    for c in &new.components {
        let old = installed.and_then(|m| m.components.iter().find(|o| o.id == c.id));
        let same = old.is_some_and(|o| o.sha256 == c.sha256 && o.version == c.version);
        if !same {
            out.push(c.id.clone());
        }
    }
    out
}

/// 内容库里已经有的那些（跨会话共用），按清单里的字节数截断。
fn blob_have(root: &std::path::Path, s: &SessionState) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for (sha, want) in s.wanted() {
        if let Some(len) = store::blob_len(root, &sha) {
            if len == want {
                out.insert(sha, len);
            }
        }
    }
    out
}

fn state_label(s: proto::UpgradeSessionState) -> &'static str {
    match s {
        proto::UpgradeSessionState::Open => "open",
        proto::UpgradeSessionState::Ready => "ready",
        proto::UpgradeSessionState::Applying => "applying",
        proto::UpgradeSessionState::Done => "done",
        proto::UpgradeSessionState::Failed => "failed",
        proto::UpgradeSessionState::Superseded => "superseded",
        proto::UpgradeSessionState::Expired => "expired",
        proto::UpgradeSessionState::Unknown => "unknown",
    }
}

/// `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>?offset=<n>`（只要令牌）
pub(crate) fn put_blob(sh: &Shared, req: &Request, id: &str, sha: &str, offset: u64, body: &[u8]) -> Response {
    if !store::valid_session_id(id) {
        return err_upgrade(400, proto::error_code::BAD_REQUEST, format!("会话号不合法：{id}"));
    }
    if !store::valid_sha256(sha) {
        return err_upgrade(400, proto::error_code::BAD_REQUEST, format!("sha256 不合法：{sha}"));
    }
    if body.len() as u64 > proto::MAX_CHUNK_BYTES {
        return err_upgrade(413, "payload_too_large", format!("一块最多 {} 字节", proto::MAX_CHUNK_BYTES));
    }
    // 严格锁序：session_lock -> blob_lock，避免并发 upload 交错写 .part 或覆盖 state.json
    let s_lock = sh.upgrade.lock_session(id);
    let _sg = s_lock.lock().unwrap_or_else(|e| e.into_inner());
    let b_lock = sh.upgrade.lock_blob(sha);
    let _bg = b_lock.lock().unwrap_or_else(|e| e.into_inner());

    let root = &sh.cfg.root;
    let mut state = match session_of(sh, id) {
        Some(s) => s,
        None => return err_upgrade(404, proto::upgrade_error_code::SESSION_STATE, format!("没有这个会话，或者它已经过期：{id}")),
    };
    if !matches!(state.state, proto::UpgradeSessionState::Open | proto::UpgradeSessionState::Ready) {
        return err_upgrade(409, proto::upgrade_error_code::SESSION_STATE, format!("会话现在是 {}，不能传内容", state_label(state.state)));
    }
    let wanted = state.wanted();
    let Some(&want) = wanted.get(sha) else {
        let why = if state.not_needed.contains(sha) {
            format!("这份内容这次用不到（盘上已经有），不用传：{sha}")
        } else {
            format!("这份内容不在会话的清单里：{sha}")
        };
        return err_upgrade(404, proto::upgrade_error_code::NOT_IN_MANIFEST, why);
    };
    // 已经收齐过的内容：直接算完
    if store::blob_len(root, sha) == Some(want) {
        state.have.insert(sha.to_string(), want);
        state.updated_at = now_iso();
        state.refresh_ready();
        let _ = state.save(root);
        return json_ok(
            200,
            &proto::UpgradeBlobAck { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), sha256: sha.to_string(), have: want, complete: true },
        );
    }
    let Some(end) = offset.checked_add(body.len() as u64) else {
        return err_upgrade(400, "bad_request", "offset 溢出");
    };
    if end > want {
        return err_upgrade(400, "bad_request", format!("这一块超过了清单里的字节数（{want}）"));
    }
    // 偏移必须等于已经收到的字节数（设计 4.5）：对不上就回 409，同时兼容 ErrorBody 与 UpgradeBlobAck。
    let cur = store::blob_part_len(root, sha);
    if offset != cur {
        return json_ok(
            409,
            &serde_json::json!({
                "schema": proto::SCHEMA,
                "agent_version": AGENT_VERSION,
                "error": proto::upgrade_error_code::OFFSET_MISMATCH,
                "message": format!("偏移不对：已收到 {cur} 字节，请从 {cur} 接着传"),
                "busy_job_id": serde_json::Value::Null,
                "sha256": sha,
                "have": cur,
                "complete": false,
            }),
        );
    }
    let have = match store::append_blob(root, sha, offset, body) {
        Ok(h) => h,
        Err(e) => return err_upgrade(500, "internal", format!("写内容失败：{e}")),
    };
    if have != end {
        return err_upgrade(500, "internal", "写进去的字节数不对");
    }
    state.have.insert(sha.to_string(), have);
    let mut complete = false;
    if have == want {
        match store::finish_blob(root, sha, want) {
            Ok(true) => complete = true,
            Ok(false) => {}
            Err(e) if e == "hash_mismatch" => {
                state.have.insert(sha.to_string(), 0);
                state.updated_at = now_iso();
                let _ = state.save(root);
                sh.audit_upgrade(req, "upgrade.blob", serde_json::json!({ "session": id, "sha256": sha }), "hash_mismatch");
                return err_upgrade(422, proto::upgrade_error_code::HASH_MISMATCH, "收齐了但 sha256 不对，这份已经删掉，请重传");
            }
            Err(e) => return err_upgrade(500, "internal", e),
        }
    }
    state.updated_at = now_iso();
    state.refresh_ready();
    if let Err(e) = state.save(root) {
        return err_upgrade(500, "internal", format!("存会话失败：{e}"));
    }
    json_ok(
        200,
        &proto::UpgradeBlobAck { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), sha256: sha.to_string(), have, complete },
    )
}

/// `GET /v1/upgrade/history?limit=10`
pub(crate) fn history(sh: &Shared, limit: usize) -> Response {
    // 同一次升级写了两行的（换完文件接着换代理），`read_history` 已经合成一条
    let mut items = crate::upgrade_apply::read_history(&sh.cfg.root);
    items.reverse(); // 新的在前
    items.truncate(limit.clamp(1, 100));
    json_ok(200, &proto::UpgradeHistory { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), items })
}

/// 升级请求的签名校验（`POST /v1/jobs` 用；设计 4.6 三种任务都要签名）。
///
/// U2 接上三个升级任务时才用到；留在这里是因为它和 `put_manifest` 的验签共用一套规则。
pub(crate) fn verify_job_signature(sh: &Shared, headers: Option<&SignHeaders>, body: &[u8]) -> Result<(), SignError> {
    // 有密钥才验；没有密钥且 require_key = false 时放行
    let key = match key_of(&sh.cfg.root) {
        Ok(Some(k)) => Some(k),
        Ok(None) if !sh.cfg.upgrade.require_key => return Ok(()),
        Ok(None) => return Err(SignError::Disabled),
        Err(_) => return Err(SignError::Signature),
    };
    let hash = upgrade_key::body_sha256(body);
    let mut nonces = sh.upgrade.nonces.lock().map_err(|_| SignError::Signature)?;
    upgrade_key::verify_request(key.as_ref(), &mut nonces, headers, proto::SIGN_USE_JOB, &hash)
}

fn json_ok<T: serde::Serialize>(status: u16, v: &T) -> Response {
    Response::json(status, proto::encode(v))
}

/// 令牌鉴权用的路径（`server::allowed` 里补）。
pub fn is_upgrade_path(segs: &[&str]) -> bool {
    matches!(segs, ["v1", "upgrade", ..])
}

/// 给 `server.rs` 用的：这几个端点要的请求体（有些要原始字节）。
pub enum UpgradeRoute<'a> {
    Inventory { files: bool },
    Nonce,
    OpenSession,
    GetSession { id: &'a str },
    PutManifest { id: &'a str },
    PutBlob { id: &'a str, sha: &'a str, offset: u64 },
    History { limit: usize },
}

/// 把路径翻译成升级路由；不是升级路径就是 `None`。
pub fn parse_route<'a>(method: &str, segs: &[&'a str], query: impl Fn(&str) -> Option<String>) -> Option<Result<UpgradeRoute<'a>, String>> {
    let r = match (method, segs) {
        ("GET", ["v1", "upgrade", "inventory"]) => {
            let files = matches!(query("files").as_deref(), Some("1") | Some("true"));
            Ok(UpgradeRoute::Inventory { files })
        }
        ("POST", ["v1", "upgrade", "nonce"]) => Ok(UpgradeRoute::Nonce),
        ("POST", ["v1", "upgrade", "sessions"]) => Ok(UpgradeRoute::OpenSession),
        ("GET", ["v1", "upgrade", "sessions", id]) => Ok(UpgradeRoute::GetSession { id }),
        ("PUT", ["v1", "upgrade", "sessions", id, "manifest"]) => Ok(UpgradeRoute::PutManifest { id }),
        ("PUT", ["v1", "upgrade", "sessions", id, "blobs", sha]) => {
            let offset = match query("offset") {
                None => 0,
                Some(v) => match v.parse::<u64>() {
                    Ok(n) => n,
                    Err(_) => return Some(Err("offset 要是非负整数".into())),
                },
            };
            Ok(UpgradeRoute::PutBlob { id, sha, offset })
        }
        ("GET", ["v1", "upgrade", "history"]) => {
            let limit = match query("limit") {
                None => 10,
                Some(v) => match v.parse::<usize>() {
                    Ok(n) => n,
                    Err(_) => return Some(Err("limit 要是正整数".into())),
                },
            };
            Ok(UpgradeRoute::History { limit })
        }
        _ => return None,
    };
    Some(r)
}

/// `allowed` 用：升级路径允许的方法。
pub fn allowed_method(segs: &[&str]) -> Option<&'static str> {
    Some(match segs {
        ["v1", "upgrade", "inventory"] | ["v1", "upgrade", "history"] | ["v1", "upgrade", "sessions", _] => "GET",
        ["v1", "upgrade", "nonce"] | ["v1", "upgrade", "sessions"] => "POST",
        ["v1", "upgrade", "sessions", _, "manifest"] | ["v1", "upgrade", "sessions", _, "blobs", _] => "PUT",
        _ => return None,
    })
}

/// 密钥指纹（写升级报告时用；审计里只记这个，不记密钥）。
pub(crate) fn key_fingerprint(sh: &Shared) -> String {
    key_of(&sh.cfg.root).ok().flatten().map(|k| k.key_id()).unwrap_or_default()
}

/// 便于单测：算一段内容的 sha256。
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

// ───────────────────── 升级任务（应用与换回） ─────────────────────

/// 一次升级类任务跑完的样子（`spawn_upgrade_job` 拿去收尾）。
pub struct JobOutcome {
    pub exit_code: i32,
    pub message: String,
    pub report: Option<proto::UpgradeReport>,
    pub cancelled: bool,
    pub handed_over: bool,
}

/// 把 `Shared` 包成状态机要的 `Env`：快照来自共享状态，停起走 `stack_cli`（mock 时走 `MockBackend`），增量同步走后端。
pub(crate) struct SharedEnv {
    sh: Arc<Shared>,
    /// 任务所在的站点：快照、模拟时的停起、增量同步、任务输出都走它。
    site: Arc<Site>,
    job_id: u64,
    cancel_flag: Option<Arc<AtomicBool>>,
    started: Instant,
    mock_fail: Option<String>,
    mock_busy_secs: u32,
    mock_up_count: AtomicUsize,
    mock_rolled_back: AtomicBool,
}

impl SharedEnv {
    pub(crate) fn for_recover(sh: Arc<Shared>) -> Self {
        let site = sh.default_site().clone();
        Self {
            sh,
            site,
            job_id: 0,
            cancel_flag: None,
            started: Instant::now(),
            mock_fail: None,
            mock_busy_secs: 0,
            mock_up_count: AtomicUsize::new(0),
            mock_rolled_back: AtomicBool::new(false),
        }
    }

    fn for_job(sh: Arc<Shared>, site: Arc<Site>, job_id: u64) -> Self {
        let cancel_flag = site.job_cancel_flag(job_id);
        let (mock_fail, mock_busy_secs) = if site.mock {
            crate::config::read_mock_upgrade_opts(&sh.cfg.toml_path())
        } else {
            (None, 0)
        };
        Self {
            sh,
            site,
            job_id,
            cancel_flag,
            started: Instant::now(),
            mock_fail,
            mock_busy_secs,
            mock_up_count: AtomicUsize::new(0),
            mock_rolled_back: AtomicBool::new(false),
        }
    }
}

impl crate::upgrade_run::Env for SharedEnv {
    fn snapshot(&self) -> Option<crate::backend::StackState> {
        let mut snap = self.site.fresh_stack()?;
        if self.site.mock {
            if self.mock_busy_secs > 0 && self.started.elapsed() < Duration::from_secs(self.mock_busy_secs as u64) {
                if let Some(b) = snap.backend.as_mut() {
                    b.worker_idle_secs = 0;
                }
            }
            if self.mock_up_count.load(Ordering::SeqCst) > 0 && !self.mock_rolled_back.load(Ordering::SeqCst) {
                if self.mock_fail.as_deref() == Some("check") {
                    if let Some(b) = snap.backend.as_mut() {
                        b.status = "degraded".into();
                    }
                    if let Some(be) = snap.services.iter_mut().find(|s| s.svc == proto::SvcName::Backend) {
                        be.state = proto::SvcState::Bad;
                    }
                } else if self.mock_fail.as_deref() == Some("storage") {
                    if let Some(b) = snap.backend.as_mut() {
                        b.storage_caught_up = false;
                    }
                }
            }
        }
        Some(snap)
    }

    fn stack(&self, args: &[&str], on_line: &mut dyn FnMut(&str)) -> anyhow::Result<crate::stack_cli::StackRun> {
        if self.site.mock && !crate::stack_cli::script_of(&self.sh.cfg.root).is_file() {
            let cmd = args.first().copied().unwrap_or("");
            if cmd == "down" {
                // `mock_upgrade_fail = "down"` 学真机上见过的样子：服务停掉了，`stack down` 最后才报错退出。
                // 这样「停失败以后把服务拉回来」那条路在 mock 下也走得到。
                let fail = self.mock_fail.as_deref() == Some("down");
                self.site.backend_send(crate::backend::BackendCommand::Down { force: false });
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline {
                    if self.site.stack().is_some_and(|s| s.services.iter().all(|sv| sv.pid == 0 && sv.state != proto::SvcState::Ok)) {
                        if fail {
                            let msg = "mock_upgrade_fail = down：模拟停服务失败（服务已经停掉，最后才报错）".to_string();
                            on_line(&msg);
                            return Ok(crate::stack_cli::StackRun { code: 4, lines: vec![msg] });
                        }
                        on_line("mock stack down: done");
                        return Ok(crate::stack_cli::StackRun { code: 0, lines: vec!["mock stack down: done".into()] });
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                anyhow::bail!("模拟环境停服务超时");
            } else if cmd == "up" {
                let n = self.mock_up_count.fetch_add(1, Ordering::SeqCst);
                if n == 0 && self.mock_fail.as_deref() == Some("up") {
                    let msg = "mock_upgrade_fail = up：模拟起服务失败".to_string();
                    on_line(&msg);
                    return Ok(crate::stack_cli::StackRun { code: 4, lines: vec![msg] });
                }
                if n > 0 {
                    self.mock_rolled_back.store(true, Ordering::SeqCst);
                }
                self.site.backend_send(crate::backend::BackendCommand::Up);
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline {
                    if self.site.stack().is_some_and(|s| s.services.iter().filter(|sv| sv.enabled).all(|sv| sv.state == proto::SvcState::Ok)) {
                        on_line("mock stack up: done");
                        return Ok(crate::stack_cli::StackRun { code: 0, lines: vec!["mock stack up: done".into()] });
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                anyhow::bail!("模拟环境起服务超时");
            }
        }
        crate::stack_cli::run_maintenance(&self.sh.cfg.root, args, on_line)
    }

    fn backend_busy(&self) -> Option<crate::stack_cli::BusyCheck> {
        if self.site.mock && !crate::stack_cli::script_of(&self.sh.cfg.root).is_file() {
            return None;
        }
        match crate::svc_upgrade::query_backend_busy(&self.sh.cfg.root) {
            Ok(busy) => Some(busy),
            Err(e) => {
                self.line(&format!("问后端忙不忙没问成（{e:#}），只看快照"));
                None
            }
        }
    }

    fn set_increments(&self, on: bool) -> Option<bool> {
        let stack = self.site.stack()?;
        if !stack.backend_ok() {
            return None;
        }
        self.site.backend_send(crate::backend::BackendCommand::SetIncrements(on));
        // 等快照里的 queue_paused 变过来（最多 20 秒）
        let want = !on;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if self.site.stack().and_then(|s| s.backend.map(|b| b.queue_paused)) == Some(want) {
                return Some(true);
            }
            if self.is_cancelled() {
                return Some(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Some(false)
    }

    fn line(&self, text: &str) {
        self.sh.push_job_line(&self.site, text);
    }

    fn sleep(&self, d: std::time::Duration) {
        std::thread::sleep(d);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst))
    }

    fn set_cancellable(&self, cancellable: bool) {
        if self.job_id > 0 {
            self.site.set_job_cancellable(self.job_id, cancellable);
        }
    }

    fn mock_fail_step(&self) -> Option<&str> {
        self.mock_fail.as_deref()
    }

    fn quiesce_broker(&self) {
        if crate::broker::quiesce(&self.sh.cfg.root) {
            self.line("换文件前停了协同 broker");
        }
    }

    fn resume_broker(&self) {
        match crate::broker::resume(&self.sh.cfg.root) {
            Ok(true) => self.line("按上次的打算把协同 broker 拉起来了"),
            Ok(false) => {}
            Err(e) => self.line(&format!("协同 broker 没有拉起来：{e}")),
        }
    }
}

/// 跑一个升级类任务（`upgrade` / `rollback` / `upgrade_agent`）。**同步阻塞**，由后台线程调。
pub(crate) fn run_job(sh: &Arc<Shared>, site: &Arc<Site>, id: u64, jr: &proto::JobRequest) -> JobOutcome {
    let root = &sh.cfg.root;
    let args = jr.args.upgrade.clone().unwrap_or_default();
    let label = crate::jobs::label_for(jr.kind, jr.args.service);
    let session = args.session.clone().unwrap_or_default();
    let manifest = if matches!(jr.kind, proto::JobKindName::Upgrade | proto::JobKindName::UpgradeAgent) {
        let s_lock = sh.upgrade.lock_session(&session);
        let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
        SessionState::load(root, &session).and_then(|s| s.manifest.clone())
    } else {
        None
    };

    if jr.kind == proto::JobKindName::UpgradeAgent {
        let Some(agent_exe) = manifest.as_ref().and_then(|m| m.agent.clone()) else {
            let msg = "会话清单里没有代理 exe（agent），不能升级代理".to_string();
            sh.push_job_line(site, &msg);
            return JobOutcome { exit_code: 2, message: msg, report: None, cancelled: false, handed_over: false };
        };
        return perform_agent_self_update(sh, site, id, &session, jr.kind, &agent_exe, None, None, None);
    }

    let p = crate::upgrade_run::Plan {
        root: root.clone(),
        session: if session.is_empty() { format!("rb-{id}") } else { session.clone() },
        kind: jr.kind,
        manifest: manifest.clone(),
        wait_idle_secs: args.wait_idle_secs.unwrap_or(300),
        allow_storage_rebuild: args.allow_storage_rebuild,
        ignore_unhealthy: args.ignore_unhealthy,
        overwrite_modified: args.overwrite_modified.clone(),
        check_secs: sh.cfg.upgrade.check_secs,
        keep_backups: sh.cfg.upgrade.keep_backups,
        by: site.client_of(id).unwrap_or_default(),
        from_ip: site.from_of(id).unwrap_or_default(),
        key_id: key_fingerprint(sh),
        skip_self_rel: running_agent_rel_path(sh),
    };
    sh.push_job_line(site, &format!("{label}开始：会话 {session}"));
    let env = SharedEnv::for_job(sh.clone(), site.clone(), id);
    let has_pkg_files = jr.kind == proto::JobKindName::Rollback
        || manifest.as_ref().is_some_and(|m| !m.files.is_empty() || m.release_json.is_some());

    let out = if has_pkg_files {
        crate::upgrade_run::run(&p, &env)
    } else {
        crate::upgrade_run::Outcome {
            report: proto::UpgradeReport {
                id: format!("{:04}-{session}", crate::upgrade_apply::next_seq(root)),
                kind: jr.kind,
                session: session.clone(),
                outcome: proto::UpgradeOutcome::NothingToDo,
                started_at: now_iso(),
                finished_at: now_iso(),
                message: "包文件清单为空".into(),
                by: p.by.clone(),
                from_ip: p.from_ip.clone(),
                key_id: p.key_id.clone(),
                ..Default::default()
            },
            lines: Vec::new(),
            cancelled: false,
        }
    };
    if out.cancelled {
        return JobOutcome { exit_code: 1, message: out.report.message.clone(), report: Some(out.report), cancelled: true, handed_over: false };
    }
    let exit_code = match out.report.outcome {
        proto::UpgradeOutcome::Ok | proto::UpgradeOutcome::NothingToDo => 0,
        proto::UpgradeOutcome::RolledBack => 1,
        _ => 2,
    };
    if jr.kind == proto::JobKindName::Upgrade
        && exit_code == 0
        && let Some(agent_exe) = manifest.as_ref().and_then(|m| m.agent.as_ref())
    {
        let mine = agent_exe_info(sh);
        if agent_exe.sha256 != mine.sha256 {
            return perform_agent_self_update(sh, site, id, &session, jr.kind, agent_exe, Some(out.report), None, None);
        }
    }
    JobOutcome { exit_code, message: out.report.message.clone(), report: Some(out.report), cancelled: false, handed_over: false }
}

/// 代理自更新闭环（设计第 6 节）：复制 `.new` → 试跑 `--self-test` → 写 `handover.json` → 改名 `.old`/`.exe` →
/// 释放端口与互斥量 → 拉起带 `--takeover` 的新进程 → 20 秒内 ping 核对；失败完整回退。
#[allow(clippy::too_many_arguments)]
pub(crate) fn perform_agent_self_update(
    sh: &Arc<Shared>,
    site: &Arc<Site>,
    job_id: u64,
    session: &str,
    kind: proto::JobKindName,
    agent: &proto::UpgradeAgentExe,
    files_report: Option<proto::UpgradeReport>,
    cur_exe_override: Option<PathBuf>,
    spawn_args_override: Option<Vec<std::ffi::OsString>>,
) -> JobOutcome {
    let root = &sh.cfg.root;
    let started_at = files_report.as_ref().map(|r| r.started_at.clone()).filter(|s| !s.is_empty()).unwrap_or_else(now_iso);
    let mine = agent_exe_info(sh);
    let seq = crate::upgrade_apply::next_seq(root);
    let report_id = format!("{seq:04}-{session}");
    let make_report = |outcome: proto::UpgradeOutcome, failed_step: &str, msg: String, rollback: Option<proto::UpgradeRollbackResult>| {
        let mut r = files_report.clone().unwrap_or_default();
        r.id = report_id.clone();
        r.kind = kind;
        r.session = session.to_string();
        r.outcome = outcome;
        r.started_at = started_at.clone();
        r.finished_at = now_iso();
        r.failed_step = failed_step.to_string();
        r.message = msg;
        r.rollback = rollback;
        r.by = site.client_of(job_id).unwrap_or_default();
        r.from_ip = site.from_of(job_id).unwrap_or_default();
        r.key_id = key_fingerprint(sh);
        r
    };

    if agent.kind != mine.kind {
        let msg = format!("代理种类不匹配：清单是 {}，正在跑的是 {}", agent.kind, mine.kind);
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    let cur_exe = match cur_exe_override {
        Some(p) => p,
        None => match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("定位当前代理 exe 失败：{e}");
                sh.push_job_line(site, &msg);
                let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg.clone(), None);
                let _ = crate::upgrade_apply::append_history(root, &rep);
                return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
            }
        },
    };
    let cur_sha = store::file_sha256(&cur_exe).unwrap_or_default();
    if cur_sha == agent.sha256 {
        let msg = format!("代理已经是最新版本（{}）", agent.version);
        sh.push_job_line(site, &msg);
        if let Some(mut r) = files_report {
            r.message = format!("{}；{msg}", r.message);
            return JobOutcome { exit_code: 0, message: r.message.clone(), report: Some(r), cancelled: false, handed_over: false };
        }
        let rep = make_report(proto::UpgradeOutcome::NothingToDo, proto::failed_step::NONE, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 0, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    let blob = store::blobs_dir(root).join(&agent.sha256);
    if !blob.is_file() {
        let msg = format!("内容库缺少新代理 exe：{}", agent.sha256);
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::AGENT_TRIAL, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    let Some(cur_name) = cur_exe.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        let msg = "代理 exe 文件名无效".to_string();
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::PREFLIGHT, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    };
    let new_exe = cur_exe.with_file_name(format!("{cur_name}.new"));
    let old_exe = cur_exe.with_file_name(format!("{cur_name}.old"));
    let _ = std::fs::remove_file(&new_exe);
    if let Err(e) = std::fs::copy(&blob, &new_exe) {
        let msg = format!("复制新代理到 {} 失败：{e}", new_exe.display());
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::AGENT_TRIAL, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&new_exe, std::fs::Permissions::from_mode(0o755));
    }
    if store::file_sha256(&new_exe).ok().as_deref() != Some(agent.sha256.as_str()) {
        let _ = std::fs::remove_file(&new_exe);
        let msg = "新代理复制到 .new 后 sha256 校验失败，已删除".to_string();
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::AGENT_TRIAL, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    // 2. 试跑 --self-test（10 秒超时）
    sh.push_job_line(site, &format!("试跑新代理：{} --self-test", new_exe.display()));
    if let Err(why) = trial_self_test(&new_exe, &agent.version) {
        let _ = std::fs::remove_file(&new_exe);
        let msg = format!("新代理试跑 --self-test 没过（{why}），未替换");
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::AGENT_TRIAL, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    // 3. 写 handover.json
    let ho = AgentHandover {
        job_id,
        session: session.to_string(),
        kind,
        from_version: AGENT_VERSION.to_string(),
        from_sha256: cur_sha,
        to_version: agent.version.clone(),
        to_sha256: agent.sha256.clone(),
        listen: sh.listen_addr().to_string(),
        started_at: started_at.clone(),
        by: site.client_of(job_id).unwrap_or_default(),
        from_ip: site.from_of(job_id).unwrap_or_default(),
        key_id: key_fingerprint(sh),
        old_pid: std::process::id(),
        files_report: files_report.clone(),
    };
    let ho_path = handover_path(root);
    let ho_tmp = ho_path.with_extension("json.tmp");
    if let Some(p) = ho_path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    if let Err(e) = serde_json::to_string_pretty(&ho)
        .map_err(std::io::Error::other)
        .and_then(|t| std::fs::write(&ho_tmp, t))
        .and_then(|()| std::fs::rename(&ho_tmp, &ho_path))
    {
        let _ = std::fs::remove_file(&new_exe);
        let _ = std::fs::remove_file(&ho_tmp);
        let msg = format!("写交接单失败：{e}");
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::AGENT_HANDOVER, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    // 4. 改名备份旧 .exe 并换上新 .exe
    let _ = std::fs::remove_file(&old_exe);
    if let Err(e) = std::fs::rename(&cur_exe, &old_exe) {
        let _ = std::fs::remove_file(&new_exe);
        let _ = std::fs::remove_file(&ho_path);
        let msg = format!("备份旧代理 exe 为 .old 失败：{e}");
        sh.push_job_line(site, &msg);
        let rep = make_report(proto::UpgradeOutcome::Failed, proto::failed_step::AGENT_HANDOVER, msg.clone(), None);
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 2, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }
    if let Err(e) = std::fs::rename(&new_exe, &cur_exe) {
        let _ = std::fs::rename(&old_exe, &cur_exe);
        let _ = std::fs::remove_file(&new_exe);
        let _ = std::fs::remove_file(&ho_path);
        let msg = format!("替换代理 exe 失败（已恢复原名）：{e}");
        sh.push_job_line(site, &msg);
        let rep = make_report(
            proto::UpgradeOutcome::RolledBack,
            proto::failed_step::AGENT_HANDOVER,
            msg.clone(),
            Some(proto::UpgradeRollbackResult { ok: true, message: "替换失败，已保留旧代理".into() }),
        );
        let _ = crate::upgrade_apply::append_history(root, &rep);
        return JobOutcome { exit_code: 1, message: msg, report: Some(rep), cancelled: false, handed_over: false };
    }

    // 5. 释放监听端口与单实例锁，拉起带 --takeover 的新代理
    sh.push_job_line(site, "已替换代理 exe，正在释放端口并拉起新代理进行交接...");
    sh.begin_handover_release();

    let spawn_args: Vec<std::ffi::OsString> = match spawn_args_override {
        Some(mut a) => {
            a.push("--takeover".into());
            a.push(std::process::id().to_string().into());
            a
        }
        None => build_takeover_args(std::env::args_os().skip(1), std::process::id()),
    };

    let spawned = spawn_detached(&cur_exe, &spawn_args);
    let mut handover_err: Option<String> = None;
    match spawned {
        Ok(mut child) => {
            let ping_addr = ping_target_addr(sh.listen_addr());
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut ok = false;
            while Instant::now() < deadline {
                if let Ok(Some(st)) = child.try_wait() {
                    handover_err = Some(format!("新代理进程提前退出（退出码 {:?}）", st.code()));
                    break;
                }
                if probe_new_agent_ping(ping_addr, &agent.version) {
                    ok = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
            if ok {
                sh.push_job_line(site, "新代理已就绪并接管端口，旧代理即将退出");
                sh.trigger_handover_shutdown();
                return JobOutcome { exit_code: 0, message: "新代理已接管".into(), report: None, cancelled: false, handed_over: true };
            }
            if handover_err.is_none() {
                handover_err = Some("新代理 20 秒内未应答 /v1/ping".into());
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        Err(e) => {
            handover_err = Some(format!("拉起新代理失败：{e}"));
        }
    }

    // 6. 交接失败：换回旧 exe 并重新接管端口与互斥量
    let why = handover_err.unwrap_or_else(|| "交接失败".into());
    let _ = std::fs::remove_file(&new_exe);
    let _ = std::fs::rename(&cur_exe, &new_exe);
    let restore_ok = std::fs::rename(&old_exe, &cur_exe).is_ok();
    let _ = std::fs::remove_file(&new_exe);
    let _ = std::fs::remove_file(&ho_path);
    sh.rollback_handover_rebind();

    let msg = if restore_ok {
        format!("代理交接失败（{why}），已换回旧代理并重新接管端口")
    } else {
        format!("代理交接失败（{why}），且回退原 exe 失败，请人工处理")
    };
    sh.push_job_line(site, &msg);
    let outcome = if restore_ok { proto::UpgradeOutcome::RolledBack } else { proto::UpgradeOutcome::Failed };
    let rep = make_report(
        outcome,
        proto::failed_step::AGENT_HANDOVER,
        msg.clone(),
        Some(proto::UpgradeRollbackResult { ok: restore_ok, message: msg.clone() }),
    );
    let _ = crate::upgrade_apply::append_history(root, &rep);
    JobOutcome { exit_code: if restore_ok { 1 } else { 2 }, message: msg, report: Some(rep), cancelled: false, handed_over: false }
}

fn trial_self_test(exe: &Path, expect_version: &str) -> Result<(), String> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--self-test")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("启动试跑失败：{e}"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = child.wait_with_output().map_err(|e| format!("读取输出失败：{e}"))?;
                if !status.success() {
                    let err = crate::token::decode_console(&out.stderr);
                    return Err(format!("退出码 {:?} {}", status.code(), err.trim()));
                }
                if !expect_version.is_empty() {
                    let combined = format!("{}\n{}", crate::token::decode_console(&out.stdout), crate::token::decode_console(&out.stderr));
                    if !combined.contains(expect_version) {
                        return Err(format!("输出中未包含期望版本 {expect_version}：{}", combined.trim()));
                    }
                }
                return Ok(());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("试跑超时（10 秒）".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("等待试跑失败：{e}")),
        }
    }
}

pub(crate) fn build_takeover_args<I>(orig_args: I, old_pid: u32) -> Vec<std::ffi::OsString>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut out = Vec::new();
    let mut skip_next = false;
    for arg in orig_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--takeover" {
            skip_next = true;
            continue;
        }
        // 免令牌不跨升级继承（2026-11-18）：`--no-auth` 只放行只读 GET，带它的代理上
        // 「重新初始化房间模型」「生成模型」这些写操作一律 401，而面板对 401 不弹提示，
        // 表现成「点了没反应」。升级是本机受控动作，新起的代理按缺省走令牌模式，
        // 面板用 `run\gui\agent.token` 自动注入，用户不用手输。
        if arg == "--no-auth" {
            continue;
        }
        // 安静退出只管「已经在跑」那一刻，接管起来的代理用不上；带过去的话，换回不认这个参数的老版本时新进程起不来。
        if arg == "--quiet-if-running" {
            continue;
        }
        out.push(arg);
    }
    out.push("--takeover".into());
    out.push(old_pid.to_string().into());
    out
}

fn spawn_detached(exe: &Path, args: &[std::ffi::OsString]) -> std::io::Result<std::process::Child> {
    let mk = |flags: u32| {
        let mut cmd = std::process::Command::new(exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | flags);
        }
        #[cfg(not(windows))]
        let _ = flags;
        cmd
    };
    #[cfg(windows)]
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    #[cfg(not(windows))]
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0;

    mk(CREATE_BREAKAWAY_FROM_JOB).spawn().or_else(|_| mk(0).spawn())
}

fn ping_target_addr(listen: std::net::SocketAddr) -> std::net::SocketAddr {
    if listen.ip().is_unspecified() {
        if listen.is_ipv6() {
            std::net::SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), listen.port())
        } else {
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), listen.port())
        }
    } else {
        listen
    }
}

fn probe_new_agent_ping(addr: std::net::SocketAddr, expect_version: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(800)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(800)));
    let req = format!("GET /v1/ping HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if s.read_to_end(&mut buf).is_err() {
        return false;
    }
    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..split]);
    if !head.lines().next().is_some_and(|l| l.contains(" 200 ")) {
        return false;
    }
    let body = String::from_utf8_lossy(&buf[split + 4..]);
    let Ok(ping) = proto::decode::<proto::Ping>(&body) else {
        return false;
    };
    ping.agent == proto::AGENT_NAME && (expect_version.is_empty() || ping.agent_version == expect_version)
}

/// 启动时交接收尾的结果。
pub(crate) struct HandoverDone {
    pub report: proto::UpgradeReport,
    pub message: String,
    /// 现在跑的确实是交接单里说的新版。
    pub ok: bool,
    /// 可以删的旧代理 exe（`<exe>.old`）。只有 `ok` 时才给；由调用方过一会儿再删。
    pub stale_old: Option<PathBuf>,
}

/// 启动时处理 `handover.json` 交接收尾（新进程 `--takeover` 闭环）。
///
/// 先核对**正在跑的 exe 的 sha256 是不是交接单里的新版**，对上了才报成功、才允许删 `<exe>.old`。
/// 对不上（换名被退回、换到一半断电后起来的还是旧版）就报失败，`<exe>.old` 留着不动：它可能是唯一的回退副本。
pub(crate) fn complete_handover_on_startup(root: &Path, table: &mut crate::jobs::JobTable) -> Option<HandoverDone> {
    complete_handover_with(root, table, std::env::current_exe().ok())
}

/// 没有交接单时旁边剩下的 `<exe>.old`：上一次交接已经收完尾，只是当时没删掉。
pub(crate) fn leftover_old_exe(root: &Path) -> Option<PathBuf> {
    if handover_path(root).exists() {
        return None;
    }
    let cur = std::env::current_exe().ok()?;
    let old = old_exe_of(&cur)?;
    old.is_file().then_some(old)
}

fn old_exe_of(cur: &Path) -> Option<PathBuf> {
    let name = cur.file_name()?.to_string_lossy().into_owned();
    Some(cur.with_file_name(format!("{name}.old")))
}

pub(crate) fn complete_handover_with(root: &Path, table: &mut crate::jobs::JobTable, cur_exe: Option<PathBuf>) -> Option<HandoverDone> {
    let ho_path = handover_path(root);
    let text = std::fs::read_to_string(&ho_path).ok()?;
    let ho: AgentHandover = serde_json::from_str(&text).ok()?;

    let cur_sha = cur_exe.as_deref().and_then(|p| store::file_sha256(p).ok()).unwrap_or_default();
    let ok = !cur_sha.is_empty() && cur_sha == ho.to_sha256;
    let (outcome, exit_code, msg) = if ok {
        let m = match &ho.files_report {
            Some(fr) if !fr.message.is_empty() => format!("{}；代理已升级（{} → {}）", fr.message, ho.from_version, ho.to_version),
            _ => format!("代理已升级并接管：{} → {}", ho.from_version, ho.to_version),
        };
        (proto::UpgradeOutcome::Ok, 0, m)
    } else if cur_sha == ho.from_sha256 {
        (
            proto::UpgradeOutcome::RolledBack,
            1,
            format!("代理升级没有完成（{} → {}）：现在跑的还是旧版 exe，交接单作废", ho.from_version, ho.to_version),
        )
    } else {
        (
            proto::UpgradeOutcome::Failed,
            2,
            format!(
                "代理升级没有完成（{} → {}）：现在跑的 exe 既不是交接单里的旧版也不是新版，旁边的 .old 没有动，请人工核对",
                ho.from_version, ho.to_version
            ),
        )
    };
    let _ = std::fs::remove_file(&ho_path);

    let mut rep = ho.files_report.clone().unwrap_or_default();
    // 同一次任务里已经换过文件的，沿用那份报告的编号（和 applied\<编号> 目录对得上）；只升代理的才新取一个。
    if rep.id.is_empty() {
        rep.id = format!("{:04}-{}", crate::upgrade_apply::next_seq(root), ho.session);
    }
    rep.kind = ho.kind;
    rep.session = ho.session.clone();
    rep.outcome = outcome;
    if rep.started_at.is_empty() {
        rep.started_at = ho.started_at.clone();
    }
    rep.finished_at = now_iso();
    rep.failed_step = if ok { String::new() } else { proto::failed_step::AGENT_HANDOVER.to_string() };
    rep.message = msg.clone();
    rep.rollback = (!ok).then(|| proto::UpgradeRollbackResult { ok: outcome == proto::UpgradeOutcome::RolledBack, message: msg.clone() });
    rep.by = ho.by.clone();
    rep.from_ip = ho.from_ip.clone();
    rep.key_id = ho.key_id.clone();

    table.complete_handover(ho.job_id, exit_code, msg.clone(), Some(rep.clone()));
    if store::valid_session_id(&ho.session)
        && let Some(mut s) = SessionState::load(root, &ho.session)
    {
        s.state = if ok { proto::UpgradeSessionState::Done } else { proto::UpgradeSessionState::Failed };
        s.updated_at = now_iso();
        let _ = s.save(root);
    }
    let _ = crate::upgrade_apply::append_history(root, &rep);
    let stale_old = if ok { cur_exe.as_deref().and_then(old_exe_of).filter(|p| p.is_file()) } else { None };
    Some(HandoverDone { report: rep, message: msg, ok, stale_old })
}
/// 便于单测：`token::base64url` 的转发（测试里要造 Bearer）。
pub fn base64url(bytes: &[u8]) -> String {
    token::base64url(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_look_like_the_design() {
        let a = new_session_id();
        let b = new_session_id();
        assert!(a.starts_with('u'), "{a}");
        assert_eq!(a.len(), 1 + 15 + 1 + 4, "{a}");
        assert_ne!(a, b, "随机段不同");
    }

    #[test]
    fn route_parsing() {
        let q = |k: &str| -> Option<String> {
            match k {
                "files" => Some("1".into()),
                "offset" => Some("16".into()),
                "limit" => Some("5".into()),
                _ => None,
            }
        };
        assert!(matches!(parse_route("GET", &["v1", "upgrade", "inventory"], q), Some(Ok(UpgradeRoute::Inventory { files: true }))));
        assert!(matches!(parse_route("POST", &["v1", "upgrade", "nonce"], q), Some(Ok(UpgradeRoute::Nonce))));
        assert!(matches!(parse_route("POST", &["v1", "upgrade", "sessions"], q), Some(Ok(UpgradeRoute::OpenSession))));
        assert!(matches!(parse_route("GET", &["v1", "upgrade", "sessions", "s1"], q), Some(Ok(UpgradeRoute::GetSession { id: "s1" }))));
        assert!(matches!(parse_route("PUT", &["v1", "upgrade", "sessions", "s1", "manifest"], q), Some(Ok(UpgradeRoute::PutManifest { id: "s1" }))));
        match parse_route("PUT", &["v1", "upgrade", "sessions", "s1", "blobs", "abc"], q) {
            Some(Ok(UpgradeRoute::PutBlob { id, sha, offset })) => {
                assert_eq!((id, sha, offset), ("s1", "abc", 16));
            }
            other => panic!("应当解析成 PutBlob，实际 {other:?}", other = if other.is_some() { "Some" } else { "None" }),
        }
        assert!(matches!(parse_route("GET", &["v1", "upgrade", "history"], q), Some(Ok(UpgradeRoute::History { limit: 5 }))));
        assert!(parse_route("GET", &["v1", "jobs"], q).is_none(), "不是升级路径");
        assert!(parse_route("DELETE", &["v1", "upgrade", "nonce"], q).is_none(), "方法不对");
    }

    #[test]
    fn allowed_methods() {
        assert_eq!(allowed_method(&["v1", "upgrade", "inventory"]), Some("GET"));
        assert_eq!(allowed_method(&["v1", "upgrade", "sessions"]), Some("POST"));
        assert_eq!(allowed_method(&["v1", "upgrade", "sessions", "x", "manifest"]), Some("PUT"));
        assert_eq!(allowed_method(&["v1", "upgrade", "sessions", "x", "blobs", "y"]), Some("PUT"));
        assert_eq!(allowed_method(&["v1", "upgrade", "nope"]), None);
    }

    #[test]
    fn iso_parse_round_trip() {
        let t_pos = parse_iso("2026-11-13T03:12:00+08:00").unwrap();
        let secs_pos = t_pos.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        // 2026-11-13T03:12:00+08:00 == 2026-11-12T19:12:00Z
        assert_eq!(secs_pos, 1794539520 - 8 * 3600);

        let t_neg = parse_iso("2026-11-12T14:12:00-05:00").unwrap();
        assert_eq!(t_neg.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1794539520 - 8 * 3600);

        let t_z = parse_iso("2026-11-12T19:12:00Z").unwrap();
        assert_eq!(t_z.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1794539520 - 8 * 3600);

        assert!(parse_iso("garbage").is_none());
        assert!(parse_iso("2026-11-13").is_none(), "没有 T 不算");
    }

    #[test]
    fn build_takeover_args_strips_old_takeover_and_appends_new_pid() {
        let args = build_takeover_args(
            ["--mock", "--takeover", "123", "--root", "D:\\r"].into_iter().map(Into::into),
            456,
        );
        assert_eq!(
            args,
            vec![
                std::ffi::OsString::from("--mock"),
                "--root".into(),
                "D:\\r".into(),
                "--takeover".into(),
                "456".into(),
            ]
        );
    }

    /// 免令牌不跨升级继承（2026-11-18）：`--no-auth` 只放行只读 GET，带它的代理上
    /// 「重新初始化房间模型」这类写操作一律 401，而面板对 401 不弹提示——现场表现成
    /// 「点了没反应」。升级拉起的新代理按缺省走令牌模式，面板从 `run\gui\agent.token`
    /// 自动注入，用户不用手输。
    #[test]
    fn build_takeover_args_drops_no_auth_so_writes_keep_working_after_upgrade() {
        let args = build_takeover_args(
            ["--root", "D:\\r", "--listen", "127.0.0.1:8600", "--no-auth"]
                .into_iter()
                .map(Into::into),
            789,
        );
        assert_eq!(
            args,
            vec![
                std::ffi::OsString::from("--root"),
                "D:\\r".into(),
                "--listen".into(),
                "127.0.0.1:8600".into(),
                "--takeover".into(),
                "789".into(),
            ],
            "新代理不再带 --no-auth：写操作要能过"
        );
        assert!(
            !args.iter().any(|a| a == "--no-auth"),
            "免令牌不得跨升级继承: {args:?}"
        );
    }

    #[test]
    fn build_takeover_args_drops_quiet_if_running() {
        let args = build_takeover_args(["--root", "D:\\r", "--quiet-if-running"].into_iter().map(Into::into), 321);
        assert_eq!(args, vec![std::ffi::OsString::from("--root"), "D:\\r".into(), "--takeover".into(), "321".into()]);
    }

    /// 备一个「重启后」的现场：一个被标成 lost 的交接任务、一个 applying 的会话、一张交接单、三份 exe。
    /// 返回（根，任务号，正在跑的 exe，`.old`）。`running` 决定正在跑的那份内容是新版、旧版还是别的。
    fn handover_scene(tag: &str, running: &[u8], files_report: Option<proto::UpgradeReport>) -> (PathBuf, u64, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("upgrade-handover-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("run/gui/jobs")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();

        let (mut table, _) = crate::jobs::JobTable::load(dir.join("run/gui/jobs"));
        let id = table.create_local(crate::jobs::NewJob {
            kind: proto::JobKindName::UpgradeAgent,
            args: proto::JobArgs::default(),
            label: "升级代理".into(),
            by: "TEST\\u".into(),
            from: "127.0.0.1".into(),
            confirm: true,
            note: String::new(),
            chain: vec![],
        });
        drop(table);

        let sess = SessionState { id: "u-ho1".into(), state: proto::UpgradeSessionState::Applying, ..Default::default() };
        sess.save(&dir).unwrap();

        let exe = dir.join("bin").join("agent.exe");
        let old = dir.join("bin").join("agent.exe.old");
        std::fs::write(&exe, running).unwrap();
        std::fs::write(&old, b"old-agent").unwrap();

        let ho = AgentHandover {
            job_id: id,
            session: "u-ho1".into(),
            kind: proto::JobKindName::UpgradeAgent,
            from_version: "0.1.0".into(),
            from_sha256: sha256_hex(b"old-agent"),
            to_version: "0.1.1".into(),
            to_sha256: sha256_hex(b"new-agent"),
            listen: "127.0.0.1:8600".into(),
            started_at: now_iso(),
            by: "TEST\\u".into(),
            from_ip: "127.0.0.1".into(),
            key_id: "12345678".into(),
            old_pid: 99999,
            files_report,
        };
        let hp = handover_path(&dir);
        std::fs::create_dir_all(hp.parent().unwrap()).unwrap();
        std::fs::write(&hp, serde_json::to_string_pretty(&ho).unwrap()).unwrap();
        (dir, id, exe, old)
    }

    #[test]
    fn complete_handover_finishes_job_session_and_history() {
        let (dir, id, exe, old) = handover_scene("ok", b"new-agent", None);
        let (mut table2, _) = crate::jobs::JobTable::load(dir.join("run/gui/jobs"));
        assert_eq!(table2.get(id).unwrap().state, proto::JobState::Lost);
        let done = complete_handover_with(&dir, &mut table2, Some(exe)).unwrap();
        assert!(done.ok);
        assert_eq!(done.report.outcome, proto::UpgradeOutcome::Ok);
        assert!(done.message.contains("0.1.0 → 0.1.1"), "{}", done.message);
        assert_eq!(done.stale_old.as_deref(), Some(old.as_path()), "对上了才把 .old 交出去删");
        assert!(old.is_file(), "这个函数自己不删 .old：旧进程可能还在等新进程应答，要留给它回退用");
        assert_eq!(table2.get(id).unwrap().state, proto::JobState::Done);
        assert_eq!(table2.get(id).unwrap().exit_code, Some(0));
        assert_eq!(SessionState::load(&dir, "u-ho1").unwrap().state, proto::UpgradeSessionState::Done);
        assert!(!handover_path(&dir).exists(), "交接单应被清理");
        assert!(store::upgrade_dir(&dir).join("history.jsonl").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handover_is_not_reported_as_success_when_the_running_exe_is_still_the_old_one() {
        // 换名被退回（或换到一半断电后起来的还是旧版），交接单却还在：不能报成功，也不能删 .old。
        let (dir, id, exe, old) = handover_scene("stale", b"old-agent", None);
        let (mut table2, _) = crate::jobs::JobTable::load(dir.join("run/gui/jobs"));
        let done = complete_handover_with(&dir, &mut table2, Some(exe)).unwrap();
        assert!(!done.ok);
        assert_eq!(done.report.outcome, proto::UpgradeOutcome::RolledBack);
        assert_eq!(done.report.failed_step, proto::failed_step::AGENT_HANDOVER);
        assert!(done.stale_old.is_none(), "没对上就不交出 .old");
        assert!(old.is_file(), ".old 原样留着");
        assert_eq!(table2.get(id).unwrap().exit_code, Some(1), "任务不能记成 0");
        assert_eq!(SessionState::load(&dir, "u-ho1").unwrap().state, proto::UpgradeSessionState::Failed);
        assert!(!handover_path(&dir).exists(), "交接单作废，下次启动不再重复报");
        let _ = std::fs::remove_dir_all(&dir);

        // 既不是旧版也不是新版：算失败，要人看。
        let (dir, id, exe, old) = handover_scene("unknown", b"something-else", None);
        let (mut table2, _) = crate::jobs::JobTable::load(dir.join("run/gui/jobs"));
        let done = complete_handover_with(&dir, &mut table2, Some(exe)).unwrap();
        assert_eq!(done.report.outcome, proto::UpgradeOutcome::Failed);
        assert!(done.stale_old.is_none() && old.is_file());
        assert_eq!(table2.get(id).unwrap().exit_code, Some(2));
        let _ = std::fs::remove_dir_all(&dir);

        // 连正在跑的 exe 都读不到：一样不报成功。
        let (dir, _id, _exe, old) = handover_scene("noexe", b"new-agent", None);
        let (mut table2, _) = crate::jobs::JobTable::load(dir.join("run/gui/jobs"));
        let done = complete_handover_with(&dir, &mut table2, None).unwrap();
        assert!(!done.ok && done.stale_old.is_none() && old.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handover_report_keeps_the_id_of_the_file_upgrade_it_belongs_to() {
        // 同一次任务先换了文件（applied\0001-u-ho1），再交接代理：报告编号要和那个目录对得上，不能再取下一个号。
        let files = proto::UpgradeReport { id: "0001-u-ho1".into(), started_at: "2026-11-17T12:00:00+08:00".into(), message: "换了 3 个文件".into(), ..Default::default() };
        let (dir, _id, exe, _old) = handover_scene("seq", b"new-agent", Some(files.clone()));
        std::fs::create_dir_all(store::upgrade_dir(&dir).join("applied").join("0001-u-ho1")).unwrap();
        // 文件换完时，旧代理已经把那份报告写进历史了
        crate::upgrade_apply::append_history(&dir, &files).unwrap();
        let (mut table2, _) = crate::jobs::JobTable::load(dir.join("run/gui/jobs"));
        let done = complete_handover_with(&dir, &mut table2, Some(exe)).unwrap();
        assert_eq!(done.report.id, "0001-u-ho1");
        assert!(done.message.starts_with("换了 3 个文件"), "{}", done.message);
        // 历史里这次升级只出一条：新代理接管后补全的那行，顶掉旧代理写的那行
        let hist = crate::upgrade_apply::read_history(&dir);
        assert_eq!(hist.len(), 1, "{hist:?}");
        assert_eq!(hist[0].message, done.message);
        assert_eq!(read_last_history(&dir).map(|r| r.message), Some(done.message.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn fresh_sessions_are_not_expired() {
        let s = SessionState { updated_at: now_iso(), ..Default::default() };
        assert!(!is_expired(&s));
        let old = SessionState { updated_at: "2020-01-01T00:00:00+08:00".into(), ..Default::default() };
        assert!(is_expired(&old));
    }

    #[test]
    fn sha256_matches_the_proto_helper() {
        assert_eq!(sha256_hex(b"{}"), upgrade_key::body_sha256(b"{}"));
    }
}
