//! 数值金标准：依赖升级（glam / Bevy）前后，落库路径上的变换分解与弯头摆放必须逐位相同。
//!
//! `aios_core::transform_from_mat4` 把 4×4 矩阵拆成 `Transform`，世界变换与本地变换都从它出。结果进
//! `trans:⟨…⟩` 记录 id（变换字节的哈希），房间判定还要求现算的与库里读回的逐位相同，所以末位都不能动。
//! glam 0.33 改写了 `Mat4::to_scale_rotation_translation`，约八分之一的输入末位差 1 ulp；aios_core
//! 因此自己保留 0.29 的算法，这里拿升级前录下的结果钉住它。
//!
//! `RotateInfo::cal_rotate_info` 同理：它算弯头（圆环体）的圆心、半径与转角，中间用到的 `Mat3::inverse`
//! 在 glam 0.33 里也换了算式，aios_core 同样留着旧算式。
//!
//! 金标准在 `tests/fixtures/numeric_golden.tsv`，是升级前（glam 0.29.3、gitee bevy fork `9d8f7921`）对
//! `Transform::from_matrix` 录的。输入由本文件自带的生成器产生（不经过 glam），覆盖任意旋转、绕坐标轴
//! 四分之一圈的整数倍、单位 / 等比 / 不等比 / 镜像缩放、带负零与大坐标的平移。
//! 要重录（只在有意改算法时）：`AIOS_UPDATE_NUMERIC_GOLDEN=1 cargo test --test numeric_golden`。

use std::path::PathBuf;

use aios_core::prim_geo::helper::RotateInfo;
use bevy_transform::prelude::Transform;
use glam::{DMat4, Mat4, Vec3};

const BLOCKS: usize = 16;
const CASES_PER_BLOCK: usize = 256;
/// 每块开头这几例整行写进金标准，块哈希对不上时能直接看到是哪个分量差了多少。
const SPELLED_OUT: usize = 4;
const ROTATE_INFO_BLOCKS: usize = 8;

fn decompose(matrix: Mat4) -> Transform {
    aios_core::transform_from_mat4(matrix)
}

/// SplitMix64：输入只由这个种子决定，录制与校验用的是同一串矩阵。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// 坐标：大多是模型量级的数，另有整数、正负零、十万到千万毫米的大数。
    fn coordinate(&mut self) -> f64 {
        let p = self.unit();
        if p < 0.60 {
            self.range(-1000.0, 1000.0)
        } else if p < 0.75 {
            self.range(-1.0, 1.0)
        } else if p < 0.85 {
            self.below(21) as f64 - 10.0
        } else if p < 0.90 {
            0.0
        } else if p < 0.93 {
            -0.0
        } else {
            let magnitude = self.range(1.0e5, 1.0e7);
            if self.below(2) == 0 { magnitude } else { -magnitude }
        }
    }

    fn axis(&mut self) -> [f64; 3] {
        if self.unit() < 0.25 {
            let mut axis = [0.0; 3];
            axis[self.below(3) as usize] = if self.below(2) == 0 { 1.0 } else { -1.0 };
            return axis;
        }
        loop {
            let v = [self.range(-1.0, 1.0), self.range(-1.0, 1.0), self.range(-1.0, 1.0)];
            let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if length > 0.05 && length <= 1.0 {
                return [v[0] / length, v[1] / length, v[2] / length];
            }
        }
    }

    /// 单位四元数 `[x, y, z, w]`：恒等、绕坐标轴转 90° 的整数倍、任意轴任意角。
    fn rotation(&mut self) -> [f64; 4] {
        let p = self.unit();
        if p < 0.12 {
            [0.0, 0.0, 0.0, 1.0]
        } else if p < 0.37 {
            let half = (self.below(8) as f64) * std::f64::consts::FRAC_PI_4;
            let (sin, cos) = half.sin_cos();
            let mut q = [0.0, 0.0, 0.0, cos];
            q[self.below(3) as usize] = sin;
            q
        } else {
            let axis = self.axis();
            let half = self.range(-std::f64::consts::PI, std::f64::consts::PI) * 0.5;
            let (sin, cos) = half.sin_cos();
            [axis[0] * sin, axis[1] * sin, axis[2] * sin, cos]
        }
    }

    fn scale(&mut self) -> [f64; 3] {
        let p = self.unit();
        if p < 0.35 {
            [1.0, 1.0, 1.0]
        } else if p < 0.55 {
            let s = self.range(0.1, 10.0);
            [s, s, s]
        } else if p < 0.70 {
            let mut s = [1.0, 1.0, 1.0];
            s[self.below(3) as usize] = -1.0;
            s
        } else {
            [self.range(0.1, 10.0), self.range(0.1, 10.0), self.range(0.1, 10.0)]
        }
    }

    /// 列主序的「缩放 → 旋转 → 平移」矩阵，全程 f64 手算。
    fn matrix(&mut self) -> [f64; 16] {
        let [x, y, z, w] = self.rotation();
        let s = self.scale();
        let t = [self.coordinate(), self.coordinate(), self.coordinate()];
        let (x2, y2, z2) = (x + x, y + y, z + z);
        let (xx, xy, xz) = (x * x2, x * y2, x * z2);
        let (yy, yz, zz) = (y * y2, y * z2, z * z2);
        let (wx, wy, wz) = (w * x2, w * y2, w * z2);
        [
            (1.0 - (yy + zz)) * s[0],
            (xy + wz) * s[0],
            (xz - wy) * s[0],
            0.0,
            (xy - wz) * s[1],
            (1.0 - (xx + zz)) * s[1],
            (yz + wx) * s[1],
            0.0,
            (xz + wy) * s[2],
            (yz - wx) * s[2],
            (1.0 - (xx + yy)) * s[2],
            0.0,
            t[0],
            t[1],
            t[2],
            1.0,
        ]
    }
}

