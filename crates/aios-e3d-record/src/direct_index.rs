//! ADR-053 D3 的三个派生索引：type / name / backref，从一次全树扫描预建。
//! dabacon 文件里只有 refno 一把主键（索引篇计划
//! `docs/plans/2026-08-30-e3d-io-index-capability-gaps.md` G3）。direct 模式要的
//! 三类查找，文件侧没有现成结构，全部由 `e3d-io::scan_elements(Full)` 的同一次
//! * **type**：`query_type_refnos_by_dbnum(&["SITE"], dbnum, has_children, _)` 的
//!   Surreal 语义是「noun 表里 `REFNO.dbnum={dbnum}` 的行」，`has_children` 过滤
//!   `pe_owner` 入边非空。文件侧等价：记录头词 3 的 noun_hash 分组；`has_children`
//!   这是 direct 唯一必须「预建」的东西（D3 原文）。
//! **失效**：索引钉在 `(dbnum, pinned_sesno, 文件身份)` 上。文件被换、时点被换，
//! 磁盘缓存默认在系统临时目录下，[`INDEX_DIR_ENV`] 可改；读不出、版本不合、指纹

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use aios_core::RefU64;
use e3d_io::record::template::TemplateProvider;
use e3d_io::refno::RefNo;
use e3d_io::{ReadOnlyEngine, ScanTier};
use serde::{Deserialize, Serialize};

/// 磁盘缓存目录的环境变量；未设时在 `%TEMP%/aios-direct-index` 下。
pub const INDEX_DIR_ENV: &str = "AIOS_DIRECT_INDEX_DIR";

/// 序列化格式版本。索引结构一变就递增，旧缓存整个作废，没有迁移。
const FORMAT_VERSION: u32 = 2;

/// 一条入边是从哪种出边反转来的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackRefVia {
    /// 记录头词 4/5：source 的 owner 是 target。
    Owner,
    /// source 的成员表里有 target。
    Member,
    /// source 的某个 ref 型属性指向 target；值是属性 hash（db1 哈希）。
    Attr(u32),
}

/// 一条入边：`source` 经 `via` 指向被查的元素。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackRef {
    pub source: u64,
    pub via: BackRefVia,
}

/// 指纹：这份索引是对哪个文件、哪个时点建的。
/// 与 `DirectStore` 的文件身份口径一致（长度 + 修改时间），再加会话号与格式
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexFingerprint {
    pub format_version: u32,
    pub dbnum: i32,
    pub pinned_sesno: u32,
    pub file_len: u64,
    /// 修改时间距 UNIX_EPOCH 的纳秒；拿不到修改时间就是 `None`，此时磁盘缓存
    /// 永不命中（宁可重建）。
    pub file_mtime_ns: Option<u128>,
}

impl IndexFingerprint {
    pub fn of(file: &Path, dbnum: i32, pinned_sesno: u32) -> std::io::Result<Self> {
        let meta = std::fs::metadata(file)?;
        Ok(Self {
            format_version: FORMAT_VERSION,
            dbnum,
            pinned_sesno,
            file_len: meta.len(),
            file_mtime_ns: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos()),
        })
    }

    fn cacheable(&self) -> bool { self.file_mtime_ns.is_some() }
}

/// 构建过程的自述，随索引一起存，供「构建耗时与体积入档」（D3 验收）直接取数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildStats {
    pub elements: u64,
    pub named: u64,
    pub inbound_edges: u64,
    /// 模板缺失/不权威、退成「只收显式 ref」的元素数。这不是错误：DICT 一类库
    pub template_fallbacks: u64,
    pub build_ms: u64,
}

