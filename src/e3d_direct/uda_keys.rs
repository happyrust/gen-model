//! UKEY → UDA 定义 refno 的解析：`ATT_UDA` 行里 `u` 记录链接的唯一来源。
//! 设计元素把 UDA 值存在以 `UKEY`（哈希）为键的显式属性区；消费者（rs-core
//! `query.rs`、`common.surql`、料表 surql）读的却是 `(ATT_UDA:{id}).udas` 里的
//! `u.UDNA / u.DYUDNA / u.UTYP`——`u` 必须是指向 `UDA:<refno>` 名词表行的记录链接，
//! 同一套判据搬到内存：一次 `SELECT id, UKEY, OLDKEY, UDNA FROM UDA` 建表，之后渲染器同步查。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use aios_core::RefU64;
use aios_core::tool::db_tool::{db1_dehash, get_uda_index, is_uda};
use serde::Deserialize;

/// `UDA` 名词表里一条定义的最小投影。
#[derive(Debug, Clone, Deserialize)]
pub struct UdaDefinitionRow {
    pub id: RefU64,
    #[serde(rename = "UKEY", default)]
    pub ukey: Option<i64>,
    #[serde(rename = "UDNA", default)]
    pub udna: Option<String>,
}

/// OLDKEY is an alias of a current key, not a second dictionary entry.
/// Keeping it out of the ordered list preserves legacy ordinal lookup.
#[derive(Deserialize)]
struct StoredDefinition {
    id: RefU64,
    #[serde(rename = "UKEY", default)]
    ukey: Option<i64>,
    #[serde(rename = "UDNA", default)]
    udna: Option<String>,
    #[serde(rename = "OLDKEY", default)]
    old_key: Option<i64>,
}

/// 一次同步 / 一个窗口共用的解析表。
#[derive(Debug, Default)]
pub struct UdaKeyMap {
    by_key: HashMap<i32, RefU64>,
    old_keys: HashMap<i32, RefU64>,
    /// 按 `UKEY` 升序排好的 `(UKEY, UDNA, id)`，给 legacy 的「四字名 + 序号」回退用。
    ordered: Vec<(i64, String, RefU64)>,
    misses: Mutex<BTreeMap<i32, BTreeSet<RefU64>>>,
}

impl Clone for UdaKeyMap {
    fn clone(&self) -> Self {
        Self {
            by_key: self.by_key.clone(),
            old_keys: self.old_keys.clone(),
            ordered: self.ordered.clone(),
            // Misses are per render attempt; copying old diagnostics would
            misses: Mutex::default(),
        }
    }
}

// UKEY and OLDKEY are 32-bit words. Both signed and unsigned numeric
// representations occur in dictionary projections.
fn stored_key(value: i64) -> Option<i32> {
    i32::try_from(value).ok().or_else(|| u32::try_from(value).ok().map(|k| k as i32))
}

impl UdaKeyMap {
    /// 空表：每个 UDA 键都会记成 miss。测试与「没有 DICT 库」的库用。
    pub fn empty() -> Self { Self::default() }

    pub fn from_rows(rows: impl IntoIterator<Item = UdaDefinitionRow>) -> Self {
        let mut by_key = HashMap::new();
        let mut ordered = Vec::new();
        for row in rows {
            let Some(ukey) = row.ukey else {
                continue;
            };
            if let Some(key) = stored_key(ukey) {
                // 同一 UKEY 多个定义时保留第一条，与 legacy `limit 1` 同义。
                by_key.entry(key).or_insert(row.id);
            }
            ordered.push((ukey, row.udna.unwrap_or_default().to_ascii_uppercase(), row.id));
        }
        ordered.sort_by(|a, b| a.0.cmp(&b.0));
        Self { by_key, ordered, ..Self::default() }
    }

    /// Build the compatibility record-link map directly from e3d-io's ordered
    /// Dictionary catalog.  Read-through mode has no DICT ingestion phase, so
    /// consulting the database here would make actual UDA values disappear.
    pub fn from_catalog(catalog: &e3d_io::uda_catalog::UdaCatalog) -> Self {
        Self::with_aliases(catalog.definitions().iter().map(|definition| {
            StoredDefinition {
                id: RefU64::from_two_nums(definition.refno.word0, definition.refno.word1),
                ukey: Some(i64::from(definition.key as i32)),
                udna: Some(definition.name.clone()),
                old_key: definition.old_key.map(|key| i64::from(key as i32)),
            }
        }))
    }

