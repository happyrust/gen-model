//! 清理与写入共用正向清单。不能从浏览器传入的名称、前缀或库中任意字符串推断清理范围。

use crate::db_migration::catalog::is_noun;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Group {
    Attributes,
    Model,
    Room,
}

impl Group {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Attributes => "属性数据",
            Self::Model => "模型数据",
            Self::Room => "房间数据",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Projection<'a> {
    pub source: &'a str,
    pub group: Group,
    pub relation: bool,
    pub fields: &'static [&'static str],
}

use Group::{Attributes, Model, Room};

pub(super) fn fixed_projections() -> &'static [Projection<'static>] {
    &[
        Projection {
            source: "pe",
            group: Attributes,
            relation: false,
            fields: &["old_pe"],
        },
        Projection {
            source: "ATT_UDA",
            group: Attributes,
            relation: false,
            fields: &[],
        },
        Projection {
            source: "inst_relate",
            group: Model,
            relation: true,
            fields: &["out", "aabb", "world_trans", "booled_id"],
        },
        Projection {
            source: "tubi_relate",
            group: Model,
            relation: true,
            fields: &["aabb", "world_trans"],
        },
        Projection {
            source: "inst_info",
            group: Model,
            relation: false,
            fields: &["ptset"],
        },
        Projection {
            source: "inst_geo",
            group: Model,
            relation: false,
            fields: &[],
        },
        Projection {
            source: "geo_relate",
            group: Model,
            relation: true,
            fields: &[],
        },
        Projection {
            source: "room_relate",
            group: Room,
            relation: true,
            fields: &[],
        },
        Projection {
            source: "room_panel_relate",
            group: Room,
            relation: true,
            fields: &[],
        },
        Projection {
            source: "room_panel_anchor",
            group: Room,
            relation: false,
            fields: &[],
        },
        // E3D 属性表：旧读侧直接读这些表（树接口读 `MDB`，登录回退读 `USER`），
        // 且 `pe.refno` 指向它们的行。`db_migration` 的 `protected()` 也把它们
        // 归为应随迁的属性表，不能在这里被静默丢掉。
        Projection {
            source: "MDB",
            group: Attributes,
            relation: false,
            fields: &[],
        },
        Projection {
            source: "USER",
            group: Attributes,
            relation: false,
            fields: &[],
        },
        Projection {
            source: "TEAM",
            group: Attributes,
            relation: false,
            fields: &[],
        },
        Projection {
            source: "DBMETA",
            group: Attributes,
            relation: false,
            fields: &[],
        },
        Projection {
            source: "DBMDAT",
            group: Attributes,
            relation: false,
            fields: &[],
        },
    ]
}

pub(super) fn projection(name: &str) -> Option<Projection<'_>> {
    if SKIPPED.iter().any(|(n, _)| *n == name) {
        return None;
    }
    if let Some(rule) = fixed_projections().iter().find(|p| p.source == name) {
        return Some(*rule);
    }
    let (group, relation) = match name {
        "pe_owner" | "ref_rev" => (Attributes, true),
        "ses" | "his_pe" | "ATT_UDA_H" | "tree_idx" => (Attributes, false),
        "aabb" | "trans" | "vec3" | "ptset" | "pe_ptset" | "world_trans" | "cal_equi" => {
            (Model, false)
        }
        "neg_relate" | "nearest_relate" => (Model, true),
        _ if is_noun(name.strip_suffix("_H").unwrap_or(name)) => (Attributes, false),
        _ => return None,
    };
    Some(Projection {
        source: name,
        group,
        relation,
        fields: &[],
    })
}

pub(super) const SKIPPED: &[(&str, &str)] = &[
    ("legacy_export_cursor", "旧版游标（不读写）"),
    ("tree_idx_state", "索引状态"),
    ("data_face_signature", "站点身份"),
    ("model_rebuild_request", "模型重建请求"),
    ("room_refresh_debt", "房间重算状态"),
    ("dbnum_watermark", "属性和模型使用不同的会话号"),
    ("dbnum_write_state", "站点写入状态"),
    ("queue_control", "站点队列控制"),
    ("storage_version", "库架构版本"),
    ("spatial_epoch", "空间计算事务号"),
    ("room_member_epoch", "房间成员版本"),
    ("model_scope_regen", "已退役的重生成状态"),
    ("gen_root", "已退役的生成根"),
    ("root_dependency", "已退役的生成根依赖"),
    ("room_assignment_override", "人工纠正覆盖表"),
    ("room_assignment_history", "人工纠正历史"),
    ("model_line", "旧读侧只消费网格"),
    // `CURD` 不是独立表：旧读侧 SQL 里的 `CURD.refno` 解析的是 `MDB.CURD` 字段
    // （指向 `pe` 行），随 `MDB` 一起投影，不需要单独导出。
    ("CURD", "MDB 的字段，不是独立表"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_business_tables_are_eligible() {
        for &(name, _) in SKIPPED {
            assert!(projection(name).is_none(), "{name}");
        }
        for name in ["review_tasks", "pe;DELETE pe"] {
            assert!(projection(name).is_none(), "{name}");
        }
        for name in ["BRAN", "EQUI", "ATT_UDA"] {
            let rule = projection(name).unwrap();
            assert_eq!(rule.group, Attributes);
            assert!(rule.fields.is_empty());
        }
    }

    #[test]
    fn e3d_attribute_tables_are_exported() {
        // 旧读侧树接口读 `MDB`、登录回退读 `USER`；`pe.refno` 指向这五张表的行。
        // 少导任何一张，旧库就会留下悬空 refno，读侧接口直接失效。
        for name in ["MDB", "USER", "TEAM", "DBMETA", "DBMDAT"] {
            let rule = projection(name).unwrap_or_else(|| panic!("{name} 应被导出"));
            assert_eq!(rule.group, Attributes, "{name}");
            assert!(!rule.relation, "{name}");
        }
    }

    #[test]
    fn room_edges_keep_their_type_and_fields() {
        for table in ["ref_rev", "pe_owner", "room_relate", "room_panel_relate"] {
            let rule = projection(table).unwrap();
            assert!(rule.relation && rule.fields.is_empty());
        }
    }
}