/// 一个库在一个时点上的派生索引：type / name / backref / attr_text。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbIndexes {
    pub fingerprint: IndexFingerprint,
    pub stats: BuildStats,
    /// noun_hash → `(refno, 成员表非空)`，键序。
    by_type: HashMap<u32, Vec<(u64, bool)>>,
    /// NAME 原文 → refnos。重名保留多值。
    by_name: HashMap<String, Vec<u64>>,
    /// target → 入边。
    inbound: HashMap<u64, Vec<BackRef>>,
    /// 字符串属性倒排表：属性 hash → 原文 → refnos。G3 的 SCOSEL 求值靠它。
    /// （`library/scosel-semantics.md` §6：全库 18482 个元素有显式 DESC，形态
    by_attr_text: HashMap<u32, HashMap<String, Vec<u64>>>,
}

impl DbIndexes {
    /// 某 noun（按 db1 哈希）的全部 refno，`has_children` 语义与
    /// `query_type_refnos_by_dbnum` 对齐：`Some(true)` 只要成员表非空的。
    pub fn refnos_of_noun_hash(&self, noun_hash: u32, has_children: Option<bool>) -> Vec<RefU64> {
        let Some(rows) = self.by_type.get(&noun_hash) else {
            return Vec::new();
        };
        rows.iter()
            .filter(|(_, childful)| has_children.is_none_or(|want| *childful == want))
            .map(|(raw, _)| RefU64(*raw))
            .collect()
    }

    /// 按 noun 名（"SITE"）查，名字在这里换成哈希，别处不得再有第二份换算。
    pub fn refnos_of_noun(&self, noun: &str, has_children: Option<bool>) -> Vec<RefU64> {
        self.refnos_of_noun_hash(e3d_attlib::db1_hash(noun), has_children)
    }

    /// 这个库里出现过的全部 noun_hash 及元素数。
    pub fn noun_census(&self) -> Vec<(u32, usize)> {
        let mut out: Vec<(u32, usize)> = self
            .by_type
            .iter()
            .map(|(hash, rows)| (*hash, rows.len()))
            .collect();
        out.sort_unstable();
        out
    }

    /// 按存储的 NAME 原文查。查不到就是没有——名字规范化（大小写、前导 `/`）
    pub fn find_named(&self, name: &str) -> Vec<RefU64> {
        self.by_name
            .get(name)
            .map(|rows| rows.iter().map(|raw| RefU64(*raw)).collect())
            .unwrap_or_default()
    }

    pub fn named_count(&self) -> usize { self.by_name.len() }

    /// 字符串属性原文 → refnos：`(attr_hash, 原文)` 全串相等。
    pub fn refnos_of_attr_text(&self, attr_hash: u32, text: &str) -> Vec<RefU64> {
        self.by_attr_text
            .get(&attr_hash)
            .and_then(|by_text| by_text.get(text))
            .map(|rows| rows.iter().map(|raw| RefU64(*raw)).collect())
            .unwrap_or_default()
    }

