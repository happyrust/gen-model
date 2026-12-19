//! 在独立进程里按实测批次标定空间树，每次执行只取一个样本。
use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_database::process_diagnostics::process_memory;

fn main() -> anyhow::Result<()> {
    let batches = std::env::args()
        .skip(1)
        .map(|s| s.parse::<u32>())
        .collect::<Result<Vec<_>, _>>()?;
    let mut tree = AccelerationTree::default();
    let before = process_memory();
    let mut index = 0u32;
    for n in batches {
        let mut boxes = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let x = (index % 64) as f32;
            let y = ((index / 64) % 64) as f32;
            let z = (index / 4096) as f32;
            index = index.checked_add(1).expect("too many entries");
            boxes.push(RStarBoundingBox {
                aabb: parry3d::bounding_volume::Aabb::new(
                    [x, y, z].into(),
                    [x + 0.5, y + 0.5, z + 0.5].into(),
                ),
                refno: aios_core::RefU64::from_two_nums(7998, index),
                noun: "EQUI".to_owned(),
            });
        }
        tree.sync_refnos(boxes);
    }
    let after = process_memory();
    anyhow::ensure!(index > 0 && tree.size() == index as usize, "树条目数无效");
    let (metric, bytes) = if before.1 > 0 && after.1 > 0 {
        ("private", after.1.saturating_sub(before.1))
    } else {
        ("rss", after.0.saturating_sub(before.0))
    };
    anyhow::ensure!(bytes > 0, "无有效内存增量");
    println!(
        "metric={metric} entries={index} bytes={bytes} bytes_per_entry={:.3}",
        bytes as f64 / index as f64
    );
    Ok(())
}
