//! rkyv 0.7 归档字节的金标准：Bevy / glam 升级的护栏。
//!
//! 这几样东西的 rkyv 字节是契约，换依赖版本时一个字节都不许变：
//!
//! - `gen_bytes_hash` 的输入。`trans:⟨…⟩`、`aabb:⟨…⟩`、`geo_relate:…` 这些记录 id 就是它算出来的
//!   （`fast_model::pdms_inst` / `cata_model` / `aabb_refresh` / `mesh_generate`），字节一变，库里既有的行就
//!   再也对不上新算的 id。
//! - `.mesh` 文件（`PlantMesh::ser_to_bytes`）：语料按内容寻址落盘，plant-ui 原生读这份字节。
//! - aios_core 里其余带 glam / `Transform` 字段的 rkyv 类型：glam 0.30 起自带的 rkyv 实现换成了 rkyv 0.8，
//!   这些类型要改成自己包装；包装前后的布局必须逐字节一致。
//!
//! 金标准在 `tests/fixtures/rkyv_layout_golden.tsv`，是升级前（glam 0.29.3、gitee bevy fork `9d8f7921`）
//! 录的。要重录（只在有意改布局时）：`AIOS_UPDATE_RKYV_GOLDEN=1 cargo test --test rkyv_layout_golden`。
//!
//! 样本里的浮点数全是字面量直接填进字段，不经过任何 glam 运算——这里钉的是布局，不是数值算法。

use std::collections::BTreeMap;
use std::path::PathBuf;

use aios_core::geometry::{EleGeosInfo, EleInstGeo, GeoBasicType};
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::parsed_data::{
    CateAxisParam, CateBoxParam, CateExtrusionParam, CateProfileParam, CateRevolutionParam,
    SProfileData, SRectData, SannData,
};
use aios_core::pdms_types::PdmsGenericType;
use aios_core::prim_geo::sphere::Sphere;
use aios_core::prim_geo::spine::{Arc3D, Line3D, Spine3D, SpineCurveType, SweepPath3D};
use aios_core::prim_geo::wire::CurveType;
use aios_core::prim_geo::{
    Dish, DishSegments, Extrusion, LCylinder, LPyramid, LSnout, PdmsTubing, Pyramid, Revolution,
    SBox, SCTorus, SCylinder, SRTorus, SweepSolid, TubiSize,
};
use aios_core::rs_transform::RsTransform;
use aios_core::shape::pdms_shape::{PlantMesh, RsVec3};
use aios_core::virtual_hole::HoleEleGeosInfo;
use aios_core::{NamedAttrMap, NamedAttrValue, RefU64, RefnoEnum};
use bevy_transform::prelude::Transform;
use glam::{DVec3, Quat, Vec2, Vec3};
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 一行「归档字节」：名字、长度、十六进制。
macro_rules! bytes_line {
    ($lines:expr, $name:expr, $value:expr) => {{
        let bytes = rkyv::to_bytes::<_, 1024>(&$value).expect("rkyv 序列化");
        $lines.push(format!("bytes\t{}\t{}\t{}", $name, bytes.len(), hex(&bytes)));
    }};
}

/// 一行「记录 id 哈希」：与生产代码同一个 `gen_bytes_hash::<_, 64>`。
macro_rules! hash_line {
    ($lines:expr, $name:expr, $value:expr) => {{
        let hash = aios_core::gen_bytes_hash::<_, 64>(&$value);
        $lines.push(format!("hash\t{}\t{}", $name, hash));
    }};
}

fn refno(n: u64) -> RefnoEnum {
    RefnoEnum::Refno(RefU64(n))
}

