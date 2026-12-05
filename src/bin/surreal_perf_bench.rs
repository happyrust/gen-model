#[path = "db8000_two_delete_fixture/archive.rs"]
#[allow(dead_code)]
mod archive;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use aios_core::pdms_types::RefU64;
use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::tool::db_tool::db1_dehash;
use aios_core::{IndexedResultsSerdeExt, RefnoEnum};
use aios_database::data_interface::e3d_collector::stream_baseline;
use aios_database::data_interface::ele_data::EleData;
use aios_database::data_interface::frozen_source::FrozenSource;
use aios_database::data_interface::staging::lifecycle::init_staging_schema;
use aios_database::fast_model::model_db_adapter::{
    PersistMedium, PersistTarget, RootScope, persist_roots_batched, recompute_dbnum_room_edges,
};
use aios_database::fast_model::model_memory_store::{
    ModelMemoryStore, ProjectedGeometry, ProjectedShape, ProjectedTube, ProjectionCommit,
    ProjectionScope, RootReceipt, packed_refno,
};
use aios_database::fast_model::room_model::{MemoryRoomCalculator, RoomPanelMap, RoomPanels};
use anyhow::{Context, Result};
use clap::Parser;
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use e3d_model::primitive_instance::PrimitiveMeshKey;
use glam::{DMat4, DVec3, Mat4, Vec3};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::opt::Config;
use surrealdb::opt::auth::Root;
use surrealdb::types::{RecordId, ToSql, Value};

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum W2Mode {
    LegacyUpsert,
    BatchInsert,
}

#[derive(Parser, Debug)]
struct Args {
    #[arg(long)]
    endpoint: String,
    #[arg(long, default_value = "bench")]
    ns: String,
    #[arg(long, default_value = "run_1")]
    db: String,
    #[arg(long, default_value = "root")]
    user: String,
    #[arg(long, default_value = "root")]
    pass: String,
    #[arg(long, default_value = "surreal-3.3.5")]
    engine_label: String,
    #[arg(long, default_value = "surrealkv")]
    storage_mode: String,
    #[arg(long, value_enum, default_value_t = W2Mode::LegacyUpsert)]
    w2_mode: W2Mode,
    #[arg(
        long,
        default_value = "tests/fixtures/issues/issue-019-cross-session-parent-child-delete"
    )]
    fixture: PathBuf,
    #[arg(long, default_value_t = 100)]
    query_iters: usize,
    #[arg(long, default_value_t = 5)]
    warmup_iters: usize,
    #[arg(long)]
    json_out: PathBuf,
}

#[derive(Serialize)]
struct QueryReport {
    name: String,
    iters: usize,
    p50_ms: f64,
    p95_ms: f64,
    mean_ms: f64,
    row_count: usize,
    result_sha256: String,
    explain_uses_index: bool,
    explain_snippet: String,
}

#[derive(Serialize)]
struct BenchReport {
    engine_label: String,
    storage_mode: String,
    endpoint: String,
    dbnum: u32,
    w1_schema_ms: f64,
    w2_parse_ms: f64,
    w2_ingest_ms: f64,
    w2_pe_rows: usize,
    w2_owner_rows: usize,
    w2_tree_idx_rows: usize,
    w3_project_ms: f64,
    w3_room_ms: f64,
    w3_inst_rows: usize,
    w3_room_edges: usize,
    w4_queries: Vec<QueryReport>,
    ws_roundtrips: u64,
    error_count: u64,
}

