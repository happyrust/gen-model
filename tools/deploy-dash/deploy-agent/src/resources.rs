//! Deployment resource recommendations are calculated on the target, never on the browser host.
use crate::backend::Metrics;
use deploy_dash_proto::{ResourceAdvice, ResourceSettings};
use std::path::Path;

pub fn supported(root: &Path) -> bool {
    use std::io::Read;
    if !cfg!(windows) {
        return false;
    }
    let Ok(file) = std::fs::File::open(root.join("stack.ps1")) else {
        return false;
    };
    // Parameter declarations are in the prologue. Decode lossily if the cut splits a UTF-8 character.
    let mut head = Vec::new();
    file.take(8192).read_to_end(&mut head).is_ok()
        && String::from_utf8_lossy(&head).contains("[switch]$AllowLowMemoryOnce")
}

pub fn local_host(raw: &str) -> bool {
    let host = raw.trim();
    if host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
        || std::env::var("COMPUTERNAME").is_ok_and(|name| host.eq_ignore_ascii_case(&name))
    {
        return true;
    }
    host.parse::<std::net::IpAddr>().is_ok_and(|ip| {
        ip.is_loopback() || ip.is_unspecified() || std::net::TcpListener::bind((ip, 0)).is_ok()
    })
}

pub fn check(values: &ResourceSettings) -> Result<(), String> {
    for (label, value, min, max) in [
        (
            "数据库上限",
            values.database_memory_limit_mb,
            0,
            i32::MAX as u32,
        ),
        (
            "后端预算",
            values.backend_memory_budget_mb,
            1,
            i32::MAX as u32,
        ),
        ("模型生成并发", values.model_root_inflight_max, 1, 8),
        ("几何计算并发", values.geometry_workers, 1, i32::MAX as u32),
        ("入库并发", values.data_batch_workers, 1, 8),
        ("读取连接数", values.model_read_connections, 0, 16),
    ] {
        if value.is_some_and(|v| !(min..=max).contains(&v)) {
            return Err(format!("{label}应为 {min}～{max} 的整数"));
        }
    }
    Ok(())
}

#[derive(Default, Clone, Copy)]
pub struct Policy {
    pub managed: bool,
    pub cache_overrides: bool,
    pub legacy_model: bool,
}

fn mib(gb: f64) -> Option<u64> {
    (gb.is_finite() && gb >= 0.0).then_some((gb * 1024.0) as u64)
}