fn transforms() -> Vec<(&'static str, Transform)> {
    vec![
        ("identity", Transform::IDENTITY),
        (
            "translation",
            Transform {
                translation: Vec3::new(1.5, -2.25, 3.0),
                rotation: Quat::from_xyzw(0.0, 0.0, 0.0, 1.0),
                scale: Vec3::new(1.0, 1.0, 1.0),
            },
        ),
        (
            "negative_zero_translation",
            Transform {
                translation: Vec3::new(-0.0, 0.0, -0.0),
                rotation: Quat::from_xyzw(0.0, 0.0, 0.0, 1.0),
                scale: Vec3::new(1.0, 1.0, 1.0),
            },
        ),
        (
            "rotation_scale",
            Transform {
                translation: Vec3::new(12345.678, -0.001, 9.5e6),
                rotation: Quat::from_xyzw(0.18257419, 0.36514837, 0.5477226, 0.73029673),
                scale: Vec3::new(2.0, 3.0, 4.0),
            },
        ),
        (
            "mirror_scale",
            Transform {
                translation: Vec3::new(-7.0, 8.0, -9.0),
                rotation: Quat::from_xyzw(0.70710677, 0.0, -0.70710677, 0.0),
                scale: Vec3::new(-1.0, 1.0, 1.0),
            },
        ),
    ]
}

fn aabb() -> Aabb {
    Aabb::new(Point::new(-1.0, -2.0, -3.0), Point::new(4.0, 5.5, 6.25))
}

fn axis(number: i32) -> CateAxisParam {
    CateAxisParam {
        refno: refno(0x0001_0002_0000_0003),
        number,
        pt: Vec3::new(0.5, 1.5, -2.5),
        dir: Some(Vec3::new(0.0, 0.0, 1.0)),
        dir_flag: 1.0,
        ref_dir: None,
        pbore: 80.0,
        pwidth: 0.0,
        pheight: 0.0,
        pconnect: "BWD".into(),
    }
}

fn plant_mesh(with_aabb: bool) -> PlantMesh {
    PlantMesh {
        indices: vec![0, 1, 2, 2, 1, 3],
        vertices: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 1.0, -0.0),
        ],
        normals: vec![
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, 1.0),
        ],
        wire_vertices: vec![vec![Vec3::new(-0.0, 2.5, -3.0), Vec3::new(4.0, 5.0, 6.0)], vec![]],
        aabb: with_aabb.then(aabb),
    }
}

