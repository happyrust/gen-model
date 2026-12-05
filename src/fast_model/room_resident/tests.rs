use super::*;
use crate::fast_model::room_model::match_room_name_hd;
use aios_core::RefU64;
use bevy_transform::components::Transform;
use glam::Vec3;
use parry3d::math::Point;

/// Real AMS /ALL source read, with no SurrealDB initialization. Keep this
/// isolated from the regular suite and give it a private meshes directory.
#[tokio::test]
#[ignore = "requires AMS source files and an isolated DB_OPTION_FILE"]
async fn ams_all_room_preload_without_database() -> anyhow::Result<()> {
    let option = aios_core::get_db_option();
    anyhow::ensure!(
        option.project_name == "AvevaMarineSample"
            && option.mdb_name.trim_start_matches('/') == "ALL",
        "this measurement requires AMS /ALL"
    );
    let started = Instant::now();
    let mut model = load_latest(
        RoomHierarchy::configured().context("room hierarchy")?,
        &option.get_room_key_word(),
        crate::fast_model::room_model::configured_match_room_fn(),
        Arc::<MeshCache>::default(),
    )
    .await?;
    let load_ms = started.elapsed().as_millis();
    warm_for_install(&mut model, &crate::options::meshes_dir_for(option)).await?;
    let stats = model.stats();
    // 装载计数、认定漏斗、现行规则（Spec 036）：与 `/health` 那三格是同一份渲染。
    let load = model
        .load_summary()
        .context("a file-backed model carries its load report")?;
    let report = serde_json::json!({
        "project": option.project_name, "mdb": option.mdb_name,
        "dbnums": model.expected_dbnums, "rooms": stats.rooms,
        "registered_panels": stats.registered_panels,
        "panels_ready": stats.panels_with_geometry,
        "missing_panels": stats.missing_panels,
        "preload_ms": load_ms, "total_ms": started.elapsed().as_millis(),
        "mesh_bytes": stats.mesh_bytes, "input_version": model.input_version(),
        "funnel": load.funnel_json(), "rule": load.rule_json(), "load": load.load_json()
    });
    println!("AMS_ROOM_PRELOAD {}", report);
    anyhow::ensure!(
        load.panels.registered == stats.registered_panels
            && load.panels.from_cache + load.panels.regenerated == stats.panels_with_geometry
            && load.funnel.compliant == stats.rooms,
        "load counts disagree with the model they describe: {load:?}"
    );
    if let Some(path) = std::env::var_os("AMS_ROOM_TIMING_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    }
    anyhow::ensure!(
        stats.rooms > 0 && stats.registered_panels > 0,
        "AMS rooms missing"
    );
    anyhow::ensure!(stats.missing_panels == 0, "AMS room panels incomplete");
    Ok(())
}

/// Spec 036 T310（SC-001「脏缓存 = 空缓存」、SC-002）。真实 AMS /ALL 文件、不连库。
///
/// **会删光并重写 `<meshes_dir>/room-input-cache`**，所以只在私有网格目录上跑：环境变量
/// `AMS_ROOM_PRIVATE_MESHES_DIR` 必须正好指着配置解析出来的那个网格目录，否则不动手。
///
/// 1. 空的缓存目录装一遍，留作对照；这一遍把盘上工件写全。
/// 2. 把工件改脏——走生产的写入口，校验和是对的、读得进来：一个库的分组工件少一间在册房间；一块面板的
///    几何整体挪了位置（块数不变、内容是错的）；另一块面板的几何行被抹光。再放一个不属于任何键的旧文件。
/// 3. 对照组：按「读缓存」装一遍，脏内容确实进了模型。没有这一步，第 4 步的「相同」什么也说明不了。
/// 4. 「全部重新生成」对着这份脏缓存装（盘上不清，进程内分组缓存里也留着第 3 步读进来的脏分组）：拓扑摘要、
///    几何摘要、房间数、面板数与第 1 步相同，两处读缓存计数都是 0，三份脏工件被本次的结果盖掉。
/// 5. 再改脏一遍，按重新初始化的顺序走「清盘上缓存 → 全部重新生成」：结果仍与第 1 步相同；缓存目录里没有
///    早于本次开始的文件，文件名集合与第 1 步写出来的一样；重新生成数 = 在册 − 无几何 − 失败。
#[tokio::test]
#[ignore = "real AMS /ALL files; wipes and rewrites <meshes>/room-input-cache: isolated DB_OPTION_FILE + AMS_ROOM_PRIVATE_MESHES_DIR required"]
async fn ams_regenerate_from_a_dirty_cache_equals_a_load_from_an_empty_one()
-> anyhow::Result<()> {
    use crate::fast_model::model_artifact;
    use crate::fast_model::model_memory_store::ProjectionCommit;
    use crate::fast_model::room_reinit::{ROOM_INPUT_CACHE_DIR, clear_room_input_cache};
    use crate::fast_model::room_topology::clear_group_cache;

    /// 一次装载里要比的东西。
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Shape {
        topology_digest: String,
        geometry_digest: String,
        input_version: String,
        rooms: usize,
        registered_panels: usize,
        panels_with_geometry: usize,
    }

    async fn load_with(
        policy: RoomLoadPolicy,
    ) -> anyhow::Result<(ResidentRoomModel, Shape, RoomLoadSummary)> {
        let option = aios_core::get_db_option();
        let started = Instant::now();
        let mut model = load_file_backed(
            ResidentForm::Latest,
            RoomHierarchy::configured().context("room hierarchy")?,
            &option.get_room_key_word(),
            crate::fast_model::room_model::configured_match_room_fn(),
            Arc::<MeshCache>::default(),
            policy,
        )
        .await?;
        warm_for_install(&mut model, &crate::options::meshes_dir()).await?;
        let stats = model.stats();
        let load = model
            .load_summary()
            .context("a file-backed model carries its load report")?;
        let shape = Shape {
            topology_digest: stats.digest,
            geometry_digest: stats.geometry_digest,
            input_version: model.input_version(),
            rooms: stats.rooms,
            registered_panels: stats.registered_panels,
            panels_with_geometry: stats.panels_with_geometry,
        };
        println!(
            "AMS_ROOM_DIRTY_CACHE_LOAD policy={} elapsed_ms={} rooms={} panels={} with_geometry={} load={}",
            policy.as_str(),
            started.elapsed().as_millis(),
            shape.rooms,
            shape.registered_panels,
            shape.panels_with_geometry,
            load.load_json()
        );
        Ok((model, shape, load))
    }

    async fn clear_cache() -> anyhow::Result<u64> {
        clear_room_input_cache()
            .await
            .map_err(|error| anyhow::anyhow!("清盘上的房间输入缓存失败: {error}"))
    }

    /// 缓存目录里的全部文件（相对路径）。
    fn cache_files(root: &Path) -> anyhow::Result<BTreeSet<String>> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) -> anyhow::Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_dir() {
                    walk(root, &path, out)?;
                } else {
                    out.insert(path.strip_prefix(root)?.to_string_lossy().into_owned());
                }
            }
            Ok(())
        }
        let mut out = BTreeSet::new();
        if root.is_dir() {
            walk(root, root, &mut out)?;
        }
        Ok(out)
    }

    /// 每份工件的键：信封的 `input` 一格。不是工件的文件（没有这一格）不在里面。
    fn artifact_keys(cache: &Path) -> anyhow::Result<Vec<String>> {
        let mut keys = Vec::new();
        for name in cache_files(cache)? {
            let bytes = std::fs::read(cache.join(&name))?;
            let Ok(envelope) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            if let Some(key) = envelope["input"].as_str() {
                keys.push(key.to_string());
            }
        }
        keys.sort();
        Ok(keys)
    }

    /// 改脏了什么，以及改之前各是什么样（用来验「被本次的结果盖掉了」）。
    struct Dirt {
        group_key: String,
        dropped_room: RoomGroup,
        clean_groups: Vec<RoomGroup>,
        moved_panel: RefnoEnum,
        emptied_panel: RefnoEnum,
        clean_commits: BTreeMap<String, ProjectionCommit>,
        stale_file: PathBuf,
    }

    /// 把一块面板名下的工件（版本键与内容签名键各一份）改掉，改之前的样子记进 `clean_commits`。
    fn tamper(
        cache: &Path,
        keys: &[String],
        panel: RefnoEnum,
        clean_commits: &mut BTreeMap<String, ProjectionCommit>,
        edit: &dyn Fn(&mut ProjectionCommit),
    ) -> anyhow::Result<()> {
        let root = crate::fast_model::e3d_model_service::parse_refno(&panel.to_string())?;
        let prefix = format!("root:{root}:");
        let mut touched = 0;
        for key in keys.iter().filter(|key| key.starts_with(&prefix)) {
            let mut commit: ProjectionCommit = model_artifact::load_value(cache, key)
                .with_context(|| format!("panel artifact {key} reads back"))?;
            anyhow::ensure!(
                !commit.upserts.is_empty(),
                "panel {panel} has geometry in the model but none in its artifact"
            );
            clean_commits.insert(key.clone(), commit.clone());
            edit(&mut commit);
            model_artifact::store_value(cache, key, &commit)?;
            touched += 1;
        }
        anyhow::ensure!(touched > 0, "panel {panel} has no artifact");
        Ok(())
    }

    fn make_dirty(cache: &Path, clean: &ResidentRoomModel) -> anyhow::Result<Dirt> {
        let keys = artifact_keys(cache)?;
        let registered: BTreeSet<RefnoEnum> =
            clean.map.rooms.iter().map(|room| room.room).collect();

        let mut dropped = None;
        for key in keys.iter().filter(|key| key.starts_with("room-groups-v2:")) {
            let clean_groups: Vec<RoomGroup> = model_artifact::load_value(cache, key)
                .with_context(|| format!("group artifact {key} reads back"))?;
            let Some(at) = clean_groups
                .iter()
                .position(|group| registered.contains(&group.room))
            else {
                continue;
            };
            let mut dirty = clean_groups.clone();
            let room = dirty.remove(at);
            model_artifact::store_value(cache, key, &dirty)?;
            dropped = Some((key.clone(), room, clean_groups));
            break;
        }
        let (group_key, dropped_room, clean_groups) =
            dropped.context("no group artifact holds a registered room")?;

        let mut victims = clean
            .panels
            .keys()
            .copied()
            .filter(|panel| !dropped_room.panels.contains(panel));
        let moved_panel = victims.next().context("a panel with geometry to move")?;
        let emptied_panel = victims
            .next()
            .context("another panel with geometry to empty")?;

        let mut clean_commits = BTreeMap::new();
        tamper(
            cache,
            &keys,
            moved_panel,
            &mut clean_commits,
            &|commit: &mut ProjectionCommit| {
                for row in &mut commit.upserts {
                    row.world_transform.w_axis.x += 1000.0;
                    row.world_bounds[0][0] += 1000.0;
                    row.world_bounds[1][0] += 1000.0;
                }
            },
        )?;
        tamper(
            cache,
            &keys,
            emptied_panel,
            &mut clean_commits,
            &|commit: &mut ProjectionCommit| commit.upserts.clear(),
        )?;

        let stale_file = cache.join("stale-from-an-earlier-run.json");
        std::fs::write(&stale_file, b"{\"left\":\"behind\"}")?;
        Ok(Dirt {
            group_key,
            dropped_room,
            clean_groups,
            moved_panel,
            emptied_panel,
            clean_commits,
            stale_file,
        })
    }

    /// 三份脏工件都被本次的结果盖掉了：内容与改脏之前相同。
    fn assert_healed(cache: &Path, dirt: &Dirt) -> anyhow::Result<()> {
        let by_room = |groups: &[RoomGroup]| {
            let mut sorted = groups.to_vec();
            sorted.sort_by_key(|group| group.room);
            sorted
        };
        let groups: Vec<RoomGroup> = model_artifact::load_value(cache, &dirt.group_key)
            .context("the group artifact reads back")?;
        anyhow::ensure!(
            by_room(&groups) == by_room(&dirt.clean_groups),
            "分组工件没有被本次的结果盖掉：现在 {} 组，改脏之前 {} 组",
            groups.len(),
            dirt.clean_groups.len()
        );
        let by_record = |commit: &ProjectionCommit| {
            let mut rows = commit.upserts.clone();
            rows.sort_by(|left, right| left.record_id.cmp(&right.record_id));
            rows
        };
        for (key, clean) in &dirt.clean_commits {
            let commit: ProjectionCommit = model_artifact::load_value(cache, key)
                .with_context(|| format!("panel artifact {key} reads back"))?;
            anyhow::ensure!(
                by_record(&commit) == by_record(clean),
                "面板工件没有被本次的结果盖掉：{key}"
            );
        }
        Ok(())
    }

    let option = aios_core::get_db_option();
    anyhow::ensure!(
        option.project_name == "AvevaMarineSample"
            && option.mdb_name.trim_start_matches('/') == "ALL",
        "this measurement requires AMS /ALL"
    );
    let meshes_dir = crate::options::meshes_dir();
    let confirmed = std::env::var_os("AMS_ROOM_PRIVATE_MESHES_DIR").context(
        "AMS_ROOM_PRIVATE_MESHES_DIR 未设置：这条用例会删光并重写 room-input-cache，只许在私有网格目录上跑",
    )?;
    anyhow::ensure!(
        std::fs::canonicalize(&confirmed)? == std::fs::canonicalize(&meshes_dir)?,
        "AMS_ROOM_PRIVATE_MESHES_DIR（{}）不是配置解析出来的网格目录（{}）",
        Path::new(&confirmed).display(),
        meshes_dir.display()
    );
    let cache = meshes_dir.join(ROOM_INPUT_CACHE_DIR);

    // 1. 空的缓存目录装一遍。
    clear_cache().await?;
    clear_group_cache();
    let (clean_model, clean, clean_load) = load_with(RoomLoadPolicy::Reuse).await?;
    anyhow::ensure!(
        clean.rooms > 0 && clean.registered_panels > 0,
        "AMS rooms missing"
    );
    anyhow::ensure!(
        clean_load.groups.from_cache == 0 && clean_load.panels.from_cache == 0,
        "空缓存那一遍不该读到任何缓存: {clean_load:?}"
    );
    let design_files = clean_load.groups.rescanned;
    let clean_files = cache_files(&cache)?;

    // 2. 改脏。
    let dirt = make_dirty(&cache, &clean_model)?;
    println!(
        "AMS_ROOM_DIRTY_CACHE_DIRT dropped_room={} moved_panel={} emptied_panel={} artifacts={}",
        dirt.dropped_room.name,
        dirt.moved_panel,
        dirt.emptied_panel,
        clean_files.len()
    );

    // 3. 对照组：读缓存，脏内容进了模型。
    clear_group_cache();
    let (control_model, control, control_load) = load_with(RoomLoadPolicy::Reuse).await?;
    anyhow::ensure!(
        control_load.groups.from_cache == design_files
            && control_load.groups.rescanned == 0
            && control_load.panels.regenerated == 0,
        "对照组应当全部读缓存: {control_load:?}"
    );
    let dropped = dirt.dropped_room.room;
    let control_rooms = &control_model.map.rooms;
    anyhow::ensure!(
        control.rooms + 1 == clean.rooms
            && !control_rooms.iter().any(|room| room.room == dropped)
            && control.topology_digest != clean.topology_digest,
        "少一间房的分组工件没有被读进来，这条用例证明不了什么:\n  clean={clean:?}\n  control={control:?}"
    );
    let moved_clean = &clean_model.panels[&dirt.moved_panel].insts;
    let moved_control = control_model
        .panels
        .get(&dirt.moved_panel)
        .map(|panel| &panel.insts)
        .context("the moved panel still has geometry in the control load")?;
    anyhow::ensure!(
        moved_control.len() == moved_clean.len() && moved_control != moved_clean,
        "挪了位置的面板几何没有被读进来，这条用例证明不了什么: {}",
        dirt.moved_panel
    );
    anyhow::ensure!(
        !control_model.panels.contains_key(&dirt.emptied_panel)
            && control_model.missing_panels.contains(&dirt.emptied_panel),
        "抹光几何行的面板工件没有被读进来，这条用例证明不了什么: {}",
        dirt.emptied_panel
    );
    anyhow::ensure!(
        control.geometry_digest != clean.geometry_digest,
        "脏的面板工件没有改变几何摘要"
    );

    // 4. 全部重新生成，盘上不清；进程内分组缓存里是第 3 步读进来的脏分组。
    let (_, regenerated, regenerated_load) = load_with(RoomLoadPolicy::Regenerate).await?;
    anyhow::ensure!(
        regenerated == clean,
        "脏缓存上的全部重新生成与空缓存装出来的不一样:\n  clean={clean:?}\n  regenerated={regenerated:?}"
    );
    anyhow::ensure!(
        regenerated_load.policy == RoomLoadPolicy::Regenerate
            && regenerated_load.groups == clean_load.groups
            && regenerated_load.funnel == clean_load.funnel
            && regenerated_load.panels == clean_load.panels,
        "全部重新生成的装载计数应与空缓存那一遍逐格相同（两处读缓存都是 0）:\n  clean={clean_load:?}\n  regenerated={regenerated_load:?}"
    );
    assert_healed(&cache, &dirt)?;
    anyhow::ensure!(
        dirt.stale_file.is_file(),
        "装载不删缓存目录里的文件——那是清盘上缓存那一步的事"
    );

    // 5. 再改脏，按重新初始化的顺序：清盘上缓存 → 全部重新生成。
    let dirt = make_dirty(&cache, &clean_model)?;
    let before_clear = cache_files(&cache)?.len() as u64;
    // 文件时间戳比 `SystemTime::now()` 粗（一个时钟节拍）：前后各让开 50 毫秒，先后才分得清。
    tokio::time::sleep(Duration::from_millis(50)).await;
    let run_started = std::time::SystemTime::now();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let cleared = clear_cache().await?;
    anyhow::ensure!(
        cleared == before_clear && cache.is_dir() && cache_files(&cache)?.is_empty(),
        "清盘上缓存应当删光 {before_clear} 个文件并留着目录，实际删了 {cleared} 个"
    );
    let (_, reinit, reinit_load) = load_with(RoomLoadPolicy::Regenerate).await?;
    anyhow::ensure!(
        reinit == clean,
        "清盘上缓存再全部重新生成，与空缓存装出来的不一样:\n  clean={clean:?}\n  reinit={reinit:?}"
    );
    anyhow::ensure!(
        reinit_load.groups.from_cache == 0
            && reinit_load.panels.from_cache == 0
            && reinit_load.panels.regenerated
                == reinit_load.panels.registered
                    - reinit_load.panels.without_geometry
                    - reinit_load.panels.failed
            && reinit_load.panels == clean_load.panels,
        "读缓存计数应为 0，重新生成数 = 在册 − 无几何 − 失败: {reinit_load:?}"
    );
    let after = cache_files(&cache)?;
    anyhow::ensure!(
        after == clean_files,
        "做完后的缓存目录与空缓存装出来的不是同一批文件：多出 {:?}，少了 {:?}",
        after.difference(&clean_files).take(5).collect::<Vec<_>>(),
        clean_files.difference(&after).take(5).collect::<Vec<_>>()
    );
    for name in &after {
        let modified = std::fs::metadata(cache.join(name))?.modified()?;
        anyhow::ensure!(
            modified >= run_started,
            "缓存目录里有早于本次开始的文件: {name}"
        );
    }
    assert_healed(&cache, &dirt)?;

    println!(
        "AMS_ROOM_DIRTY_CACHE_RESULT {}",
        serde_json::json!({
            "rooms": clean.rooms,
            "registered_panels": clean.registered_panels,
            "panels_with_geometry": clean.panels_with_geometry,
            "topology_digest": clean.topology_digest,
            "geometry_digest": clean.geometry_digest,
            "design_files": design_files,
            "cache_files": clean_files.len(),
            "empty_cache": clean_load.load_json(),
            "control_reads_dirt": {
                "rooms": control.rooms,
                "panels_with_geometry": control.panels_with_geometry,
                "load": control_load.load_json(),
            },
            "regenerate_over_dirt": regenerated_load.load_json(),
            "clear_then_regenerate": reinit_load.load_json(),
            "cleared_files": cleared,
        })
    );
    Ok(())
}