pub fn recommend(
    metrics: Option<&Metrics>,
    registered_sites: u32,
    simultaneous_sites: u32,
    existing: bool,
    policy: Policy,
) -> ResourceAdvice {
    let n = simultaneous_sites.max(1);
    let metrics = metrics.filter(|m| {
        m.cores > 0
            && m.mem_total_gb > 0.0
            && mib(m.mem_total_gb).is_some()
            && mib(m.commit_free_gb).is_some()
    });
    let total_mb = metrics.and_then(|m| mib(m.mem_total_gb));
    let commit_free_mb = metrics.and_then(|m| mib(m.commit_free_gb));
    let cores = metrics.map(|m| m.cores);
    let core_share = (cores.unwrap_or(1) / n).max(1);
    let share_mb = total_mb.map(|mb| mb.saturating_sub((mb.div_ceil(4)).max(2048)) / u64::from(n));
    // Only count the local database and backend being replaced. Other sites stay charged.
    let owned = metrics.filter(|_| existing).map_or(0, |m| {
        m.per_svc[usize::from(!policy.managed)..2]
            .iter()
            .flatten()
            .filter_map(|p| mib(p.mem_gb))
            .fold(0u64, u64::saturating_add)
    });
    let available_mb = commit_free_mb.map(|free| free.saturating_add(owned));
    let tier = match share_mb.unwrap_or(0) {
        0..5120 => 0,
        5120..10240 => 1,
        10240..20480 => 2,
        _ => 3,
    };
    let tiers = [
        (1024, 2048, 1, 2, 1, 2),
        (1536, 3072, 2, 2, 1, 2),
        (2048, 4096, 4, 4, 1, 4),
        (4096, 8192, 4, 8, 2, 8),
    ];
    let mut selected = tier;
    while selected > 0 {
        let (db, be, ..) = tiers[selected];
        if available_mb
            .is_some_and(|free| free >= u64::from(be + if policy.managed { db } else { 0 }))
        {
            break;
        }
        selected -= 1;
    }
    let (db, be, roots, geometry, batches, reads) = tiers[selected];
    ResourceAdvice {
        registered_sites,
        simultaneous_sites: n,
        total_mb,
        commit_free_mb,
        cores,
        share_mb,
        available_mb,
        core_share,
        reduced: selected < tier,
        managed_database: policy.managed,
        cache_overrides: policy.cache_overrides,
        legacy_model: policy.legacy_model,
        recommended: ResourceSettings {
            database_memory_limit_mb: policy.managed.then_some(db),
            backend_memory_budget_mb: Some(be),
            memory_enforce: Some(true),
            model_root_inflight_max: Some(if policy.legacy_model {
                1
            } else {
                core_share.min(roots)
            }),
            geometry_workers: Some(core_share.min(geometry)),
            data_batch_workers: Some(core_share.min(batches)),
            model_read_connections: Some(core_share.min(reads)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ProcMetric;

    fn local() -> Policy {
        Policy {
            managed: true,
            ..Default::default()
        }
    }

    #[test]
    fn tiers_cpu_and_multiple_sites() {
        for (ram, n, db, be, roots) in [
            (4, 1, 1024, 2048, 1),
            (8, 1, 1536, 3072, 2),
            (16, 1, 2048, 4096, 4),
            (32, 2, 2048, 4096, 4),
            (64, 2, 4096, 8192, 4),
            (64, 1, 4096, 8192, 4),
        ] {
            let m = Metrics {
                cores: 16,
                mem_total_gb: ram as f64,
                commit_free_gb: ram as f64,
                ..Default::default()
            };
            let r = recommend(Some(&m), 1, n, false, local());
            assert_eq!(
                (
                    r.recommended.database_memory_limit_mb,
                    r.recommended.backend_memory_budget_mb,
                    r.recommended.model_root_inflight_max
                ),
                (Some(db), Some(be), Some(roots))
            );
        }
        let m = Metrics {
            cores: 1,
            mem_total_gb: 64.,
            commit_free_gb: 60.,
            ..Default::default()
        };
        let r = recommend(Some(&m), 4, 4, false, local()).recommended;
        assert_eq!(
            (
                r.geometry_workers,
                r.model_root_inflight_max,
                r.model_read_connections,
                r.data_batch_workers
            ),
            (Some(1), Some(1), Some(1), Some(1))
        );
    }

    #[test]
    fn subtracts_no_other_site_and_does_not_double_charge_current_site() {
        let mut m = Metrics {
            cores: 8,
            mem_total_gb: 32.,
            commit_free_gb: 2.,
            ..Default::default()
        };
        m.per_svc = [1., 3., 8., 8.].map(|mem_gb| {
            Some(ProcMetric {
                mem_gb,
                ..Default::default()
            })
        });
        let new = recommend(Some(&m), 1, 2, false, local());
        assert!(new.reduced);
        assert_eq!(new.available_mb, Some(2048));
        assert_eq!(new.recommended.backend_memory_budget_mb, Some(2048));
        let existing = recommend(Some(&m), 1, 1, true, local());
        assert_eq!(existing.available_mb, Some(6144));
        assert_eq!(existing.recommended.backend_memory_budget_mb, Some(4096));
        let remote = recommend(Some(&m), 1, 1, true, Policy::default());
        assert_eq!(remote.available_mb, Some(5120));
        assert_eq!(remote.recommended.database_memory_limit_mb, None);
        let stale = recommend(None, 1, 1, false, local());
        assert_eq!(stale.total_mb, None);
        assert_eq!(stale.recommended.geometry_workers, Some(1));
    }

    #[test]
    fn rejects_invalid_values_and_unknown_settings() {
        for bad in [
            r#"{"model_read_connections":17}"#,
            r#"{"data_batch_workers":0}"#,
            r#"{"geometry_workers":0}"#,
            r#"{"model_root_inflight_max":9}"#,
            r#"{"backend_memory_budget_mb":0}"#,
        ] {
            assert!(check(&serde_json::from_str(bad).unwrap()).is_err());
        }
        for bad in [
            r#"{"env":{}}"#,
            r#"{"geometry_workers":1.5}"#,
            r#"{"database_memory_limit_mb":-1}"#,
        ] {
            assert!(serde_json::from_str::<ResourceSettings>(bad).is_err());
        }
        assert!(
            check(&ResourceSettings {
                database_memory_limit_mb: Some(0),
                model_read_connections: Some(0),
                ..Default::default()
            })
            .is_ok()
        );
    }
}