fn collect() -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();

    // ── 内存布局：包装成立的前提 ──
    for (name, size, align) in [
        ("Vec2", size_of::<Vec2>(), align_of::<Vec2>()),
        ("Vec3", size_of::<Vec3>(), align_of::<Vec3>()),
        ("DVec3", size_of::<DVec3>(), align_of::<DVec3>()),
        ("Quat", size_of::<Quat>(), align_of::<Quat>()),
        ("Transform", size_of::<Transform>(), align_of::<Transform>()),
    ] {
        lines.push(format!("layout\t{name}\t{size}\t{align}"));
    }

    // ── 记录 id 的输入：Transform / Aabb / 关系体字符串 ──
    for (name, transform) in transforms() {
        // 上游 Bevy 的 `Transform` 没有 rkyv 实现：字节经 `RsTransform` 取，哈希走生产代码用的
        // `gen_transform_hash`。金标准里这几行是 fork 时代直接对 `Transform` 录的，必须原样对上。
        bytes_line!(lines, format!("transform.{name}"), RsTransform(transform));
        lines.push(format!(
            "hash\ttransform.{name}\t{}",
            aios_core::gen_transform_hash(&transform)
        ));
    }
    bytes_line!(lines, "aabb", aabb());
    hash_line!(lines, "aabb", aabb());
    bytes_line!(lines, "aabb.option_some", Some(aabb()));
    hash_line!(lines, "aabb.option_some", Some(aabb()));
    bytes_line!(lines, "aabb.option_none", Option::<Aabb>::None);
    hash_line!(lines, "aabb.option_none", Option::<Aabb>::None);
    let relate_body = String::from(
        "in: inst_info:⟨17496_171606⟩, out: inst_geo:⟨1⟩, trans: trans:⟨2⟩, geom_refno: pe:17496_171606, pts: [], geo_type: 'Pos', visible: true ",
    );
    bytes_line!(lines, "relate_body", relate_body);
    hash_line!(lines, "relate_body", relate_body);

    // ── .mesh ──
    for with_aabb in [false, true] {
        let mesh = plant_mesh(with_aabb);
        let bytes = mesh.ser_to_bytes();
        lines.push(format!(
            "bytes\tplant_mesh.aabb_{with_aabb}\t{}\t{}",
            bytes.len(),
            hex(&bytes)
        ));
    }

    // ── aios_core 里带 glam / Transform 字段的 rkyv 类型 ──
    bytes_line!(lines, "RsVec3", RsVec3(Vec3::new(1.0, -2.0, 3.5)));
    bytes_line!(lines, "RsTransform", RsTransform(transforms()[3].1));
    bytes_line!(lines, "CateAxisParam", axis(1));
    bytes_line!(
        lines,
        "CateBoxParam",
        CateBoxParam {
            refno: refno(11),
            size: Vec3::new(1.0, 2.0, 3.0),
            offset: Vec3::new(-0.5, 0.25, 0.0),
            centre_line_flag: true,
            tube_flag: false,
        }
    );
    bytes_line!(
        lines,
        "CateExtrusionParam",
        CateExtrusionParam {
            pa: Some(axis(1)),
            pb: None,
            height: 10.0,
            x: 1.0,
            y: 2.0,
            z: 3.0,
            verts: vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.5), Vec3::new(1.0, 1.0, 0.0)],
            centre_line_flag: false,
            tube_flag: true,
            refno: refno(12),
        }
    );
    bytes_line!(
        lines,
        "CateRevolutionParam",
        CateRevolutionParam {
            pa: None,
            pb: Some(axis(2)),
            angle: 90.0,
            verts: vec![Vec3::new(0.0, 1.0, 0.0), Vec3::new(2.0, 1.0, 0.0)],
            x: 0.5,
            y: 0.25,
            z: 0.125,
            centre_line_flag: true,
            tube_flag: false,
            refno: refno(13),
        }
    );
    let sann = SannData {
        refno: refno(14),
        xy: Vec2::new(1.0, 2.0),
        dxy: Vec2::new(0.1, 0.2),
        paxis: Some(axis(3)),
        pangle: 45.0,
        pradius: 10.0,
        pwidth: 2.0,
        drad: 0.5,
        dwid: 0.25,
        plin_pos: Vec2::new(-1.0, -2.0),
        plin_axis: Vec3::new(0.0, 1.0, 0.0),
        plax: Vec3::new(1.0, 0.0, 0.0),
        na_axis: Vec3::new(0.0, 0.0, 1.0),
    };
    bytes_line!(lines, "SannData", sann);
    let sprofile = SProfileData {
        refno: refno(15),
        verts: vec![Vec2::new(0.0, 0.0), Vec2::new(1.0, 0.0), Vec2::new(1.0, 2.0)],
        frads: vec![0.0, 0.5, 0.0],
        plax: Vec3::new(1.0, 0.0, 0.0),
        plin_pos: Vec2::new(0.5, 0.5),
        plin_axis: Vec3::new(0.0, 1.0, 0.0),
        na_axis: Vec3::new(0.0, 0.0, 1.0),
    };
    bytes_line!(lines, "SProfileData", sprofile);
    bytes_line!(
        lines,
        "SRectData",
        SRectData {
            refno: refno(16),
            center: Vec2::new(0.5, -0.5),
            size: Vec2::new(2.0, 4.0),
            dxy: Vec2::new(0.0, 0.1),
            plax: Vec3::new(1.0, 0.0, 0.0),
            plin_pos: Vec2::new(0.0, 0.0),
            plin_axis: Vec3::new(0.0, 1.0, 0.0),
            na_axis: Vec3::new(0.0, 0.0, 1.0),
        }
    );
    bytes_line!(
        lines,
        "SCTorus",
        SCTorus {
            paax_pt: Vec3::new(1.0, 0.0, 0.0),
            paax_dir: Vec3::new(0.0, 1.0, 0.0),
            pbax_pt: Vec3::new(0.0, 1.0, 0.0),
            pbax_dir: Vec3::new(1.0, 0.0, 0.0),
            pdia: 0.5,
        }
    );
    bytes_line!(
        lines,
        "LCylinder",
        LCylinder {
            paxi_expr: "Z".into(),
            paxi_pt: Vec3::new(0.0, 0.0, 1.0),
            paxi_dir: Vec3::new(0.0, 0.0, 1.0),
            pbdi: -1.0,
            ptdi: 2.0,
            pdia: 0.75,
            negative: false,
            segments: Some(16),
        }
    );
    let scylinder = SCylinder {
        paxi_expr: "Z".into(),
        paxi_pt: Vec3::new(0.25, 0.5, 0.75),
        paxi_dir: Vec3::new(0.0, 0.0, 1.0),
        phei: 3.0,
        pdia: 1.5,
        btm_shear_angles: [0.0, 15.0],
        top_shear_angles: [-15.0, 0.0],
        negative: true,
        center_in_mid: false,
    };
    bytes_line!(lines, "SCylinder", scylinder);
    bytes_line!(
        lines,
        "Dish",
        Dish {
            paax_expr: "Z".into(),
            paax_pt: Vec3::new(0.0, 0.0, 2.0),
            paax_dir: Vec3::new(0.0, 0.0, 1.0),
            pdis: 0.1,
            pheig: 0.4,
            pdia: 2.0,
            prad: 0.0,
            segments: Some(DishSegments::Spherical {
                around: 24,
                meridional: 6,
            }),
        }
    );
    let extrusion = Extrusion {
        verts: vec![
            vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 1.0, 0.0)],
            vec![Vec3::new(0.25, 0.25, 0.0)],
        ],
        height: 2.5,
        cur_type: CurveType::Fill,
    };
    bytes_line!(lines, "Extrusion", extrusion);
    bytes_line!(
        lines,
        "LPyramid",
        LPyramid {
            pbax_pt: Vec3::new(1.0, 0.0, 0.0),
            pbax_dir: Vec3::new(1.0, 0.0, 0.0),
            pcax_pt: Vec3::new(0.0, 1.0, 0.0),
            pcax_dir: Vec3::new(0.0, 1.0, 0.0),
            paax_pt: Vec3::new(0.0, 0.0, 1.0),
            paax_dir: Vec3::new(0.0, 0.0, 1.0),
            pbtp: 1.0,
            pctp: 2.0,
            pbbt: 3.0,
            pcbt: 4.0,
            ptdi: 5.0,
            pbdi: -5.0,
            pbof: 0.5,
            pcof: 0.25,
        }
    );
    bytes_line!(
        lines,
        "Pyramid",
        Pyramid {
            pbax_pt: Vec3::new(1.0, 0.0, 0.0),
            pbax_dir: Vec3::new(1.0, 0.0, 0.0),
            pcax_pt: Vec3::new(0.0, 1.0, 0.0),
            pcax_dir: Vec3::new(0.0, 1.0, 0.0),
            paax_pt: Vec3::new(0.0, 0.0, 1.0),
            paax_dir: Vec3::new(0.0, 0.0, 1.0),
            pbtp: 1.0,
            pctp: 2.0,
            pbbt: 3.0,
            pcbt: 4.0,
            ptdi: 5.0,
            pbdi: -5.0,
            pbof: 0.5,
            pcof: 0.25,
        }
    );
    bytes_line!(
        lines,
        "polyhedron.Polygon",
        aios_core::prim_geo::polyhedron::Polygon {
            loops: vec![vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)]],
        }
    );
    bytes_line!(
        lines,
        "Revolution",
        Revolution {
            verts: vec![vec![Vec3::new(1.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 1.0)]],
            angle: 180.0,
            rot_dir: Vec3::new(0.0, 0.0, 1.0),
            rot_pt: Vec3::new(0.0, 0.0, 0.0),
        }
    );
    bytes_line!(
        lines,
        "SRTorus",
        SRTorus {
            paax_expr: "X".into(),
            paax_pt: Vec3::new(1.0, 0.0, 0.0),
            paax_dir: Vec3::new(1.0, 0.0, 0.0),
            pbax_expr: "Y".into(),
            pbax_pt: Vec3::new(0.0, 1.0, 0.0),
            pbax_dir: Vec3::new(0.0, 1.0, 0.0),
            pheig: 0.5,
            pdia: 0.25,
        }
    );
    let sbox = SBox {
        center: Vec3::new(0.5, 0.5, 0.5),
        size: Vec3::new(1.0, 2.0, 3.0),
    };
    bytes_line!(lines, "SBox", sbox);
    bytes_line!(
        lines,
        "LSnout",
        LSnout {
            paax_expr: "Z".into(),
            paax_pt: Vec3::new(0.0, 0.0, 0.0),
            paax_dir: Vec3::new(0.0, 0.0, 1.0),
            pbax_expr: "X".into(),
            pbax_pt: Vec3::new(0.0, 0.0, 0.0),
            pbax_dir: Vec3::new(1.0, 0.0, 0.0),
            ptdi: 1.0,
            pbdi: -1.0,
            ptdm: 0.5,
            pbdm: 1.5,
            poff: 0.125,
            btm_on_top: false,
            segments: None,
        }
    );
    bytes_line!(
        lines,
        "Spine3D",
        Spine3D {
            refno: refno(17),
            pt0: Vec3::new(0.0, 0.0, 0.0),
            pt1: Vec3::new(1.0, 0.0, 0.0),
            thru_pt: Vec3::new(0.5, 0.5, 0.0),
            center_pt: Vec3::new(0.5, 0.0, 0.0),
            cond_pos: Vec3::new(0.0, 0.0, 0.0),
            radius: 0.5,
            curve_type: SpineCurveType::THRU,
            preferred_dir: Vec3::new(0.0, 0.0, 1.0),
        }
    );
    let arc = Arc3D {
        center: Vec3::new(0.0, 0.0, 0.0),
        radius: 2.0,
        angle: 1.5707964,
        start_pt: Vec3::new(2.0, 0.0, 0.0),
        clock_wise: true,
        axis: Vec3::new(0.0, 0.0, 1.0),
        pref_axis: Vec3::new(0.0, 1.0, 0.0),
    };
    bytes_line!(lines, "Arc3D", arc);
    let line = Line3D {
        start: Vec3::new(0.0, 0.0, 0.0),
        end: Vec3::new(0.0, 0.0, 5.0),
        is_spine: true,
    };
    bytes_line!(lines, "Line3D", line);
    bytes_line!(
        lines,
        "SweepSolid.line",
        SweepSolid {
            profile: CateProfileParam::SPRO(sprofile.clone()),
            drns: Some(DVec3::new(0.0, 0.0, -1.0)),
            drne: None,
            bangle: 30.0,
            plax: Vec3::new(1.0, 0.0, 0.0),
            extrude_dir: DVec3::new(0.0, 0.0, 1.0),
            height: 5.0,
            path: SweepPath3D::Line(line.clone()),
            lmirror: false,
        }
    );
    bytes_line!(
        lines,
        "SweepSolid.arc",
        SweepSolid {
            profile: CateProfileParam::SANN(sann.clone()),
            drns: None,
            drne: Some(DVec3::new(1.0, 0.0, 0.0)),
            bangle: 0.0,
            plax: Vec3::new(0.0, 1.0, 0.0),
            extrude_dir: DVec3::new(0.0, 1.0, 0.0),
            height: 0.0,
            path: SweepPath3D::SpineArc(arc.clone()),
            lmirror: true,
        }
    );
    bytes_line!(
        lines,
        "PdmsTubing",
        PdmsTubing {
            leave_refno: refno(18),
            arrive_refno: refno(19),
            start_pt: Vec3::new(0.0, 0.0, 0.0),
            end_pt: Vec3::new(0.0, 0.0, 3.0),
            desire_leave_dir: Vec3::new(0.0, 0.0, 1.0),
            leave_ref_dir: Some(Vec3::new(1.0, 0.0, 0.0)),
            desire_arrive_dir: Vec3::new(0.0, 0.0, -1.0),
            tubi_size: TubiSize::BoreSize(100.0),
            index: 3,
        }
    );
    let mut ptset_map = BTreeMap::new();
    ptset_map.insert(1, axis(1));
    ptset_map.insert(2, axis(2));
    bytes_line!(
        lines,
        "EleGeosInfo",
        EleGeosInfo {
            refno: refno(20),
            sesno: 7,
            cata_hash: Some("1234567890".into()),
            cata_refno: Some(refno(21)),
            visible: true,
            generic_type: PdmsGenericType::PIPE,
            aabb: Some(aabb()),
            world_transform: transforms()[3].1,
            flow_pt_indexs: vec![1, 2],
            ptset_map,
            has_cata_neg: false,
            is_solid: true,
        }
    );
    bytes_line!(
        lines,
        "EleInstGeo",
        EleInstGeo {
            geo_hash: 0xDEAD_BEEF_0123_4567,
            refno: refno(22),
            geo_param: PdmsGeoParam::PrimSCylinder(scylinder.clone()),
            pts: vec![1, 2, 3],
            aabb: None,
            transform: transforms()[4].1,
            visible: true,
            is_tubi: false,
            geo_type: GeoBasicType::Pos,
            cata_neg_refnos: vec![refno(23)],
        }
    );
    bytes_line!(
        lines,
        "HoleEleGeosInfo",
        HoleEleGeosInfo {
            refno: RefU64(24),
            geo_hash: Some("42".into()),
            visible: false,
            aabb: Some(aabb()),
            transform: transforms()[1].1,
            pts: vec![],
            geo_type: GeoBasicType::Neg,
            geo_param: PdmsGeoParam::PrimBox(sbox.clone()),
        }
    );
    bytes_line!(lines, "PdmsGeoParam.extrusion", PdmsGeoParam::PrimExtrusion(extrusion.clone()));

    // ── 枚举变体里的向量、属性表 ──
    let sphere = Sphere {
        center: Vec3::new(1.0, -2.0, 3.5),
        radius: 4.25,
        segments: Some(12),
    };
    bytes_line!(lines, "Sphere", sphere.clone());
    bytes_line!(lines, "PdmsGeoParam.sphere", PdmsGeoParam::PrimSphere(sphere));
    bytes_line!(
        lines,
        "NamedAttrValue.vec3",
        NamedAttrValue::Vec3Type(Vec3::new(1.0, -2.0, 3.5))
    );
    let mut attmap = NamedAttrMap::default();
    attmap
        .map
        .insert("POS".into(), NamedAttrValue::Vec3Type(Vec3::new(10.0, 20.5, -30.25)));
    attmap
        .map
        .insert("NAME".into(), NamedAttrValue::StringType("/PIPE-1".into()));
    attmap.map.insert("HEIG".into(), NamedAttrValue::F32Type(12.5));
    bytes_line!(lines, "NamedAttrMap", attmap);

    lines
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("rkyv_layout_golden.tsv")
}