#[tokio::test]
#[ignore = "measures all AMS DESI model generation and rooms from real files"]
async fn ams_all_desi_models_and_rooms_without_database() -> anyhow::Result<()> {
    measure_ams_memory_rooms(None, false).await
}

#[tokio::test]
#[ignore = "real AMS cached model output: vertex optimization edge parity"]
async fn ams_cached_room_vertex_optimization_parity() -> anyhow::Result<()> {
    measure_ams_memory_rooms(Some(1112), true).await
}

#[tokio::test]
#[ignore = "real AMS 8000 model and room calculation parity; isolated DB_OPTION_FILE required"]
async fn ams_8000_models_and_rooms_without_database() -> anyhow::Result<()> {
    measure_ams_memory_rooms(Some(8000), true).await
}

/// ADR-073 D12 / 源码钉 16 (c) 的真文件版：装一份键对不上此刻文件版本的「陈旧」模型，第一次任务
/// 开工前对齐必须从真 AMS /ALL 文件整份重建并装上（`Rebuilt`，代号换成真值、生命周期 `Ready`、
/// `last_swap.note = task-start refresh`）；紧接着第二次对齐 composite 已相同 → `Unchanged`、零重建。
/// 只读文件、不连库。跑法：`cargo test --lib -- --ignored --exact <本用例> --nocapture`。
#[tokio::test]
#[ignore = "real AMS /ALL files: task-start refresh rebuilds the resident from a stale key, then reuses it"]
async fn ams_task_start_refresh_rebuilds_from_a_stale_key_and_then_reuses_the_generation()
-> anyhow::Result<()> {
    let option = aios_core::get_db_option();
    anyhow::ensure!(
        option.project_name == "AvevaMarineSample"
            && option.mdb_name.trim_start_matches('/') == "ALL",
        "requires AMS /ALL"
    );
    let _on = crate::options::RoomMembershipOverride::set(true);
    let restore = lifecycle();
    let stale = model_of(groups(), vec![], Arc::default());
    let stale_key = stale.manifest.key.clone();
    {
        let _serial = crate::fast_model::spatial_state::lock_spatial_serial().await;
        resident_rooms()
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .install(stale);
    }
    set_lifecycle(ResidentLifecycle::Ready {
        generation: "stale".into(),
        completed_at: String::new(),
    });

    let started = Instant::now();
    let first = refresh_before_task().await;
    let first_ms = started.elapsed().as_millis();
    let RoomReferenceRefresh::Rebuilt {
        previous_key,
        key,
        generation_changed,
        ..
    } = &first
    else {
        set_lifecycle(restore);
        anyhow::bail!("键对不上就该重建，却回了 {first:?}");
    };
    anyhow::ensure!(
        previous_key.as_deref() == Some(stale_key.as_str()),
        "{first:?}"
    );
    anyhow::ensure!(key != &stale_key && *generation_changed, "{first:?}");
    let current = current_for_calculation()?;
    let stats = current.stats();
    anyhow::ensure!(
        stats.rooms > 0 && stats.registered_panels > 0 && stats.missing_panels == 0,
        "重建后的模型该是真 AMS：{stats:?}"
    );
    anyhow::ensure!(
        matches!(lifecycle(), ResidentLifecycle::Ready { .. }),
        "{:?}",
        lifecycle()
    );
    let swap = last_generation_swap().context("重建要记一次换代观测")?;
    anyhow::ensure!(
        swap.note.as_deref() == Some("task-start refresh (ADR-073 D12)"),
        "{swap:?}"
    );

    let again = Instant::now();
    let second = refresh_before_task().await;
    let second_ms = again.elapsed().as_millis();
    anyhow::ensure!(
        matches!(&second, RoomReferenceRefresh::Unchanged { key: same } if same == key),
        "composite 相同就该复用，却回了 {second:?}"
    );
    println!(
        "AMS_ROOM_REFRESH {}",
        serde_json::json!({
            "rebuilt_ms": first_ms, "probe_only_ms": second_ms,
            "rooms": stats.rooms, "registered_panels": stats.registered_panels,
            "missing_panels": stats.missing_panels, "generation": current.input_version(),
            "diff": swap.diff,
        })
    );
    set_lifecycle(restore);
    Ok(())
}

/// ADR-073 D8 / 源码钉 14 (b) 的真文件版：MDB 声明了、搜索根里却没有文件的那个 DESI（环境变量
/// `AMS_ROOM_EXPECT_MISSING_DESI`，例如把 SCB 目录从搜索根里拿掉后的 6003）→ 探针把它点进
/// `missing_design`、冻结源里没有它；常驻模型**照样建起来**（`load_latest` 不再 Err）、缺口进
/// `problems`、生命周期 `Degraded`、计算器照冻、`ensure_ready` 放行。跑法：`DB_OPTION_FILE` 指向一份
/// `project_path` 缺那个项目目录的配置，`AMS_ROOM_EXPECT_MISSING_DESI=6003`。
#[tokio::test]
#[ignore = "real AMS files with one DESI project removed from the search root; needs DB_OPTION_FILE + AMS_ROOM_EXPECT_MISSING_DESI"]
async fn ams_missing_desi_degrades_the_room_reference_instead_of_blocking_it()
-> anyhow::Result<()> {
    use crate::fast_model::room_model::MemoryRoomCalculator;
    let option = aios_core::get_db_option();
    anyhow::ensure!(
        option.project_name == "AvevaMarineSample"
            && option.mdb_name.trim_start_matches('/') == "ALL",
        "requires AMS /ALL"
    );
    let expected: u32 = std::env::var("AMS_ROOM_EXPECT_MISSING_DESI")
        .context("AMS_ROOM_EXPECT_MISSING_DESI=<dbnum>")?
        .trim()
        .parse()?;
    let frozen = crate::fast_model::room_topology::latest_frozen_sources().await?;
    anyhow::ensure!(
        frozen
            .missing_design
            .iter()
            .any(|(dbnum, _)| *dbnum == expected),
        "探针要把缺文件的 DESI 点进 missing_design: {:?}",
        frozen.missing_design
    );
    anyhow::ensure!(
        !frozen
            .sources
            .iter()
            .any(|source| source.dbnum() as u32 == expected),
        "缺文件的 DESI 不在冻结源里"
    );
    let started = Instant::now();
    let mut model = load_latest(
        RoomHierarchy::configured().context("room hierarchy")?,
        &option.get_room_key_word(),
        crate::fast_model::room_model::configured_match_room_fn(),
        Arc::<MeshCache>::default(),
    )
    .await
    .context("缺一个 DESI 文件时常驻模型必须照样建起来（D8）")?;
    warm_for_install(&mut model, &crate::options::meshes_dir_for(option)).await?;
    anyhow::ensure!(
        model
            .missing_dbnums
            .iter()
            .any(|(dbnum, _)| *dbnum == expected),
        "{:?}",
        model.missing_dbnums
    );
    let problems = model.problems.join("\n");
    anyhow::ensure!(
        problems.contains("reason=missing-desi-file")
            && problems.contains(&expected.to_string()),
        "{problems}"
    );
    let stats = model.stats();
    anyhow::ensure!(stats.rooms > 0 && stats.registered_panels > 0, "{stats:?}");
    let state = lifecycle_for(&model);
    anyhow::ensure!(
        matches!(state, ResidentLifecycle::Degraded { .. }),
        "{state:?}"
    );
    let generation = model.input_version();
    let calculator =
        MemoryRoomCalculator::new(Arc::new(model), crate::options::meshes_dir_for(option))
            .context("Degraded 的模型照样冻得出计算器（D10）")?;
    anyhow::ensure!(calculator.resident_generation() == generation);
    let restore = lifecycle();
    set_lifecycle(state);
    let admitted = ensure_ready();
    set_lifecycle(restore);
    admitted.context("Degraded 放行（D10）")?;
    println!(
        "AMS_ROOM_MISSING_DESI {}",
        serde_json::json!({
            "missing_design": frozen.missing_design, "sources": frozen.sources.len(),
            "rooms": stats.rooms, "registered_panels": stats.registered_panels,
            "missing_panels": stats.missing_panels, "problems": stats.problems,
            "build_ms": started.elapsed().as_millis(),
        })
    );
    Ok(())
}

#[tokio::test]
#[ignore = "real AMS 7022 model and room initialization after route repair"]
async fn ams_7022_models_and_rooms_without_database() -> anyhow::Result<()> {
    measure_ams_memory_rooms(Some(7022), false).await
}

#[tokio::test]
#[ignore = "real AMS 7330 zero-length section model and room completion"]
async fn ams_7330_models_and_rooms_without_database() -> anyhow::Result<()> {
    measure_ams_memory_rooms(Some(7330), false).await
}

#[tokio::test]
#[ignore = "real AMS 7048 explicit-angle model and room completion"]
async fn ams_7048_models_and_rooms_without_database() -> anyhow::Result<()> {
    measure_ams_memory_rooms(Some(7048), false).await
}

async fn measure_ams_memory_rooms(
    only_dbnum: Option<u32>,
    check_parity: bool,
) -> anyhow::Result<()> {
    use crate::data_interface::frozen_source::FrozenSource;
    use crate::fast_model::e3d_model_service::{E3dModelService, parse_refno};
    use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
    use crate::fast_model::{model_artifact, room_model::MemoryRoomCalculator};
    let option = aios_core::get_db_option();
    anyhow::ensure!(
        option.project_name == "AvevaMarineSample"
            && option.mdb_name.trim_start_matches('/') == "ALL",
        "requires AMS /ALL"
    );
    let output =
        std::env::var_os("AMS_ROOM_TIMING_REPORT").context("timing output path required")?;
    let started = Instant::now();
    let mut model = load_latest(
        RoomHierarchy::configured().context("room hierarchy")?,
        &option.get_room_key_word(),
        crate::fast_model::room_model::configured_match_room_fn(),
        Arc::<MeshCache>::default(),
    )
    .await?;
    warm_for_install(&mut model, &crate::options::meshes_dir_for(option)).await?;
    anyhow::ensure!(
        model.missing_panels.is_empty(),
        "room definitions incomplete"
    );
    let room_preload_ms = started.elapsed().as_millis();
    let room_version = model.input_version();
    let sources = model.source_tokens.clone();
    let expected_files = sources.len();
    let calculator =
        MemoryRoomCalculator::new(Arc::new(model), crate::options::meshes_dir_for(option))?;
    let memory = ModelMemoryStore::default();
    let cache_dir = crate::options::meshes_dir_for(option).join("model-input-cache");
    let dependencies = crate::fast_model::e3d_model_service::current_mdb_sources()?
        .0
        .into_iter()
        .map(|pin| FrozenSource::capture(pin.file)?.commit_token_json())
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut timings = Vec::new();
    let mut failed_dbnums = Vec::new();
    for token in sources {
        let source = FrozenSource::from_commit_token_json(&token)?.reopen_verified()?;
        let dbnum = source.dbnum() as u32;
        if only_dbnum.is_some_and(|only| only != dbnum) {
            continue;
        }
        let session = source.target_sesno();
        let file_started = Instant::now();
        println!("[ams-phase] phase=dbnum_initialize_started dbnum={dbnum} sesno={session}");
        let roots =
            crate::data_interface::window_root_plan::enumerate_target_roots(dbnum, session)
                .await?;
        let enumerate_ms = file_started.elapsed().as_millis();
        let service =
            E3dModelService::from_initialization_sources(&source, &dependencies).await?;
        let input = service.initialization_target_hash(dbnum, session)?;
        let generation_started = Instant::now();
        let mut missing = Vec::new();
        let mut cached = 0;
        for root in &roots {
            let root = parse_refno(&root.root.to_string())?;
            if let Some(commit) = model_artifact::load(
                &cache_dir,
                &crate::options::meshes_dir_for(option),
                &input,
                root,
            ) {
                memory.commit(ProjectionScope::Current, vec![commit]);
                cached += 1;
            } else {
                missing.push(root.to_string());
            }
        }
        let generated = missing.len();
        let mut failures = Vec::new();
        if !missing.is_empty() {
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let produce = service.generate_frozen_roots(dbnum, &missing, tx);
            let consume = async {
                let mut received = BTreeSet::new();
                while let Some(result) = rx.recv().await {
                    anyhow::ensure!(
                        received.insert(result.root.to_string()),
                        "duplicate model output"
                    );
                    match result.outcome {
                        Ok(commit) => {
                            model_artifact::store(&cache_dir, &input, result.root, &commit)?;
                            memory.commit(ProjectionScope::Current, vec![commit]);
                        }
                        Err(error) => failures.push(format!("{}: {error}", result.root)),
                    }
                }
                anyhow::ensure!(
                    received == missing.iter().cloned().collect::<BTreeSet<_>>(),
                    "missing model output"
                );
                anyhow::Ok(())
            };
            futures::future::try_join(produce, consume).await?;
        }
        let generation_ms = generation_started.elapsed().as_millis();
        crate::fast_model::e3d_model_service::forget_generation_input(dbnum);
        let (epoch, records) = memory.snapshot_dbnum(dbnum);
        let room_started = Instant::now();
        let mut edge_count = None;
        let mut reference_room_ms = None;
        let mut optimized_room_ms = None;
        if failures.is_empty() {
            // 房间输入版本结构随第三枚水位退了（ADR-073 D2）：算的是哪一版模型、按哪一版
            // 面板定义，直接两格传给计算器。
            match calculator.calculate(dbnum, session as i32, &room_version, &records) {
                Ok(edges) => {
                    optimized_room_ms = Some(room_started.elapsed().as_millis());
                    edge_count = Some(edges.len());
                    if check_parity {
                        let reference_started = Instant::now();
                        let reference = calculator.calculate_with_component_bvh(
                            dbnum,
                            session as i32,
                            &room_version,
                            &records,
                        )?;
                        reference_room_ms = Some(reference_started.elapsed().as_millis());
                        let key = |edge: &crate::fast_model::room_model::ElementRoomEdge| {
                            (
                                edge.panel,
                                edge.room_num.clone(),
                                edge.member.refno,
                                edge.member.inside_count,
                                edge.member.center_dist.to_bits(),
                            )
                        };
                        anyhow::ensure!(
                            edges.iter().map(key).eq(reference.iter().map(key)),
                            "optimized room calculation differs from component-BVH reference"
                        );
                    }
                }
                Err(error) => failures.push(format!("room calculation: {error:#}")),
            }
        }
        anyhow::ensure!(
            memory.commit_epoch(dbnum) == epoch,
            "model changed during room calculation"
        );
        source.reopen_verified()?;
        if !failures.is_empty() {
            failed_dbnums.push(dbnum);
        }
        let timing = serde_json::json!({"dbnum": dbnum, "sesno": session,
            "roots": roots.len(), "generated": generated, "cached": cached,
            "records": records.len(), "enumerate_ms": enumerate_ms,
            "model_ms": generation_ms, "room_ms": room_started.elapsed().as_millis(),
            "optimized_room_ms": optimized_room_ms, "reference_room_ms": reference_room_ms,
            "room_edges": edge_count, "total_ms": file_started.elapsed().as_millis(), "failures": failures});
        println!("AMS_DBNUM_TIMING {timing}");
        timings.push(timing);
        std::fs::write(
            &output,
            serde_json::to_vec_pretty(&serde_json::json!({
                "room_preload_ms": room_preload_ms, "expected_files": expected_files,
                "completed_files": timings.len(), "dbnums": timings,
                "failed_dbnums": failed_dbnums, "total_ms": started.elapsed().as_millis(),
                "scope": "e3d-model generation and memory room calculation; excludes data ingest and publication"
            }))?,
        )?;
    }
    anyhow::ensure!(
        failed_dbnums.is_empty(),
        "unfinished dbnums: {failed_dbnums:?}"
    );
    Ok(())
}

fn r(id: u32) -> RefnoEnum {
    RefnoEnum::from(RefU64::from_two_nums(24384, id))
}

fn group(room: u32, name: &str, panels: &[u32]) -> RoomGroup {
    RoomGroup {
        room: r(room),
        name: name.into(),
        panels: panels.iter().map(|id| r(*id)).collect(),
    }
}

fn keywords() -> Vec<String> {
    vec!["-RM".to_string()]
}

fn aabb(min: f32, max: f32) -> Aabb {
    Aabb::new(Point::new(min, min, min), Point::new(max, max, max))
}

fn inst(panel: u32, geo_hash: &str, translation: f32, bounds: (f32, f32)) -> GeomInstQuery {
    GeomInstQuery {
        refno: r(panel),
        old_refno: None,
        owner: r(1),
        world_aabb: aabb(bounds.0, bounds.1),
        world_trans: Transform::from_translation(Vec3::splat(translation)),
        insts: vec![aios_core::ModelHashInst {
            geo_hash: geo_hash.into(),
            ..Default::default()
        }],
        has_neg: false,
        generic: "PANE".into(),
        pts: None,
        date: None,
    }
}

fn manifest(form: ResidentForm, key: &str) -> ResidentManifest {
    ResidentManifest {
        form,
        key: key.into(),
    }
}