    /// Case-insensitive NAME substring search over the frozen index.
    pub fn search_names(&self, query: &str) -> Vec<(String, RefU64)> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut out = self
            .by_name
            .iter()
            .filter(|(name, _)| name.to_ascii_lowercase().contains(&needle))
            .flat_map(|(name, rows)| rows.iter().map(move |raw| (name.clone(), RefU64(*raw))))
            .collect::<Vec<_>>();
        out.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.0.cmp(&right.1.0)));
        out
    }

    /// 指向 `target` 的全部入边。
    pub fn inbound_of(&self, target: RefU64) -> &[BackRef] {
        self.inbound
            .get(&target.0)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 从打开的引擎构建。锁与池化是 `DirectStore` 的事，这里只管扫和装。
    pub fn build(
        engine: &mut ReadOnlyEngine,
        provider: &mut TemplateProvider,
        attlib: &e3d_attlib::AttlibData,
        fingerprint: IndexFingerprint,
    ) -> anyhow::Result<Self> {
        let started = Instant::now();
        let owner_hash = e3d_attlib::db1_hash("OWNER");
        let scanned: Vec<e3d_io::ScannedElement> = engine
            .scan_elements(ScanTier::Full)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut by_type: HashMap<u32, Vec<(u64, bool)>> = HashMap::new();
        let mut by_name: HashMap<String, Vec<u64>> = HashMap::new();
        let mut inbound: HashMap<u64, Vec<BackRef>> = HashMap::new();
        let mut by_attr_text: HashMap<u32, HashMap<String, Vec<u64>>> = HashMap::new();
        let mut stats = BuildStats { elements: scanned.len() as u64,..Default::default() };
        for element in &scanned {
            let parsed = element.parsed.as_ref().expect("ScanTier::Full carries the parsed record");
            let source = raw(element.refno);
            by_type.entry(element.noun_hash).or_default().push((source, !parsed.members.is_empty()));
            if let Some(name) = &element.name {
                stats.named += 1;
                by_name.entry(name.clone()).or_default().push(source);
            }
            let mut push = |target: RefNo, via: BackRefVia| {
                let target = raw(target);
                if target == source || target == 0 {
                    return;
                }
                inbound
                    .entry(target)
                    .or_default()
                    .push(BackRef { source, via });
                stats.inbound_edges += 1;
            };
            push(element.owner, BackRefVia::Owner);
            for member in &parsed.members {
                push(*member, BackRefVia::Member);
            }

            // 显式流的两件事都在这一遍里做完：ref 型属性反转入边，文本型属性进
            for attribute in &parsed.explicit_attributes {
                use e3d_io::record::explicit::ExplicitValue;
                match &attribute.value {
                    ExplicitValue::RefNo(target) => push(*target, BackRefVia::Attr(attribute.hash)),
                    ExplicitValue::RefNoArray(targets) => {
                        for target in targets {
                            push(*target, BackRefVia::Attr(attribute.hash));
                        }
                    }
                    _ => {}
                }
                // `indexed_text` 只对 inline `Text` 给 `Some`；hunk（`RawWords`）与
                // `TextList` 都是 `None`，于是「hunk 不进表」由这一个函数决定，
                if let Some(text) = indexed_text(&attribute.value) {
                    index_text_attribute(&mut by_attr_text, attribute.hash, text, source);
                }
            }

            // 隐式区的 ref 型属性，按描述符抽取。模板缺失/不权威不是整库失败：
            let template = match provider.template_for(element.noun_hash) {
                Ok(Some(template)) => template,
                _ => {
                    stats.template_fallbacks += 1;
                    continue;
                }
            };
            let extraction = match engine.extract_parsed_element_with_descriptors(
                element.refno,
                parsed,
                attlib,
                template,
            ) {
                Ok(extraction) => extraction,
                Err(_) => {
                    stats.template_fallbacks += 1;
                    continue;
                }
            };
            for attribute in &extraction.attributes {
                use e3d_io::record::descriptor::{AttributeExtractionStatus, DescriptorValue};
                // 只收文件里真存了值的（含公式覆盖）；默认值不是出边——它不指向
                if !matches!(
                    attribute.status,
                    AttributeExtractionStatus::Decoded | AttributeExtractionStatus::DecodedExplicit
                ) {
                    continue;
                }
                // 头字段那条 Owner 边已收，模板里的 OWNER 描述符不再计一次。
                if attribute.hash == owner_hash {
                    continue;
                }
                match &attribute.value {
                    Some(DescriptorValue::RefNo(target)) => {
                        push(*target, BackRefVia::Attr(attribute.hash));
                    }
                    Some(DescriptorValue::RefNoArray(targets)) => {
                        for target in targets {
                            push(*target, BackRefVia::Attr(attribute.hash));
                        }
                    }
                    _ => {}
                }
            }
        }
        stats.build_ms = started.elapsed().as_millis() as u64;
        Ok(Self { fingerprint, stats, by_type, by_name, inbound, by_attr_text, })
    }

    /// 指纹命中读缓存，不中就构建并写回。
    pub fn load_or_build(
        engine: &mut ReadOnlyEngine,
        provider: &mut TemplateProvider,
        attlib: &e3d_attlib::AttlibData,
        fingerprint: IndexFingerprint,
    ) -> anyhow::Result<Self> {
        let cache = cache_path(&fingerprint);
        if fingerprint.cacheable() {
            if let Some(hit) = read_cache(&cache, &fingerprint) {
                return Ok(hit);
            }
        }
        let built = Self::build(engine, provider, attlib, fingerprint)?;
        if built.fingerprint.cacheable() {
            // 写失败只意味着下次重建，不值得让本次构建跟着失败。
            let _ = write_cache(&cache, &built);
        }
        Ok(built)
    }
}