#[test]
fn rkyv_archive_bytes_and_record_id_hashes_match_the_golden_file() {
    let actual = collect();
    let path = fixture_path();

    if std::env::var_os("AIOS_UPDATE_RKYV_GOLDEN").is_some() {
        let mut text = actual.join("\n");
        text.push('\n');
        std::fs::write(&path, text).expect("写金标准");
        eprintln!("金标准已重录：{}（{} 行）", path.display(), actual.len());
        return;
    }

    let golden = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("读不到金标准 {}：{error}", path.display()));
    let expected: Vec<&str> = golden.lines().collect();

    let key = |line: &str| {
        let mut parts = line.splitn(3, '\t');
        let kind = parts.next().unwrap_or_default().to_owned();
        let name = parts.next().unwrap_or_default().to_owned();
        (kind, name)
    };
    let expected_by_key: BTreeMap<_, _> = expected.iter().map(|line| (key(line), *line)).collect();
    let actual_by_key: BTreeMap<_, _> = actual.iter().map(|line| (key(line), line.as_str())).collect();

    let mut problems = Vec::new();
    for (k, want) in &expected_by_key {
        match actual_by_key.get(k) {
            None => problems.push(format!("缺 {} {}", k.0, k.1)),
            Some(got) if got != want => problems.push(format!(
                "变了 {} {}\n    金标准：{}\n    现在　：{}",
                k.0, k.1, want, got
            )),
            Some(_) => {}
        }
    }
    for k in actual_by_key.keys() {
        if !expected_by_key.contains_key(k) {
            problems.push(format!("多 {} {}（金标准里没有，要重录）", k.0, k.1));
        }
    }
    assert!(
        problems.is_empty(),
        "rkyv 归档字节 / 记录 id 哈希与金标准不一致（{} 处）：\n{}",
        problems.len(),
        problems.join("\n")
    );
}