/// 两间合规房 R301(7, 8) / R302(9)，一间不合规 LOBBY(22)，一间没关键字 F001(16)。
fn groups() -> Vec<RoomGroup> {
    vec![
        group(5, "/1RX-RM03-R301", &[7, 8]),
        group(6, "/1RX-RM03-R302", &[9]),
        group(21, "/2RX-RM01-LOBBY", &[22]),
        group(15, "/1RX-STRU-F001", &[16]),
    ]
}

fn model_of(
    groups: Vec<RoomGroup>,
    insts: Vec<GeomInstQuery>,
    meshes: Arc<MeshCache>,
) -> ResidentRoomModel {
    let map = registered_map(&groups, &keywords(), match_room_name_hd);
    ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "m1"),
        groups,
        map,
        insts,
        meshes,
    )
}

#[test]
fn assemble_keeps_only_registered_panels_and_lists_the_ones_without_geometry() {
    let model = model_of(
        groups(),
        vec![
            inst(7, "mesh-a", 0.0, (0.0, 1.0)),
            // 同一块面板第二条行：包围盒取并、实例取并。
            inst(7, "mesh-b", 1.0, (0.5, 2.0)),
            // 不合规房间的面板：拿到几何也不进模型，但在排除集里。
            inst(22, "mesh-c", 0.0, (0.0, 1.0)),
            // 包围盒不可用：视同没几何。
            inst(9, "mesh-d", 0.0, (f32::NAN, 1.0)),
        ],
        Arc::default(),
    );
    assert_eq!(model.map.rooms.len(), 2, "LOBBY 不满足命名校验");
    assert_eq!(registered_panels(&model.map), vec![r(7), r(8), r(9)]);
    assert_eq!(
        model.map.all_panels,
        [r(7), r(8), r(9), r(22)]
            .into_iter()
            .collect::<std::collections::HashSet<_>>(),
        "命名不合规房间的面板也进排除集；没命中关键字的不算房间（与 room_topology 同口径）"
    );
    let seven = model.panel(r(7)).expect("7 有几何");
    assert_eq!(seven.room, r(5));
    assert_eq!(seven.room_num, "R301");
    assert_eq!(seven.insts.len(), 2);
    assert_eq!(seven.world_aabb, aabb(0.0, 2.0));
    assert_eq!(
        seven.insts[1].matrix,
        Mat4::from_translation(Vec3::splat(1.0)),
        "世界矩阵 = world_trans * transform 已乘好"
    );
    assert!(model.panel(r(22)).is_none());
    assert_eq!(
        model.missing_panels,
        vec![r(8), r(9)],
        "没行的 8 与包围盒坏的 9"
    );
    // D-A (a)：`missing` 里再分一刀——9 有行却不可用（挡参照、入队），8 从未生成（不挡）。
    assert_eq!(
        model.unusable_panels,
        BTreeSet::from([r(9)]),
        "只有包围盒坏的 9 算不可用；一条行都没有的 8 不算"
    );
    assert_eq!(model.stats().unusable_panels, 1);
    assert_eq!(model.digest, topology_digest(&groups()));
    let stats = model.stats();
    assert_eq!(
        (
            stats.rooms,
            stats.registered_panels,
            stats.panels_with_geometry,
            stats.missing_panels
        ),
        (2, 3, 1, 2)
    );
    assert_eq!(
        stats.missing_panels_by_dbnum,
        BTreeMap::from([(24384, 2)]),
        "无几何按库分组，/health 拿它点名来自未监听的库（Q20 (a)）"
    );
}

#[test]
fn topology_digest_ignores_order_and_tracks_names_and_panel_sets() {
    let base = groups();
    let mut shuffled = base.clone();
    shuffled.reverse();
    shuffled[3].panels.reverse();
    assert_eq!(topology_digest(&base), topology_digest(&shuffled));

    let mut renamed = base.clone();
    renamed[0].name = "/1RX-RM03-R309".into();
    assert_ne!(topology_digest(&base), topology_digest(&renamed));

    let mut moved = base.clone();
    moved[0].panels.pop();
    moved[1].panels.push(r(8));
    assert_ne!(topology_digest(&base), topology_digest(&moved));

    let mut extra = base.clone();
    extra.push(group(99, "/X", &[]));
    assert_ne!(
        topology_digest(&base),
        topology_digest(&extra),
        "没关键字的房也算拓扑"
    );
}

fn map_of(groups: &[RoomGroup]) -> RoomPanelMap {
    registered_map(groups, &keywords(), match_room_name_hd)
}

#[test]
fn diff_is_empty_for_identical_registered_views() {
    let old = map_of(&groups());
    let mut reordered = groups();
    reordered.reverse();
    let diff = TopologyDiff::between(&old, &map_of(&reordered));
    assert!(diff.is_empty(), "{diff:?}");
}

#[test]
fn a_panel_moved_between_rooms_is_recalculated_and_nothing_is_removed() {
    let old = map_of(&groups());
    let new = map_of(&[
        group(5, "/1RX-RM03-R301", &[7]),
        group(6, "/1RX-RM03-R302", &[9, 8]),
    ]);
    let diff = TopologyDiff::between(&old, &new);
    assert_eq!(diff.recalc_panels, BTreeSet::from([r(8)]));
    assert!(diff.removed_panels.is_empty());
    assert!(diff.renumbered_rooms.is_empty());
    assert_eq!(diff.touched_panels(), BTreeSet::from([r(8)]));
}

#[test]
fn a_room_leaving_the_keyword_or_naming_rule_removes_every_panel_beneath() {
    let old = map_of(&groups());
    // R301 改出关键字；R302 改成命名不合规。
    let new = map_of(&[
        group(5, "/1RX-STRU-R301", &[7, 8]),
        group(6, "/1RX-RM03-HALL", &[9]),
    ]);
    let diff = TopologyDiff::between(&old, &new);
    assert_eq!(diff.removed_panels, BTreeSet::from([r(7), r(8), r(9)]));
    assert!(diff.recalc_panels.is_empty());
    assert!(diff.renumbered_rooms.is_empty());
}

#[test]
fn a_renumbered_room_with_the_same_panels_only_changes_the_column() {
    let old = map_of(&groups());
    let new = map_of(&[
        group(5, "/1RX-RM03-R309", &[7, 8]),
        group(6, "/1RX-RM03-R302", &[9]),
    ]);
    let diff = TopologyDiff::between(&old, &new);
    assert!(diff.removed_panels.is_empty());
    assert!(diff.recalc_panels.is_empty(), "改房间号不重算：{diff:?}");
    assert_eq!(
        diff.renumbered_rooms,
        vec![RoomRenumber {
            room: r(5),
            old_num: "R301".into(),
            new_num: "R309".into(),
            panels: vec![r(7), r(8)],
        }]
    );
    assert_eq!(diff.touched_panels(), BTreeSet::from([r(7), r(8)]));
    assert_eq!(
        diff.summary(),
        "removed=0 recalc=0 renumbered_rooms=1 (panels 2)"
    );
}

#[test]
fn renumbering_plus_panel_changes_split_into_column_change_and_recalc() {
    let old = map_of(&groups());
    // R301 → R309，同时 8 走了、10 来了：7 改列，10 重算，8 删。
    let new = map_of(&[
        group(5, "/1RX-RM03-R309", &[7, 10]),
        group(6, "/1RX-RM03-R302", &[9]),
    ]);
    let diff = TopologyDiff::between(&old, &new);
    assert_eq!(diff.removed_panels, BTreeSet::from([r(8)]));
    assert_eq!(diff.recalc_panels, BTreeSet::from([r(10)]));
    assert_eq!(diff.renumbered_rooms.len(), 1);
    assert_eq!(diff.renumbered_rooms[0].panels, vec![r(7)]);
}

fn box_mesh() -> PlantMesh {
    let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
    let vertices = vec![
        v(0.0, 0.0, 0.0),
        v(1.0, 0.0, 0.0),
        v(1.0, 1.0, 0.0),
        v(0.0, 1.0, 0.0),
        v(0.0, 0.0, 1.0),
        v(1.0, 0.0, 1.0),
        v(1.0, 1.0, 1.0),
        v(0.0, 1.0, 1.0),
    ];
    let indices = vec![
        0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7,
        6, 3, 0, 4, 3, 4, 7,
    ];
    let mut mesh = PlantMesh {
        indices,
        vertices,
        normals: vec![],
        wire_vertices: vec![],
        aabb: None,
    };
    mesh.aabb = mesh.cal_aabb();
    mesh
}

#[test]
fn tri_meshes_are_shared_across_generations_by_geo_hash_and_world_matrix() {
    let dir = tempfile::tempdir().unwrap();
    box_mesh()
        .ser_to_file(&dir.path().join("box.mesh"))
        .unwrap();
    let meshes: Arc<MeshCache> = Arc::default();
    let first = model_of(
        groups(),
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        meshes.clone(),
    );
    let second = model_of(
        groups(),
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        meshes.clone(),
    );
    let a = first.panel_tri_meshes(r(7), dir.path()).unwrap();
    let b = second.panel_tri_meshes(r(7), dir.path()).unwrap();
    assert_eq!(a.len(), 1);
    assert!(
        Arc::ptr_eq(&a[0], &b[0]),
        "同 geo_hash + 同世界矩阵 = 同一份三角网"
    );
    assert_eq!(meshes.len(), 1);
    assert_eq!(a[0].vertices().len(), 8);

    // 同一份 .mesh、面板挪了位置：矩阵变了就是另一把键，不复用旧位置的网格。
    let moved = model_of(
        groups(),
        vec![inst(7, "box", 5.0, (5.0, 6.0))],
        meshes.clone(),
    );
    let c = moved.panel_tri_meshes(r(7), dir.path()).unwrap();
    assert!(!Arc::ptr_eq(&a[0], &c[0]));
    assert_eq!(meshes.len(), 2);
    assert!(c[0].vertices().iter().all(|p| p.x >= 5.0));

    // 网格文件不在：失败带路径，不静默成空集。
    let broken = model_of(
        groups(),
        vec![inst(7, "missing", 0.0, (0.0, 1.0))],
        meshes.clone(),
    );
    let failures = broken.panel_tri_meshes(r(7), dir.path()).unwrap_err();
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("missing.mesh"), "{failures:?}");
    // 不在模型里的面板同样是失败，不是空集。
    assert!(first.panel_tri_meshes(r(8), dir.path()).is_err());
}

#[test]
fn for_membership_never_hands_latest_to_ingest_and_keeps_two_generations() {
    let mut rooms = ResidentRooms::default();
    assert!(rooms.for_membership(DataFace::Ingest).is_none());
    assert!(rooms.for_membership(DataFace::ReadThrough).is_none());

    let published_a = ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "p-a"),
        groups(),
        map_of(&groups()),
        vec![],
        rooms.mesh_cache(),
    );
    let first = rooms.install(published_a);
    assert!(first.diff.is_none(), "第一代没有上一代");
    assert!(rooms.is_current(&manifest(ResidentForm::Published, "p-a")));
    assert!(
        !rooms.is_current(&manifest(ResidentForm::Latest, "p-a")),
        "键相同形态不同不算同一份"
    );

    let latest = ResidentRoomModel::assemble(
        manifest(ResidentForm::Latest, "l-1"),
        groups(),
        map_of(&groups()),
        vec![],
        rooms.mesh_cache(),
    );
    rooms.install(latest);
    let ingest = rooms
        .for_membership(DataFace::Ingest)
        .expect("摄入拿 published");
    assert_eq!(ingest.manifest.form, ResidentForm::Published);
    let read_through = rooms
        .for_membership(DataFace::ReadThrough)
        .expect("读透拿 latest");
    assert_eq!(read_through.manifest.form, ResidentForm::Latest);

    let renamed = vec![
        group(5, "/1RX-RM03-R309", &[7, 8]),
        group(6, "/1RX-RM03-R302", &[9]),
    ];
    let published_b = ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "p-b"),
        renamed.clone(),
        map_of(&renamed),
        vec![],
        rooms.mesh_cache(),
    );
    let second = rooms.install(published_b);
    let diff = second.diff.expect("换代给出与上一代的差");
    assert_eq!(diff.renumbered_rooms.len(), 1);
    let (current, previous) = rooms.generations(ResidentForm::Published);
    assert_eq!(current.unwrap().manifest.key, "p-b");
    assert_eq!(previous.unwrap().manifest.key, "p-a");
    assert!(
        rooms
            .for_membership(DataFace::ReadThrough)
            .is_some_and(|m| m.manifest.key == "l-1"),
        "换 published 不动 latest"
    );

    let published_c = ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "p-c"),
        renamed.clone(),
        map_of(&renamed),
        vec![],
        rooms.mesh_cache(),
    );
    rooms.install(published_c);
    let (current, previous) = rooms.generations(ResidentForm::Published);
    assert_eq!(current.unwrap().manifest.key, "p-c");
    assert_eq!(previous.unwrap().manifest.key, "p-b", "只留两代");
    assert_eq!(rooms.stats().len(), 2);
}

/// 「重新初始化房间模型」的进程内清理（Spec 036 FR-003）：两种形态的两代模型、面板网格缓存、换代段账本一起放掉。
/// 清过之后两种形态都拿不到模型（冻不出计算器）、两代都是空的、账本没有段；网格缓存换成了另一份空的——
/// 已开工的任务手里那份旧模型与旧缓存原样不动（它按旧模型算完），新模型从空缓存建起。清过之后照常装第一代：
/// 没有上一代可比，也不往账本里记段。
#[tokio::test]
async fn forgetting_all_rooms_drops_both_forms_both_generations_the_meshes_and_the_ledger() {
    let dir = tempfile::tempdir().unwrap();
    box_mesh()
        .ser_to_file(&dir.path().join("box.mesh"))
        .unwrap();
    let mut rooms = ResidentRooms::default();
    let old_meshes = rooms.mesh_cache();

    // 摄入一路两代（第二代把面板 8 挪了房间 → 账本记一段，并带一块预热过的网格），读透一路一代。
    rooms.install(model_of(groups(), vec![], rooms.mesh_cache()));
    let moved = vec![
        group(5, "/1RX-RM03-R301", &[7]),
        group(6, "/1RX-RM03-R302", &[9, 8]),
    ];
    let mut second = model_of(
        moved,
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        rooms.mesh_cache(),
    );
    second.warm_meshes(dir.path()).await.unwrap();
    rooms.install(second);
    rooms.install(ResidentRoomModel::assemble(
        manifest(ResidentForm::Latest, "l-1"),
        groups(),
        map_of(&groups()),
        vec![],
        rooms.mesh_cache(),
    ));
    let held = rooms
        .for_membership(DataFace::Ingest)
        .expect("control: 摄入一路装着模型");
    assert!(rooms.for_membership(DataFace::ReadThrough).is_some());
    assert_eq!(old_meshes.len(), 1, "control: 缓存里有一块预热过的网格");
    assert_eq!(
        rooms.swap_segments().len(),
        1,
        "control: 面板挪了房间，账本记了一段"
    );

    assert_eq!(
        rooms.forget_all(),
        ForgottenRooms {
            models: 3,
            meshes: 1,
            swap_segments: 1,
        }
    );

    for (face, name) in [(DataFace::Ingest, "摄入"), (DataFace::ReadThrough, "读透")] {
        assert!(
            rooms.for_membership(face).is_none(),
            "{name}：清过之后拿不到模型"
        );
    }
    for form in [ResidentForm::Published, ResidentForm::Latest] {
        let (current, previous) = rooms.generations(form);
        assert!(
            current.is_none() && previous.is_none(),
            "{}：两代都放掉",
            form.as_str()
        );
    }
    assert!(rooms.stats().is_empty());
    assert!(rooms.swap_segments().is_empty(), "账本清空");
    let fresh = rooms.mesh_cache();
    assert!(
        !Arc::ptr_eq(&fresh, &old_meshes) && fresh.len() == 0,
        "网格缓存换成另一份空的"
    );
    // 已开工的任务手里那份旧模型与旧缓存原样不动。
    assert_eq!(old_meshes.len(), 1);
    assert!(held.panel(r(7)).is_some());
    assert_eq!(
        rooms.forget_all(),
        ForgottenRooms::default(),
        "已经空了再清：什么都没有"
    );

    let first = rooms.install(model_of(groups(), vec![], rooms.mesh_cache()));
    assert!(
        first.diff.is_none() && first.panels.is_none(),
        "清过之后装的是第一代"
    );
    assert!(rooms.swap_segments().is_empty());
}

/// 与「重新初始化房间模型」互斥（Spec 036 S0）：开工前对齐入口那一道 `Loading` 查在等锁之前，等锁期间
/// 重新初始化占了门的话，拿到锁必须**再查一遍**并原样退出——不按缓存再建一份模型，也不去改它立的「初始化中」。
///
/// 确定性的做法：测试自己先持住那把锁，把对齐推进一步——它过了入口检查、停在等锁上（`Pending`）；这时把
/// 生命周期翻成 `Loading`（重新初始化占门），再放锁：对齐拿到锁后直接回 `NotApplicable`，生命周期还是那份
/// `Loading`。没有那道再查的话，它会接着去探文件版本、重建并把状态写成就绪 / 未通过。
#[cfg(any(feature = "project_hd", feature = "project_hh"))]
#[tokio::test]
async fn a_refresh_waiting_for_the_lock_steps_aside_once_reinitialize_holds_the_gate() {
    let scope = TestLifecycleScope::enter();
    let _on = crate::options::RoomMembershipOverride::set(true);
    scope.set(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: String::new(),
    });

    let held = hold_refresh_lock().await;
    let mut refresh = Box::pin(refresh_before_task());
    let first =
        std::future::poll_fn(|cx| std::task::Poll::Ready(refresh.as_mut().poll(cx))).await;
    assert!(
        first.is_pending(),
        "control: 过了入口检查（房间开关开着、状态就绪、有 resident 体制），停在等锁上: {first:?}"
    );

    let reinitializing = ResidentLifecycle::Loading {
        phase: "clear".into(),
        started_at: "fixture".into(),
    };
    scope.set(reinitializing.clone());
    drop(held);

    assert_eq!(refresh.await, RoomReferenceRefresh::NotApplicable);
    assert_eq!(lifecycle(), reinitializing, "它立的「初始化中」原样不动");
}