/// 平移、旋转、缩放十个 f32 的位模式。
fn bits(transform: &Transform) -> [u32; 10] {
    let t = transform.translation.to_array();
    let r = transform.rotation.to_array();
    let s = transform.scale.to_array();
    [t[0], t[1], t[2], r[0], r[1], r[2], r[3], s[0], s[1], s[2]].map(f32::to_bits)
}

/// 一组弯头输入的结果：圆心 3、转角、转轴 3、半径共八个 f32 的位模式；算不出来（`None`）记一个全 1。
/// NaN 统一成同一个位模式——这里比的是数值，不是 NaN 的符号位。
fn rotate_info_bits(rng: &mut Rng) -> Vec<u32> {
    fn direction(rng: &mut Rng) -> Vec3 {
        let axis = rng.axis();
        Vec3::new(axis[0] as f32, axis[1] as f32, axis[2] as f32)
    }
    fn point(rng: &mut Rng) -> Vec3 {
        Vec3::new(
            rng.coordinate() as f32,
            rng.coordinate() as f32,
            rng.coordinate() as f32,
        )
    }
    let a_dir = direction(rng);
    let b_dir = direction(rng);
    let a_pt = point(rng);
    // 一成的样本两点重合，走「只有方向、没有弦」的那条分支。
    let b_pt = if rng.unit() < 0.1 { a_pt } else { point(rng) };
    let default_r = rng.range(10.0, 500.0) as f32;
    match RotateInfo::cal_rotate_info(a_dir, a_pt, b_dir, b_pt, default_r) {
        None => vec![u32::MAX],
        Some(info) => [
            info.center.x,
            info.center.y,
            info.center.z,
            info.angle,
            info.rot_axis.x,
            info.rot_axis.y,
            info.rot_axis.z,
            info.radius,
        ]
        .map(|value| if value.is_nan() { f32::NAN.to_bits() } else { value.to_bits() })
        .to_vec(),
    }
}

fn collect() -> Vec<String> {
    let mut lines = Vec::new();
    let mut rng = Rng(0x0061_696f_735f_6d34);
    for block in 0..BLOCKS {
        // FNV-1a，吃这一块里每个结果的全部位。
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for case in 0..CASES_PER_BLOCK {
            // 与生产路径同一个入口：f64 矩阵先 `as_mat4()` 再分解。
            let matrix = DMat4::from_cols_array(&rng.matrix()).as_mat4();
            let result = bits(&decompose(matrix));
            for word in result {
                for byte in word.to_le_bytes() {
                    hash ^= byte as u64;
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            if case < SPELLED_OUT {
                let spelled: Vec<String> = result.iter().map(|word| format!("{word:08x}")).collect();
                lines.push(format!("case\ttransform_from_mat4\t{block}.{case}\t{}", spelled.join(" ")));
            }
        }
        lines.push(format!("block\ttransform_from_mat4\t{block}\t{CASES_PER_BLOCK}\t{hash:016x}"));
    }

    let mut rng = Rng(0x0072_6f74_6174_6531);
    for block in 0..ROTATE_INFO_BLOCKS {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for case in 0..CASES_PER_BLOCK {
            let result = rotate_info_bits(&mut rng);
            for word in &result {
                for byte in word.to_le_bytes() {
                    hash ^= byte as u64;
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            if case < SPELLED_OUT {
                let spelled: Vec<String> = result.iter().map(|word| format!("{word:08x}")).collect();
                lines.push(format!("case\trotate_info\t{block}.{case}\t{}", spelled.join(" ")));
            }
        }
        lines.push(format!("block\trotate_info\t{block}\t{CASES_PER_BLOCK}\t{hash:016x}"));
    }
    lines
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("numeric_golden.tsv")
}

#[test]
fn transform_decomposition_and_bend_placement_match_the_bits_recorded_before_the_upgrade() {
    let actual = collect();
    let path = fixture_path();

    if std::env::var_os("AIOS_UPDATE_NUMERIC_GOLDEN").is_some() {
        let mut text = actual.join("\n");
        text.push('\n');
        std::fs::write(&path, text).expect("写金标准");
        eprintln!("金标准已重录：{}（{} 行）", path.display(), actual.len());
        return;
    }

    let golden = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("读不到金标准 {}：{error}", path.display()));
    let expected: Vec<&str> = golden.lines().collect();
    assert_eq!(
        expected.len(),
        actual.len(),
        "金标准行数与现在不一致：样本集改过就要重录"
    );
    let differing: Vec<String> = expected
        .iter()
        .zip(&actual)
        .filter(|(want, got)| *want != got)
        .map(|(want, got)| format!("    金标准：{want}\n    现在　：{got}"))
        .collect();
    assert!(
        differing.is_empty(),
        "与升级前录下的结果不再逐位相同（{} 行）。`transform_from_mat4` 的 `case` 行是平移 3、旋转 4、缩放 3 共十个 f32 的位模式，`rotate_info` 的是圆心 3、转角、转轴 3、半径共八个：\n{}",
        differing.len(),
        differing.join("\n")
    );
}