    fn with_aliases(rows: impl IntoIterator<Item = StoredDefinition>) -> Self {
        let mut aliases = HashMap::new();
        let mut map = Self::from_rows(rows.into_iter().map(|def| {
            if def.ukey.and_then(stored_key).is_some()
                && let Some(old) = def.old_key.and_then(stored_key)
                && old != 0
            {
                aliases.entry(old).or_insert(def.id);
            }
            UdaDefinitionRow { id: def.id, ukey: def.ukey, udna: def.udna }
        }));
        aliases.retain(|key, _| !map.by_key.contains_key(key));
        map.old_keys = aliases;
        map
    }

    /// 从当前 SurrealDB 的 `UDA` 表建表。DICT 相先于 DESI 相同步，所以 DESI 基线 /
    /// 增量到这里时定义已经在库里；表为空不是错误（项目没有 UDA 或没配 DICT 库）。
    pub async fn load() -> anyhow::Result<Self> {
        Self::load_on(&aios_core::SUL_DB).await
    }

    /// 同 [`UdaKeyMap::load`]，目标库由调用方给（结构化 sink 在 backup lane 上渲 `ATT_UDA` 时用）。
    pub async fn load_on(db: &surrealdb::Surreal<surrealdb::engine::any::Any>) -> anyhow::Result<Self> {
        let mut response = db
            .query("SELECT id, UKEY, OLDKEY, UDNA FROM UDA;")
            .await
            .map_err(|e| anyhow::anyhow!("读取 UDA 定义表失败: {e}"))?;
        let rows: Vec<StoredDefinition> = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解码 UDA 定义表失败: {e}"))?;
        Ok(Self::with_aliases(rows))
    }

    pub fn len(&self) -> usize { self.by_key.len() + self.old_keys.len() }

    pub fn is_empty(&self) -> bool { self.by_key.is_empty() }

    /// 依次匹配 UKEY、OLDKEY，最后使用旧版四字名与序号。
    pub fn resolve(&self, hash: i32) -> Option<RefU64> {
        // E3D stores unsigned keys. A high-bit key is signed only in the
        // compatibility map, where only an exact key match is safe.
        if hash >= 0 && !is_uda(hash) {
            return None;
        }
        if let Some(refno) = self.by_key.get(&hash).or_else(|| self.old_keys.get(&hash)) {
            return Some(*refno);
        }
        if hash < 0 {
            return None;
        }
        let dehashed = db1_dehash(hash as u32);
        let name = dehashed.get(1..)?;
        if name.is_empty() {
            return None;
        }
        let index = get_uda_index(hash as u32).unwrap_or_default() as usize;
        self.ordered
            .iter()
            .filter(|(_, udna, _)| udna.contains(name))
            .nth(index)
            .map(|(_, _, id)| *id)
    }

    pub(super) fn is_alias(&self, hash: i32) -> bool { self.old_keys.contains_key(&hash) }

    /// 解析并在查不到时记账；渲染器用这一条。
    pub fn resolve_for(&self, element: RefU64, hash: i32) -> Option<RefU64> {
        let resolved = self.resolve(hash);
        if resolved.is_none() {
            if let Ok(mut misses) = self.misses.lock() {
                misses.entry(hash).or_default().insert(element);
            }
        }
        resolved
    }

    /// 取走到目前为止的全部 miss：`hash → 受影响元素`。
    pub fn take_misses(&self) -> BTreeMap<i32, BTreeSet<RefU64>> {
        self.misses
            .lock()
            .map(|mut misses| std::mem::take(&mut *misses))
            .unwrap_or_default()
    }