fn raw(refno: RefNo) -> u64 { RefU64::from_two_nums(refno.word0, refno.word1).0 }

/// 字符串属性倒排表的一格：`by_attr_text[属性 hash][原文] = [refno...]`。
/// 在 `build()` 的**同一遍** `scan_elements(ScanTier::Full)` 里被调，不另开扫描
fn index_text_attribute(
    by_attr_text: &mut HashMap<u32, HashMap<String, Vec<u64>>>,
    attr_hash: u32,
    text: &str,
    source: u64,
) {
    by_attr_text.entry(attr_hash).or_default().entry(text.to_string()).or_default().push(source);
}

/// 一个显式属性的值是否该进字符串倒排表——`Some(原文)` 才进。
/// **只收 inline 的 `ExplicitValue::Text`**，其余一律 `None`：
///   `explicit_attributes` 里是五字地址 `[1,page,packed,count,words]`，原文在别处。
///   这里是「记录原样解析」的那一遍，没有 pages 可读（`resolve_hunks` 是另一个
/// `build()` 只能通过它把值放进表，所以 `indexed_text(RawWords) == None` 就等价于
fn indexed_text(value: &e3d_io::record::explicit::ExplicitValue) -> Option<&str> {
    use e3d_io::record::explicit::ExplicitValue;
    match value {
        ExplicitValue::Text(text) => Some(text.as_str()),
        _ => None,
    }
}

/// 缓存文件路径：目录来自环境或系统临时目录，文件名带 dbnum 与会话号。
fn cache_path(fingerprint: &IndexFingerprint) -> PathBuf {
    let dir = std::env::var_os(INDEX_DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("aios-direct-index"));
    dir.join(format!("idx-v{}-db{}-s{}.bin", FORMAT_VERSION, fingerprint.dbnum, fingerprint.pinned_sesno))
}

fn read_cache(path: &Path, expected: &IndexFingerprint) -> Option<DbIndexes> {
    let bytes = std::fs::read(path).ok()?;
    let indexes: DbIndexes = bincode::deserialize(&bytes).ok()?;
    (&indexes.fingerprint == expected).then_some(indexes)
}