fn quote_surql(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

fn ref_parts(u: RefU64) -> (u32, u32) {
    ((u.0 >> 32) as u32, (u.0 & 0xFFFF_FFFF) as u32)
}

fn ref_raw(u: RefU64) -> String {
    let (a, b) = ref_parts(u);
    format!("{a}_{b}")
}

fn pe_lit(u: RefU64) -> String {
    format!("pe:⟨{}⟩", ref_raw(u))
}

fn record_id_canon(id: &RecordId) -> String {
    format!(
        "{}:{}",
        id.table.as_str(),
        aios_core::rs_surreal::record_id_key_to_raw(&id.key)
    )
}

fn sha256_lines(lines: &[String]) -> String {
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn closed_box_mesh(min: Vec3, max: Vec3) -> PlantMesh {
    let vertices = vec![
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    ];
    let indices = vec![
        0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7, 6,
        3, 0, 4, 3, 4, 7,
    ];
    let mut mesh = PlantMesh {
        indices,
        vertices,
        normals: Vec::new(),
        wire_vertices: Vec::new(),
        aabb: None,
    };
    mesh.aabb = mesh.cal_aabb();
    mesh
}

async fn run_checked(
    db: &Surreal<Any>,
    sql: &str,
    ws_roundtrips: &mut u64,
    error_count: &mut u64,
) -> Result<surrealdb::IndexedResults> {
    *ws_roundtrips += 1;
    match db.query(sql).await {
        Ok(resp) => match resp.check() {
            Ok(ok) => Ok(ok),
            Err(e) => {
                *error_count += 1;
                Err(anyhow::anyhow!("statement error: {e}"))
            }
        },
        Err(e) => {
            *error_count += 1;
            Err(anyhow::anyhow!("transport error: {e}"))
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let mut ws_roundtrips: u64 = 0;
    let mut error_count: u64 = 0;

    let db = surrealdb::engine::any::connect((args.endpoint.clone(), Config::default().ast_payload()))
        .await
        .with_context(|| format!("connect {}", args.endpoint))?;
    db.signin(Root {
        username: args.user.clone(),
        password: args.pass.clone(),
    })
    .await
    .context("signin")?;
    db.use_ns(&args.ns)
        .use_db(&args.db)
        .await
        .context("use ns/db")?;

    // W1: 冷启动 Schema 初始化
    let w1_start = Instant::now();
    if let Err(e) = init_staging_schema(&db).await {
        error_count += 1;
        return Err(e);
    }
    // init_staging_schema 已完成全部函数、表与索引部署（含 idx_*_anc[*]）
    ws_roundtrips += 8;
    let w1_schema_ms = w1_start.elapsed().as_secs_f64() * 1000.0;

    // W2: 解析 db8000 sesno 26 全库活元素
    let w2_parse_start = Instant::now();
    let extracted = archive::verify_and_extract(&args.fixture)?;
    let final_path = extracted.path_for_role("parent_deleted")?;
    let frozen = FrozenSource::capture(&final_path)?;
    let dbnum = frozen.dbnum() as u32;
    let mut elements: Vec<(u32, EleData)> = Vec::new();
    stream_baseline(&frozen, frozen.db_type(), 256, |chunk| {
        elements.extend(chunk.elements);
        Ok(())
    })?;
    elements.sort_by_key(|(_, ele)| ele.refno.0);

    let mut live_map: HashMap<u64, &(u32, EleData)> = HashMap::with_capacity(elements.len());
    for pair in &elements {
        live_map.insert(pair.1.refno.0, pair);
    }

    let mut pe_stmts = Vec::with_capacity(elements.len());
    let mut owner_children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut tree_stmts = Vec::with_capacity(elements.len());
    let mut noun_by_id: HashMap<u64, String> = HashMap::with_capacity(elements.len());
    for (_, ele) in &elements {
        noun_by_id.insert(ele.refno.0, db1_dehash(ele.noun));
    }

    let mut tree_paths: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut subtree_candidates: Vec<(u64, Vec<u64>)> = Vec::new();

    for (sesno, ele) in &elements {
        let noun = &noun_by_id[&ele.refno.0];
        let owner_lit = if ele.owner.0 == 0 {
            "pe:0_0".to_string()
        } else {
            pe_lit(ele.owner)
        };
        let stmt_or_obj = match args.w2_mode {
            W2Mode::LegacyUpsert => format!(
                "UPSERT {} SET refno = {}, owner = {}, noun = {}, name = {}, dbnum = {}, sesno = {}, deleted = false;",
                pe_lit(ele.refno),
                pe_lit(ele.refno),
                owner_lit,
                quote_surql(noun),
                quote_surql(&ele.name),
                dbnum,
                sesno,
            ),
            W2Mode::BatchInsert => format!(
                "{{ id: {}, refno: {}, owner: {}, noun: {}, name: {}, dbnum: {}, sesno: {}, deleted: false }}",
                pe_lit(ele.refno),
                pe_lit(ele.refno),
                owner_lit,
                quote_surql(noun),
                quote_surql(&ele.name),
                dbnum,
                sesno,
            ),
        };
        pe_stmts.push(stmt_or_obj);

        if ele.owner.0 != 0 && ele.owner.0 != ele.refno.0 && live_map.contains_key(&ele.owner.0) {
            owner_children
                .entry(ele.owner.0)
                .or_default()
                .push(ele.refno.0);
        }

        // 计算 tree_idx 键（与 tree_idx.rs 口径一致：WORL 键 [dbnum]，其余 [dbnum, top..self]）
        let path: Vec<u64> = if noun == "WORL" {
            vec![dbnum as u64]
        } else {
            let mut chain = Vec::new();
            let mut cur = ele.refno.0;
            let mut steps = 0usize;
            while steps < 16 {
                steps += 1;
                let Some((_, node)) = live_map.get(&cur) else {
                    break;
                };
                if noun_by_id[&cur] == "WORL" {
                    break;
                }
                chain.push(cur);
                if node.owner.0 == 0 || node.owner.0 == cur || !live_map.contains_key(&node.owner.0)
                {
                    break;
                }
                cur = node.owner.0;
            }
            chain.reverse();
            let mut p = Vec::with_capacity(chain.len() + 1);
            p.push(dbnum as u64);
            p.extend(chain);
            p
        };
        let key_lit = path
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        tree_stmts.push(match args.w2_mode {
            W2Mode::LegacyUpsert => format!(
                "UPSERT tree_idx:[{key_lit}] SET target = {}, noun = {};",
                pe_lit(ele.refno),
                quote_surql(noun),
            ),
            W2Mode::BatchInsert => format!(
                "{{ id: tree_idx:[{key_lit}], target: {}, noun: {} }}",
                pe_lit(ele.refno),
                quote_surql(noun),
            ),
        });
        if (noun == "ZONE" || noun == "EQUI" || noun == "SITE") && path.len() >= 2 {
            subtree_candidates.push((ele.refno.0, path.clone()));
        }
        tree_paths.insert(ele.refno.0, path);
    }

    let mut owner_stmts = Vec::new();
    for (owner_u64, kids) in &owner_children {
        let owner_ref = RefU64(*owner_u64);
        let owner_key = pe_lit(owner_ref);
        for (slot, kid_u64) in kids.iter().enumerate() {
            let kid_key = pe_lit(RefU64(*kid_u64));
            owner_stmts.push(match args.w2_mode {
                W2Mode::LegacyUpsert => format!(
                    "RELATE {kid_key}->pe_owner:[{owner_key}, {slot}]->{owner_key} SET order = {slot};"
                ),
                W2Mode::BatchInsert => format!(
                    "{{ id: pe_owner:[{owner_key}, {slot}], in: {kid_key}, out: {owner_key}, order: {slot} }}"
                ),
            });
        }
    }
    let w2_parse_ms = w2_parse_start.elapsed().as_secs_f64() * 1000.0;

    // W2 DB 写入计时
    let w2_ingest_start = Instant::now();
    match args.w2_mode {
        W2Mode::LegacyUpsert => {
            for chunk in pe_stmts.chunks(200) {
                let sql = format!("BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;", chunk.join("\n"));
                run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            }
            for chunk in owner_stmts.chunks(200) {
                let sql = format!("BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;", chunk.join("\n"));
                run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            }
            for chunk in tree_stmts.chunks(200) {
                let sql = format!("BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;", chunk.join("\n"));
                run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            }
        }
        W2Mode::BatchInsert => {
            for chunk in pe_stmts.chunks(250) {
                let sql = format!(
                    "BEGIN TRANSACTION;\nINSERT IGNORE INTO pe [{}] RETURN NONE;\nCOMMIT TRANSACTION;",
                    chunk.join(",")
                );
                run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            }
            for chunk in owner_stmts.chunks(250) {
                let sql = format!(
                    "BEGIN TRANSACTION;\nINSERT RELATION IGNORE INTO pe_owner [{}] RETURN NONE;\nCOMMIT TRANSACTION;",
                    chunk.join(",")
                );
                run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            }
            for chunk in tree_stmts.chunks(250) {
                let sql = format!(
                    "BEGIN TRANSACTION;\nINSERT IGNORE INTO tree_idx [{}] RETURN NONE;\nCOMMIT TRANSACTION;",
                    chunk.join(",")
                );
                run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            }
        }
    }
    let state_sql = format!(
        "BEGIN TRANSACTION;\n\
         UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, sesno = 26, applied_sesno = 26, db_type = 'DESI';\n\
         UPSERT tree_idx_state:{dbnum} SET dbnum = {dbnum}, sesno = 26, layout = 2;\n\
         COMMIT TRANSACTION;"
    );
    run_checked(&db, &state_sql, &mut ws_roundtrips, &mut error_count).await?;
    let w2_ingest_ms = w2_ingest_start.elapsed().as_secs_f64() * 1000.0;

    // W3: 构造确定性投影记录（~400 件，按互不相交的交付根分组）与 4 个房间面板
    let mut member_candidates: Vec<(u64, u64, String)> = Vec::new();
    let mut per_root_count: HashMap<u64, usize> = HashMap::new();
    for (_, ele) in &elements {
        let noun = &noun_by_id[&ele.refno.0];
        if !matches!(noun.as_str(), "WORL" | "SITE" | "ZONE" | "MNUM" | "DBMETA") {
            let delivery_root = tree_paths
                .get(&ele.refno.0)
                .and_then(|tp| {
                    tp.iter().skip(1).copied().find(|&id| {
                        noun_by_id.get(&id).is_some_and(|n| {
                            !matches!(n.as_str(), "WORL" | "SITE" | "ZONE" | "MNUM" | "DBMETA")
                        })
                    })
                })
                .unwrap_or(ele.refno.0);
            let cnt = per_root_count.entry(delivery_root).or_insert(0);
            if *cnt >= 25 {
                continue;
            }
            *cnt += 1;
            member_candidates.push((ele.refno.0, delivery_root, noun.clone()));
        }
        if member_candidates.len() >= 400 {
            break;
        }
    }
    anyhow::ensure!(
        !member_candidates.is_empty(),
        "db8000 fixture yielded no component candidates"
    );

    let sample_ref0 = ref_parts(RefU64(member_candidates[0].0)).0;
    let used_ref1: HashSet<u32> = elements
        .iter()
        .map(|(_, e)| ref_parts(e.refno).1)
        .collect();
    let base_room_ref1 = used_ref1.iter().copied().max().unwrap_or(100_000) + 10_000;
    let room_nums = ["R101", "R102", "R103", "R104"];
    let mut room_refs = Vec::new();
    let mut panel_refs = Vec::new();
    let mut room_seed_sql = String::from("BEGIN TRANSACTION;\n");
    for i in 0..4u32 {
        let r_ref = RefU64::from_two_nums(sample_ref0, base_room_ref1 + i);
        let p_ref = RefU64::from_two_nums(sample_ref0, base_room_ref1 + 100 + i);
        room_refs.push(RefnoEnum::from(r_ref));
        panel_refs.push(RefnoEnum::from(p_ref));
        let r_pe = pe_lit(r_ref);
        let p_pe = pe_lit(p_ref);
        let rn = room_nums[i as usize];
        room_seed_sql.push_str(&format!(
            "UPSERT {r_pe} SET refno = {r_pe}, noun = 'FRMW', name = '/1RX-RM01-{rn}', dbnum = {dbnum}, deleted = false;\n\
             UPSERT {p_pe} SET refno = {p_pe}, noun = 'PANE', owner = {r_pe}, name = '/1RX-RM01-{rn}-P', dbnum = {dbnum}, deleted = false;\n\
             RELATE {p_pe}->pe_owner:[{r_pe}, 0]->{r_pe} SET order = 0;\n\
             RELATE {r_pe}->room_panel_relate:⟨{}_{}⟩->{p_pe} SET room_num = '{rn}';\n",
            ref_raw(r_ref),
            ref_raw(p_ref),
        ));
    }
    room_seed_sql.push_str("COMMIT TRANSACTION;");
    run_checked(&db, &room_seed_sql, &mut ws_roundtrips, &mut error_count).await?;

    let panel_meshes = (0..4usize)
        .map(|i| {
            let x0 = (i as f32) * 2000.0;
            (
                panel_refs[i],
                closed_box_mesh(Vec3::new(x0, 0.0, 0.0), Vec3::new(x0 + 1800.0, 1800.0, 1800.0)),
                Mat4::IDENTITY,
            )
        })
        .collect::<Vec<_>>();
    let mut room_panels_vec = Vec::with_capacity(4);
    let mut all_panels = HashSet::new();
    for i in 0..4usize {
        all_panels.insert(panel_refs[i]);
        room_panels_vec.push(RoomPanels {
            room: room_refs[i],
            room_num: room_nums[i].to_string(),
            panels: vec![panel_refs[i]],
        });
    }
    let room_calc = MemoryRoomCalculator::from_memory_panels(
        RoomPanelMap {
            rooms: room_panels_vec,
            all_panels,
        },
        panel_meshes,
    )?;

    // 按父 root 分组进 ModelMemoryStore
    let mut by_root: BTreeMap<u64, Vec<(u64, String)>> = BTreeMap::new();
    for (mem_u64, parent_u64, noun) in &member_candidates {
        by_root
            .entry(*parent_u64)
            .or_default()
            .push((*mem_u64, noun.clone()));
    }
    let store = ModelMemoryStore::default();
    let mut proj_roots: Vec<RefNo> = Vec::with_capacity(by_root.len());
    let mut commits = Vec::with_capacity(by_root.len());
    let mut proj_member_u64s = Vec::with_capacity(member_candidates.len());
    let mut room_root_candidates = Vec::new();

    for (idx, (root_u64, members)) in by_root.iter().enumerate() {
        let (ra, rb) = ref_parts(RefU64(*root_u64));
        let root_no = RefNo::new(ra, rb);
        let root_dbnum = root_no.dbno();
        proj_roots.push(root_no);
        if noun_by_id.get(root_u64).map(String::as_str) == Some("EQUI") && members.len() >= 2 {
            room_root_candidates.push(*root_u64);
        }

        let mut upserts = Vec::with_capacity(members.len() + 1);
        for (j, (mem_u64, noun)) in members.iter().enumerate() {
            proj_member_u64s.push(*mem_u64);
            let (ma, mb) = ref_parts(RefU64(*mem_u64));
            let mem_no = RefNo::new(ma, mb);
            let room_slot = (idx + j) % 4;
            let base_x = (room_slot as f64) * 2000.0 + 200.0 + ((j % 10) as f64) * 50.0;
            let bounds = [
                [base_x as f32, 200.0, 200.0],
                [(base_x + 40.0) as f32, 240.0, 240.0],
            ];
            let mut ancs = Vec::new();
            // 用真实 tree_paths 的反转链 [self, ..., top] 填充 anc
            if let Some(tp) = tree_paths.get(mem_u64) {
                for &seg in tp.iter().skip(1).rev() {
                    ancs.push(seg as i64);
                }
            } else {
                ancs.push(packed_refno(mem_no));
                ancs.push(packed_refno(root_no));
            }
            upserts.push(ProjectedGeometry {
                record_id: format!("{ma}_{mb}"),
                geometry_id: GeometryId::Element {
                    refno: format!("{ma}/{mb}"),
                },
                source_refno: mem_no,
                dbnum: root_dbnum,
                source_sesno: 26,
                noun: noun.clone(),
                mesh_id: format!("bench_mesh_{}", (idx + j) % 16),
                world_transform: DMat4::from_translation(DVec3::new(base_x, 200.0, 200.0)),
                world_bounds: bounds,
                ancestors: ancs,
                shape: ProjectedShape::Canonical {
                    key: PrimitiveMeshKey::CylinderV3 { segments: 16 },
                    local_transform: DMat4::IDENTITY,
                    local_bounds: [[-10.0, -10.0, 0.0], [10.0, 10.0, 40.0]],
                },
                tube: None,
            });
        }
        if members.len() >= 2 {
            let (a0, b0) = ref_parts(RefU64(members[0].0));
            let (a1, b1) = ref_parts(RefU64(members[1].0));
            let m0 = RefNo::new(a0, b0);
            let m1 = RefNo::new(a1, b1);
            let room_slot = idx % 4;
            let base_x = (room_slot as f64) * 2000.0 + 400.0;
            upserts.push(ProjectedGeometry {
                record_id: format!("tubi_{ra}_{rb}_0"),
                geometry_id: GeometryId::ImpliedTube {
                    container_refno: format!("{ra}/{rb}"),
                    route_ordinal: 0,
                    from_refno: format!("{a0}/{b0}"),
                    to_refno: format!("{a1}/{b1}"),
                },
                source_refno: root_no,
                dbnum: root_dbnum,
                source_sesno: 26,
                noun: "TUBI".into(),
                mesh_id: "bench_tube_mesh".into(),
                world_transform: DMat4::from_translation(DVec3::new(base_x, 300.0, 300.0)),
                world_bounds: [
                    [base_x as f32, 300.0, 300.0],
                    [(base_x + 80.0) as f32, 350.0, 350.0],
                ],
                ancestors: vec![packed_refno(root_no)],
                shape: ProjectedShape::Baked,
                tube: Some(ProjectedTube {
                    route_ordinal: 0,
                    from: m0,
                    to: m1,
                    invalid: false,
                }),
            });
        }
        let geom_cnt = upserts.len();
        commits.push(ProjectionCommit {
            upserts,
            receipt: Some((
                root_no,
                RootReceipt {
                    source_sesno: 26,
                    model_target: None,
                    manifest_hash: format!("bench-{ra}_{rb}-n{geom_cnt}"),
                    geometry_count: geom_cnt,
                    published_line_count: 0,
                    published_via: "bench".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        });
    }
    store.commit(ProjectionScope::Current, commits);
    let proj_dbnum = proj_roots[0].dbno();
    let target = PersistTarget::new(&db, PersistMedium::RocksDb);

    let w3_proj_start = Instant::now();
    let batched = persist_roots_batched(target, &store, proj_dbnum, &proj_roots, None).await?;
    if !batched.failed.is_empty() {
        error_count += batched.failed.len() as u64;
        anyhow::bail!("persist_roots_batched failed: {:?}", batched.failed);
    }
    ws_roundtrips += batched.rows.map_or(0, |r| r.commits as u64);
    let w3_project_ms = w3_proj_start.elapsed().as_secs_f64() * 1000.0;

    let w3_room_start = Instant::now();
    let room_out = recompute_dbnum_room_edges(
        target,
        &store,
        proj_dbnum,
        &room_calc,
        None,
        RootScope::All,
    )
    .await?;
    ws_roundtrips += room_out.commits as u64;
    let w3_room_ms = w3_room_start.elapsed().as_secs_f64() * 1000.0;

    #[derive(Deserialize)]
    struct CntRow {
        c: usize,
    }
    let w3_inst_rows = run_checked(
        &db,
        "SELECT count() AS c FROM inst_relate GROUP ALL;",
        &mut ws_roundtrips,
        &mut error_count,
    )
    .await?
    .take_serde::<Vec<CntRow>>(0)?
    .first()
    .map_or(0, |r| r.c);
    let w3_room_edges = run_checked(
        &db,
        "SELECT count() AS c FROM room_relate GROUP ALL;",
        &mut ws_roundtrips,
        &mut error_count,
    )
    .await?
    .take_serde::<Vec<CntRow>>(0)?
    .first()
    .map_or(0, |r| r.c);

    // W4: 选定确定性多目标读样本
    let mut anc_targets: Vec<u64> = by_root.keys().copied().take(10).collect();
    anc_targets.sort_unstable();
    subtree_candidates.sort_by_key(|(id, _)| *id);
    let tree_targets: Vec<Vec<u64>> = subtree_candidates
        .into_iter()
        .take(10)
        .map(|(_, p)| p)
        .collect();
    let mut room_targets: Vec<u64> = proj_member_u64s.iter().copied().take(7).collect();
    for r in room_root_candidates.into_iter().take(3) {
        room_targets.push(r);
    }
    let inst_targets: Vec<u64> = proj_member_u64s.iter().copied().take(10).collect();

    let mut w4_queries = Vec::new();

    // Q1: anc CONTAINS
    {
        let mut sorted_rows = Vec::new();
        for &anc_u64 in &anc_targets {
            let sql = format!(
                "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {anc_u64} AND aabb.d != NONE;"
            );
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let ids: Vec<String> = resp.take(0)?;
            for id in ids {
                sorted_rows.push(format!("{anc_u64}:{id}"));
            }
        }
        sorted_rows.sort();
        let ex_sql = format!(
            "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {} AND aabb.d != NONE EXPLAIN FULL;",
            anc_targets[0]
        );
        let ex_val: Value = run_checked(&db, &ex_sql, &mut ws_roundtrips, &mut error_count)
            .await?
            .take(0)?;
        let ex_text = ex_val.to_sql();
        let uses_index = !ex_text.contains("TableScan") && ex_text.contains("idx_inst_relate_anc");
        if !uses_index {
            error_count += 1;
            anyhow::bail!("Q1 anc CONTAINS missed idx_inst_relate_anc: {ex_text}");
        }
        let mut lats = Vec::with_capacity(args.query_iters);
        for i in 0..(args.warmup_iters + args.query_iters) {
            let anc_u64 = anc_targets[i % anc_targets.len()];
            let sql = format!(
                "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {anc_u64} AND aabb.d != NONE;"
            );
            let t0 = Instant::now();
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let _: Vec<String> = resp.take(0)?;
            if i >= args.warmup_iters {
                lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let mean_ms = lats.iter().sum::<f64>() / lats.len().max(1) as f64;
        lats.sort_by(f64::total_cmp);
        w4_queries.push(QueryReport {
            name: "Q1_anc_contains".into(),
            iters: args.query_iters,
            p50_ms: percentile_ms(&lats, 0.50),
            p95_ms: percentile_ms(&lats, 0.95),
            mean_ms,
            row_count: sorted_rows.len(),
            result_sha256: sha256_lines(&sorted_rows),
            explain_uses_index: uses_index,
            explain_snippet: ex_text.chars().take(240).collect(),
        });
    }

    // Q2: tree_idx 主键前缀区间查询
    {
        let range_sql = |path: &[u64]| -> String {
            let elems = path.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
            format!("SELECT VALUE target FROM tree_idx:[{elems}]..=[{elems}, ..];")
        };
        let mut sorted_rows = Vec::new();
        for p in &tree_targets {
            let sql = range_sql(p);
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let ids: Vec<RecordId> = resp.take(0)?;
            let prefix = p.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            for id in ids {
                sorted_rows.push(format!("{prefix}:{}", record_id_canon(&id)));
            }
        }
        sorted_rows.sort();
        let ex_sql = format!(
            "{} EXPLAIN;",
            range_sql(&tree_targets[0]).trim_end_matches(';')
        );
        let ex_val: Value = run_checked(&db, &ex_sql, &mut ws_roundtrips, &mut error_count)
            .await?
            .take(0)?;
        let ex_text = ex_val.to_sql();
        let uses_index = !ex_text.contains("TableScan");
        if !uses_index {
            error_count += 1;
            anyhow::bail!("Q2 tree_idx range fell back to TableScan: {ex_text}");
        }
        let mut lats = Vec::with_capacity(args.query_iters);
        for i in 0..(args.warmup_iters + args.query_iters) {
            let sql = range_sql(&tree_targets[i % tree_targets.len()]);
            let t0 = Instant::now();
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let _: Vec<RecordId> = resp.take(0)?;
            if i >= args.warmup_iters {
                lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let mean_ms = lats.iter().sum::<f64>() / lats.len().max(1) as f64;
        lats.sort_by(f64::total_cmp);
        w4_queries.push(QueryReport {
            name: "Q2_tree_idx_subtree".into(),
            iters: args.query_iters,
            p50_ms: percentile_ms(&lats, 0.50),
            p95_ms: percentile_ms(&lats, 0.95),
            mean_ms,
            row_count: sorted_rows.len(),
            result_sha256: sha256_lines(&sorted_rows),
            explain_uses_index: uses_index,
            explain_snippet: ex_text.chars().take(240).collect(),
        });
    }

    // Q3: fn::room_code
    {
        let mut sorted_rows = Vec::new();
        for &u in &room_targets {
            let pe = pe_lit(RefU64(u));
            let sql = format!("RETURN fn::room_code({pe}) ?? [];");
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let codes: Vec<String> = resp.take(0)?;
            sorted_rows.push(format!("{}:{}", ref_raw(RefU64(u)), codes.join("|")));
        }
        sorted_rows.sort();
        let mut lats = Vec::with_capacity(args.query_iters);
        for i in 0..(args.warmup_iters + args.query_iters) {
            let pe = pe_lit(RefU64(room_targets[i % room_targets.len()]));
            let sql = format!("RETURN fn::room_code({pe}) ?? [];");
            let t0 = Instant::now();
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let _: Vec<String> = resp.take(0)?;
            if i >= args.warmup_iters {
                lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let mean_ms = lats.iter().sum::<f64>() / lats.len().max(1) as f64;
        lats.sort_by(f64::total_cmp);
        w4_queries.push(QueryReport {
            name: "Q3_room_code_lookup".into(),
            iters: args.query_iters,
            p50_ms: percentile_ms(&lats, 0.50),
            p95_ms: percentile_ms(&lats, 0.95),
            mean_ms,
            row_count: sorted_rows.len(),
            result_sha256: sha256_lines(&sorted_rows),
            explain_uses_index: true,
            explain_snippet: "stored_function:fn::room_code".into(),
        });
    }

    // Q4: inst_relate + geo_relate 点查
    {
        #[derive(Deserialize)]
        struct InstGeoRow {
            id: RecordId,
            #[serde(rename = "in")]
            in_pe: RecordId,
            out: RecordId,
            #[serde(default)]
            geos: Vec<RecordId>,
        }
        let query_sql = |u: u64| -> String {
            let pe = pe_lit(RefU64(u));
            format!(
                "SELECT id, in, out, (SELECT VALUE out FROM out->geo_relate WHERE visible) AS geos FROM inst_relate WHERE in = {pe};"
            )
        };
        let mut sorted_rows = Vec::new();
        for &u in &inst_targets {
            let sql = query_sql(u);
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let rows: Vec<InstGeoRow> = resp.take_serde(0)?;
            for row in rows {
                let mut gs = row.geos.iter().map(record_id_canon).collect::<Vec<_>>();
                gs.sort();
                sorted_rows.push(format!(
                    "{}|{}|{}|[{}]",
                    record_id_canon(&row.id),
                    record_id_canon(&row.in_pe),
                    record_id_canon(&row.out),
                    gs.join(",")
                ));
            }
        }
        sorted_rows.sort();
        let ex_sql = format!(
            "{} EXPLAIN FULL;",
            query_sql(inst_targets[0]).trim_end_matches(';')
        );
        let ex_val: Value = run_checked(&db, &ex_sql, &mut ws_roundtrips, &mut error_count)
            .await?
            .take(0)?;
        let ex_text = ex_val.to_sql();
        let uses_index = !ex_text.contains("TableScan") && ex_text.contains("idx_inst_relate_in");
        if !uses_index {
            error_count += 1;
            anyhow::bail!("Q4 inst_relate point read missed idx_inst_relate_in: {ex_text}");
        }
        let mut lats = Vec::with_capacity(args.query_iters);
        for i in 0..(args.warmup_iters + args.query_iters) {
            let sql = query_sql(inst_targets[i % inst_targets.len()]);
            let t0 = Instant::now();
            let mut resp = run_checked(&db, &sql, &mut ws_roundtrips, &mut error_count).await?;
            let _: Vec<InstGeoRow> = resp.take_serde(0)?;
            if i >= args.warmup_iters {
                lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let mean_ms = lats.iter().sum::<f64>() / lats.len().max(1) as f64;
        lats.sort_by(f64::total_cmp);
        w4_queries.push(QueryReport {
            name: "Q4_inst_geo_point_read".into(),
            iters: args.query_iters,
            p50_ms: percentile_ms(&lats, 0.50),
            p95_ms: percentile_ms(&lats, 0.95),
            mean_ms,
            row_count: sorted_rows.len(),
            result_sha256: sha256_lines(&sorted_rows),
            explain_uses_index: uses_index,
            explain_snippet: ex_text.chars().take(240).collect(),
        });
    }

    let report = BenchReport {
        engine_label: args.engine_label,
        storage_mode: args.storage_mode,
        endpoint: args.endpoint,
        dbnum: proj_dbnum,
        w1_schema_ms,
        w2_parse_ms,
        w2_ingest_ms,
        w2_pe_rows: pe_stmts.len(),
        w2_owner_rows: owner_stmts.len(),
        w2_tree_idx_rows: tree_stmts.len(),
        w3_project_ms,
        w3_room_ms,
        w3_inst_rows,
        w3_room_edges,
        w4_queries,
        ws_roundtrips,
        error_count,
    };

    if let Some(parent) = args.json_out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&args.json_out, serde_json::to_string_pretty(&report)?)?;
    println!(
        "[{}] W1={:.1}ms W2(parse={:.1}ms, ingest={:.1}ms, pe={}, owner={}, tree={}) W3(proj={:.1}ms, room={:.1}ms, inst={}, room_edges={}) roundtrips={} errors={}",
        report.engine_label,
        report.w1_schema_ms,
        report.w2_parse_ms,
        report.w2_ingest_ms,
        report.w2_pe_rows,
        report.w2_owner_rows,
        report.w2_tree_idx_rows,
        report.w3_project_ms,
        report.w3_room_ms,
        report.w3_inst_rows,
        report.w3_room_edges,
        report.ws_roundtrips,
        report.error_count,
    );
    Ok(())
}