/// 源码钉（Spec 036 S0）：开工前对齐拿到串行锁之后、读已装模型与探文件版本之前，再查一遍 `Loading`。
/// 行为见 `a_refresh_waiting_for_the_lock_steps_aside_once_reinitialize_holds_the_gate`。
#[test]
fn the_task_start_refresh_rechecks_loading_between_the_lock_and_the_probe() {
    let source = include_str!("../room_resident.rs").replace("\r\n", "\n");
    let body = source
        .split_once("pub(crate) async fn refresh_before_task(")
        .expect("开工前对齐")
        .1
        .split_once("\n}\n")
        .expect("函数体闭合")
        .0;
    let lock = body
        .find("refresh_lock().lock().await")
        .expect("对齐共用一把串行锁");
    let recheck = body[lock..]
        .find("if matches!(lifecycle(), ResidentLifecycle::Loading { .. }) {")
        .map(|at| lock + at)
        .expect("拿到锁之后要再查一遍 Loading");
    let installed = body
        .find("let installed = resident_rooms()")
        .expect("读已装上的那份模型");
    let probe = body
        .find("latest_frozen_sources().await")
        .expect("探文件版本");
    assert!(
        recheck < installed && recheck < probe,
        "再查必须在读已装模型、探文件版本之前——晚了就是按缓存再建一份、把「初始化中」改回就绪: {body}"
    );
    assert!(
        body[recheck..installed].contains("return RoomReferenceRefresh::NotApplicable;"),
        "查到 Loading 原样退出，不探针、不重建: {body}"
    );
}

