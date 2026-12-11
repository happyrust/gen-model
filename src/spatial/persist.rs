use dashmap::DashMap;
use parry3d::bounding_volume::Aabb;
use std::collections::HashMap;
use tokio::task::JoinSet;

use crate::surreal_retry::execute_model_write;

fn render_vec3_chunk_sql(chunk: &[u64], vec3_map: &DashMap<u64, String>) -> String {
    let mut sql = String::new();
    for &k in chunk {
        let v = vec3_map.get(&k).unwrap();
        let json = format!("{{'id':vec3:⟨{}⟩, 'd':{}}}", k, v.value());
        sql.push_str(&format!("INSERT IGNORE INTO vec3 {};", json));
    }
    sql
}

#[cfg(test)]
mod tests {
    use super::*;
    use surrealdb::engine::any::connect;

    #[tokio::test]
    async fn vec3_statement_failure_reaches_the_mesh_caller() {
        let instance = connect("mem://").await.expect("mem boots");
        let points = DashMap::new();
        points.insert(1, "{".to_string());
        let sql = render_vec3_chunk_sql(&[1], &points);
        let result = crate::surreal_retry::execute_surreal_checked_on(&instance, &sql, "insert vec3 records").await;
        assert!(result.is_err(), "malformed vec3 write must fail the caller");
    }
}

pub async fn save_transforms_to_surreal(trans_map: &HashMap<u64, String>) -> anyhow::Result<()> {
    if !trans_map.is_empty() {
        let keys = trans_map.keys().collect::<Vec<_>>();
        for chunk in keys.chunks(100) {
            let mut sql = "".to_string();
            for &k in chunk {
                let v = trans_map.get(&k).unwrap();
                let json = format!("{{'id':trans:⟨{}⟩, 'd':{}}}", k, v);
                sql.push_str(&format!("INSERT IGNORE INTO trans {};", json));
            }
            // 此前是 `.unwrap()`：传输抖动直接 panic 掉整个 Transform 任务，
            execute_model_write(&sql, "insert trans records").await?;
        }
    }
    Ok(())
}