    /// 把 miss 写成一句回执告警；没有 miss 返回 `None`。
    pub fn misses_warning(&self, dbnum: u32) -> Option<String> {
        let misses = self.take_misses();
        if misses.is_empty() {
            return None;
        }
        let affected: usize = misses.values().map(BTreeSet::len).sum();
        let detail = misses
            .iter()
            .take(8)
            .map(|(hash, elements)| {
                let sample = elements
                    .iter()
                    .take(3)
                    .map(|r| r.to_string())
                    .collect::<Vec<_>>().join("/");
                format!("{}(0x{:x})×{}[{}]", db1_dehash(*hash as u32), *hash as u32, elements.len(), sample)
            })
            .collect::<Vec<_>>().join("、");
        Some(format!(
            "dbnum={dbnum}: {} 个 UDA 键在 UDA 表里没有定义，{affected} 个元素的这些 UDA 值未写入 ATT_UDA：{detail}",
            misses.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u64, ukey: i64, udna: &str) -> UdaDefinitionRow {
        UdaDefinitionRow { id: RefU64(id), ukey: Some(ukey), udna: Some(udna.to_string()), }
    }

    fn uda_hash(name4: &str, index: u32) -> i32 {
        let mut k: u32 = 0;
        for (i, ch) in name4.bytes().enumerate() {
            k += ((ch as u32) - 32) * 64u32.pow(i as u32);
        }
        (0x171F_AD39u32 + k + (index << 24)) as i32
    }

    #[test]
    fn exact_ukey_wins_and_non_uda_hashes_are_never_resolved() {
        let hash = uda_hash("ROOM", 0);
        let map = UdaKeyMap::from_rows([row(1, hash as i64, ":ROOM")]);
        assert_eq!(map.resolve(hash), Some(RefU64(1)));
        assert_eq!(map.resolve(0x0008_1F4B), None, "普通属性哈希不是 UDA 键");
        assert!(map.take_misses().is_empty(), "resolve 不记账，resolve_for 才记");
    }

    #[test]
    fn fallback_matches_dehashed_name_by_ukey_order_and_index() {
        let stored = uda_hash("SECT", 1);
        let map = UdaKeyMap::from_rows([row(30, 300, ":H-SECTCODE"), row(10, 100, ":SECTA"), row(20, 200, ":OTHER"),]);
        // 含 "SECT" 的按 UKEY 升序是 [":SECTA"(100), ":H-SECTCODE"(300)]，序号 1 → 300。
        assert_eq!(map.resolve(stored), Some(RefU64(30)));
        assert_eq!(map.resolve(uda_hash("SECT", 0)), Some(RefU64(10)));
        assert_eq!(map.resolve(uda_hash("SECT", 2)), None);
    }

    #[tokio::test]
    async fn loads_surreal_record_links_and_resolves_both_generations_of_a_uda() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("uda_test").use_db("dictionary").await.unwrap();
        db.query("CREATE UDA:⟨13292_5⟩ SET UDNA='EPower', UKEY=642952061, OLDKEY=402565470;
                  CREATE UDA:⟨13292_6⟩ SET UDNA='Other', UKEY=642952062;")
            .await.unwrap().check().unwrap();
        let map = UdaKeyMap::load_on(&db).await.unwrap();
        let id = RefU64::from_two_nums(13292, 5);
        assert_eq!(map.resolve(642952061), Some(id));
        assert_eq!(map.resolve(402565470), Some(id));
        assert_eq!(map.resolve(642952062), Some(RefU64::from_two_nums(13292, 6)));
        assert_eq!(map.resolve(0), None);
    }

    #[test]
    fn old_key_resolves_without_stealing_a_current_key_or_changing_name_ordinals() {
        let a = uda_hash("LOAD", 0);
        let b = uda_hash("LOAD", 1);
        let c = uda_hash("LOAD", 2);
        let keys = UdaKeyMap::with_aliases([
            StoredDefinition { id: RefU64(1), ukey: Some(a as i64), udna: Some(":LOAD1".into()), old_key: Some(b as i64) },
            StoredDefinition { id: RefU64(2), ukey: Some(b as i64), udna: Some(":LOAD2".into()), old_key: Some(c as i64) },
        ]);
        assert_eq!(keys.resolve(a), Some(RefU64(1)));
        assert_eq!(keys.resolve(b), Some(RefU64(2)));
        assert_eq!(keys.resolve(c), Some(RefU64(2)));
        assert!(!keys.is_alias(b));
        assert!(keys.is_alias(c));
        assert_eq!(keys.ordered.len(), 2);
        assert_eq!(keys.resolve(uda_hash("LOAD", 3)), None);
    }

    #[test]
    fn high_bit_keys_require_an_exact_signed_or_unsigned_match() {
        let keys = UdaKeyMap::with_aliases([StoredDefinition {
            id: RefU64(7),
            ukey: Some(0x8100_0001),
            old_key: Some(i64::from(0x8200_0001u32 as i32)),
            udna: None,
        }]);
        assert_eq!(keys.resolve(0x8100_0001u32 as i32), Some(RefU64(7)));
        assert_eq!(keys.resolve(0x8200_0001u32 as i32), Some(RefU64(7)));
        assert_eq!(keys.resolve(0x8300_0001u32 as i32), None);
        assert_eq!(stored_key(0x1_8100_0001), None);
        assert_eq!(stored_key(i64::MIN), None);
    }

    #[test]
    fn misses_are_recorded_per_hash_with_the_elements_that_hit_them() {
        let map = UdaKeyMap::empty();
        let hash = uda_hash("ZZZZ", 0);
        assert_eq!(map.resolve_for(RefU64(7), hash), None);
        assert_eq!(map.resolve_for(RefU64(8), hash), None);
        let warning = map.misses_warning(8000).expect("有 miss 就有告警");
        assert!(warning.contains("dbnum=8000"), "{warning}");
        assert!(warning.contains("2 个元素"), "{warning}");
        assert!(map.misses_warning(8000).is_none(), "take 之后清零");
    }
}