fn write_cache(path: &Path, indexes: &DbIndexes) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = bincode::serialize(indexes)?;
    // 先写旁文件再改名，读端永远看不到半个文件。
    let tmp = path.with_extension("bin.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_without_a_mtime_never_hits_the_cache() {
        let fingerprint = IndexFingerprint {
            format_version: FORMAT_VERSION,
            dbnum: 1,
            pinned_sesno: 2,
            file_len: 3,
            file_mtime_ns: None,
        };
        assert!(!fingerprint.cacheable());
    }

    fn empty_indexes() -> DbIndexes {
        DbIndexes {
            fingerprint: IndexFingerprint {
                format_version: FORMAT_VERSION,
                dbnum: 1,
                pinned_sesno: 1,
                file_len: 0,
                file_mtime_ns: None,
            },
            stats: BuildStats::default(),
            by_type: HashMap::new(),
            by_name: HashMap::new(),
            inbound: HashMap::new(),
            by_attr_text: HashMap::new(),
        }
    }

    #[test]
    fn queries_on_an_empty_index_answer_empty_not_panic() {
        let indexes = empty_indexes();
        assert!(indexes.refnos_of_noun("SITE", None).is_empty());
        assert!(indexes.find_named("/NOWHERE").is_empty());
        assert!(indexes.inbound_of(RefU64(7)).is_empty());
    }

    #[test]
    fn an_empty_attr_text_index_answers_empty_without_panicking() {
        let indexes = empty_indexes();
        assert!(indexes.refnos_of_attr_text(999_999, "不存在").is_empty());
        assert!(indexes.refnos_of_attr_text(e3d_attlib::db1_hash("DESC"), "不存在").is_empty());
        assert!(indexes.refnos_of_attr_text(0, "").is_empty());
    }

    #[test]
    fn the_format_version_bump_invalidates_old_cache_names() {
        assert_eq!(FORMAT_VERSION, 2, "FORMAT_VERSION 必须是 2");
        let fingerprint = IndexFingerprint {
            format_version: FORMAT_VERSION,
            dbnum: 7,
            pinned_sesno: 11,
            file_len: 1,
            file_mtime_ns: Some(1),
        };
        let path = cache_path(&fingerprint);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert_eq!(name, "idx-v2-db7-s11.bin", "缓存文件名要带 v2");
        let probe = std::env::temp_dir().join("aios-direct-index-fingerprint-probe.bin");
        std::fs::write(&probe, b"probe").expect("probe file writes");
        let real = IndexFingerprint::of(&probe, 7, 11).expect("probe file stats");
        assert_eq!(real.format_version, 2, "指纹里的 format_version 也要是 2");
        let _ = std::fs::remove_file(&probe);
        let stale = IndexFingerprint { format_version: 1,..fingerprint.clone() };
        assert_ne!(stale, fingerprint);
    }

    #[test]
    fn text_attributes_are_indexed_by_hash_and_value() {
        let desc = e3d_attlib::db1_hash("DESC");
        let name = e3d_attlib::db1_hash("NAME");
        let mut by_attr_text: HashMap<u32, HashMap<String, Vec<u64>>> = HashMap::new();
        by_attr_text.entry(desc).or_default().insert("AREA01PIPE".to_string(), vec![1, 2]);
        by_attr_text.entry(desc).or_default().insert("AREA01GRID".to_string(), vec![3]);
        by_attr_text.entry(name).or_default().insert("AREA01PIPE".to_string(), vec![9]);
        let indexes = DbIndexes { by_attr_text,..empty_indexes() };
        assert_eq!(indexes.refnos_of_attr_text(desc, "AREA01PIPE"), vec![RefU64(1), RefU64(2)], "DESC=AREA01PIPE 的两个元素都要查回来");
        assert_eq!(indexes.refnos_of_attr_text(desc, "AREA01GRID"), vec![RefU64(3)]);
        assert_eq!(indexes.refnos_of_attr_text(name, "AREA01PIPE"), vec![RefU64(9)], "同原文不同属性互不串味");
        assert!(indexes.refnos_of_attr_text(desc, "AREAGRID").is_empty());
        assert!(indexes.refnos_of_attr_text(desc, "area01pipe").is_empty(), "首版区分大小写");
    }

    /// `RawWords([1,page,packed,count,words])`、字符串数组 `TextList`、整型数组
    #[test]
    fn hunk_values_are_skipped_without_failing_the_build() {
        use e3d_io::record::explicit::ExplicitValue;
        assert_eq!(indexed_text(&ExplicitValue::Text("AREA01PIPE".into())), Some("AREA01PIPE"));
        assert_eq!(indexed_text(&ExplicitValue::RawWords(vec![1, 4211, 0, 3, 60])), None, "hunk 的五字地址不是原文，不得进表");
        assert_eq!(indexed_text(&ExplicitValue::TextList(vec!["A".into(), "B".into()])), None, "字符串数组不是 SCOSEL 的 402 要比较的标量");
        assert_eq!(indexed_text(&ExplicitValue::IntArray(vec![1, 2])), None);
        assert_eq!(indexed_text(&ExplicitValue::Integer(7)), None);
        let mut table: HashMap<u32, HashMap<String, Vec<u64>>> = HashMap::new();
        if let Some(text) = indexed_text(&ExplicitValue::RawWords(vec![1, 0, 0, 3, 60])) {
            index_text_attribute(&mut table, 604_480, text, 42);
        }
        assert!(table.is_empty(), "hunk 值不该建出任何桶");
    }

}