/// 反向传播的输入（ADR-073 D13 反查，D1）：`install()` 对着被换下的那一代给出 [`PanelDelta`]——拓扑差点到的
/// 三类原样分格，再补上**只动几何**的在册面板（拓扑差是空的、盒却变了，含旧代没几何新代有了的）；
/// `removed` 不带盒、`recalc` 只带新盒去问空间（`query_boxes`；离开的成员从库上按面板取，`leaving_panels`），
/// 几何没变的面板一块都不进；第一代没有上一代。
#[test]
fn install_reports_which_panels_moved_and_where_their_boxes_are() {
    let mut rooms = ResidentRooms::default();
    // 第一代：R301(7, 8) / R302(9)；7 与 9 有几何，8 在册没几何（保护集）。
    let first = rooms.install(model_of(
        groups(),
        vec![
            inst(7, "box", 0.0, (0.0, 1.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
        ],
        rooms.mesh_cache(),
    ));
    assert!(first.panels.is_none(), "第一代没有上一代");

    // 第二代：拓扑一字不动；7 挪了位置、9 原样、8 有了几何。
    let second = rooms.install(model_of(
        groups(),
        vec![
            inst(7, "box", 5.0, (5.0, 6.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
            inst(8, "box", 0.0, (20.0, 21.0)),
        ],
        rooms.mesh_cache(),
    ));
    assert!(
        second.diff.as_ref().is_some_and(TopologyDiff::is_empty),
        "只动几何：拓扑差是空的"
    );
    let delta = second.panels.expect("换代给出面板变化");
    assert!(delta.removed.is_empty() && delta.renumbered.is_empty());
    assert_eq!(
        delta
            .recalc
            .iter()
            .map(|entry| entry.panel)
            .collect::<Vec<_>>(),
        vec![r(7), r(8)],
        "挪了的与新有几何的进 recalc，原样的 9 不进: {delta:?}"
    );
    assert_eq!(delta.geometry_changed, 2);
    let moved = &delta.recalc[0];
    assert_eq!(moved.old, Some(PanelBounds([[0.0; 3], [1.0; 3]])));
    assert_eq!(moved.new, Some(PanelBounds([[5.0; 3], [6.0; 3]])));
    let gained = &delta.recalc[1];
    assert_eq!(
        gained.old, None,
        "旧代里没几何：没有旧盒——它离开的成员由库上此刻名下的成员边答（L1-P）"
    );
    assert_eq!(gained.new, Some(PanelBounds([[20.0; 3], [21.0; 3]])));
    assert_eq!(
        delta
            .query_boxes()
            .iter()
            .map(|aabb| aabb.mins.x)
            .collect::<Vec<_>>(),
        vec![5.0, 20.0],
        "只问新盒（7 的新位置、8 的新位置）；旧盒 [0, 1] 不问——7 旧位置里的成员从库上取"
    );
    assert_eq!(
        delta.leaving_panels(),
        vec![r(7), r(8)],
        "recalc 里的每一块都到库上取此刻名下的成员"
    );
    assert_eq!(
        delta.summary(),
        "removed=0 renumbered_rooms=0 recalc=2 (geometry_only 2)"
    );

    // 第三代：R301 改号成 R309（7、8 改列）、R302 改出关键字（9 不在册了）；几何都没动。
    let renamed = vec![
        group(5, "/1RX-RM03-R309", &[7, 8]),
        group(6, "/1RX-STRU-R302", &[9]),
    ];
    let third = rooms.install(ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "m3"),
        renamed.clone(),
        registered_map(&renamed, &keywords(), match_room_name_hd),
        vec![
            inst(7, "box", 5.0, (5.0, 6.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
            inst(8, "box", 0.0, (20.0, 21.0)),
        ],
        rooms.mesh_cache(),
    ));
    let delta = third.panels.expect("换代给出面板变化");
    assert_eq!(delta.removed, vec![r(9)]);
    assert_eq!(delta.renumbered.len(), 1);
    assert_eq!(delta.renumbered[0].panels, vec![r(7), r(8)]);
    assert!(
        delta.recalc.is_empty() && delta.geometry_changed == 0,
        "几何没动、拓扑差只有改号与移出：不反查空间: {delta:?}"
    );
    assert_eq!(
        delta.leaving_panels(),
        vec![r(9)],
        "不在册了的面板名下的成员要到库上取来重算归属（L1-P）；只改号的不进"
    );
    assert!(delta.query_boxes().is_empty(), "removed 不带盒");
    assert!(!delta.is_empty());

    // 换代段账本（M1，2026-09-19）：谁重建谁记——两次换代各记一段 `from → to → panels`，第一代没有上一代不记；
    // 段的两端就是两代的 `input_version`，任何任务的准入链都能沿它接（`room_recompute::scope_for_task`）。
    let segments = rooms.swap_segments();
    assert_eq!(segments.len(), 2, "{segments:?}");
    assert_eq!(
        (
            segments[0].from_generation.as_str(),
            segments[0].to_generation.as_str()
        ),
        (
            first.model.input_version().as_str(),
            second.model.input_version().as_str()
        )
    );
    assert_eq!(
        segments[0].panels.recalc.len(),
        2,
        "第二代那一段带着挪了的两块"
    );
    assert_eq!(
        (
            segments[1].from_generation.as_str(),
            segments[1].to_generation.as_str()
        ),
        (
            second.model.input_version().as_str(),
            third.model.input_version().as_str()
        )
    );
    assert_eq!(
        segments[1].panels, delta,
        "第三代那一段就是 install 回的那份面板变化"
    );
    let health = rooms.swap_ledger_health(Instant::now());
    assert_eq!(health["entries"], 2);
    assert_eq!(health["capacity"], SwapLedger::DEFAULT_CAPACITY);
    assert_eq!(health["segments"].as_array().map(Vec::len), Some(2));
}

/// 保护集成员重新有几何（审核 L1 → L1-P，2026-09-19）：一块面板「有几何 → 几何不可用（保护集，旧边留着）→ 再一代
/// 仍不可用 → 几何又可用但位置变了」。此前反查要靠旧盒问「旧位置里成员是谁」，保护期还得把上一次可用的盒一代代带下去
/// （L1 的 `protected_bounds`）——只活在进程内，重启就丢、丢了漏算。现在「离开的成员」从库上按面板取
/// （`room_reverse::durable_panel_members`，[`PanelDelta::leaving_panels`]），旧盒不再是反查的输入：`query_boxes` 只有新盒、
/// `PanelMove::old` 只给日志看、模型上没有任何带盒的字段。
#[test]
fn a_panel_that_regains_geometry_after_protection_is_looked_up_by_its_new_box_and_its_durable_members()
 {
    let mut rooms = ResidentRooms::default();
    let box_of = |min: f32| PanelBounds([[min; 3], [min + 1.0; 3]]);
    // 第一代：7、8、9 都有几何；8 在 [20, 21]。
    let first = rooms.install(model_of(
        groups(),
        vec![
            inst(7, "box", 0.0, (0.0, 1.0)),
            inst(8, "box", 0.0, (20.0, 21.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
        ],
        rooms.mesh_cache(),
    ));
    assert_eq!(first.model.current_bounds(r(8)), Some(box_of(20.0)));
    assert_eq!(
        first.model.current_bounds(r(22)),
        None,
        "不在册的面板没有盒"
    );

    // 第二代：8 的几何不可用（一条几何行都没有）→ 保护集。这一段面板变化里没有 8（旧代有、新代没了不进：边受保护、
    // 也算不出）；模型上不带它的旧盒。
    let second = rooms.install(model_of(
        groups(),
        vec![
            inst(7, "box", 0.0, (0.0, 1.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
        ],
        rooms.mesh_cache(),
    ));
    assert_eq!(second.model.missing_panels, vec![r(8)]);
    assert_eq!(
        second.model.current_bounds(r(8)),
        None,
        "保护中：此刻没有盒；上一次可用的盒不再带（L1 的 protected_bounds 已退役）"
    );
    let delta = second.panels.expect("换代给出面板变化");
    assert!(
        delta.is_empty(),
        "几何不可用那一段不反查、也不进账本: {delta:?}"
    );

    // 第三代：8 仍不可用；7 挪了一下，让这一段非空、进账本。
    let third = rooms.install(model_of(
        groups(),
        vec![
            inst(7, "box", 2.0, (2.0, 3.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
        ],
        rooms.mesh_cache(),
    ));
    let delta = third.panels.expect("换代给出面板变化");
    assert_eq!(
        delta
            .recalc
            .iter()
            .map(|entry| entry.panel)
            .collect::<Vec<_>>(),
        vec![r(7)],
        "8 仍在保护集：这一段里没有它: {delta:?}"
    );
    assert_eq!(
        delta
            .query_boxes()
            .iter()
            .map(|aabb| aabb.mins.x)
            .collect::<Vec<_>>(),
        vec![2.0],
        "只问新盒：7 挪到哪、谁进来了；7 旧位置里的成员从库上按面板取"
    );

    // 第四代：8 有了几何、位置变到 [40, 41]。旧盒 None（保护期不带盒）、新盒 [40, 41]；查空间的只有新盒，8 旧位置里成员的
    // 陈旧边由库上此刻算在 8 名下的成员边答（`leaving_panels` 点名它）。
    let fourth = rooms.install(model_of(
        groups(),
        vec![
            inst(7, "box", 2.0, (2.0, 3.0)),
            inst(8, "box", 0.0, (40.0, 41.0)),
            inst(9, "box", 0.0, (10.0, 11.0)),
        ],
        rooms.mesh_cache(),
    ));
    assert!(
        fourth.model.missing_panels.is_empty(),
        "重新有几何：不在保护集"
    );
    let delta = fourth.panels.expect("换代给出面板变化");
    assert_eq!(
        delta.recalc,
        vec![PanelMove {
            panel: r(8),
            old: None,
            new: Some(box_of(40.0)),
        }],
        "旧盒 None（保护期不带盒）：反查不需要它: {delta:?}"
    );
    assert_eq!(delta.geometry_changed, 1);
    assert_eq!(
        delta
            .query_boxes()
            .iter()
            .map(|aabb| aabb.mins.x)
            .collect::<Vec<_>>(),
        vec![40.0],
        "反查只问新盒：新位置补边；旧位置清陈旧边走成员那一路"
    );
    assert_eq!(
        delta.leaving_panels(),
        vec![r(8)],
        "库上此刻算在 8 名下的成员就是要清陈旧边的那些"
    );
    // 账本里那一段带的就是这份（任何任务沿它接段反查都只问新盒 + 成员）。
    let segments = rooms.swap_segments();
    assert_eq!(
        segments
            .last()
            .map(|segment| segment.panels.query_boxes().len()),
        Some(1)
    );

    // 同形：从没可用过的面板有了几何——旧盒同样 None，成员那一路查到空、只问新盒。两种「旧盒 None」不再需要分辨。
    let mut fresh = ResidentRooms::default();
    fresh.install(model_of(
        groups(),
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        fresh.mesh_cache(),
    ));
    let gained = fresh.install(model_of(
        groups(),
        vec![
            inst(7, "box", 0.0, (0.0, 1.0)),
            inst(8, "box", 0.0, (40.0, 41.0)),
        ],
        fresh.mesh_cache(),
    ));
    let delta = gained.panels.expect("换代给出面板变化");
    assert_eq!(
        delta.recalc,
        vec![PanelMove {
            panel: r(8),
            old: None,
            new: Some(box_of(40.0)),
        }],
        "从没可用过：没有旧位置；库上也没有它名下的成员边"
    );
    assert_eq!(delta.leaving_panels(), vec![r(8)]);
}

/// 换代段账本的纯函数（M1，2026-09-19）：空段不记、同两代不记；同 `from → to` 替换旧的（位置不变）；满了丢最早的；
/// `segments` 按记入先后；`/health` 那一格报条数 / 容量 / 最老年龄 / 各段一句。
#[test]
fn the_swap_ledger_keeps_the_latest_segments_and_replaces_a_repeated_pair() {
    let moved = |old: f32, new: f32| PanelDelta {
        recalc: vec![PanelMove {
            panel: r(7),
            old: Some(PanelBounds([[old; 3], [old + 1.0; 3]])),
            new: Some(PanelBounds([[new; 3], [new + 1.0; 3]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    };
    let swap = |from: &str, to: &str, panels: PanelDelta| PanelSwap {
        from_generation: from.into(),
        to_generation: to.into(),
        panels,
    };
    let now = Instant::now();
    let mut ledger = SwapLedger::with_capacity(3);
    assert!(
        !ledger.record(swap("g1", "g2", PanelDelta::default()), now),
        "空段不记（换代另有原因，这一段说不了成员边）"
    );
    assert!(
        !ledger.record(swap("g1", "g1", moved(0.0, 1.0)), now),
        "同两代不是一段"
    );
    assert_eq!(ledger.len(), 0);
    assert!(ledger.record(swap("g1", "g2", moved(0.0, 1.0)), now));
    assert!(ledger.record(swap("g2", "g3", moved(1.0, 2.0)), now));
    assert!(
        ledger.record(swap("g1", "g2", moved(0.0, 5.0)), now),
        "同 from → to 替换旧的"
    );
    assert_eq!(ledger.len(), 2);
    let segments = ledger.segments();
    assert_eq!(
        segments
            .iter()
            .map(|swap| (swap.from_generation.as_str(), swap.to_generation.as_str()))
            .collect::<Vec<_>>(),
        vec![("g1", "g2"), ("g2", "g3")],
        "替换不换位置"
    );
    assert_eq!(
        segments[0].panels.recalc[0].new,
        Some(PanelBounds([[5.0; 3], [6.0; 3]])),
        "替换后是新的那份"
    );
    assert!(ledger.record(swap("g3", "g4", moved(2.0, 3.0)), now));
    assert!(ledger.record(swap("g4", "g5", moved(3.0, 4.0)), now));
    assert_eq!(ledger.len(), 3, "满了丢最早的");
    assert_eq!(
        ledger
            .segments()
            .iter()
            .map(|swap| swap.from_generation.as_str())
            .collect::<Vec<_>>(),
        vec!["g2", "g3", "g4"]
    );
    let health = ledger.health(now + Duration::from_millis(250));
    assert_eq!(health["entries"], 3);
    assert_eq!(health["capacity"], 3);
    assert_eq!(health["oldest_age_ms"], 250);
    assert_eq!(
        health["segments"][0],
        "g2 → g3（removed=0 renumbered_rooms=0 recalc=1 (geometry_only 1)）"
    );
    assert_eq!(
        SwapLedger::default().health(now),
        serde_json::json!({
            "entries": 0,
            "capacity": SwapLedger::DEFAULT_CAPACITY,
            "oldest_age_ms": serde_json::Value::Null,
            "segments": [],
        })
    );
}

/// 预热按缓存键去重；`.mesh` 读不出的面板搬进保护集、不阻代（ADR-073 D9）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eager_mesh_warm_deduplicates_keys_and_demotes_a_panel_whose_mesh_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    box_mesh()
        .ser_to_file(&dir.path().join("box.mesh"))
        .unwrap();
    let meshes: Arc<MeshCache> = Arc::default();
    let mut model = model_of(
        vec![group(5, "/1RX-RM03-R301", &[7, 8])],
        vec![
            inst(7, "box", 0.0, (0.0, 1.0)),
            inst(8, "box", 0.0, (0.0, 1.0)),
        ],
        meshes.clone(),
    );
    model.warm_meshes(dir.path()).await.expect("warm succeeds");
    let stats = model.stats();
    assert_eq!(
        (
            stats.mesh_keys_expected,
            stats.mesh_keys_warmed,
            stats.mesh_warm_failed
        ),
        (1, 1, 0)
    );
    assert!(stats.mesh_bytes > 0);
    assert_eq!(meshes.len(), 1);

    // `.mesh` 读不出：这块面板搬进保护集、记一条缺口，**不阻代**（ADR-073 D9，源码钉 12）。
    let mut broken = model_of(
        vec![group(5, "/1RX-RM03-R301", &[7, 8])],
        vec![
            inst(7, "missing", 0.0, (0.0, 1.0)),
            inst(8, "box", 0.0, (0.0, 1.0)),
        ],
        meshes,
    );
    let before = broken.geometry_digest.clone();
    broken.warm_meshes(dir.path()).await.expect(
        "a panel whose mesh cannot be read degrades the generation, it does not block it",
    );
    assert_eq!(broken.stats().mesh_warm_failed, 1);
    assert!(
        broken.panel(r(7)).is_none() && broken.panel(r(8)).is_some(),
        "7 搬出有几何那一侧，8 照旧"
    );
    assert_eq!(broken.missing_panels, vec![r(7)], "7 进保护集");
    assert_eq!(broken.problems.len(), 1);
    assert!(
        broken.problems[0].contains("stage=mesh-warm")
            && broken.problems[0].contains(&format!("panel={}", r(7))),
        "{:?}",
        broken.problems
    );
    assert_ne!(
        broken.geometry_digest, before,
        "候选集变了，几何摘要（input_version 的一部分）随之重算"
    );
    assert!(
        matches!(lifecycle_for(&broken), ResidentLifecycle::Degraded { .. }),
        "带缺口的模型 = degraded"
    );
}

/// 几何侧的口径（ADR-073 D9，2026-09-16；取代共识 D-A (a) 的「有行却不可用挡参照」）：
/// **从未生成**与**有几何行却不可用**的在册面板一律只留痕、不阻代——它们不进索引、逐根写边
/// 时是保护集。此前后者整份 Err → resident `Blocked` → 之后每个任务的全部根判死，
/// 一块坏面板换整库房间不算，与「一处输入缺失」的分量不成比例。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eager_mesh_warm_degrades_on_unusable_geometry_and_never_generated_panels_alike() {
    let dir = tempfile::tempdir().unwrap();
    box_mesh()
        .ser_to_file(&dir.path().join("box.mesh"))
        .unwrap();

    // 面板 7 有可用几何；8、9 在册但一条几何行都没有（从未生成）。
    let mut sparse = model_of(
        groups(),
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        Arc::default(),
    );
    assert!(
        sparse.missing_panels.contains(&r(8)) && sparse.unusable_panels.is_empty(),
        "夹具前提：8/9 是「从未生成」而不是「不可用」: {:?}",
        sparse.missing_panels
    );
    sparse
        .warm_meshes(dir.path())
        .await
        .expect("从未生成的面板只留痕，不阻整代");
    let stats = sparse.stats();
    assert_eq!(
        (
            stats.mesh_keys_expected,
            stats.mesh_keys_warmed,
            stats.mesh_warm_failed
        ),
        (1, 1, 0)
    );
    assert_eq!(stats.missing_panels, 2, "留痕照旧：8、9 在指标里点名");
    assert!(
        sparse.problems.is_empty()
            && matches!(lifecycle_for(&sparse), ResidentLifecycle::Ready { .. }),
        "从未生成不是缺口：没有边可陈旧，几何到来时随它的根算；模型 ready"
    );

    // 面板 9 有几何行、包围盒不可用（NaN）→ 只留痕，理由点名 stage=geometry；不阻代。
    let mut unusable = model_of(
        groups(),
        vec![
            inst(7, "box", 0.0, (0.0, 1.0)),
            inst(9, "box", 0.0, (f32::NAN, 1.0)),
        ],
        Arc::default(),
    );
    assert!(
        unusable.unusable_panels.contains(&r(9)),
        "夹具前提：9 不可用"
    );
    unusable
        .warm_meshes(dir.path())
        .await
        .expect("不可用几何只留痕，不阻代（ADR-073 D9）");
    assert!(
        unusable.panel(r(9)).is_none() && unusable.missing_panels.contains(&r(9)),
        "9 不进有几何那一侧，进保护集"
    );
    let problems = unusable.problems.join("\n");
    assert!(
        problems.contains("stage=geometry")
            && problems.contains("reason=invalid-geometry")
            && problems.contains(&format!("panel={}", r(9))),
        "{problems}"
    );
    match lifecycle_for(&unusable) {
        ResidentLifecycle::Degraded { problems, .. } => assert_eq!(problems.len(), 1),
        other => panic!("带缺口的模型 = degraded，不是 {other:?}"),
    }
}

#[tokio::test]
async fn mesh_pruning_drops_warmed_keys_that_never_reached_install() {
    let dir = tempfile::tempdir().unwrap();
    box_mesh()
        .ser_to_file(&dir.path().join("box.mesh"))
        .unwrap();
    let meshes: Arc<MeshCache> = Arc::default();
    let mut rooms = ResidentRooms {
        meshes: meshes.clone(),
        ..Default::default()
    };
    let mut installed = model_of(
        vec![group(5, "/1RX-RM03-R301", &[7])],
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        meshes.clone(),
    );
    installed.warm_meshes(dir.path()).await.unwrap();
    rooms.install(installed);

    let mut abandoned = model_of(
        vec![group(6, "/1RX-RM03-R302", &[8])],
        vec![inst(8, "box", 3.0, (0.0, 1.0))],
        meshes.clone(),
    );
    abandoned.warm_meshes(dir.path()).await.unwrap();
    assert_eq!(meshes.len(), 2);

    rooms.prune_meshes();
    assert_eq!(meshes.len(), 1);
}

/// 完成定义 #5 的业务 ready 门（S1）：初始化未完成时，会写房间边的入口拿不到放行——
/// `Loading` / `Blocked` 结构化 `UPDATING`。`Disabled` / `Unsupported`
/// 是「本进程没有 resident 体制」，放行走今天的路：开关判定收在状态机里，
/// `room_model.rs` 不判开关（源码钉 `the_full_rebuild_entry_never_takes_the_resident_model`）。
/// **`Degraded` 放行**（ADR-073 D10，源码钉 13）：装好了、带着已点名的缺口，计算器照常冻。
///
/// 全局 lifecycle 单例，测完复原；本测试二进制里没有别的用例在运行期碰这几个入口。
#[test]
fn the_ready_gate_returns_structured_updating_until_the_model_is_ready() {
    let _scope = TestLifecycleScope::enter();

    mark_loading("mesh-warm");
    let error = ensure_ready().expect_err("loading 必须拦");
    assert!(
        error.to_string().starts_with(RESIDENT_MODEL_UPDATING),
        "门要给结构化 UPDATING，不是随手一句话: {error}"
    );
    assert!(error.to_string().contains("loading:mesh-warm"), "{error}");

    set_lifecycle(ResidentLifecycle::Blocked {
        problems: vec!["建模失败".into()],
    });
    assert!(ensure_ready().is_err(), "blocked 没有可信的当前代");

    set_lifecycle(ResidentLifecycle::Degraded {
        generation: "g1".into(),
        problems: vec!["dbnum=6003 stage=source reason=missing-desi-file name=SCBDESI".into()],
    });
    assert!(
        ensure_ready().is_ok(),
        "degraded = 装好了、带着已点名的缺口：计算器照常冻，缺口在保护集 / 不在册（ADR-073 D10）"
    );

    set_lifecycle(ResidentLifecycle::Ready {
        generation: "g2".into(),
        completed_at: String::new(),
    });
    assert!(ensure_ready().is_ok());

    mark_disabled("configuration");
    assert!(ensure_ready().is_ok(), "关着 = 没有体制，走今天的路，不拦");
    if crate::options::room_membership() {
        mark_disabled(STARTUP_NOT_EVALUATED_SOURCE);
        let pending_err = ensure_ready().expect_err("启动尚未评估不得冒充已禁用放行");
        assert!(
            pending_err.to_string().starts_with(RESIDENT_MODEL_UPDATING),
            "{pending_err}"
        );
    }
    mark_unsupported("project_hd/project_hh feature is absent");
    assert!(ensure_ready().is_ok());
}
/// ADR-073 D12：重建没成时留旧代继续算，`Degraded` 记一条 `stage=refresh` 缺口——同一条只留最新，
/// 不随每个任务开工一次次堆；代号是计算输入摘要（与 `lifecycle_for` 同一个字串），模型自带的缺口原样在前。
#[test]
fn a_failed_refresh_keeps_the_previous_generation_and_exactly_one_refresh_problem() {
    let mut previous = model_of(
        groups(),
        vec![inst(7, "box", 0.0, (0.0, 1.0))],
        Arc::default(),
    );
    previous
        .problems
        .push("dbnum=6003 stage=source reason=missing-desi-file name=SCBDESI".into());
    let ResidentLifecycle::Degraded {
        generation,
        problems,
    } = lifecycle_after_refresh_failure(&previous, "boom 1")
    else {
        panic!("留旧代 = degraded");
    };
    assert_eq!(generation, previous.input_version());
    assert_eq!(problems.len(), 2);
    assert_eq!(
        problems[0],
        "dbnum=6003 stage=source reason=missing-desi-file name=SCBDESI"
    );
    assert!(
        problems[1].starts_with("stage=refresh") && problems[1].contains("boom 1"),
        "{problems:?}"
    );
    // 上一次的 refresh 缺口若混进模型缺口里，再失败一次也只留最新那一条。
    previous.problems = problems;
    let ResidentLifecycle::Degraded { problems, .. } =
        lifecycle_after_refresh_failure(&previous, "boom 2")
    else {
        panic!("留旧代 = degraded");
    };
    assert_eq!(problems.len(), 2, "同一条只留最新一次: {problems:?}");
    assert!(
        problems[1].contains("boom 2") && !problems.iter().any(|p| p.contains("boom 1")),
        "{problems:?}"
    );
    match lifecycle_for(&previous) {
        ResidentLifecycle::Degraded { generation: g, .. } => assert_eq!(g, generation),
        other => panic!("{other:?}"),
    }
}

/// 源码钉（ADR-073 D12）：任务开工前对齐接在每一处冻计算器 / 冻代号**之前**——批次执行体的模型半边、
/// ModelOnly 执行体（启动追平 `model_sesno → 文件最新` 与 `model/rebuild` 都走它——此前漏了，停机期间
/// 新增 / 搬走的面板进不了常驻）、初始化双 lane 的模型半边、读透侧 ensure 的准入（启动房间屏障那一档
/// 显式带代号，不换）；探针不得起 `E3dModelService`（那一步整套装 schema，每个任务开工付一次就把任务拖垮）。
#[test]
fn the_task_start_refresh_precedes_every_calculator_freeze_and_stays_cheap() {
    let worker = concat!(
        include_str!("../../data_interface/batch_worker/task_context.rs"),
        "\n",
        include_str!("../../data_interface/batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../../data_interface/batch_worker/runner.rs"),
        "\n",
        include_str!("../../data_interface/batch_worker.rs"),
    );
    // 两个执行体各自一段：从函数头到第一个顶格 `}`（LF / CRLF 都认），别让后一个函数的字样替前一个作证。
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("执行体").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }
    for (label, start) in [
        ("批次执行体", "async fn execute_frozen_batch_body("),
        ("ModelOnly 执行体", "async fn execute_model_only_body("),
    ] {
        let body = function_body(worker, start);
        let refresh = body
            .find("refresh_room_reference_before_task(job.dbnum)")
            .unwrap_or_else(|| panic!("{label}的模型半边开工前必须对齐常驻房间模型: {body}"));
        let side_actions = body
            .find("run_model_side_actions(env, mgr, &side_actions)")
            .unwrap_or_else(|| panic!("{label}: 位姿 / 删除 / 级联"));
        let worklist = body
            .find("run_unit_worklist(")
            .unwrap_or_else(|| panic!("{label}: 单元工作单"));
        assert!(
            refresh < side_actions && refresh < worklist,
            "{label}: 对齐必须早于冻计算器的每一处"
        );
        // 一任务一台（B/T1）：本任务的计算器在对齐之后、单元工作单之前冻一次，并真的传进去。
        let freeze = body
            .find("TaskRoomCalculator::freeze()")
            .unwrap_or_else(|| panic!("{label}: 对齐之后冻本任务那一台: {body}"));
        assert!(
            refresh < freeze && freeze < worklist,
            "{label}: 冻在对齐之后、单元工作单之前"
        );
        assert!(
            body[worklist..].contains("&rooms,"),
            "{label}: 冻好的那台要传给单元工作单，不许它自己再冻: {body}"
        );
    }

    let init = include_str!("../../data_interface/dbnum_initialize.rs");
    let half = init
        .split_once("async fn model_half_inner(")
        .expect("初始化模型半边")
        .1;
    assert!(
        half.find("refresh_room_reference_before_task(dbnum)")
            .expect("初始化对齐")
            < half
                .find("frozen_room_calculator()")
                .expect("初始化冻计算器"),
        "初始化双 lane 的模型半边先对齐再冻"
    );

    let ensure = include_str!("../../data_interface/model_dbnum_ensure.rs");
    let refresh = ensure
        .find("refresh_room_reference_before_task(dbnum)")
        .expect("ensure 准入对齐");
    let generation = ensure
        .find("required_room_generation()?;")
        .expect("ensure 准入冻代号");
    assert!(refresh < generation, "代号在对齐之后冻");
    assert!(
        ensure[..refresh].contains("explicit_room_generation().is_none()"),
        "启动房间屏障那一档不换代"
    );

    let topology = include_str!("../room_topology.rs");
    let probe = topology
        .split_once("pub(crate) async fn latest_frozen_sources(")
        .expect("探针")
        .1
        .split_once("\n}\n")
        .expect("函数总有结尾")
        .0;
    assert!(
        !probe.contains("E3dModelService::from_current")
            && !probe.contains("from_frozen_sources(")
            && !probe.contains("open_from_env"),
        "探针不装 schema、不起 E3D 服务: {probe}"
    );
}

/// 源码钉（审核 P3-7）：在册视图之差只算一遍——`ResidentRooms::install` 算的那一份随
/// `StartupInitOutcome::diff` 带出来，`refresh_before_task` 拿它写日志与换代回执，不再对同两份
/// 视图调第二次 `TopologyDiff::between`。两个启动装载器都要把 `install()` 的 `diff` 接住、不许 `.model` 丢掉。
#[test]
fn the_task_start_refresh_reuses_the_install_diff_instead_of_computing_it_twice() {
    let source = include_str!("../room_resident.rs")
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("函数头").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }
    let refresh = function_body(source, "pub(crate) async fn refresh_before_task(");
    assert!(
        !refresh.contains("TopologyDiff::between("),
        "开工前对齐不自己再算一遍在册视图之差: {refresh}"
    );
    assert!(
        refresh.contains("let diff = outcome.diff;"),
        "用 install() 顺手算的那一份: {refresh}"
    );
    for installer in [
        "async fn initialize_file_backed_at_startup(",
        "async fn initialize_latest_at_startup(",
    ] {
        let body = function_body(source, installer);
        let destructures = body.contains("let InstallOutcome { model, diff, panels } =")
            || body.contains("let InstallOutcome {\n        model,\n        diff,\n        panels,\n    } =")
            || body.contains(
                "let InstallOutcome {\r\n        model,\r\n        diff,\r\n        panels,\r\n    } =",
            );
        assert!(
            destructures && body.contains("diff,") && body.contains("panels,"),
            "{installer} 要把 install() 的 diff 与 panels 接进回执，不许 `.model` 丢掉: {body}"
        );
    }
    assert_eq!(
        source.matches("TopologyDiff::between(").count(),
        2,
        "生产代码里只剩两处算差：启动对比（StartupRoomPlan）与 install()"
    );
}

/// 源码钉（审核 P3-8）：开工前对齐**不许在空间串行锁里调**。`refresh_before_task` 的装载走
/// `initialize_file_backed_at_startup`，那里取 `spatial_state::lock_spatial_serial()` 整份替换，而那是一把
/// tokio Mutex、不可重入——持着它调开工前对齐 = 自锁，不报错、任务永远收不了尾。钉法：全仓生产代码
/// （每个文件到第一个内联 `#[cfg(test)] mod … {` 为止）里每一处 `refresh_before_task()` /
/// `refresh_room_reference_before_task(` 的调用，所在函数体全文不含 `lock_spatial_serial(`；调用点就是已知的
/// 五处（适配层转手、两个执行体、初始化模型半边、ensure 准入），新调用点先确认不在锁内再进这张表；
/// 装载器那一处持锁照旧在——它是这条规矩的由来。
#[test]
fn the_task_start_refresh_is_never_called_under_the_spatial_serial_lock() {
    /// 递归遍历 `dir` 下的所有 `.rs` 文件，交给 `visit` 看路径与全文。
    fn each_rs_file(dir: &std::path::Path, visit: &mut impl FnMut(&std::path::Path, &str)) {
        let entries = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("读取目录 {} 失败: {error}", dir.display()));
        for entry in entries {
            let path = entry.expect("目录项不可读").path();
            if path.is_dir() {
                each_rs_file(&path, visit);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
                visit(&path, &text);
            }
        }
    }
    /// 生产代码段：到第一个 `#[cfg(test)]` 紧跟内联 `mod xxx {` 为止；外置的 `#[cfg(test)] mod xxx;`
    /// 只是声明，不截（`data_interface/mod.rs` 那种后面还有生产代码）。
    fn production_part(text: &str) -> &str {
        const ATTRIBUTE: &str = "#[cfg(test)]";
        let mut from = 0;
        while let Some(found) = text[from..].find(ATTRIBUTE) {
            let at = from + found;
            let line = text[at + ATTRIBUTE.len()..]
                .trim_start()
                .lines()
                .next()
                .unwrap_or_default()
                .trim();
            let line = line
                .strip_prefix("pub(crate) ")
                .or_else(|| line.strip_prefix("pub "))
                .unwrap_or(line);
            if line.starts_with("mod ") && line.ends_with('{') {
                return &text[..at];
            }
            from = at + ATTRIBUTE.len();
        }
        text
    }
    /// 调用点所在的函数：往前找最近一行以 `[pub[(crate)]] [async] fn` 开头的函数头，函数体到与函数头
    /// 同缩进的 `}` 为止（LF / CRLF 都认）。
    fn enclosing_fn(production: &str, call_at: usize) -> (String, &str) {
        let mut header = None;
        let mut offset = 0;
        for line in production[..call_at].split_inclusive('\n') {
            let trimmed = line.trim_start();
            let indent = line.len() - trimmed.len();
            let signature = trimmed
                .strip_prefix("pub(crate) ")
                .or_else(|| trimmed.strip_prefix("pub(super) "))
                .or_else(|| trimmed.strip_prefix("pub "))
                .unwrap_or(trimmed);
            let signature = ["const ", "async ", "unsafe "]
                .iter()
                .fold(signature, |s, prefix| s.strip_prefix(prefix).unwrap_or(s));
            if let Some(rest) = signature.strip_prefix("fn ") {
                let name = rest
                    .split(|c: char| c == '(' || c == '<')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                header = Some((offset, indent, name));
            }
            offset += line.len();
        }
        let (start, indent, name) = header.expect("调用点总在某个函数里");
        let closing = format!("\n{}}}", " ".repeat(indent));
        let body = &production[start..];
        let mut from = 0;
        let end = loop {
            let found = body[from..]
                .find(&closing)
                .unwrap_or_else(|| panic!("函数 {name} 总有结尾"));
            let at = from + found + closing.len();
            match body.as_bytes().get(at) {
                None | Some(b'\r') | Some(b'\n') => break at,
                _ => from = at,
            }
        };
        (name, &body[..end])
    }

    let src_root = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    let mut sites = Vec::new();
    each_rs_file(&src_root, &mut |path, text| {
        let file = path
            .strip_prefix(&src_root)
            .expect("src 之下")
            .to_string_lossy()
            .replace('\\', "/");
        if file.ends_with("_tests.rs")
            || file.ends_with("/tests.rs")
            || file.contains("/tests/")
            || file.starts_with("test/")
        {
            return;
        }
        let production = production_part(text);
        for call in [
            "refresh_before_task()",
            "refresh_room_reference_before_task(",
        ] {
            for (at, _) in production.match_indices(call) {
                let line_start = production[..at].rfind('\n').map_or(0, |i| i + 1);
                let line = production[line_start..].trim_start();
                if line.starts_with("//") || production[..at].ends_with("fn ") {
                    continue; // 注释里的提及、函数定义本身
                }
                let (name, body) = enclosing_fn(production, at);
                assert!(
                    !body.contains("lock_spatial_serial("),
                    "{file}::{name} 持着空间串行锁调开工前对齐 = 自锁（装载在 lock_spatial_serial 里整份替换，\
                     tokio Mutex 不可重入）: {body}"
                );
                let site = format!("{file}::{name}");
                if !sites.contains(&site) {
                    sites.push(site);
                }
            }
        }
    });
    sites.sort();
    assert_eq!(
        sites,
        [
            "data_interface/batch_worker.rs::execute_frozen_batch_body",
            "data_interface/batch_worker.rs::execute_model_only_body",
            "data_interface/dbnum_initialize.rs::model_half_inner",
            "data_interface/model_dbnum_ensure.rs::start_with_purpose",
            "data_interface/on_demand_model.rs::align_room_reference_before_generate",
            "fast_model/model_db_adapter.rs::refresh_room_reference_before_task",
        ],
        "开工前对齐的生产调用点变了：新调用点先确认它（与它的调用方）不在 lock_spatial_serial 之内，再进这张表"
    );

    // 规矩的由来：装载器持锁照旧在，`refresh_before_task` 确实经它装载。
    let own = production_part(include_str!("../room_resident.rs"));
    let refresh_at = own
        .find("pub(crate) async fn refresh_before_task(")
        .expect("开工前对齐");
    let (_, refresh) = enclosing_fn(own, refresh_at + "pub(crate) async fn ".len());
    assert!(
        refresh.contains("initialize_file_backed_at_startup(")
            && !refresh.contains("lock_spatial_serial("),
        "开工前对齐经装载器换代、自己不持锁: {refresh}"
    );
    let installer_at = own
        .find("async fn initialize_file_backed_at_startup(")
        .expect("装载器");
    let (_, installer) = enclosing_fn(own, installer_at + "async fn ".len());
    assert!(
        installer.contains("lock_spatial_serial().await"),
        "装载器在空间串行锁里整份替换——这条规矩因它而立: {installer}"
    );
}

/// 审核 P3-6：同一文件版本 composite 下重建连续失败按指数退避（30s 起翻倍、10min 封顶）；composite 变了
/// = 输入变了，立刻再试、从 1 数起；冷却期一到照样再试（暂时性故障照样自愈，不是永久跳过）。
#[test]
fn a_failed_rebuild_backs_off_under_the_same_composite_and_rearms_when_the_files_move() {
    let t0 = Instant::now();
    let first = RebuildBackoff::after_failure(None, "k1", "mdb unreadable".into(), t0);
    assert_eq!(first.failures, 1);
    assert_eq!(first.retry_at, t0 + REBUILD_BACKOFF_BASE);
    assert_eq!(
        first.remaining("k1", t0),
        Some(REBUILD_BACKOFF_BASE),
        "冷却期内同一 composite 不重建"
    );
    assert_eq!(
        first.remaining("k1", t0 + REBUILD_BACKOFF_BASE / 2),
        Some(REBUILD_BACKOFF_BASE / 2)
    );
    assert_eq!(
        first.remaining("k2", t0),
        None,
        "composite 变了 = 输入变了，立刻再试"
    );
    assert_eq!(
        first.remaining("k1", t0 + REBUILD_BACKOFF_BASE),
        None,
        "冷却期一到再试——暂时性故障照样自愈"
    );

    let at = t0 + REBUILD_BACKOFF_BASE;
    let second = RebuildBackoff::after_failure(Some(&first), "k1", "still".into(), at);
    assert_eq!(second.failures, 2, "同一 composite 累加");
    assert_eq!(second.retry_at, at + REBUILD_BACKOFF_BASE * 2, "翻倍");
    assert_eq!(second.last_error, "still");
    let moved = RebuildBackoff::after_failure(Some(&second), "k2", "other".into(), at);
    assert_eq!(moved.failures, 1, "换了 composite 从 1 数起");
    assert_eq!(moved.retry_at, at + REBUILD_BACKOFF_BASE);

    assert_eq!(RebuildBackoff::cooldown(0), REBUILD_BACKOFF_BASE, "0 当 1");
    assert_eq!(RebuildBackoff::cooldown(1), REBUILD_BACKOFF_BASE);
    assert_eq!(RebuildBackoff::cooldown(2), REBUILD_BACKOFF_BASE * 2);
    assert_eq!(RebuildBackoff::cooldown(3), REBUILD_BACKOFF_BASE * 4);
    assert_eq!(
        RebuildBackoff::cooldown(6),
        REBUILD_BACKOFF_CAP,
        "30s × 2^5 = 16min → 封顶 10min"
    );
    assert_eq!(
        RebuildBackoff::cooldown(u32::MAX),
        REBUILD_BACKOFF_CAP,
        "不溢出"
    );

    let health = second.health(at + Duration::from_secs(10));
    assert_eq!(health["failures"], 2);
    assert_eq!(health["key"], "k1");
    assert_eq!(health["last_error"], "still");
    assert_eq!(
        health["retry_in_ms"],
        (REBUILD_BACKOFF_BASE * 2 - Duration::from_secs(10)).as_millis() as u64
    );
    let deferred = RoomReferenceRefresh::Deferred {
        key: "k1".into(),
        error: "still".into(),
        kept_previous: false,
        failures: 2,
        retry_in_ms: 50_000,
    };
    let line = deferred.log_line().expect("退避要在任务日志里说一句");
    assert!(
        line.contains("连续失败 2 次") && line.contains("50000ms") && line.contains("blocked"),
        "{line}"
    );
}

#[test]
fn degraded_self_heal_respects_built_at_cooldown_and_exponential_probe_backoff() {
    note_degraded_probe_settled();
    let built = Instant::now();
    assert!(
        !degraded_self_heal_due(built, "k1", built + Duration::from_secs(5)),
        "刚建完 30s 内连发任务不重复重探"
    );
    let t1 = built + REBUILD_BACKOFF_BASE;
    assert!(
        degraded_self_heal_due(built, "k1", t1),
        "过 30s 允许重探自愈"
    );
    note_degraded_probe_unchanged("k1", t1);
    assert!(!degraded_self_heal_due(
        built,
        "k1",
        t1 + Duration::from_secs(10)
    ));
    let t2 = t1 + REBUILD_BACKOFF_BASE;
    assert!(degraded_self_heal_due(built, "k1", t2));
    note_degraded_probe_unchanged("k1", t2);
    assert!(
        !degraded_self_heal_due(built, "k1", t2 + REBUILD_BACKOFF_BASE),
        "第二次无变化重探退避翻倍到 60s"
    );
    assert!(degraded_self_heal_due(
        built,
        "k1",
        t2 + REBUILD_BACKOFF_BASE * 2
    ));
    assert!(
        degraded_self_heal_due(built, "k2", t2 + Duration::from_secs(1)),
        "换了 composite 不继承旧键的退避"
    );
    note_degraded_probe_settled();
}

/// 源码钉（审核 P3-6）：退避判在重建之前、只看探针给的 composite；建成了清账、没建成记账；这本账只有
/// `refresh_before_task` 一处写（启动装载器失败不记——进程起来后第一个任务总要亲自试一次，那就是自愈的机会）。
#[test]
fn the_task_start_refresh_backs_off_before_rebuilding_and_settles_the_ledger_on_both_outcomes()
{
    let source = include_str!("../room_resident.rs")
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    let refresh = source
        .split_once("pub(crate) async fn refresh_before_task(")
        .expect("函数头")
        .1;
    let end = refresh
        .find("\n}\r\n")
        .or_else(|| refresh.find("\n}\n"))
        .expect("函数总有结尾");
    let refresh = &refresh[..end];
    let probe = refresh.find("latest_frozen_sources().await").expect("探针");
    let deferred = refresh
        .find("RoomReferenceRefresh::Deferred {")
        .expect("退避回执");
    let rebuild = refresh
        .find("initialize_file_backed_at_startup(")
        .expect("重建");
    assert!(
        probe < deferred && deferred < rebuild,
        "退避判在探针之后、重建之前: {refresh}"
    );
    assert!(
        refresh.contains("backoff.remaining(&probe.composite, started)"),
        "只看探针给的 composite: {refresh}"
    );
    assert!(
        refresh.contains("set_rebuild_backoff(None);"),
        "建成了清账: {refresh}"
    );
    let record = refresh
        .find("RebuildBackoff::after_failure(")
        .expect("没建成记账");
    assert!(
        rebuild < record && refresh[record..].contains("&probe.composite,"),
        "记账在重建之后、对着探针给的同一 composite: {refresh}"
    );
    assert_eq!(
        source.matches("set_rebuild_backoff(").count(),
        3,
        "退避账只有 refresh_before_task 写（定义 + 清账 + 记账）"
    );
    assert_eq!(
        source.matches("RebuildBackoff::after_failure(").count(),
        1,
        "记账只在 refresh_before_task 的 Err 臂"
    );
}

/// 参照行只动 `resident_reference` 一格：空间凭据原样，`room_model` 那种按字段投影的读法
/// 不受影响；读回来逐字相等。
#[tokio::test]
async fn resident_reference_roundtrips_and_leaves_the_spatial_stamp_alone() {
    use surrealdb::engine::any::connect;

    let db = connect("mem://").await.expect("mem boots");
    db.use_ns("room_resident")
        .use_db("reference")
        .await
        .unwrap();
    db.query(
        "UPSERT room_build:main SET spatial_epoch = 355, tree_entries = 105650, \
         rebuild_required = false, built_at = time::now();",
    )
    .await
    .unwrap()
    .check()
    .unwrap();
    assert!(read_resident_reference_on(&db).await.unwrap().is_none());

    let model = model_of(groups(), vec![], Arc::default())
        .with_source_tokens(vec!["tok-a".into(), "tok-b".into()]);
    let reference = ResidentReference::for_model(&model);
    assert_eq!(reference.form, "published");
    assert_eq!((reference.rooms, reference.registered_panels), (2, 3));
    write_resident_reference_on(&db, &reference).await.unwrap();
    assert_eq!(
        read_resident_reference_on(&db).await.unwrap(),
        Some(reference.clone())
    );

    #[derive(serde::Deserialize)]
    struct Stamp {
        spatial_epoch: u64,
        tree_entries: u64,
        rebuild_required: Option<bool>,
    }
    let mut response = db
        .query("SELECT spatial_epoch, tree_entries, rebuild_required FROM room_build:main;")
        .await
        .unwrap()
        .check()
        .unwrap();
    let stamps: Vec<Stamp> = response.take(0).unwrap();
    assert_eq!(stamps.len(), 1);
    assert_eq!(
        (
            stamps[0].spatial_epoch,
            stamps[0].tree_entries,
            stamps[0].rebuild_required
        ),
        (355, 105650, Some(false)),
        "空间凭据一格没动"
    );

    // 再写一次是覆盖，不是追加。
    let mut newer = reference.clone();
    newer.digest = "other".into();
    write_resident_reference_on(&db, &newer).await.unwrap();
    assert_eq!(read_resident_reference_on(&db).await.unwrap(), Some(newer));
}

#[test]
fn plan_startup_covers_no_reference_unchanged_apply_mismatch_and_unreadable() {
    let current_published = model_of(groups(), vec![], Arc::default());
    assert_eq!(
        plan_startup(None, &current_published, None),
        StartupRoomPlan::NoReference
    );

    let mut same = ResidentReference::for_model(&current_published);
    assert_eq!(
        plan_startup(Some(&same), &current_published, None),
        StartupRoomPlan::Unchanged
    );

    // 形态换了：参照说的不是这一路。
    same.form = "latest".into();
    assert_eq!(
        plan_startup(Some(&same), &current_published, None),
        StartupRoomPlan::NoReference
    );

    // 同键摘要不等 = 同一组文件版本拓扑却不同 = 库被动过（两形态同判）。
    let mut tampered = ResidentReference::for_model(&current_published);
    tampered.digest = "not-the-same".into();
    assert!(matches!(
        plan_startup(Some(&tampered), &current_published, None),
        StartupRoomPlan::IntegrityMismatch { .. }
    ));

    // 键不同（文件真前进了）：摘要不等 → 拿旧视图 diff；旧视图读不回来 → 不猜。
    let renamed = vec![
        group(5, "/1RX-RM03-R309", &[7, 8]),
        group(6, "/1RX-RM03-R302", &[9]),
    ];
    let current_latest = ResidentRoomModel::assemble(
        manifest(ResidentForm::Latest, "c2"),
        renamed.clone(),
        map_of(&renamed),
        vec![],
        Arc::default(),
    );
    let old_latest = ResidentRoomModel::assemble(
        manifest(ResidentForm::Latest, "c1"),
        groups(),
        map_of(&groups()),
        vec![],
        Arc::default(),
    );
    let reference = ResidentReference::for_model(&old_latest);
    let plan = plan_startup(Some(&reference), &current_latest, Some(Ok(&old_latest.map)));
    let StartupRoomPlan::Apply(diff) = &plan else {
        panic!("{plan:?}");
    };
    assert_eq!(diff.renumbered_rooms.len(), 1);
    assert!(plan.summary().starts_with("对比 → "), "{}", plan.summary());
    assert_eq!(
        plan_startup(
            Some(&reference),
            &current_latest,
            Some(Err("checksum".into()))
        ),
        StartupRoomPlan::ReferenceUnreadable("checksum".into())
    );
    assert!(matches!(
        plan_startup(Some(&reference), &current_latest, None),
        StartupRoomPlan::ReferenceUnreadable(_)
    ));
}

/// d-42：摄入侧不再是恒等式——键不同就拿旧视图 diff，与读透同一张臂表；`IntegrityMismatch`
/// 只留给「同键不等」，两形态同判，旧视图给了也不看。回退到「摄入侧摘要不等即 mismatch」即红。
#[test]
fn plan_startup_diffs_by_key_in_both_forms_and_reserves_mismatch_for_the_same_key() {
    let old = model_of(groups(), vec![], Arc::default());
    assert_eq!(old.manifest.form, ResidentForm::Published);
    let renamed = vec![
        group(5, "/1RX-RM03-R309", &[7, 8]),
        group(6, "/1RX-RM03-R302", &[9]),
    ];
    let current = ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "m2"),
        renamed.clone(),
        map_of(&renamed),
        vec![],
        Arc::default(),
    );
    let reference = ResidentReference::for_model(&old);
    assert_ne!(reference.key, current.manifest.key);

    let plan = plan_startup(Some(&reference), &current, Some(Ok(&old.map)));
    let StartupRoomPlan::Apply(diff) = &plan else {
        panic!("摄入侧键不同必须走 diff，不是 IntegrityMismatch: {plan:?}");
    };
    assert_eq!(diff.renumbered_rooms.len(), 1);
    assert!(diff.removed_panels.is_empty() && diff.recalc_panels.is_empty());
    assert!(matches!(
        plan_startup(Some(&reference), &current, None),
        StartupRoomPlan::ReferenceUnreadable(_)
    ));
    assert_eq!(
        plan_startup(Some(&reference), &current, Some(Err("checksum".into()))),
        StartupRoomPlan::ReferenceUnreadable("checksum".into())
    );

    let mut same_key = ResidentReference::for_model(&current);
    same_key.digest = "tampered".into();
    assert!(matches!(
        plan_startup(Some(&same_key), &current, Some(Ok(&old.map))),
        StartupRoomPlan::IntegrityMismatch { .. }
    ));
    let current_latest = ResidentRoomModel::assemble(
        manifest(ResidentForm::Latest, "c1"),
        renamed.clone(),
        map_of(&renamed),
        vec![],
        Arc::default(),
    );
    let mut latest_same_key = ResidentReference::for_model(&current_latest);
    latest_same_key.digest = "tampered".into();
    assert!(matches!(
        plan_startup(Some(&latest_same_key), &current_latest, Some(Ok(&old.map))),
        StartupRoomPlan::IntegrityMismatch { .. }
    ));
}
/// 改列只碰交集里面板的边：`room_num` 变、边 id 不变、别的房间与不在交集的面板原样。
#[tokio::test]
async fn renumber_statements_change_only_the_room_num_column_of_the_intersection() {
    use surrealdb::engine::any::connect;

    let db = connect("mem://").await.expect("mem boots");
    db.use_ns("room_resident").use_db("renumber").await.unwrap();
    db.query(
        "CREATE pe:24384_1 SET noun = 'FRMW'; CREATE pe:24384_2 SET noun = 'FRMW'; \
         CREATE pe:24384_7 SET noun = 'PANE'; CREATE pe:24384_8 SET noun = 'PANE'; CREATE pe:24384_11 SET noun = 'PANE'; \
         CREATE pe:24384_5 SET noun = 'EQUI'; CREATE pe:24384_6 SET noun = 'BOX'; CREATE pe:24384_9 SET noun = 'EQUI'; CREATE pe:24384_12 SET noun = 'EQUI'; \
         INSERT RELATION INTO room_panel_relate [{ id: room_panel_relate:⟨24384_1_24384_7⟩, in: pe:24384_1, out: pe:24384_7, room_num: 'R301' }]; \
         RELATE pe:24384_1->room_panel_relate->pe:24384_8 SET room_num = 'R301'; \
         RELATE pe:24384_2->room_panel_relate->pe:24384_11 SET room_num = 'R302'; \
         INSERT RELATION INTO room_relate [{ id: room_relate:⟨24384_7_24384_5⟩, in: pe:24384_7, out: pe:24384_5, room_num: 'R301' }]; \
         RELATE pe:24384_7->room_relate->pe:24384_6 SET room_num = 'R301'; \
         RELATE pe:24384_8->room_relate->pe:24384_9 SET room_num = 'R301'; \
         RELATE pe:24384_11->room_relate->pe:24384_12 SET room_num = 'R302';",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    let statements = render_renumber_statements(&RoomRenumber {
        room: r(1),
        old_num: "R301".into(),
        new_num: "R309".into(),
        panels: vec![r(7)],
    });
    assert_eq!(statements.len(), 2);
    db.query(format!(
        "BEGIN TRANSACTION; {} COMMIT TRANSACTION;",
        statements.join(" ")
    ))
    .await
    .expect("transport")
    .check()
    .expect("statements");

    async fn room_nums(
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        sql: &str,
    ) -> Vec<String> {
        let mut response = db.query(sql).await.unwrap().check().unwrap();
        let mut nums: Vec<String> = response.take(0).unwrap();
        nums.sort();
        nums
    }
    assert_eq!(
        room_nums(&db, "SELECT VALUE room_num FROM pe:24384_7->room_relate;").await,
        vec!["R309", "R309"],
        "7 的两条成员边改列"
    );
    assert_eq!(
        room_nums(
            &db,
            "SELECT VALUE room_num FROM pe:24384_7<-room_panel_relate;"
        )
        .await,
        vec!["R309"],
        "7 的房间边改列"
    );
    assert_eq!(
        room_nums(&db, "SELECT VALUE room_num FROM pe:24384_8->room_relate;").await,
        vec!["R301"],
        "8 不在交集里，原样"
    );
    assert_eq!(
        room_nums(&db, "SELECT VALUE room_num FROM pe:24384_11->room_relate;").await,
        vec!["R302"],
        "别的房间原样"
    );
    let ids = room_nums(&db, "SELECT VALUE <string>id FROM pe:24384_7->room_relate;").await;
    assert!(
        ids.iter().any(|id| id.contains("24384_7_24384_5")),
        "边 id 不动: {ids:?}"
    );
    let edges: Vec<surrealdb::sql::Thing> = db
        .query("SELECT VALUE id FROM room_relate;")
        .await
        .unwrap()
        .check()
        .unwrap()
        .take(0)
        .unwrap();
    assert_eq!(edges.len(), 4, "改列不增删边");
}

/// 回退即红：归属路径只许经 [`ensure_current`]（它内部是唯一调 [`ResidentRooms::for_membership`]
/// 的地方）取模型，不许自己摸进程单例、两代或点名形态。
///
/// 启动对比（`room_startup.rs`）的换代点走的就是 `ensure_current`；哪一路由
/// `data_face()` 决定，代码里出现 `ResidentForm::Latest` 就是绕开了这个决定。注释可以提
/// ——`room_model.rs` 的凭据读法就在注释里点名 `resident_blocked` 为什么会先于全量重建
/// 把行建出来。
#[test]
fn membership_paths_only_take_the_model_through_for_membership() {
    for (name, source) in [("room_model.rs", include_str!("../room_model.rs"))] {
        let mentions: Vec<&str> = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| {
                line.contains("room_resident")
                    || line.contains("ResidentRooms")
                    || line.contains("resident_rooms()")
            })
            .collect();
        for line in &mentions {
            assert!(
                !line.contains(".generations(")
                    && !line.contains("ResidentForm::Latest")
                    && !line.contains("resident_rooms()"),
                "{name}: 归属路径不得直接摸进程单例、两代或点名形态: {line}"
            );
        }
        if !mentions.is_empty() {
            assert!(
                source.contains("for_membership(") || source.contains("ensure_current("),
                "{name}: 用了常驻模型却没经 for_membership / ensure_current 取"
            );
        }
    }
}

/// `resident_blocked` 只动自己那一格：写原因 / 清成 NONE 都不碰 `resident_reference` 与空间凭据；
/// 原因里的引号与换行照样往返。
#[tokio::test]
async fn resident_blocked_roundtrips_and_leaves_the_rest_of_the_record_alone() {
    use surrealdb::engine::any::connect;

    let db = connect("mem://").await.expect("mem boots");
    db.use_ns("room_resident").use_db("blocked").await.unwrap();
    db.query("UPSERT room_build:main SET spatial_epoch = 355, tree_entries = 105650;")
        .await
        .unwrap()
        .check()
        .unwrap();
    let reference = ResidentReference::for_model(&model_of(groups(), vec![], Arc::default()));
    write_resident_reference_on(&db, &reference).await.unwrap();
    assert_eq!(read_resident_blocked_on(&db).await.unwrap(), None);

    let reason = "发布清单为空（基线没建成）：'不装' \"零间房\" 的模型\n第二行";
    db.query(render_resident_blocked_write(Some(reason)))
        .await
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(
        read_resident_blocked_on(&db).await.unwrap().as_deref(),
        Some(reason)
    );
    assert_eq!(
        read_resident_reference_on(&db).await.unwrap(),
        Some(reference.clone()),
        "参照那一格没动"
    );

    db.query(render_resident_blocked_write(None))
        .await
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(read_resident_blocked_on(&db).await.unwrap(), None);
    #[derive(serde::Deserialize)]
    struct Stamp {
        spatial_epoch: u64,
        tree_entries: u64,
    }
    let mut response = db
        .query("SELECT spatial_epoch, tree_entries FROM room_build:main;")
        .await
        .unwrap()
        .check()
        .unwrap();
    let stamps: Vec<Stamp> = response.take(0).unwrap();
    assert_eq!(
        (stamps[0].spatial_epoch, stamps[0].tree_entries),
        (355, 105650),
        "空间凭据没动"
    );
    assert_eq!(
        read_resident_reference_on(&db).await.unwrap(),
        Some(reference)
    );
}

/// `/health.room_build.resident`：无几何的在册面板按库点名，限定域之外的库单独成一句；
/// 全在限定域里就没有那一句；启动结局原样带出。
///
/// 这里的 24384 是**退路**——`model_of` 没给文件归属，只好按面板 refno 的头一段报。
/// 生产两路都给（[`missing_geometry_is_grouped_by_the_file_dbnum_not_the_refno_dbnum`]）。
#[test]
fn resident_health_names_unwatched_libraries_with_missing_geometry() {
    let model = model_of(
        groups(),
        vec![inst(7, "mesh-a", 0.0, (0.0, 1.0))],
        Arc::default(),
    );
    let stats = vec![model.stats()];
    let report = StartupInitReport {
        blocked: None,
        summary: Some("[房间初始化] published …".into()),
        expected_dbnums: vec![8000],
        duration_ms: Some(2950),
        rss_bytes: Some(512 * 1024 * 1024),
        at: "2026-09-07T23:59:00+08:00".into(),
    };

    let health = resident_health_from(Some(&report), None, &stats, |dbnum| dbnum != 24384);
    assert_eq!(health["startup"]["blocked"], serde_json::Value::Null);
    assert_eq!(health["startup"]["summary"], "[房间初始化] published …");
    assert_eq!(
        health["last_swap"],
        serde_json::Value::Null,
        "还没换过代：这一格是 null，不是零计数"
    );
    assert_eq!(health["models"].as_array().unwrap().len(), 1);
    assert_eq!(health["models"][0]["form"], "published");
    assert_eq!(health["models"][0]["missing_panels"], 2);
    assert_eq!(
        health["models"][0]["missing_geometry"],
        serde_json::json!([{ "dbnum": 24384, "panels": 2, "watched": false }])
    );
    let notice = health["unwatched_missing_geometry_notice"]
        .as_str()
        .expect("限定域之外的库要点名");
    assert!(
        notice.starts_with("2 块在册面板无几何，来自未监听的库 [24384]"),
        "{notice}"
    );
    assert!(notice.contains("watch_dbnums"), "{notice}");

    let health = resident_health_from(None, None, &stats, |_| true);
    assert_eq!(health["startup"], serde_json::Value::Null);
    assert_eq!(health["models"][0]["missing_geometry"][0]["watched"], true);
    assert_eq!(
        health["unwatched_missing_geometry_notice"],
        serde_json::Value::Null,
        "库都在限定域里：无几何是模型链还没到，不是限定域圈出来的"
    );

    let blocked = StartupInitReport {
        blocked: Some("枚举 MDB 设计库失败".into()),
        summary: None,
        expected_dbnums: Vec::new(),
        duration_ms: None,
        rss_bytes: None,
        at: String::new(),
    };
    let health = resident_health_from(Some(&blocked), None, &[], |_| true);
    assert_eq!(health["startup"]["blocked"], "枚举 MDB 设计库失败");
    assert_eq!(health["models"], serde_json::json!([]));
}

/// `/health.room_build.resident.last_swap`（P4）：最近一次换代的 diff 摘要与护栏结论原样带出，
/// 且与启动那一格互不覆盖。
#[test]
fn resident_health_carries_the_last_generation_swap_and_the_guard_verdict() {
    let swap = GenerationSwapReport {
        form: "published".into(),
        key: "abc123".into(),
        diff: Some("removed=1 recalc=2 renumbered_rooms=0 (panels 0)".into()),
        touched_panels: 3,
        matched_targets: 0,
        round_targets: 4,
        guard_fired: true,
        note: Some("账本触发可能漏了".into()),
        at: "2026-09-08T10:00:00+08:00".into(),
    };
    let health = resident_health_from(None, Some(&swap), &[], |_| true);
    assert_eq!(health["last_swap"]["guard_fired"], true);
    assert_eq!(health["last_swap"]["touched_panels"], 3);
    assert_eq!(health["last_swap"]["matched_targets"], 0);
    assert_eq!(health["last_swap"]["round_targets"], 4);
    assert_eq!(
        health["last_swap"]["diff"],
        "removed=1 recalc=2 renumbered_rooms=0 (panels 0)"
    );
    assert_eq!(health["last_swap"]["note"], "账本触发可能漏了");
    assert_eq!(health["startup"], serde_json::Value::Null);
}

/// 「无几何按库」报的是**文件**库号，不是面板 refno 的头一段——两套编号：ams7997 里的
/// 元素 refno 形如 `24381_*`，而 `watch_dbnums` / 发布清单 / 水位说的都是 7997。
///
/// 照 refno 报有两处错，2026-09-08 的真库门（`watch_dbnums=[8000]`）两处都撞上了：
/// `/health` 把「7997 的 229 块面板」写成「24381」；而 `is_watched` 收到的是 refno 库号，
/// 拿去问 `watch_scope::admits` 恒假，**被监听**库的面板也会被诬成「来自未监听的库」。
#[test]
fn missing_geometry_is_grouped_by_the_file_dbnum_not_the_refno_dbnum() {
    let by_file = vec![
        (7997, vec![group(5, "/1RX-RM03-R301", &[7, 8])]),
        (8000, vec![group(6, "/1RX-RM03-R302", &[9])]),
    ];
    let room_files = room_files_of(&by_file);
    let flat = crate::fast_model::room_topology::flatten_groups_by_file(by_file);
    let map = registered_map(&flat, &keywords(), match_room_name_hd);
    let model = ResidentRoomModel::assemble(
        manifest(ResidentForm::Published, "m1"),
        flat,
        map,
        vec![inst(7, "mesh-a", 0.0, (0.0, 1.0))],
        Arc::default(),
    )
    .with_room_files(room_files);

    assert_eq!(model.missing_panels.len(), 2, "8 与 9 没有几何行");
    assert_eq!(
        model.stats().missing_panels_by_dbnum,
        BTreeMap::from([(7997, 1), (8000, 1)]),
        "键是文件库号；面板 refno 的头一段 24384 一个都不许出现"
    );

    // 限定域说的也是文件库号：7997 未监听要点名，8000 监听着不许算进那一句。
    let health = resident_health_from(None, None, &[model.stats()], |dbnum| dbnum == 8000);
    let notice = health["unwatched_missing_geometry_notice"]
        .as_str()
        .expect("7997 未监听");
    assert!(
        notice.starts_with("1 块在册面板无几何，来自未监听的库 [7997]"),
        "{notice}"
    );

    // 没有文件归属的模型（纯测搭的）退回 refno 头一段，不至于把面板数报成 0。
    assert_eq!(
        model_of(groups(), vec![], Arc::default())
            .stats()
            .missing_panels_by_dbnum,
        BTreeMap::from([(24384, 3)]),
    );
}

/// 回执一行：每个文件 `dbnum@sesno 动作`（前进带 `旧→新`、动过的带冻结耗时）、清单前进的
/// 告警、模型统计里无几何按库分组（Q20 (a)）；读透没有清单，只报每个令牌的冻结耗时。
#[test]
fn startup_init_summary_names_every_file_and_groups_missing_geometry_by_dbnum() {
    let model = Arc::new(model_of(
        groups(),
        vec![inst(7, "mesh-a", 0.0, (0.0, 1.0))],
        Arc::default(),
    ));
    let step = |dbnum: u32, sesno: u32, action: ManifestAction| ManifestStep {
        dbnum,
        path: PathBuf::from(format!("ams{dbnum}")),
        sesno,
        action,
    };
    let outcome = StartupInitOutcome {
        form: ResidentForm::Published,
        steps: vec![
            step(7997, 155, ManifestAction::Added),
            step(8000, 12, ManifestAction::OwnedByRounds),
            step(8001, 7, ManifestAction::Current),
            step(8002, 3, ManifestAction::Advanced { from_sesno: 2 }),
        ],
        frozen: vec![(7997, 155, 7370), (8002, 3, 180)],
        advance_warning: None,
        model: Arc::clone(&model),
        diff: None,
        panels: None,
        elapsed_ms: 8000,
    };
    let line = outcome.summary();
    assert!(line.starts_with("[房间初始化] published 文件 ["), "{line}");
    assert!(line.contains("7997@155 新增 7370ms"), "{line}");
    assert!(
        line.contains("8000@12 归轮次,"),
        "没动的文件不带耗时: {line}"
    );
    assert!(line.contains("8001@7 保留,"), "{line}");
    assert!(line.contains("8002@2→3 前进 180ms]"), "{line}");
    assert!(
        line.contains(
            "→ 2 间房 / 3 块在册面板 / 1 块有几何 / 2 块无几何 无几何按库 {24384: 2} / 网格 0/0 键 0.0 MB 耗时 8000ms"
        ),
        "{line}"
    );
    assert!(!line.contains('（'), "没告警就没有括号: {line}");

    let warned = StartupInitOutcome {
        form: ResidentForm::Published,
        steps: vec![step(7997, 155, ManifestAction::Added)],
        frozen: Vec::new(),
        advance_warning: Some("清单前进跳过：存在未完成的文件发布".into()),
        model: Arc::clone(&model),
        diff: None,
        panels: None,
        elapsed_ms: 12,
    };
    let line = warned.summary();
    assert!(
        line.contains("[7997@155 新增]（清单前进跳过：存在未完成的文件发布） → "),
        "{line}"
    );

    let latest = StartupInitOutcome {
        form: ResidentForm::Latest,
        steps: Vec::new(),
        frozen: vec![(8000, 12, 5), (7997, 155, 7370)],
        advance_warning: None,
        model,
        diff: None,
        panels: None,
        elapsed_ms: 7400,
    };
    let line = latest.summary();
    assert!(
        line.starts_with(
            "[房间初始化] latest 文件 [8000@12 冻结 5ms, 7997@155 冻结 7370ms] → "
        ),
        "{line}"
    );
}

/// 源码钉（P2 换代点）：身份探针只许用那一个规范键——两形态都是
/// `room_topology::latest_frozen_sources` 的 composite（发布清单键随 ADR-062 作废）。它在这里
/// 自己拼一个摘要，键就与模型自带的 `manifest` 对不上：每轮都判「文件变了」、每轮整份重建，
/// 而且不报错。
#[test]
fn the_manifest_probe_takes_both_keys_from_their_canonical_source() {
    let source = include_str!("../room_resident.rs");
    let probe = source
        .split_once("async fn probe_manifest(")
        .expect("probe_manifest 必须存在")
        .1
        .split_once("pub(crate) async fn ensure_current(")
        .expect("probe_manifest 后面就是 ensure_current")
        .0;
    assert!(
        !probe.contains("published_file_inputs") && !probe.contains("manifest_key("),
        "两种形态均使用文件侧版本，不能读旧发布快照: {probe}"
    );
    assert!(
        probe.contains("latest_frozen_sources()"),
        "读透侧的键必须来自 room_topology::latest_frozen_sources: {probe}"
    );
    assert!(
        !probe.contains("Sha256") && !probe.contains("::digest("),
        "探针不得自己拼摘要，两个键各只有一个定义: {probe}"
    );
}

/// 源码钉（P2 换代点）：读透侧那个 composite 只许有一个定义。`load_room_groups_from_files`
/// 自己再算一遍的话，它与探针会在「令牌怎么排序、怎么序列化」上悄悄分家——键一漂，
/// 每轮都是整份重建（ams7997 一次 6–7 s），却没有任何一处会报错。
#[test]
fn the_read_through_change_key_has_exactly_one_definition() {
    let source = include_str!("../room_topology.rs");
    assert_eq!(
        source.matches("digest::digest(").count(),
        1,
        "room_topology.rs 里只许 latest_frozen_sources 算这个摘要"
    );
    let loader = source
        .split_once("pub async fn load_room_groups_from_files(")
        .expect("load_room_groups_from_files 必须存在")
        .1
        .split_once("\n}\n")
        .expect("函数总有结尾")
        .0;
    assert!(
        loader.contains("latest_frozen_sources().await?"),
        "文件侧读法必须与探针共用 latest_frozen_sources: {loader}"
    );
}

/// 源码钉（原则 4）：四份房间文件不认识 `watch_scope`——哪些清单行归文件轮次管由调用方传进来，
/// 房间是参照系，不是增量的一部分。注释里可以提它（说明为什么不引用），代码行里不许出现
/// 这个模块名（`use` 与 `watch_scope::…` 路径都算）。`room_startup.rs`（启动对比与应用，d-42）
/// 同受此钉：对比不限初始化前进过的库（D3），它不需要知道限定域。
#[test]
fn room_files_never_consult_the_watch_scope() {
    let needle = ["watch_", "scope"].concat();
    let names_the_module = |code: &str| {
        code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|token| token == needle.as_str())
    };
    for (name, source) in [
        ("room_resident.rs", include_str!("../room_resident.rs")),
        ("room_topology.rs", include_str!("../room_topology.rs")),
        ("room_load.rs", include_str!("../room_load.rs")),
        ("room_reinit.rs", include_str!("../room_reinit.rs")),
    ] {
        for (index, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap_or_default();
            assert!(
                !names_the_module(code),
                "{name}:{}: 房间文件不得引用 {needle}（限定域圈的是数据批次，房间是参照系）: {line}",
                index + 1
            );
        }
    }
}

#[test]
fn resident_room_model_exposes_room_dbnums_and_per_dbnum_map() {
    let r1 = RefnoEnum::from(RefU64::from_two_nums(7001, 10));
    let r2 = RefnoEnum::from(RefU64::from_two_nums(7002, 20));
    let p1 = RefnoEnum::from(RefU64::from_two_nums(7001, 11));
    let p2 = RefnoEnum::from(RefU64::from_two_nums(7002, 21));
    let model = model_of(
        vec![
            RoomGroup {
                room: r1,
                name: "/1RX-RM03-R301".into(),
                panels: vec![p1],
            },
            RoomGroup {
                room: r2,
                name: "/1RX-RM03-R302".into(),
                panels: vec![p2],
            },
        ],
        vec![],
        Arc::default(),
    )
    .with_room_files(BTreeMap::from([(r1, 7001), (r2, 7002)]));

    assert_eq!(model.room_dbnums(), BTreeSet::from([7001, 7002]));
    let map_7001 = model.map_for_dbnum(7001);
    assert_eq!(map_7001.rooms.len(), 1);
    assert_eq!(map_7001.rooms[0].room, r1);
    assert_eq!(map_7001.all_panels, std::collections::HashSet::from([p1]));
}

#[test]
fn panel_preload_plan_skips_service_on_full_cache_hit_and_falls_back_on_miss() {
    use crate::data_interface::frozen_source::FrozenSource;
    use crate::fast_model::model_artifact;
    use crate::fast_model::model_memory_store::{
        ProjectedGeometry, ProjectedShape, ProjectionCommit, RootReceipt,
    };
    use e3d_io::refno::RefNo;
    use e3d_model::elmodl::GeometryId;

    let dir = tempfile::tempdir().unwrap();
    let mesh_dir = dir.path().join("meshes");
    let cache_dir = mesh_dir.join("room-input-cache");
    std::fs::create_dir_all(&mesh_dir).unwrap();

    let source_hit = FrozenSource::synthetic(r"C:\fixture\ams7001_0001", 7001, "DESI", 12);
    let token_hit = source_hit.commit_token_json().unwrap();
    let source_miss = FrozenSource::synthetic(r"C:\fixture\ams7002_0001", 7002, "DESI", 22);
    let token_miss = source_miss.commit_token_json().unwrap();
    let source_unused = FrozenSource::synthetic(r"C:\fixture\ams7003_0001", 7003, "DESI", 32);
    let token_unused = source_unused.commit_token_json().unwrap();

    let mesh_id = "mesh-panel-ok";
    let mesh_file = mesh_dir.join(format!("{mesh_id}.mesh"));
    std::fs::write(&mesh_file, b"mesh").unwrap();

    let panel_hit = RefnoEnum::from(RefU64::from_two_nums(24384, 101));
    let panel_miss = RefnoEnum::from(RefU64::from_two_nums(24384, 202));
    let root_hit = RefNo::new(24384, 101);
    let target_hash_hit = "hash-7001-v1".to_string();

    let commit = ProjectionCommit {
        upserts: vec![ProjectedGeometry {
            record_id: "g1".into(),
            geometry_id: GeometryId::Element {
                refno: root_hit.to_string(),
            },
            source_refno: root_hit,
            dbnum: 7001,
            source_sesno: 12,
            noun: "PANE".into(),
            mesh_id: mesh_id.into(),
            world_transform: glam::DMat4::IDENTITY,
            world_bounds: [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
            ancestors: vec![],
            shape: ProjectedShape::Baked,
            tube: None,
        }],
        receipt: Some((
            root_hit,
            RootReceipt {
                source_sesno: 12,
                model_target: None,
                manifest_hash: target_hash_hit.clone(),
                geometry_count: 1,
                published_line_count: 0,
                published_via: "e3d-model".into(),
                room: None,
            },
        )),
        ..Default::default()
    };
    model_artifact::store(&cache_dir, &target_hash_hit, root_hit, &commit).unwrap();

    let mut by_file = BTreeMap::from([
        (7001, BTreeSet::from([panel_hit])),
        (7002, BTreeSet::from([panel_miss])),
    ]);
    let mut hashed_dbnums = Vec::new();
    let dep_tokens = vec![token_hit.clone(), token_miss.clone(), token_unused.clone()];
    let entries = plan_panel_preload_entries(
        &[token_hit.clone(), token_miss, token_unused],
        &dep_tokens,
        &HashMap::new(),
        &mut by_file,
        &cache_dir,
        &mesh_dir,
        RoomLoadPolicy::Reuse,
        |source, _| {
            hashed_dbnums.push(source.dbnum());
            Ok(format!("hash-{}-v1", source.dbnum()))
        },
    )
    .unwrap();
    assert!(by_file.is_empty());
    assert_eq!(
        hashed_dbnums,
        vec![7001, 7002],
        "unused DESI file without registered panels must not be hashed or planned"
    );
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].dbnum, 7001);
    assert_eq!(entries[0].cached_count, 1);
    assert!(
        entries[0].missing_roots.is_empty(),
        "full cache hit must produce zero missing roots so E3dModelService is skipped"
    );
    assert_eq!(entries[0].cached_records.len(), 1);

    assert_eq!(entries[1].dbnum, 7002);
    assert_eq!(entries[1].cached_count, 0);
    assert_eq!(entries[1].missing_roots, vec!["24384/202".to_string()]);

    // 全部重新生成（Spec 036）：版本键工件就在盘上、依赖也没变，照样一块都不读——在册面板全部待生成。
    let mut by_file_regenerate = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
    let entries_regenerate = plan_panel_preload_entries(
        &[token_hit.clone()],
        &dep_tokens,
        &HashMap::new(),
        &mut by_file_regenerate,
        &cache_dir,
        &mesh_dir,
        RoomLoadPolicy::Regenerate,
        |source, _| Ok(format!("hash-{}-v1", source.dbnum())),
    )
    .unwrap();
    assert_eq!(entries_regenerate[0].cached_count, 0);
    assert!(entries_regenerate[0].cached_records.is_empty());
    assert_eq!(
        entries_regenerate[0].missing_roots,
        vec!["24384/101".to_string()],
        "regenerate must not read the artifact that is sitting on disk"
    );
    // 不读不等于删：同一份工件随后按读缓存的口径仍然命中。
    let mut by_file_reuse = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
    let entries_reuse = plan_panel_preload_entries(
        &[token_hit.clone()],
        &dep_tokens,
        &HashMap::new(),
        &mut by_file_reuse,
        &cache_dir,
        &mesh_dir,
        RoomLoadPolicy::Reuse,
        |source, _| Ok(format!("hash-{}-v1", source.dbnum())),
    )
    .unwrap();
    assert_eq!(entries_reuse[0].cached_count, 1);
    assert!(entries_reuse[0].missing_roots.is_empty());

    // Changing target hash (simulating dependency change) invalidates cache lookup.
    let mut by_file_changed = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
    let entries_changed = plan_panel_preload_entries(
        &[token_hit.clone()],
        &dep_tokens,
        &HashMap::new(),
        &mut by_file_changed,
        &cache_dir,
        &mesh_dir,
        RoomLoadPolicy::Reuse,
        |source, _| Ok(format!("hash-{}-v2", source.dbnum())),
    )
    .unwrap();
    assert_eq!(entries_changed[0].cached_count, 0);
    assert_eq!(
        entries_changed[0].missing_roots,
        vec!["24384/101".to_string()],
        "dependency hash change must miss room-input-cache and fall back to generation"
    );

    // Removing the referenced .mesh file must invalidate the artifact cache hit.
    std::fs::remove_file(&mesh_file).unwrap();
    let mut by_file_missing_mesh = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
    let entries_missing_mesh = plan_panel_preload_entries(
        &[token_hit],
        &dep_tokens,
        &HashMap::new(),
        &mut by_file_missing_mesh,
        &cache_dir,
        &mesh_dir,
        RoomLoadPolicy::Reuse,
        |source, _| Ok(format!("hash-{}-v1", source.dbnum())),
    )
    .unwrap();
    assert_eq!(entries_missing_mesh[0].cached_count, 0);
    assert_eq!(
        entries_missing_mesh[0].missing_roots,
        vec!["24384/101".to_string()],
        "missing .mesh file must fall back to regeneration"
    );
}

#[test]
fn note_source_files_total_resets_done_counter_for_each_round() {
    let progress = RwLock::new(ResidentProgress::default());
    note_source_files_total_in(&progress, 3);
    note_source_file_done_in(&progress);
    note_source_file_done_in(&progress);
    {
        let snap = progress.read().unwrap();
        assert_eq!((snap.files_done, snap.files_total), (2, 3));
    }
    note_source_files_total_in(&progress, 5);
    {
        let snap = progress.read().unwrap();
        assert_eq!(
            (snap.files_done, snap.files_total),
            (0, 5),
            "starting a new source-snapshot round must reset files_done"
        );
    }
    note_source_file_done_in(&progress);
    assert_eq!(progress.read().unwrap().files_done, 1);
}

/// 认定漏斗三格由同一遍认定数出来（Spec 036 FR-041）：候选 = 收到的分组数，关键字命中 = 过了关键字的
/// 组数，合规 = 在册房间数。不带漏斗的 [`registered_map`] 是同一份实现的包装。
#[test]
fn the_funnel_counts_each_stage_of_the_same_pass_that_registers_the_rooms() {
    let (map, funnel) = registered_map_with_funnel(&groups(), &keywords(), match_room_name_hd);
    assert_eq!(
        funnel,
        RoomFunnel {
            candidates: 4,
            keyword_hits: 3,
            compliant: 2,
        },
        "4 组候选；F001 没有关键字 → 3；LOBBY 房间号不合规 → 2"
    );
    assert_eq!(
        map.rooms.len(),
        funnel.compliant,
        "合规那一格就是在册房间数"
    );

    let wrapped = registered_map(&groups(), &keywords(), match_room_name_hd);
    assert_eq!(registered_panels(&wrapped), registered_panels(&map));
    assert_eq!(wrapped.all_panels, map.all_panels);
    assert_eq!(wrapped.rooms.len(), map.rooms.len());

    // 一个关键字都没配：候选照数，后两格是 0——不是「全部命中」。
    let (unkeyed, funnel) = registered_map_with_funnel(&groups(), &[], match_room_name_hd);
    assert!(unkeyed.rooms.is_empty());
    assert_eq!(
        funnel,
        RoomFunnel {
            candidates: 4,
            keyword_hits: 0,
            compliant: 0,
        }
    );

    // 一个候选都没有：三格都是 0。
    let (_, funnel) = registered_map_with_funnel(&[], &keywords(), match_room_name_hd);
    assert_eq!(funnel, RoomFunnel::default());
}

/// 装载计数对着模型**此刻**的几何算（Spec 036 FR-041）：读缓存 / 重新生成只数有可用几何的，拿回来却
/// 没有可用几何的进「无几何」；网格预热把面板降级之后数字跟着变；四格加起来恒等于在册。不是从文件装的
/// 模型没有装载报告，`/health` 那三格是 null、不是 0。
#[test]
fn the_load_summary_is_counted_against_the_geometry_the_model_holds_now() {
    use crate::fast_model::room_load::{GroupLoadCounts, PanelLoadCounts, health_fields};

    // 7、8 的几何读自缓存，9 是这次重新生成的；没有生成失败的。
    let report = RoomLoadReport {
        policy: RoomLoadPolicy::Reuse,
        groups: GroupLoadCounts {
            from_cache: 1,
            rescanned: 0,
        },
        funnel: RoomFunnel {
            candidates: 4,
            keyword_hits: 3,
            compliant: 2,
        },
        rule: crate::fast_model::room_model::room_rule(RoomHierarchy::Hd, &keywords()),
        panels: PanelProvenance {
            cached: BTreeSet::from([r(7), r(8)]),
            generated: BTreeSet::from([r(9)]),
            failed: Vec::new(),
        },
    };
    let mut model = model_of(
        groups(),
        vec![
            inst(7, "mesh-a", 0.0, (0.0, 1.0)),
            // 9 有行、包围盒不可用：生成拿回来了，却没有可用几何。8 的工件里一条行都没有。
            inst(9, "mesh-d", 0.0, (f32::NAN, 1.0)),
        ],
        Arc::default(),
    )
    .with_load_report(report);

    let summary = model.load_summary().expect("带着装载报告");
    assert_eq!(
        summary.panels,
        PanelLoadCounts {
            registered: 3,
            from_cache: 1,
            regenerated: 0,
            without_geometry: 2,
            failed: 0,
        }
    );
    let stats = model.stats();
    assert_eq!(summary.panels.registered, stats.registered_panels);
    assert_eq!(
        summary.panels.from_cache + summary.panels.regenerated,
        stats.panels_with_geometry
    );

    // 网格预热读不出 7 的网格 → 降级：它不再算「读缓存」，进「无几何」；总数不变。
    model.demote_panel(r(7));
    let demoted = model.load_summary().expect("带着装载报告");
    assert_eq!(
        demoted.panels,
        PanelLoadCounts {
            registered: 3,
            from_cache: 0,
            regenerated: 0,
            without_geometry: 3,
            failed: 0,
        }
    );
    for (name, value) in health_fields(Some(&demoted)) {
        assert!(value.is_object(), "{name} 有报告时是一个对象");
    }

    let bare = model_of(groups(), Vec::new(), Arc::default());
    assert!(
        bare.load_summary().is_none(),
        "不是从文件装的模型没有装载报告"
    );
    for (name, value) in health_fields(bare.load_summary().as_ref()) {
        assert!(value.is_null(), "{name} 拿不到就是 null，不填 0");
    }
}

/// 「面板生成」这一段进度（Spec 036 FR-040）：确有待生成的才开段；装载中连生命周期相位一起换；跑在
/// `Ready` 下的开工前对齐只报数、不换段（不把生成入口拉成拒绝）；进下一段清零时两格归零、在飞保留。
#[test]
fn panel_generate_progress_opens_its_own_phase_only_when_there_is_something_to_generate() {
    let lifecycle = RwLock::new(ResidentLifecycle::Loading {
        phase: "source-snapshot".to_owned(),
        started_at: "t0".to_owned(),
    });
    let progress = RwLock::new(ResidentProgress {
        phase: "source-snapshot".to_owned(),
        files_done: 2,
        files_total: 2,
        edge_recompute_in_flight: true,
        ..ResidentProgress::default()
    });

    // 全部命中缓存：没有这一段，相位、计数、生命周期原样。
    note_panel_generate_total_in(&lifecycle, &progress, 0);
    assert_eq!(
        *lifecycle.read().unwrap(),
        ResidentLifecycle::Loading {
            phase: "source-snapshot".to_owned(),
            started_at: "t0".to_owned(),
        }
    );
    {
        let frame = progress.read().unwrap();
        assert_eq!(frame.phase, "source-snapshot");
        assert_eq!((frame.files_done, frame.files_total), (2, 2));
        assert_eq!((frame.panels_done, frame.panels_total), (0, 0));
    }

    // 装载中、有 3 块要生成：生命周期与进度帧一起换段，上一段的计数清零，在飞不抹。
    note_panel_generate_total_in(&lifecycle, &progress, 3);
    assert!(matches!(
        &*lifecycle.read().unwrap(),
        ResidentLifecycle::Loading { phase, .. } if phase == PANEL_GENERATE_PHASE
    ));
    note_panel_generate_done_in(&progress, 1);
    note_panel_generate_done_in(&progress, 2);
    {
        let frame = progress.read().unwrap();
        assert_eq!(frame.phase, PANEL_GENERATE_PHASE);
        assert_eq!((frame.files_done, frame.files_total), (0, 0));
        assert_eq!((frame.panels_done, frame.panels_total), (3, 3));
        assert!(frame.edge_recompute_in_flight);
        let json = serde_json::to_value(&*frame).unwrap();
        assert_eq!(json["phase"], "panel-generate");
        assert_eq!(json["panels_done"], 3);
        assert_eq!(json["panels_total"], 3);
    }

    // 进下一段（网格预热）：面板两格归零，在飞仍然保留。
    reset_progress_in(&progress, "mesh-warm");
    {
        let frame = progress.read().unwrap();
        assert_eq!((frame.panels_done, frame.panels_total), (0, 0));
        assert!(frame.edge_recompute_in_flight);
    }

    // 任务开工前对齐：模型在 `Ready` 下重建，生成入口照常放行——只报数，相位与生命周期不动。
    let ready = ResidentLifecycle::Ready {
        generation: "g1".to_owned(),
        completed_at: "t1".to_owned(),
    };
    let lifecycle = RwLock::new(ready.clone());
    let progress = RwLock::new(ResidentProgress {
        phase: "edge-recompute".to_owned(),
        dbnums_done: 1,
        dbnums_total: 2,
        ..ResidentProgress::default()
    });
    note_panel_generate_total_in(&lifecycle, &progress, 4);
    note_panel_generate_done_in(&progress, 1);
    assert_eq!(*lifecycle.read().unwrap(), ready);
    let frame = progress.read().unwrap();
    assert_eq!(frame.phase, "edge-recompute");
    assert_eq!((frame.dbnums_done, frame.dbnums_total), (1, 2));
    assert_eq!((frame.panels_done, frame.panels_total), (1, 4));
}

/// 源码钉（Spec 036 FR-011 / FR-012）：面板工件的两次查找——版本键、内容签名键——都过装载策略，
/// 「全部重新生成」时一次都不读；写回不看策略。内容签名键那一次单测走不到（合成的冻结来源没有可扫的
/// 索引），所以两次查找由这枚钉一起看住；版本键那一次的行为见
/// `panel_preload_plan_skips_service_on_full_cache_hit_and_falls_back_on_miss`。
#[test]
fn both_panel_artifact_lookups_are_gated_by_the_load_policy() {
    let source = include_str!("../room_resident.rs")
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("函数头").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }

    let plan = function_body(source, "fn plan_panel_preload_entries<FHash>(");
    assert!(
        plan.contains("let reads_cache = policy.reads_cache();"),
        "读不读缓存只问装载策略这一句"
    );
    let lookup = "model_artifact::load(";
    assert_eq!(
        plan.matches(lookup).count(),
        2,
        "面板工件只有两次查找（版本键、内容签名键）；多出一次就要回答它过不过装载策略"
    );
    let version_pass = plan
        .split_once("let first_pass")
        .expect("版本键查找")
        .1
        .split_once(".collect();")
        .expect("版本键查找收尾")
        .0;
    assert!(
        version_pass.contains("reads_cache") && version_pass.contains(lookup),
        "版本键查找必须过 reads_cache"
    );
    let gate = "if reads_cache && !missing_parsed.is_empty() {";
    assert_eq!(
        plan.matches(gate).count(),
        1,
        "内容签名键二查整段由这一句守着"
    );
    assert!(
        plan.find(gate).expect("二查的入口") < plan.rfind(lookup).expect("二查里的查找"),
        "内容签名键查找在 reads_cache 守着的那一段里"
    );

    // 写回照旧：生成拿到的每块面板按版本键写一份、有内容签名的再写一份，都不问策略。
    let preload = function_body(source, "async fn preload_panel_projection(");
    assert_eq!(preload.matches("model_artifact::store(").count(), 2);
    assert!(
        !preload.contains("reads_cache"),
        "全部重新生成只跳过读取，写回不看策略"
    );
}

/// `/health.room_build.resident` 总带着认定漏斗、现行规则、装载计数三格（Spec 036 FR-042）：有从文件装的
/// 模型时是对象，否则是 null；进度帧带面板两格。别的用例可能正往进程级单例里装模型，所以这里只钉「键在、
/// 形状对」；数值由 `the_load_summary_is_counted_against_the_geometry_the_model_holds_now` 钉。
#[test]
fn resident_health_always_carries_the_funnel_the_rule_and_the_load_counts() {
    let health = resident_health(|_| true);
    for key in ["funnel", "rule", "load"] {
        let value = health
            .get(key)
            .unwrap_or_else(|| panic!("/health 的房间段缺 {key} 这一格"));
        assert!(value.is_null() || value.is_object(), "{key} = {value}");
    }
    let progress = &health["progress"];
    assert!(
        progress["panels_done"].is_u64() && progress["panels_total"].is_u64(),
        "进度帧带面板两格: {progress}"
    );
}
