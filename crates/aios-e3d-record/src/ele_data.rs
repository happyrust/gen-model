//! 数据面的元素记录：`EleData`。
//! 这是 `old-parse-pdms-db::parse::EleData` 的本仓定义（parse_pdms_db 退役清单 §B1，2026-09-04）：
//! 而是数据面的 DTO——今天唯一的生产写者是 e3d-io 底座的 `e3d_collector`
//! （`DbSet@T` 上的 `DbElement` → `direct_attmap::to_named_attmap` → `EleData`），唯一的消费者是
//! 属性。收集器按 e3d-io 描述符的状态分拣（见 `e3d_collector::assemble_ele_data`），与 legacy

use aios_core::types::whole_attmap::ExplicitAttr;
use aios_core::{NamedAttrMap, RefU64, RefU64Vec, RefnoEnum, WholeAttMap};

/// 一个元素在某一会话时刻的完整状态。
#[derive(Debug, Clone, Default)]
pub struct EleData {
    pub refno: RefU64,
    pub owner: RefU64,
    /// noun 的 db1 哈希（`TYPE` 字）。
    pub noun: u32,
    pub whole_attmap: WholeAttMap,
    /// 成员表（`owner.children` 包含性的来源）。
    pub children: RefU64Vec,
    pub name: String,
}

impl EleData {
    #[inline]
    pub fn att_map(&self) -> &NamedAttrMap { self.whole_attmap.att_map() }

    #[inline]
    pub fn explicit_attmap(&self) -> &NamedAttrMap { self.whole_attmap.explicit_attmap() }

    #[inline]
    pub fn explicit_attmap_mut(&mut self) -> &mut NamedAttrMap { self.whole_attmap.explicit_attmap_mut() }

    #[inline]
    pub fn uda_atts(&self) -> &Vec<ExplicitAttr> { self.whole_attmap.uda_atts() }

    #[inline]
    pub fn uda_atts_mut(&mut self) -> &mut Vec<ExplicitAttr> { self.whole_attmap.uda_atts_mut() }

    #[inline]
    pub fn att_map_mut(&mut self) -> &mut NamedAttrMap { self.whole_attmap.att_map_mut() }

    /// 会话内 refno（`REFNO` 属性）的枚举形式。
    #[inline]
    pub fn refno_enum(&self) -> RefnoEnum { self.att_map().ses_refno().into() }

    /// `REFNO` 属性里的最新 refno（与字段 `refno` 同名是 legacy 接口原样）。
    #[inline]
    pub fn refno(&self) -> RefU64 { self.att_map().latest_refno() }

    #[inline]
    pub fn latest_refno_enum(&self) -> RefnoEnum { self.att_map().latest_refno().into() }
}
