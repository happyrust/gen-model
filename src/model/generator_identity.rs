//! 生成器身份（GitHub #73）。
//! 一份几何是谁算出来的 = vendor 三家的构建身份（e3d-model，以及它读库、求目录 PML 所经的 e3d-io、e3d-attlib；
//! 各自是 crate 版本 + 提交号 / 源码哈希，`build.rs` 注入，见 [`crate::build_info::E3D_MODEL_BUILD_ID`] 等）+ 本仓版本
//!   单元级发布（`same_target_outside_the_design_window`）都比它，变了就整根重算；
//! - 整库模型提交成功时更新 `dbnum_watermark.model_generator`。正水位差分保留原落款，
//!   以便启动或 `update/execute` 检出未按当前生成器重建的库。
//! 2026-10-27 之前指纹的 `e3d-model:` 槽填的是本仓自己的 `CARGO_PKG_VERSION`：只换 vendor 不动本仓版本号时
//! 指纹一字不变，e3d-model 的几何修复对「源没变」的根一项都落不下去。换成这一版后旧回执的指纹全部对不上：
//! 2026-11-07 起再加 `e3d-io:`、`e3d-attlib:` 两段：只改 e3d-io 的几何修复（目录 PML 的 POD、操作码 1012）

use std::sync::OnceLock;

/// 手写的画法规则标签：某条画法改了口径就在末尾追加 / 升版一个标签，旧回执随之作废。
pub const RULE_TAGS: &str = "route-atta-pass-through-v1;route-atta-anci-only-v1;catalogue-atta-paxi-frame-v2;catalogue-route-scyl-paxi-frame-v1;catalogue-pml-sqrt-atan-v1;catalogue-pml-flex-mask-v1;catalogue-pml-uda-key-v1;catalogue-lpyr-negative-pbax-v1;section-fitt-posl-frame-v1;catalogue-cylinder-cuts-v1;design-cyli-centered-z-v1;design-snout-revolution-facets-v1;design-negative-ctor-grid-v2;polyhedron-member-order-v1;pohe-polygon-panels-v1;cable-tray-missing-rpath-origin-v1;section-finite-empty-length-v1;explicit-word-angle-units-v1;mesh-coplanar-cancel-v1;closed-source-fallback-v3;csg-kernel-manifold-rust-v1";

/// 本进程的生成器指纹：
/// `e3d-model:<身份>;e3d-io:<身份>;e3d-attlib:<身份>;aios-database:<本仓版本>;<规则标签>`。
pub fn generator_fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT.get_or_init(|| {
        format!(
            "e3d-model:{};e3d-io:{};e3d-attlib:{};aios-database:{};{RULE_TAGS}",
            crate::build_info::E3D_MODEL_BUILD_ID,
            crate::build_info::E3D_IO_BUILD_ID,
            crate::build_info::E3D_ATTLIB_BUILD_ID,
            crate::build_info::VERSION
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_info::{
        E3D_ATTLIB_BUILD_ID, E3D_ATTLIB_VERSION, E3D_IO_BUILD_ID, E3D_IO_VERSION,
        E3D_MODEL_BUILD_ID, E3D_MODEL_VERSION, VERSION,
    };

    #[test]
    fn the_fingerprint_carries_the_vendor_build_identity_and_the_rule_tags() {
        let fingerprint = generator_fingerprint();
        let head = format!(
            "e3d-model:{E3D_MODEL_BUILD_ID};e3d-io:{E3D_IO_BUILD_ID};e3d-attlib:{E3D_ATTLIB_BUILD_ID};aios-database:{VERSION};"
        );
        assert!(fingerprint.starts_with(&head), "{fingerprint}");
        assert!(fingerprint.ends_with(RULE_TAGS), "{fingerprint}");
        for (name, version, build_id) in [
            ("e3d-model", E3D_MODEL_VERSION, E3D_MODEL_BUILD_ID),
            ("e3d-io", E3D_IO_VERSION, E3D_IO_BUILD_ID),
            ("e3d-attlib", E3D_ATTLIB_VERSION, E3D_ATTLIB_BUILD_ID),
        ] {
            assert_ne!(build_id, "unknown", "build.rs 没找到 {name} vendor 目录（../vendor/{name} 或对应的 *_VENDOR_DIR）");
            assert!(build_id.starts_with(&format!("{version}@")), "{name}: {build_id}");
        }
        assert!(!RULE_TAGS.contains(' '), "标签串不许带空格，它要原样进 SurrealQL 字符串");
    }
}
