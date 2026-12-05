//! On-demand model generation service.
//!
//! The viewer calls this service when a requested reference has no renderable
//! model. Concurrent misses for the same delivery unit are coalesced: after
//! acquiring the unit lock the service rechecks the database, so only the first
//! request performs generation.

use aios_core::{RefnoEnum, SUL_DB};
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::data_interface::generation_root::{
    configured_delivery_unit_types, is_coarse_hierarchy_noun, resolve_live_element_generation_root,
};
use crate::data_interface::manual_update::{generate_unit_model, generation_root_lock};
use crate::data_interface::mesh_purge::{self, ClearGeometry, MeshPurgeReport};
use crate::data_interface::model_coverage::{
    generation_root_cache_current, generation_roots_cache_current,
};
use crate::data_interface::model_scope_regen;
use crate::data_interface::room_read_through::SessionRule;
use crate::data_interface::tidb_manager::AiosDBManager;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnDemandModelStatus {
    AlreadyAvailable,
    Generated,
    /// 生成跑完了却没有一条画得出来：写出的实例全都画不出来，或者本来就一条都没
    /// 写出（无子件的 BRAN、纯作层级用的 STRU）。这是这份数据的终局而不是一次
    /// 失败：重发同一个请求只会重跑一遍生成，结果一模一样。
    NoRenderableGeometry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnDemandModelResult {
    pub requested_refno: String,
    pub generation_root: String,
    pub generation_root_noun: String,
    pub status: OnDemandModelStatus,
    pub model_available: bool,
    /// Instances the viewer can draw.
    pub model_instance_count: usize,
    /// Instances written for the subtree, drawable or not. The two differ
    /// exactly when generation produced rows the viewer drops.
    pub generated_instance_count: usize,
    /// 这个节点范围覆盖的去重后生成根数。
    #[serde(default)]
    pub generation_root_count: usize,
    /// Exact roots covered by a scope request.  For a single-root request this
    /// contains the same value as `generation_root`.
    #[serde(default)]
    pub generation_roots: Vec<String>,
    /// 本次凭最新数据完成凭证直接复用的生成根数。
    #[serde(default)]
    pub cached_root_count: usize,
    /// 本次确实执行生成的生成根数。
    #[serde(default)]
    pub generated_root_count: usize,
    /// 本次实际跑过生成的根（`AlreadyAvailable` 不在里面）。不进 HTTP JSON：
    /// 响应形状保持原契约，只给返回前的落盘确认用。
    #[serde(skip)]
    pub generated_root_refnos: Vec<String>,
    /// 本次范围里报错被跳过的生成根数。范围生成逐根记错、其余根照常跑完（不再首错中止整片），
    /// 客户端拿 `failed_root_count > 0` 以 `force = false` 重发同一范围补齐缺口。
    #[serde(default)]
    pub failed_root_count: usize,
    /// 失败根点名：refno + 首错摘要。单根路径恒为空——单根失败本来就是整个请求失败，
    /// 直接走 `Err`。
    #[serde(default)]
    pub failed_roots: Vec<ScopeRootFailure>,
}

/// 范围生成里没跑出来的单根记录。`error` 是 `{error:#}` 形态的首错摘要：只进日志与详情，
/// 分型仍走请求级错误（全灭时首错原样上抛，`ensure_error` 按域分型）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeRootFailure {
    /// 没生成出来的生成根。
    pub generation_root: String,
    /// 首错摘要。
    pub error: String,
    /// 重发同一请求有没有意义：根锁被占 / 刚生成完被判过期 / 初始化门还没放行——这些等一等
    /// 再发就补齐；几何真坏之类的终局失败标 false，客户端不必为它干等整段补齐窗口。
    #[serde(default)]
    pub retryable: bool,
}

impl AiosDBManager {
    /// 清掉 `requested_refno` 范围内已发布的产物——**范围清理的唯一实现**，两条入口共用：
    /// 右键「重新生成模型」（`force = true`）在逐根重算之前先调它（2026-10-10 定：重新生成 =
    /// 先删后生成），右键「清理模型」（`DELETE /model/subtree`，`handlers::model_delete_subtree`）
    /// 只调它、不生成。`roots` 是调用方从 e3d-io 骨架解出的范围内生成根（只用来拿锁）。
    ///
    /// 不清直接重算是替换不掉库里产物的：生成流水线拿着旧回执会走两条捷径——「目标没变、投影完整
    /// → 只重盖章」（`e3d_model_service::cached_root_commit`）和「清单逐位没变 → 几何一条不动」
    /// （`project_geometry_delta`）——`force` 只跳过了凭证命中，没跳过它们；根已经解不出来的旧产物
    /// （孤儿）更没人删。清掉之后每根的 `prior` 为空、回执为空，只能整根重新发布。
    ///
    /// 清的范围是整个请求子树（记录按祖先链取），与确认框那句「范围内已有的产物会被重算替换」
    /// 同一口径。形态分三路：
    /// - 「只写内存」作用域（`model_read_route` R2，读透形态下 `/model/generate` 一律在此作用域里）：
    ///   只清进程内投影、不碰 durable 权威库、不过初始化门——与同作用域下的生成路径同一口径；
    /// - 读透形态：同上，另把同一笔删除渲成墓碑进 mirror spool（它的持久面）；
    /// - 摄入形态走 [`Self::delete_model_subtree`]（库 + 投影 + 账本，过初始化门）。
    ///
    /// 三路清之前都先对范围内的生成根 `try_generation_root`（都在删除入口 `projection_removal` 里拿），
    /// 被占就按「正在后台生成」回 409、一行不删。拿齐根锁再等库级锁，而同库每一次生成全程都攥着那把锁：
    /// 不先拿根锁的话，删除会排队等完同库任何在飞的生成，再把别人刚发布的那一根清掉重算。根锁清完即放，
    /// 之后逐根生成各自再拿。
    ///
    /// 代价（有意为之）：清掉到重新发布之间，这个范围在 `/model/records` 上是空的；某根重算失败时
    /// 它的旧产物也不再保留（原来 `IncompleteRoot::Discard` 会「保旧」），回执按失败报、要重试再点一次。
    ///
    /// `geometry = Purge`（`purge_meshes=true`；`force = true` 的先删一律如此）时连这片范围引用过的
    /// 几何一起清：键在删行**之前**收（行一删就再也收不出来；收不动整趟中止、一行不删），
    /// `inst_geo` 行与 `.mesh` 在删行**之后**清（反过来会先把模型还要用的几何删掉而产物还在）。
    /// 库是权威面才有权威行可收、可删；「只写内存」/ 读透只有投影那一份，只删文件。口径与
    /// 共享键的取舍见 [`mesh_purge`] 模块文档。返回那一笔账（`Keep` 时 `None`）。
    pub async fn clear_model_scope(
        &self,
        requested_refno: RefnoEnum,
        roots: &[crate::data_interface::generation_root::GenerationRoot],
        geometry: ClearGeometry,
    ) -> anyhow::Result<Option<MeshPurgeReport>> {
        let memory_only = crate::data_interface::model_read_route::memory_only_scope().is_some();
        let read_through = crate::options::data_face().is_read_through();
        let unbaselined_durable =
            memory_only && !read_through && crate::options::store_mode().is_durable();
        // 库是权威面或未建立水位的持久库有已落盘行可收、可删；只有纯内存 / 读透只清投影。
        let durable = !(memory_only || read_through) || unbaselined_durable;
        // 几何键在删行之前收：行一删掉，库与投影都再也说不出这片范围引用过哪些网格。
        // 收不动就整趟中止（一行不删）——半成品比不删更难收拾。
        let keys = if geometry.purges() {
            let _probe = crate::bench_probe::stage("clear.scope_mesh_ids");
            Some(mesh_purge::scope_mesh_ids(requested_refno, durable).await?)
        } else {
            None
        };
        let line_keys = if geometry.purges() {
            let _probe = crate::bench_probe::stage("clear.scope_line_ids");
            Some(mesh_purge::scope_line_ids(requested_refno, durable).await?)
        } else {
            None
        };
        crate::bench_probe::note(|| {
            format!(
                "clear_model_scope roots={} mesh_keys={} line_keys={} memory_only={memory_only} read_through={read_through} durable={durable}",
                roots.len(),
                keys.as_ref().map_or(0, |keys| keys.len()),
                line_keys.as_ref().map_or(0, |keys| keys.len()),
            )
        });
        if memory_only || read_through {
            let _probe = crate::bench_probe::stage("clear.projected_scope");
            self.clear_projected_scope(requested_refno, roots, read_through)
                .await?;
            if unbaselined_durable {
                // 未建立库级水位的持久库：按需生成结果也会经写后台落进 RocksDB（GitHub #146）。
                // 重启回读放行后，显式删子树或强制重生成若只清内存投影会把旧库行留下来，
                // 因此同步清掉这片作用域的持久行并摘掉账本记录。
                let target = crate::data_interface::generation_root::refno_to_e3d(requested_refno);
                let mut targets = if roots.is_empty() {
                    vec![target]
                } else {
                    roots
                        .iter()
                        .map(|root| crate::data_interface::generation_root::refno_to_e3d(root.root))
                        .collect()
                };
                targets.push(target);
                targets.sort_unstable_by_key(|r| (r.word0, r.word1));
                targets.dedup();
                for scope_root in &targets {
                    let tombstone = crate::fast_model::model_db_adapter::render_spooled_scope_deletion(
                        *scope_root,
                        &targets,
                        &[],
                    );
                    SUL_DB.query(tombstone).await?.check()?;
                }
                for scope_root in &targets {
                    let dbnum = scope_root.dbno();
                    let refno = crate::data_interface::generation_root::refno_from_e3d(*scope_root);
                    crate::data_interface::model_root_ledger::forget_root(dbnum, refno);
                }
            }
        } else {
            let _probe = crate::bench_probe::stage("clear.delete_model_subtree");
            self.delete_model_subtree(requested_refno).await?;
        }
        // 几何排在产物行之后：反过来会先把模型还要用的几何删掉、而产物还在。
        match keys {
            Some(keys) => {
                let purge_probe = crate::bench_probe::stage("clear.purge_geometry");
                let mut report = mesh_purge::purge_geometry(&SUL_DB, keys, durable).await?;
                drop(purge_probe);
                if let Some(line_keys) = line_keys {
                    let _probe = crate::bench_probe::stage("clear.purge_line_files");
                    let (removed, kept) =
                        mesh_purge::purge_line_files(&SUL_DB, line_keys, durable).await?;
                    report.lines_removed = removed;
                    report.lines_in_use_kept = kept;
                }
                Ok(Some(report))
            }
            None => Ok(None),
        }
    }

    /// 「只写内存」/ 读透那一路的范围清理，交给删除入口 `projection_removal::remove_subtree`：范围内的生成根
    /// 逐个 try-lock（没解出根就对请求节点自己拿），被占回 409、一行不删；拿齐再等库级锁、清投影。根锁清完即放。
    /// 从 [`Self::clear_model_scope`] 与读透形态的 [`Self::delete_model_subtree`] 两处进，投影删法只有这一条路。
    async fn clear_projected_scope(
        &self,
        requested_refno: RefnoEnum,
        roots: &[crate::data_interface::generation_root::GenerationRoot],
        spool_tombstone: bool,
    ) -> anyhow::Result<()> {
        use crate::data_interface::projection_removal::{self, RemovalRequest, TombstoneSink};
        projection_removal::remove_subtree(RemovalRequest {
            subtrees: vec![requested_refno],
            lock_roots: roots.iter().map(|root| root.root.to_pdms_str()).collect(),
            tombstone: if spool_tombstone {
                TombstoneSink::Spool
            } else {
                TombstoneSink::None
            },
        })
        .await?;
        Ok(())
    }

    /// 摄入形态的删法（库 + 投影 + 账本，过初始化门）：解出覆盖 `requested_refno` 的生成根，交给删除入口
    /// `projection_removal::remove_subtree` **整根**删——投影与库里的几何按根结算、墓碑直接写库；`inst_relate`
    /// 与房间边按请求的 PE 子树删，再加上几何行 `anc` 还挂在它或这几个根下面的已删构件：和它一起删的
    /// 子件已经没有 `pe_owner` 边；同一窗口里同根下别的被删子树，行也随这次墓碑没了。入口拿的根锁与
    /// 库级生成锁随返回值一直攥到账本摘完。
    ///
    /// 读透形态没有 `pe` 可解根、也没有权威库可删，转给 [`Self::clear_projected_scope`]（对请求节点 try-lock
    /// 后只清投影、进 spool 墓碑）。HTTP 入口 `DELETE /model/subtree` 不直接调这里，走
    /// [`Self::clear_model_scope`]（带骨架解出的根与读路由作用域）；这里剩下的直接调用方是增量窗口的
    /// `DeleteCleanup` 与 CLI，都是摄入形态语义。
    async fn collect_subtree_and_root_refnos_for_delete(
        requested_refno: RefnoEnum,
        unit_types: &[String],
    ) -> anyhow::Result<(Vec<RefnoEnum>, Vec<RefnoEnum>)> {
        let can_use_index = !crate::data_interface::task_registry::TaskRegistry::global()
            .has_running_data_batch()
            && requested_refno.is_valid()
            && requested_refno.is_latest();
        if can_use_index {
            let subtree_probe = crate::bench_probe::stage("delete.collect_pe_subtree");
            match crate::data_interface::tree_idx::subtree_with_generation_context_on(
                &SUL_DB,
                requested_refno.refno(),
            )
            .await
            {
                Ok(Some(ctx)) => {
                    drop(subtree_probe);
                    crate::bench_probe::note(|| {
                        "collect_pe_subtree roots=1 by_index=1 by_edges=0 ask_index=true"
                            .to_owned()
                    });
                    let mut subtree: Vec<RefnoEnum> =
                        ctx.subtree.into_iter().map(RefnoEnum::from).collect();
                    subtree.sort_by_cached_key(RefnoEnum::to_string);
                    let resolve_probe =
                        crate::bench_probe::stage("delete.resolve_generation_roots");
                    let roots =
                        crate::data_interface::generation_root::resolve_generation_root_refnos_from_nodes(
                            &subtree,
                            &ctx.nodes,
                            unit_types,
                        );
                    drop(resolve_probe);
                    return Ok((subtree, roots));
                }
                Ok(None) => {
                    drop(subtree_probe);
                }
                Err(error) => {
                    drop(subtree_probe);
                    log::warn!("[tree_idx] 删模型合并取子树与解根失败，改走分步路: {error:#}");
                }
            }
        }

        // 这几步只读查询在一个 SITE 上是几百到上千句：走持久层的大批量版，语句多时分到写道上读。
        let subtree_probe = crate::bench_probe::stage("delete.collect_pe_subtree");
        let mut subtree =
            crate::data_interface::helper::collect_pe_subtree_refnos_durable(&[requested_refno])
                .await?
                .into_iter()
                .collect::<Vec<_>>();
        drop(subtree_probe);
        subtree.sort_by_cached_key(RefnoEnum::to_string);

        let resolve_probe = crate::bench_probe::stage("delete.resolve_generation_roots");
        let mut roots = crate::data_interface::generation_root::resolve_generation_roots_durable(
            &subtree,
            unit_types,
        )
        .await?
        .into_iter()
        .map(|root| root.root)
        .collect::<Vec<_>>();
        // 解出来的是「每个元素一个根」，同一个根重复几十次：先去重（保持首次出现的顺序），
        // 后面的成员查找、根锁、墓碑、账本都按根走一遍就够。
        let mut distinct = std::collections::HashSet::with_capacity(roots.len());
        roots.retain(|root| distinct.insert(*root));
        drop(resolve_probe);
        Ok((subtree, roots))
    }

    pub async fn delete_model_subtree(&self, requested_refno: RefnoEnum) -> anyhow::Result<()> {
        use crate::data_interface::projection_removal::{self, RemovalRequest, TombstoneSink};
        crate::data_interface::initialization_phase::require_model_generation()?;

        if crate::options::data_face().is_read_through() {
            return self.clear_projected_scope(requested_refno, &[], true).await;
        }

        let unit_types = configured_delivery_unit_types();
        let (subtree, mut roots) =
            Self::collect_subtree_and_root_refnos_for_delete(requested_refno, &unit_types).await?;
        crate::bench_probe::note(|| {
            format!(
                "delete_model_subtree subtree_elements={} generation_roots={}",
                subtree.len(),
                roots.len()
            )
        });
        if roots.is_empty() {
            roots.push(requested_refno);
        }
        let lock_roots = roots.iter().map(RefnoEnum::to_pdms_str).collect::<Vec<_>>();

        // 墓碑按根、按同一个 `anc` 删几何行，删完就认不出这些已删构件了。
        let member_scope = [roots.as_slice(), &[requested_refno]].concat();
        let members_probe = crate::bench_probe::stage("delete.deleted_members");
        let deleted_members = crate::data_interface::helper::deleted_geometry_members_under_via(
            crate::data_interface::helper::ReadVia::Durable,
            &member_scope,
        )
        .await
        .map_err(|e| e.context(format!("collect deleted members under {requested_refno}")))?;
        drop(members_probe);
        crate::bench_probe::note(|| {
            format!(
                "delete_model_subtree member_scope={} deleted_members={}",
                member_scope.len(),
                deleted_members.len()
            )
        });

        let removal_probe = crate::bench_probe::stage("delete.remove_subtree");
        let _removal = projection_removal::remove_subtree(RemovalRequest {
            subtrees: roots,
            lock_roots: lock_roots.clone(),
            tombstone: TombstoneSink::Database,
        })
        .await?;
        drop(removal_probe);
        // 清理范围 = 请求节点的 pe 子树 ∪ 已删成员各自的 pe 子树。请求节点那一棵解根之前已经收过
        // （墓碑不动 `pe` / `pe_owner`），不再沿边重收一遍；只有已删成员名下的还要现展开。
        let relate_probe = crate::bench_probe::stage("delete.inst_relate_subtree");
        let mut cleanup = subtree.clone();
        if !deleted_members.is_empty() {
            let mut covered = subtree
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>();
            let mut under_members =
                crate::data_interface::helper::collect_pe_subtree_refnos_durable(&deleted_members)
                    .await
                    .map_err(|e| anyhow::anyhow!("collect deleted PE subtree failed: {e}"))?
                    .into_iter()
                    .filter(|refno| covered.insert(*refno))
                    .collect::<Vec<_>>();
            under_members.sort_by_cached_key(RefnoEnum::to_string);
            cleanup.extend(under_members);
        }
        crate::data_interface::helper::delete_inst_relate_elements(cleanup, 300).await?;
        drop(relate_probe);

        // 库里没有逐根凭证行可删（`gen_root` 退役，ADR-079）：这些根在进程内账本上的那一条摘掉，
        // 别让「上一版成了」的记录把刚删掉的几何当成还在。
        for root in &lock_roots {
            if let Some(refno) = crate::data_interface::model_root_ledger::parse_root(root) {
                let dbnum = crate::data_interface::generation_root::refno_to_e3d(refno).dbno();
                crate::data_interface::model_root_ledger::forget_root(dbnum, refno);
            }
        }
        Ok(())
    }

    /// Ensure that `requested_refno` has a renderable model.
    ///
    /// A missing model is normalized through the shared generation-root policy,
    /// then generated once through the same backend path used by manual updates.
    ///
    /// `force` re-runs generation on a root that has already settled. Without it
    /// a root whose generation produced nothing drawable is reported as such
    /// rather than regenerated on every request.
    pub async fn ensure_model_generated(
        &self,
        requested_refno: RefnoEnum,
        force: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        let (root, root_noun) = resolve_generation_root(requested_refno).await?;
        self.ensure_exact_generation_root(requested_refno, root, &root_noun, force, true)
            .await
    }

    /// Generate a root that has already been resolved by the authoritative
    /// hierarchy source. Direct mode obtains this tuple from e3d-io and must not
    /// send it back through the Surreal owner-chain resolver, which can select a
    /// different (usually coarser) root.
    async fn ensure_exact_generation_root(
        &self,
        requested_refno: RefnoEnum,
        root: RefnoEnum,
        root_noun: &str,
        force: bool,
        align_rooms: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        // Detached producers must never lose an active transaction or frozen window.
        if super::batch_worker::active_data_window().is_some()
            || super::staging::write_context::active_staging_writes().is_some()
        {
            return self
                .ensure_exact_generation_root_inner(
                    requested_refno,
                    root,
                    root_noun,
                    force,
                    align_rooms,
                )
                .await;
        }
        static FLIGHTS: std::sync::OnceLock<
            super::generation_flight::Flights<OnDemandModelResult>,
        > = std::sync::OnceLock::new();
        let identity_probe = crate::bench_probe::span("root.source_identity_before");
        let version = generation_source_identity(root).await?;
        drop(identity_probe);
        let memory_scope = super::model_read_route::memory_only_scope();
        let key = format!(
            "{}|{}|{}|{}|{}|{:?}",
            self.db_option.project_name,
            self.db_option.mdb_name,
            root.to_pdms_str(),
            force,
            version,
            memory_scope
        );
        let manager = self.clone();
        let noun = root_noun.to_string();
        let future = FLIGHTS.get_or_init(Default::default).run(key, async move {
            let work =
                manager.ensure_exact_generation_root_inner(root, root, &noun, force, align_rooms);
            match memory_scope {
                Some(dbnum) => super::model_read_route::scope_memory_only(dbnum, work).await,
                None => work.await,
            }
        });
        let flight_probe = crate::bench_probe::span("root.flight");
        let mut result = tokio::time::timeout(std::time::Duration::from_secs(110), future)
            .await
            .map_err(|_| ModelGenerationInProgress {
                root_refno: root.to_pdms_str(),
            })??;
        drop(flight_probe);
        let _after_probe = crate::bench_probe::span("root.post_checks");
        // 两道后验失败都不是「正在后台生成」：生成已经完成，只是世界变了（源文件在生成期间前移）
        // 或判据说这根不算新。报成 `ModelGenerationInProgress` 会把这两种都藏在同一句 409 里
        // （2026-09-19 字典库会话位 0 那一桩就是这么被盖了一天）。
        anyhow::ensure!(
            generation_source_identity(root).await? == version,
            ModelStaleAfterGeneration {
                root_refno: root.to_pdms_str(),
                reason: "源文件版本在生成期间前移",
            }
        );
        let read_through = crate::options::data_face().is_read_through();
        let durable_cache_allowed = !read_through && crate::options::store_mode().is_durable();
        let receipt_or_durable_ok = match result.status {
            OnDemandModelStatus::Generated => memory_root_current(root, SessionRule::NotBehind).await?,
            _ if durable_cache_allowed => true,
            _ => memory_root_current(root, SessionRule::NotBehind).await?,
        };
        anyhow::ensure!(
            receipt_or_durable_ok,
            ModelStaleAfterGeneration {
                root_refno: root.to_pdms_str(),
                reason: "投影回执的模型目标核对不过，原因见日志 [模型目标核对]",
            }
        );
        result.requested_refno = requested_refno.to_pdms_str();
        Ok(result)
    }

    async fn ensure_exact_generation_root_inner(
        &self,
        requested_refno: RefnoEnum,
        root: RefnoEnum,
        root_noun: &str,
        force: bool,
        align_rooms: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        let rebuild_probe = crate::bench_probe::span("root.inner.reject_during_rebuild");
        crate::data_interface::model_rebuild::reject_ensure_during_rebuild(root).await?;
        drop(rebuild_probe);
        let root_refno = root.to_pdms_str();
        let _guard = try_generation_root(&root_refno)?;
        let cache_probe = crate::bench_probe::span("root.inner.cache_current");

        // 「只写内存」作用域（plan 2026-09-06 §8 R2）：这个库在 rocksdb 里还没准备好，模型面的
        // 状态只在进程内投影里——判「已可用」、数 renderable、都只问投影；durable pending 与
        // 初始化门一概不碰（它们都是持久层上的事）。判据本身在 `model_read_route`，这里只认
        // 作用域，不重拼。
        let memory_only = crate::data_interface::model_read_route::memory_only_scope().is_some();
        // Never report a partially-written model while another generation owns
        // this root. Once the lock is ours, a completed prior run is safe to reuse.
        // A durable credential survives restart, but /model/records serves the
        // process projection: a root only counts as cached once the projection holds it.
        // 两半各答各的（ADR-089 D1）：库级承诺（`generation_root_cache_current`：水位 / 目录落款 / 账本）答「到文件
        // 最新一版还新不新」，回执那一半只答「还是同一份文件、没落后」。此前回执半边也要会话等值，而窗口规划器的
        // `advance` 根回执留在 S（ADR-079 D3）——任何窗口落地后每个未触根都被判过期整根重算，E3D 每次登录写的 DBMDAT
        // 会话让这件事天天发生（GitHub #65）。读穿 / 只写内存形态问同一枚水位（D5）：听得到就按「没落后」判，
        // 水位行不在 / 没盖到 / 读不到就退回等值，不让任何库比从前更越权。
        let read_through = crate::options::data_face().is_read_through();
        let durable_cache_allowed = !read_through && crate::options::store_mode().is_durable();
        let cache_current = if memory_only || read_through {
            let promised = match generation_root_cache_current(&root_refno).await {
                Ok(hit) => Some(hit),
                Err(error) => {
                    log::debug!(
                        "[按需生成] 生成根 {root_refno} 的库级承诺读不到，回执按等值判: {error:#}"
                    );
                    None
                }
            };
            if durable_cache_allowed && promised == Some(true) {
                true
            } else {
                let rule = if promised == Some(true) {
                    SessionRule::NotBehind
                } else {
                    SessionRule::Exact
                };
                memory_root_current(root, rule).await?
            }
        } else {
            generation_root_cache_current(&root_refno).await?
                && (durable_cache_allowed
                    || memory_root_current(root, SessionRule::NotBehind).await?)
        };
        drop(cache_probe);
        if !force && cache_current {
            let _probe = crate::bench_probe::span("root.inner.cached_counts");
            let counts = counts_with_durable_fallback(&[root], durable_cache_allowed).await?;
            let line_count = line_count_with_durable_fallback(&[root], durable_cache_allowed).await?;
            let status = if counts.renderable == 0 && line_count > 0 {
                OnDemandModelStatus::AlreadyAvailable
            } else {
                cached_status(counts)
            };
            let mut result = describe(requested_refno, root, root_noun, status, counts, false);
            if line_count > 0 {
                result.model_available = true;
            }
            return Ok(result);
        }

        // Existing stable geometry stays readable during initialization, but a
        // miss must not create durable work or start generation before all data
        // phases (and the configured startup-wide model pass) have settled.
        // 只写内存的库不受这道门管：它既不造 durable 工作，也不是启动全量（R2）。
        if !memory_only {
            crate::data_interface::initialization_phase::require_model_generation()?;
        }

        // 不再先落 durable pending 行再生成（ADR-072 D5）：`/model/ensure` 是任务之外按根串行的
        // 第二个写者（ADR-071 D5），生成完就地合块落库、盖根凭证；进程在生成中途崩溃，这一根
        // 的凭证没盖，下一次点它（或该库任务的规划器按凭证缺口）照常重生成——没有第二本账要收。
        // 缓存命中已经在上面返回。只有真要生成时才对齐房间参照，避免每次
        // `/model/generate` 都付一遍文件版本探针。范围请求会先对齐一次再把
        // `align_rooms` 传 false，同一请求不重复探针。
        if align_rooms {
            let _probe = crate::bench_probe::span("root.inner.align_rooms");
            align_room_reference_before_generate(root).await;
        }
        let generate_probe = crate::bench_probe::span("root.inner.generate_unit_model");
        generate_unit_model(self, &root_refno).await?;
        drop(generate_probe);

        let counts = memory_counts(&[root]);
        let line_count = memory_line_count(&[root]);
        let status = if counts.renderable == 0 && line_count > 0 {
            OnDemandModelStatus::Generated
        } else {
            post_generation_status(counts)
        };
        let mut result = describe(requested_refno, root, root_noun, status, counts, true);
        if line_count > 0 {
            result.model_available = true;
        }
        Ok(result)
    }

    /// 确保一个树节点覆盖的**全部**生成根都与最新已应用数据一致。
    ///
    /// WORL/SITE/ZONE 等容器本身不是生成根，但它们是合法显示范围：先展开完整
    /// PE 子树，再按统一策略解析、排序和去重生成根。每个根仍走
    /// [`Self::ensure_model_generated`]，所以锁、durable pending、完成凭证和强制重跑
    /// 语义只有一份实现。
    pub async fn ensure_model_scope_generated(
        &self,
        requested_refno: RefnoEnum,
        force: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        let can_use_index = !crate::data_interface::task_registry::TaskRegistry::global()
            .has_running_data_batch()
            && requested_refno.is_valid()
            && requested_refno.is_latest();
        if can_use_index {
            match crate::data_interface::tree_idx::subtree_with_generation_context_on(
                &SUL_DB,
                requested_refno.refno(),
            )
            .await
            {
                Ok(Some(ctx)) => {
                    let mut subtree: Vec<RefnoEnum> =
                        ctx.subtree.into_iter().map(RefnoEnum::from).collect();
                    subtree.sort_by_key(RefnoEnum::to_string);
                    if subtree.is_empty() {
                        return self.ensure_model_generated(requested_refno, force).await;
                    }
                    let unit_types = configured_delivery_unit_types();
                    let roots =
                        crate::data_interface::generation_root::resolve_generation_roots_from_nodes(
                            crate::data_interface::helper::ReadVia::Durable,
                            &subtree,
                            &ctx.nodes,
                            &unit_types,
                        )
                        .await?
                        .into_iter()
                        .map(|(_, root)| root)
                        .collect();
                    return self
                        .ensure_model_scope_generated_from_roots(requested_refno, roots, force)
                        .await;
                }
                Ok(None) => {}
                Err(error) => {
                    log::warn!("[tree_idx] 范围生成合并取子树与解根失败，改走分步路: {error:#}");
                }
            }
        }
        let subtree =
            crate::data_interface::helper::collect_pe_subtree_refnos_durable(&[requested_refno])
                .await?
                .into_iter()
                .collect::<Vec<_>>();
        self.ensure_model_scope_generated_from_refnos(requested_refno, subtree, force)
            .await
    }

    /// Same scope semantics with a caller-supplied authoritative subtree. In
    /// direct mode the HTTP layer supplies this from e3d-io, so model display
    /// does not repeat the hierarchy read through SurrealDB.
    pub async fn ensure_model_scope_generated_from_refnos(
        &self,
        requested_refno: RefnoEnum,
        mut subtree: Vec<RefnoEnum>,
        force: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        subtree.sort_by_key(RefnoEnum::to_string);
        if subtree.is_empty() {
            return self.ensure_model_generated(requested_refno, force).await;
        }

        let unit_types = configured_delivery_unit_types();
        let mut roots = crate::data_interface::generation_root::resolve_generation_roots_durable(
            &subtree,
            &unit_types,
        )
        .await?;
        self.ensure_model_scope_generated_from_roots(requested_refno, roots, force)
            .await
    }

    /// 单根失败不再中止整片（2026-10-20 不全修复）：`force` 先把范围清成空，首错上抛
    /// 会留下「已删未重生」的半截状态。现在逐根记进 `failed_roots`、其余根照常跑完；
    /// 全部失败时才把首错原样上抛（`ensure_error` 按域分型照旧）。
    ///
    /// 进程级中断（issue #59）：摄入形态下先删后生成的范围在清理之前落一行持久留痕
    /// （`model_scope_regen`），全部根落盘之后才删；进程死在中途，下次启动就绪后以
    /// `force = false` 续跑。同一范围的 `force = false` 请求（客户端补齐、人再点一次）接手
    /// 那一行，成了一样删。
    pub async fn ensure_model_scope_generated_from_roots(
        &self,
        requested_refno: RefnoEnum,
        mut roots: Vec<crate::data_interface::generation_root::GenerationRoot>,
        force: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        roots.sort_by_key(|root| root.root.to_pdms_str());
        roots.dedup_by_key(|root| root.root);
        // 只写内存 / 读透的清理不删权威库，没有要留痕的洞。
        let durable_scope = crate::data_interface::model_read_route::memory_only_scope().is_none()
            && !crate::options::data_face().is_read_through();
        let pending = match (durable_scope, force) {
            (true, true) => Some(model_scope_regen::begin(requested_refno, roots.len()).await?),
            (true, false) => model_scope_regen::adopt(requested_refno),
            (false, _) => None,
        };
        let outcome = self.regenerate_scope(requested_refno, roots, force).await;
        if let Some(run) = pending {
            model_scope_regen::settle(run, outcome.as_ref()).await;
        }
        outcome
    }

    /// [`Self::ensure_model_scope_generated_from_roots`] 的本体：`force` 先删整个请求范围，再逐根生成。
    async fn regenerate_scope(
        &self,
        requested_refno: RefnoEnum,
        roots: Vec<crate::data_interface::generation_root::GenerationRoot>,
        force: bool,
    ) -> anyhow::Result<OnDemandModelResult> {
        // 从进门到出门都算「在用生成输入」：先删要二十多秒，中途不让闲时释放把上一次用过的输入放掉。
        let _generating = crate::fast_model::model_idle_release::hold();
        if force {
            // 先删后生成（见 `clear_model_scope`）。放在解根之后、逐根加锁之前：清理自己拿
            // 根锁 / 库级锁，范围内有根正在生成就按「正在后台生成」回，不与它抢。
            // 连几何一起清（2026-10-22）：马上就重新生成，这片范围还在用的 `inst_geo` 行与 `.mesh`
            // 会被写回，旧键不留着占盘；单位几何与共享键的取舍见 `mesh_purge`。
            let _probe = crate::bench_probe::stage("scope.clear");
            self.clear_model_scope(requested_refno, &roots, ClearGeometry::Purge)
                .await?;
        }
        if roots.is_empty() {
            return self.ensure_model_generated(requested_refno, force).await;
        }
        crate::bench_probe::note(|| {
            format!(
                "regenerate_scope refno={} roots={} force={force}",
                requested_refno.to_pdms_str(),
                roots.len()
            )
        });

        let root_count = roots.len();
        let root_refnos = roots.iter().map(|root| root.root).collect::<Vec<_>>();
        let generation_roots = roots
            .iter()
            .map(|root| root.root.to_pdms_str())
            .collect::<Vec<_>>();
        let scope_noun = roots
            .iter()
            .find(|root| root.root == requested_refno)
            .map(|root| root.noun.clone())
            .unwrap_or_else(|| "SCOPE".to_owned());
        let mut tally = ScopeRootTally::default();
        let mut rooms_aligned = false;
        // 只写内存的库（plan 2026-09-06 §8 R2）：凭证与计数先看投影，RocksDB 介质下允许命中已落盘根。
        let memory_only = crate::data_interface::model_read_route::memory_only_scope().is_some();
        let read_through = crate::options::data_face().is_read_through();
        let durable_cache_allowed = !read_through && crate::options::store_mode().is_durable();
        let current_probe = crate::bench_probe::stage("scope.current_roots");
        let current_roots = if force {
            std::collections::HashSet::new()
        } else if memory_only || read_through {
            // 整批只借一次阻塞线程：一个作用域有几百个根，逐根 `spawn_blocking` 就是
            // 几百次调度往返，而每根要做的只是几次 stat。
            // 库级承诺盖到的根按「没落后」判，其余退回等值（ADR-089 D5）；水位读不到就是空集，全部等值。
            let promised = generation_roots_cache_current(&generation_roots)
                .await
                .unwrap_or_else(|error| {
                    log::debug!("[按需生成] 作用域的库级承诺读不到，回执按等值判: {error:#}");
                    std::collections::HashSet::new()
                });
            let pinned = pinned_data_window();
            let candidates = root_refnos.clone();
            let promised_for_blocking = promised.clone();
            let mut hits = tokio::task::spawn_blocking(move || {
                candidates
                    .into_iter()
                    .filter(|root| {
                        let rule = if promised_for_blocking.contains(&root.to_pdms_str()) {
                            SessionRule::NotBehind
                        } else {
                            SessionRule::Exact
                        };
                        memory_root_current_on_thread(*root, pinned, rule)
                    })
                    .map(|root| root.to_pdms_str())
                    .collect::<std::collections::HashSet<_>>()
            })
            .await?;
            if durable_cache_allowed {
                hits.extend(promised);
            }
            hits
        } else {
            generation_roots_cache_current(
                &roots
                    .iter()
                    .map(|root| root.root.to_pdms_str())
                    .collect::<Vec<_>>(),
            )
            .await?
        };
        drop(current_probe);
        let loop_probe = crate::bench_probe::stage("scope.root_loop");
        // 没命中的根攒起来一次交齐（见 `generate_scope_group`）；宽度写 0 就回到一根一根排队的老路。
        let batch_width = scope_batch_roots();
        let mut misses = Vec::new();
        for root in roots {
            // A scope can contain hundreds of delivery roots. Calling
            // `ensure_model_generated` for every cache hit would recount each
            // root's full instance subtree, then recount the whole requested
            // scope below. On AMS 1112 that quadratic read path exceeded the
            // HTTP worker's 120 s budget even though all 212 credentials were
            // current. A current credential is the authoritative cache hit;
            // only misses need the generation path and its per-root counts.
            // Under durable storage (RocksDB), a persisted root remains readable
            // via durable fallback after restart even when evicted from kv-mem.
            let current = current_roots.contains(&root.root.to_pdms_str())
                && (durable_cache_allowed
                    || match memory_root_current(root.root, SessionRule::NotBehind).await {
                        Ok(current) => current,
                        // 投影核对本身垮了（阻塞线程 join 失败等）不拦整片：照常进生成路径，
                        // 生成里的同一道核对会再裁一次，真坏就记进 `failed_roots`。
                        Err(error) => {
                            log::warn!(
                                "[按需生成] 生成根 {} 的投影核对失败，照常生成: {error:#}",
                                root.root.to_pdms_str()
                            );
                            false
                        }
                    });
            if current {
                tally.cached += 1;
                continue;
            }
            if !rooms_aligned {
                let _probe = crate::bench_probe::stage("scope.align_rooms");
                align_room_reference_before_generate(root.root).await;
                rooms_aligned = true;
            }
            if batch_width > 0 {
                misses.push(root);
                continue;
            }
            match self
                .ensure_exact_generation_root(root.root, root.root, &root.noun, force, false)
                .await
            {
                Ok(result) => tally.settled(&result),
                Err(error) => tally.failed(requested_refno, &root, error, force),
            }
        }
        // 批量入口一次只收一个库的根；范围里的根已按 refno 排好，同库的本来就挨着。
        let mut start = 0;
        while start < misses.len() {
            let dbnum =
                crate::data_interface::generation_root::refno_to_e3d(misses[start].root).dbno();
            let mut end = start + 1;
            while end < misses.len()
                && end - start < batch_width
                && crate::data_interface::generation_root::refno_to_e3d(misses[end].root).dbno()
                    == dbnum
            {
                end += 1;
            }
            self.generate_scope_group(
                requested_refno,
                &misses[start..end],
                force,
                durable_cache_allowed,
                &mut tally,
            )
            .await;
            start = end;
        }
        drop(loop_probe);
        let (cached_root_count, generated_root_count, generated_root_refnos, failed_roots) =
            tally.into_counts(requested_refno, root_count)?;

        let counts_probe = crate::bench_probe::stage("scope.counts");
        let counts = counts_with_durable_fallback(&root_refnos, durable_cache_allowed).await?;
        drop(counts_probe);
        let lines_probe = crate::bench_probe::stage("scope.line_count");
        let line_count =
            line_count_with_durable_fallback(&root_refnos, durable_cache_allowed).await?;
        drop(lines_probe);
        crate::bench_probe::note(|| {
            format!(
                "regenerate_scope done cached={cached_root_count} generated={generated_root_count} failed={} records={} lines={line_count}",
                failed_roots.len(),
                counts.renderable
            )
        });
        crate::bench_probe::dump("regenerate_scope");
        let has_renderable = counts.renderable > 0 || line_count > 0;
        let status = if !has_renderable {
            OnDemandModelStatus::NoRenderableGeometry
        } else if generated_root_count > 0 {
            OnDemandModelStatus::Generated
        } else {
            OnDemandModelStatus::AlreadyAvailable
        };
        // 只写内存的库还没摄入 `pe`，noun 只能从根名单里来（与读透同一条路）。
        let noun = if memory_only || crate::options::data_face().is_read_through() {
            scope_noun
        } else {
            aios_core::get_pe(requested_refno)
                .await?
                .map_or_else(|| "SCOPE".to_owned(), |pe| pe.noun)
        };
        Ok(OnDemandModelResult {
            requested_refno: requested_refno.to_pdms_str(),
            generation_root: requested_refno.to_pdms_str(),
            generation_root_noun: noun,
            status,
            model_available: has_renderable,
            model_instance_count: counts.renderable,
            generated_instance_count: counts.written,
            generation_root_count: root_count,
            generation_roots,
            cached_root_count,
            generated_root_count,
            generated_root_refnos,
            failed_root_count: failed_roots.len(),
            failed_roots,
        })
    }

    /// 范围里没命中的一组根（同一个库）一次交给批量入口 `generate_roots_report`，不再一根一根排队。
    ///
    /// 逐根排队时每一根都单独建一个生成服务、把自己当成一批交出去、再开一次设计文件办目录依赖：
    /// 批量入口里的常驻 worker 每次只领得到一根，并发用不上。7997 最大的 SITE（1541 根）实测这一段 102 s，
    /// 同一批根一次交齐只要几秒。
    ///
    /// 逐根的结局与 [`Self::ensure_exact_generation_root`] 同一口径：
    /// - 根锁逐个 try-lock，被占的那几根点名成「正在后台生成」，不排队，其余照常；
    /// - 生成入口整个报错（初始化门、源文件读不开……）是全组同一个错，逐根点名、类型留给第一根；
    /// - 入口点名失败的根只记它自己，不拦同组别的根；
    /// - 生成期间源文件前移、或回执核对不过，按「刚生成完就被判成不是最新」报。
    ///
    /// 根锁攥到这一组结完账为止。
    async fn generate_scope_group(
        &self,
        requested_refno: RefnoEnum,
        group: &[crate::data_interface::generation_root::GenerationRoot],
        force: bool,
        durable_cache_allowed: bool,
        tally: &mut ScopeRootTally,
    ) {
        let _probe = crate::bench_probe::span("scope.group");
        let mut owned = Vec::with_capacity(group.len());
        let mut guards = Vec::with_capacity(group.len());
        for root in group {
            if let Err(error) =
                crate::data_interface::model_rebuild::reject_ensure_during_rebuild(root.root).await
            {
                tally.failed(requested_refno, root, error, force);
                continue;
            }
            match try_generation_root(&root.root.to_pdms_str()) {
                Ok(guard) => {
                    owned.push(root);
                    guards.push(guard);
                }
                Err(busy) => tally.failed(requested_refno, root, busy.into(), force),
            }
        }
        let Some(first) = owned.first().map(|root| root.root) else {
            return;
        };
        // 一组根在同一个库、同一份源文件里，身份问一次。
        let version = match generation_source_identity(first).await {
            Ok(version) => version,
            Err(error) => {
                tally.group_failed(requested_refno, &owned, error, force);
                return;
            }
        };
        let root_refnos = owned
            .iter()
            .map(|root| root.root.to_pdms_str())
            .collect::<Vec<_>>();
        let generate_probe = crate::bench_probe::span("scope.group.generate");
        let report =
            crate::data_interface::model_refresh::ModelRefreshPolicy::generate_roots_report(
                self,
                &root_refnos,
                None,
            )
            .await;
        drop(generate_probe);
        let report = match report {
            Ok(report) => report,
            Err(error) => {
                tally.group_failed(requested_refno, &owned, error, force);
                return;
            }
        };
        let _settle_probe = crate::bench_probe::span("scope.group.settle");
        // 两道后验与逐根那条路相同，都不是「正在后台生成」：生成已经完成，只是世界变了。
        match generation_source_identity(first).await {
            Ok(now) if now == version => {}
            Ok(_) => {
                for root in &owned {
                    tally.failed(
                        requested_refno,
                        root,
                        ModelStaleAfterGeneration {
                            root_refno: root.root.to_pdms_str(),
                            reason: "源文件版本在生成期间前移",
                        }
                        .into(),
                        force,
                    );
                }
                return;
            }
            Err(error) => {
                tally.group_failed(requested_refno, &owned, error, force);
                return;
            }
        }
        let failures = report
            .failures
            .into_iter()
            .map(|failure| (failure.root, failure.error))
            .collect::<std::collections::HashMap<_, _>>();
        // 回执核对要做文件 stat：整组只借一次阻塞线程。
        let pinned = pinned_data_window();
        let candidates = owned.iter().map(|root| root.root).collect::<Vec<_>>();
        let receipts_current = match tokio::task::spawn_blocking(move || {
            candidates
                .into_iter()
                .filter(|root| memory_root_current_on_thread(*root, pinned, SessionRule::NotBehind))
                .collect::<std::collections::HashSet<_>>()
        })
        .await
        {
            Ok(current) => current,
            Err(error) => {
                tally.group_failed(requested_refno, &owned, error.into(), force);
                return;
            }
        };
        for (root, root_refno) in owned.iter().zip(&root_refnos) {
            if let Some(error) = failures.get(root_refno) {
                tally.failed(
                    requested_refno,
                    root,
                    anyhow::anyhow!(
                        "e3d-model generation failed for 1 root(s): {root_refno}: {error}"
                    ),
                    force,
                );
                continue;
            }
            let counts = memory_counts(&[root.root]);
            let line_count = memory_line_count(&[root.root]);
            let status = if counts.renderable == 0 && line_count > 0 {
                OnDemandModelStatus::Generated
            } else {
                post_generation_status(counts)
            };
            let receipt_ok = match status {
                OnDemandModelStatus::Generated => receipts_current.contains(&root.root),
                _ if durable_cache_allowed => true,
                _ => receipts_current.contains(&root.root),
            };
            if !receipt_ok {
                tally.failed(
                    requested_refno,
                    root,
                    ModelStaleAfterGeneration {
                        root_refno: root_refno.clone(),
                        reason: "投影回执的模型目标核对不过，原因见日志 [模型目标核对]",
                    }
                    .into(),
                    force,
                );
                continue;
            }
            let mut result = describe(root.root, root.root, &root.noun, status, counts, true);
            if line_count > 0 {
                result.model_available = true;
            }
            tally.settled(&result);
        }
        drop(guards);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelGenerationInProgress {
    pub root_refno: String,
}

impl std::fmt::Display for ModelGenerationInProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "生成根 {} 正在后台生成", self.root_refno)
    }
}

impl std::error::Error for ModelGenerationInProgress {}

/// 按需生成**已经跑完**，后验却说这根不是最新：源文件在生成期间前移，或投影回执的模型目标
/// 核对不过。与 [`ModelGenerationInProgress`]（还有人在生成 / 等超时）是两回事——客户端同样
/// 该重试，但排障时要能一眼分开。HTTP 面照旧映射 409。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStaleAfterGeneration {
    pub root_refno: String,
    pub reason: &'static str,
}

impl std::fmt::Display for ModelStaleAfterGeneration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "生成根 {} 刚生成完就被判成不是最新：{}",
            self.root_refno, self.reason
        )
    }
}

impl std::error::Error for ModelStaleAfterGeneration {}

pub(super) fn try_generation_root(
    root_refno: &str,
) -> Result<tokio::sync::OwnedMutexGuard<()>, ModelGenerationInProgress> {
    generation_root_lock(root_refno)
        .try_lock_owned()
        .map_err(|_| ModelGenerationInProgress {
            root_refno: root_refno.to_string(),
        })
}

/// 环境变量名：范围按需生成一次交给批量入口的根数上限（[`scope_batch_roots`]）。
pub const SCOPE_BATCH_ROOTS_ENV: &str = "AIOS_ON_DEMAND_SCOPE_BATCH_ROOTS";

/// 缺省一组最多 2048 根。7997 最大的 SITE（1541 根）整个装进一组，生成中内存峰值 1.3 GB（工具形态实测）；
/// 再大的范围按这个宽度切成几组，一组结完账才交下一组，在算的东西不随范围无限长大。
const DEFAULT_SCOPE_BATCH_ROOTS: usize = 2048;

/// 取值规则：没设、空白、认不出的值 → 缺省；`0` → 不攒批，回到一根一根排队（回退开关）。
fn scope_batch_roots_from(raw: Option<&str>) -> usize {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<usize>().ok())
        .unwrap_or(DEFAULT_SCOPE_BATCH_ROOTS)
}

/// 范围按需生成（[`AiosDBManager::generate_scope_group`]）一组交多少根。进程启动后读一次。
fn scope_batch_roots() -> usize {
    static WIDTH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WIDTH.get_or_init(|| {
        scope_batch_roots_from(std::env::var(SCOPE_BATCH_ROOTS_ENV).ok().as_deref())
    })
}

/// 范围生成的逐根结局（2026-10-20 不全修复）：一根失败只点名进 `failed`、不中止整片——`force` 已先把
/// 范围清成空，首错上抛会把「已删未重生」的半截状态留给用户。`first_failure` 留住首错的 anyhow 链：
/// 全灭时原样抛回，`ensure_error` 照样分型。
#[derive(Debug, Default)]
struct ScopeRootTally {
    cached: usize,
    generated: usize,
    generated_roots: Vec<String>,
    failed: Vec<ScopeRootFailure>,
    first_failure: Option<anyhow::Error>,
}

impl ScopeRootTally {
    fn settled(&mut self, result: &OnDemandModelResult) {
        match result.status {
            OnDemandModelStatus::Generated => self.generated += 1,
            OnDemandModelStatus::AlreadyAvailable | OnDemandModelStatus::NoRenderableGeometry => {
                self.cached += 1
            }
        }
        self.generated_roots
            .extend(result.generated_root_refnos.iter().cloned());
    }

    /// `forced`：这一轮是强制重生成，它刚把这片范围删过，这一根此刻没有模型。它不可重试的失败
    /// 记进账本（`Failed`，同一错误连败照 ISSUE-029 判死）：下一窗并进 regen、一致性判决数它「还在赶」。
    /// 可重试的不记——根锁被占、初始化门这些与这根坏不坏无关。`force = false` 的补齐轮次（客户端
    /// 续跑、接手留痕、启动续跑）也不记：同一次点击里它们会把同一根反复重试，记了会在几秒内把
    /// 连败数抬到判死线。
    fn failed(
        &mut self,
        requested_refno: RefnoEnum,
        root: &crate::data_interface::generation_root::GenerationRoot,
        error: anyhow::Error,
        forced: bool,
    ) {
        let rendered = format!("{error:#}");
        let retryable = root_failure_is_retryable(&error);
        self.failed_as(requested_refno, root, rendered, retryable, forced);
        if self.first_failure.is_none() {
            self.first_failure = Some(error);
        }
    }

    /// [`Self::failed`] 的记账那一半，错误已经渲成文字、可否重试已经判好。一组根被同一个错误拦下时用
    /// （[`Self::group_failed`]）：`anyhow::Error` 不能克隆，各根只带它的文字和同一个判决进来，
    /// 带类型的那一个由调用方留作首错。
    fn failed_as(
        &mut self,
        requested_refno: RefnoEnum,
        root: &crate::data_interface::generation_root::GenerationRoot,
        rendered: String,
        retryable: bool,
        forced: bool,
    ) {
        log::error!(
            "[按需生成] 范围 {} 内生成根 {} 失败（retryable={}），继续其余根: {}",
            requested_refno.to_pdms_str(),
            root.root.to_pdms_str(),
            retryable,
            rendered
        );
        if forced && !retryable {
            let dbnum = crate::data_interface::generation_root::refno_to_e3d(root.root).dbno();
            crate::data_interface::model_root_ledger::record_failed(
                dbnum, root.root, &root.noun, 0, &rendered,
            );
        }
        self.failed.push(ScopeRootFailure {
            generation_root: root.root.to_pdms_str(),
            error: rendered,
            retryable,
        });
    }

    /// 同一个错误拦下了整组根：逐根点名，记同一句话、同一个判决；带类型的错误本身留作首错
    /// （全灭时上抛的就是它，HTTP 面还分得出类型）。
    fn group_failed(
        &mut self,
        requested_refno: RefnoEnum,
        roots: &[&crate::data_interface::generation_root::GenerationRoot],
        error: anyhow::Error,
        forced: bool,
    ) {
        if roots.is_empty() {
            return;
        }
        let rendered = format!("{error:#}");
        let retryable = root_failure_is_retryable(&error);
        for root in roots {
            self.failed_as(requested_refno, root, rendered.clone(), retryable, forced);
        }
        if self.first_failure.is_none() {
            self.first_failure = Some(error);
        }
    }

    /// 全灭 = 整个请求失败：与旧的「首错中止」同一口径上抛首错（根锁冲突仍是 409、初始化门仍是 409、
    /// 上游故障仍是它自己的码），失败点名跟着错误日志走。部分失败 = 200 回执点名 `failed_roots`，
    /// 客户端补齐。返回 `(命中, 生成, 实际生成的根, 失败点名)`。
    fn into_counts(
        self,
        requested_refno: RefnoEnum,
        root_count: usize,
    ) -> anyhow::Result<(usize, usize, Vec<String>, Vec<ScopeRootFailure>)> {
        if root_count > 0 && self.failed.len() == root_count {
            return Err(self.first_failure.unwrap_or_else(|| {
                anyhow::anyhow!(
                    "范围 {} 的 {root_count} 个生成根全部失败",
                    requested_refno.to_pdms_str()
                )
            }));
        }
        Ok((
            self.cached,
            self.generated,
            self.generated_roots,
            self.failed,
        ))
    }
}

/// 重发同一请求有没有意义（`ScopeRootFailure::retryable`，也是账本记不记、启动续跑再不再试的判据）：
/// 与 HTTP 面判成 409 冲突、或带 `Retry-After` 的 503 的那几类同一口径（`handlers::ensure_error` /
/// `ApiError::from_domain`）——根锁被占、刚生成完被判过期、初始化门、房间参照模型在建、写后台不收、
/// 依赖库还在入库或读不开。
pub fn root_failure_is_retryable(error: &anyhow::Error) -> bool {
    use crate::data_interface::batch_scheduler::{DbnumIngestState, dbnum_ingest_state};
    use crate::data_interface::direct_store::DirectStoreError;

    fn caused_by<T: std::error::Error + Send + Sync + 'static>(error: &anyhow::Error) -> bool {
        error.downcast_ref::<T>().is_some()
            || error
                .chain()
                .any(|cause| cause.downcast_ref::<T>().is_some())
    }
    caused_by::<ModelGenerationInProgress>(error)
        || caused_by::<ModelStaleAfterGeneration>(error)
        || caused_by::<super::initialization_phase::InitializationNotReady>(error)
        || caused_by::<crate::fast_model::model_memory_store::OverlayRejected>(error)
        || error.chain().any(|cause| {
            cause
                .to_string()
                .starts_with(crate::fast_model::room_resident::RESIDENT_MODEL_UPDATING)
                || match cause.downcast_ref::<DirectStoreError>() {
                    Some(DirectStoreError::Session { .. }) => true,
                    Some(DirectStoreError::NoFileForDbnum { dbnum }) => {
                        !matches!(dbnum_ingest_state(*dbnum as u32), DbnumIngestState::Settled)
                    }
                    _ => false,
                }
                || matches!(
                    cause.downcast_ref::<e3d_io::DbElementError>(),
                    Some(e3d_io::DbElementError::Open { .. })
                )
        })
}

/// Instances found for a subtree, split by whether the viewer can draw them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct InstanceCounts {
    written: usize,
    renderable: usize,
}

/// The outcomes that need no generation run. `written > 0` means generation has
/// already been here, so a subtree with nothing drawable stays that way until
/// the underlying geometry is fixed — regenerating it just burns the same
/// minutes again.
fn cached_status(counts: InstanceCounts) -> OnDemandModelStatus {
    if counts.renderable > 0 {
        OnDemandModelStatus::AlreadyAvailable
    } else {
        OnDemandModelStatus::NoRenderableGeometry
    }
}

/// 生成跑完之后的定性。
///
/// 与 [`settled_status`] 的区别全在 `written == 0` 上：**生成之前**它只说明"还没
/// 人来生成过"，得去跑一趟；**生成之后**它说明这份数据本来就是空的（无子件的
/// BRAN、纯作层级用的 STRU）。
///
/// 这里曾经对 `written == 0` 抛 500。那违反 API 契约（§4.5）：空是数据的终局不是
/// 服务故障，报 5xx 只会让前端把"本来就空"当成故障反复重试，而底下的数据不变，
/// 重发拿到的还是同一个空结果。空与不可画二者对客户端是同一件事——没得画——所以
/// 归到同一个状态，实例数照样在 `generated_instance_count` 里如实回报。
fn post_generation_status(counts: InstanceCounts) -> OnDemandModelStatus {
    if counts.renderable > 0 {
        OnDemandModelStatus::Generated
    } else {
        OnDemandModelStatus::NoRenderableGeometry
    }
}

/// 真要生成之前对齐常驻房间参照（ADR-073 D12）。缓存命中不走这里。
///
/// 重建换了代号就立刻扫房间债，与原先 HTTP 入口的行为相同；没换代则不出声。
async fn align_room_reference_before_generate(root: RefnoEnum) {
    if !crate::options::room_membership() {
        return;
    }
    let dbnum = crate::data_interface::generation_root::refno_to_e3d(root).dbno();
    if dbnum == 0 {
        return;
    }
    let refresh =
        crate::fast_model::model_db_adapter::refresh_room_reference_before_task(dbnum).await;
    if matches!(
        refresh,
        crate::fast_model::room_resident::RoomReferenceRefresh::Rebuilt {
            generation_changed: true,
            ..
        }
    ) {
        crate::data_interface::room_recompute::trigger_immediate_debt_sweep();
    }
}

fn describe(
    requested_refno: RefnoEnum,
    root: RefnoEnum,
    root_noun: &str,
    status: OnDemandModelStatus,
    counts: InstanceCounts,
    produced: bool,
) -> OnDemandModelResult {
    OnDemandModelResult {
        requested_refno: requested_refno.to_pdms_str(),
        generation_root: root.to_pdms_str(),
        generation_root_noun: root_noun.to_owned(),
        status,
        model_available: counts.renderable > 0,
        model_instance_count: counts.renderable,
        generated_instance_count: counts.written,
        generation_root_count: 1,
        generation_roots: vec![root.to_pdms_str()],
        cached_root_count: usize::from(status != OnDemandModelStatus::Generated),
        generated_root_count: usize::from(status == OnDemandModelStatus::Generated),
        generated_root_refnos: if produced {
            vec![root.to_pdms_str()]
        } else {
            Vec::new()
        },
        failed_root_count: 0,
        failed_roots: Vec::new(),
    }
}

/// Frozen-window and staging scopes are task-locals: they must be read on the calling
/// task, because they do not follow a closure onto a blocking thread.
fn pinned_data_window() -> bool {
    super::batch_worker::active_data_window().is_some()
        || super::staging::write_context::active_staging_writes().is_some()
}

/// 核对源文件身份要做文件 stat，不能占着 runtime 线程；判「窗口已钉」的那两个
/// task-local 由调用方在自己的任务上读好再传进来。`rule` 见 [`SessionRule`]（ADR-089 D1 / D5）。
async fn memory_root_current(root: RefnoEnum, rule: SessionRule) -> anyhow::Result<bool> {
    let pinned = pinned_data_window();
    Ok(
        tokio::task::spawn_blocking(move || memory_root_current_on_thread(root, pinned, rule))
            .await?,
    )
}

fn memory_root_current_on_thread(root: RefnoEnum, pinned_window: bool, rule: SessionRule) -> bool {
    crate::fast_model::e3d_model_service::parse_refno(&root.to_pdms_str())
        .ok()
        .and_then(|root| {
            crate::fast_model::model_memory_store::ModelMemoryStore::global().receipt(
                crate::fast_model::model_memory_store::ProjectionScope::Current,
                root,
            )
        })
        .is_some_and(|receipt| {
            // Frozen/task-local callers retain their pinned-window cache semantics.
            if pinned_window {
                return true;
            }
            receipt.model_target.as_ref().is_some_and(|target| {
                super::room_read_through::target_current_under(target, rule).unwrap_or_else(
                    |error| {
                        // 核对不了（文件 stat 不到、会话解不出）按过期处理，但要说出来：此前这一句被吞成
                        // 「正在后台生成」，日志里一行不剩。
                        println!(
                            "[模型目标核对] 生成根 {} 的目标核对不了，按过期处理: {error:#}",
                            root.to_pdms_str()
                        );
                        false
                    },
                )
            })
        })
}

async fn generation_source_identity(root: RefnoEnum) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || {
        let native = super::generation_root::refno_to_e3d(root);
        let version = super::model_source::root_source_version(native)?;
        cached_commit_token(&version.file)
    })
    .await?
}

/// 提交令牌只取决于源文件。文件戳没变就直接交上回读的那一份，不再每次打开文件、
/// 重算会话页摘要。戳变了（有人写进了新会话）立刻重捕，生成前后的比对仍然看得到。
fn cached_commit_token(file: &std::path::Path) -> anyhow::Result<String> {
    let meta = std::fs::metadata(file)
        .with_context(|| format!("stat 冻结源 {} 失败", file.display()))?;
    let stamp = (
        meta.len(),
        meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
    );
    let mut cache = COMMIT_TOKENS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((cached_stamp, token)) = cache.get(file) {
        if *cached_stamp == stamp {
            return Ok(token.clone());
        }
    }
    drop(cache);
    let source = super::frozen_source::FrozenSource::capture(file)?;
    let token = source.commit_token_json()?;
    let mut cache = COMMIT_TOKENS
        .get()
        .expect("commit token cache")
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.insert(file.to_path_buf(), (stamp, token.clone()));
    Ok(token)
}

static COMMIT_TOKENS: std::sync::OnceLock<
    std::sync::Mutex<
        std::collections::HashMap<
            std::path::PathBuf,
            ((u64, std::time::SystemTime), String),
        >,
    >,
> = std::sync::OnceLock::new();

/// 冷读行数按「库水位 + 这根账本会话 + 账本遗忘世代」缓存。三格不变，库上的几何行就不会变；
/// 任一格前进（整库追平、按需生成、删子树或清库）就重新数。
async fn cached_durable_renderable_count(root: RefnoEnum) -> anyhow::Result<usize> {
    let native = super::generation_root::refno_to_e3d(root);
    let dbnum = native.dbno();
    let model_sesno = crate::data_interface::dbnum_state::DbnumState::read(dbnum)
        .await?
        .map(|state| state.model_sesno)
        .unwrap_or(0);
    let ledger_sesno = crate::data_interface::model_root_ledger::entry(dbnum, root)
        .map(|entry| entry.source_end_sesno)
        .unwrap_or(0);
    let forget_epoch = crate::data_interface::model_root_ledger::forget_epoch();
    let key = (root.refno().0, model_sesno, ledger_sesno, forget_epoch);
    if let Some(hit) = DURABLE_COUNTS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .copied()
    {
        return Ok(hit);
    }
    let count =
        crate::fast_model::model_record_reader::durable_renderable_count(&SUL_DB, root).await?;
    DURABLE_COUNTS
        .get()
        .expect("durable count cache")
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, count);
    Ok(count)
}

static DURABLE_COUNTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<(u64, i32, i32, u64), usize>>,
> = std::sync::OnceLock::new();

fn memory_counts(roots: &[RefnoEnum]) -> InstanceCounts {
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    let mut ids = std::collections::HashSet::new();
    for root in roots {
        let Ok(root) = crate::fast_model::e3d_model_service::parse_refno(&root.to_pdms_str())
        else {
            continue;
        };
        ids.extend(
            store
                .records_of_root(
                    crate::fast_model::model_memory_store::ProjectionScope::Current,
                    root,
                )
                .into_iter()
                .map(|record| record.record_id),
        );
    }
    InstanceCounts {
        written: ids.len(),
        renderable: ids.len(),
    }
}

async fn counts_with_durable_fallback(
    roots: &[RefnoEnum],
    allow_durable: bool,
) -> anyhow::Result<InstanceCounts> {
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    let mut ids = std::collections::HashSet::new();
    let mut cold_roots = Vec::new();
    let mut seen_cold = std::collections::HashSet::new();
    for root in roots {
        let Ok(parsed) = crate::fast_model::e3d_model_service::parse_refno(&root.to_pdms_str())
        else {
            continue;
        };
        if store
            .receipt(
                crate::fast_model::model_memory_store::ProjectionScope::Current,
                parsed,
            )
            .is_some()
        {
            ids.extend(
                store
                    .records_of_root(
                        crate::fast_model::model_memory_store::ProjectionScope::Current,
                        parsed,
                    )
                    .into_iter()
                    .map(|record| record.record_id),
            );
        } else if allow_durable && seen_cold.insert(*root) {
            cold_roots.push(*root);
        }
    }
    let mut durable_total = 0usize;
    crate::bench_probe::note(|| {
        format!(
            "counts_with_durable_fallback roots={} cold_roots={}",
            roots.len(),
            cold_roots.len()
        )
    });
    for root in cold_roots {
        let _probe = crate::bench_probe::span("counts.durable_count_per_root");
        durable_total += cached_durable_renderable_count(root).await?;
    }
    let total = ids.len() + durable_total;
    Ok(InstanceCounts {
        written: total,
        renderable: total,
    })
}

fn memory_line_count(roots: &[RefnoEnum]) -> usize {
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        let Ok(parsed) = crate::fast_model::e3d_model_service::parse_refno(&root.to_pdms_str())
        else {
            continue;
        };
        for line in store.lines_of_root(
            crate::fast_model::model_memory_store::ProjectionScope::Current,
            parsed,
        ) {
            seen.insert(line.record_id);
        }
    }
    seen.len()
}

async fn line_count_with_durable_fallback(
    roots: &[RefnoEnum],
    allow_durable: bool,
) -> anyhow::Result<usize> {
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    let mut mem_ids = std::collections::HashSet::new();
    let mut cold = Vec::new();
    let mut seen_cold = std::collections::HashSet::new();
    for root in roots {
        let Ok(parsed) = crate::fast_model::e3d_model_service::parse_refno(&root.to_pdms_str())
        else {
            continue;
        };
        let lines = store.lines_of_root(
            crate::fast_model::model_memory_store::ProjectionScope::Current,
            parsed,
        );
        if !lines.is_empty()
            || store
                .receipt(
                    crate::fast_model::model_memory_store::ProjectionScope::Current,
                    parsed,
                )
                .is_some()
        {
            for line in lines {
                mem_ids.insert(line.record_id);
            }
        } else if allow_durable && seen_cold.insert(parsed) {
            cold.push(parsed);
        }
    }
    let mut durable_total = 0usize;
    crate::bench_probe::note(|| {
        format!(
            "line_count_with_durable_fallback roots={} cold_roots={}",
            roots.len(),
            cold.len()
        )
    });
    for parsed in cold {
        let _probe = crate::bench_probe::span("counts.durable_line_count_per_root");
        durable_total += crate::fast_model::line_rows::durable_scope_line_count(
            &crate::data_interface::staging::active_data_db(),
            parsed,
        )
        .await?;
    }
    Ok(mem_ids.len() + durable_total)
}

/// 解析不出生成根的两种缘由。调用方（HTTP 层）据此分型：客户端对着容器该做的事
/// （展开一层、逐个 ensure）与对着一个不存在的 refno 该做的事完全不同，混在一个
/// `internal` 里它无从判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnresolvableRoot {
    /// 库里没有这个构件。
    NotFound,
    /// WORL / SITE / ZONE 这类容器，按契约恒被拒绝做生成根。
    Container,
    /// 构件在、也不是容器，但生成根策略仍给不出根。
    NoRoot,
}

impl std::fmt::Display for UnresolvableRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("构件不存在"),
            Self::Container => f.write_str("容器不能做生成根，请展开一层后对子节点逐个 ensure"),
            Self::NoRoot => f.write_str("构件向上找不到任何合法生成根"),
        }
    }
}

impl std::error::Error for UnresolvableRoot {}

async fn resolve_generation_root(
    requested_refno: RefnoEnum,
) -> anyhow::Result<(RefnoEnum, String)> {
    let unit_types = configured_delivery_unit_types();
    if let Some(root) = resolve_live_element_generation_root(requested_refno, &unit_types).await? {
        return Ok((root.root, root.noun));
    }
    Err(
        anyhow::Error::new(unresolvable_reason(requested_refno).await).context(format!(
            "构件 {} 无法解析生成根",
            requested_refno.to_pdms_str()
        )),
    )
}

/// 分型只在失败之后跑，正常路径不多这一次查询。查询本身出错时按「不存在」报——
/// 同一条链路刚刚才读过这个构件，这时候读不到，最可能的解释就是它不在。
async fn unresolvable_reason(refno: RefnoEnum) -> UnresolvableRoot {
    match aios_core::get_pe(refno).await {
        Ok(Some(pe)) if is_coarse_hierarchy_noun(&pe.noun) => UnresolvableRoot::Container,
        Ok(Some(_)) => UnresolvableRoot::NoRoot,
        _ => UnresolvableRoot::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_status_is_stable_for_client_protocol() {
        let result = OnDemandModelResult {
            requested_refno: "16192/1".into(),
            generation_root: "16192/2".into(),
            generation_root_noun: "EQUI".into(),
            status: OnDemandModelStatus::Generated,
            model_available: true,
            model_instance_count: 3,
            generated_instance_count: 3,
            generation_root_count: 1,
            generation_roots: vec!["16192/2".into()],
            cached_root_count: 0,
            generated_root_count: 1,
            generated_root_refnos: Vec::new(),
            failed_root_count: 0,
            failed_roots: vec![],
        };
        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: OnDemandModelResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, result);
        assert!(
            !json.contains("generated_root_refnos"),
            "落盘名单不进响应 JSON: {json}"
        );
    }

    /// 缓存命中不列入「本次生成」；真正生成过的根（包括画不出来的终局）才列入，
    /// 供接口返回前只刷这一批。
    #[test]
    fn only_a_produced_root_is_listed_for_the_durable_flush() {
        let cached = describe(
            RefnoEnum::from("24384/1"),
            RefnoEnum::from("24384/1"),
            "EQUI",
            OnDemandModelStatus::AlreadyAvailable,
            InstanceCounts {
                written: 4,
                renderable: 4,
            },
            false,
        );
        assert!(cached.generated_root_refnos.is_empty());
        let produced = describe(
            RefnoEnum::from("24384/2"),
            RefnoEnum::from("24384/2"),
            "EQUI",
            OnDemandModelStatus::Generated,
            InstanceCounts {
                written: 4,
                renderable: 4,
            },
            true,
        );
        assert_eq!(produced.generated_root_refnos, vec!["24384/2".to_string()]);
        assert!(
            !serde_json::to_string(&produced)
                .unwrap()
                .contains("generated_root_refnos")
        );
    }

    /// 房间参照刷新和落盘确认只挂在真正生成的路径上：缓存命中在对齐之前返回，
    /// HTTP 入口不再无条件刷新，刷盘只吃 `generated_root_refnos`。
    #[test]
    fn a_cache_hit_skips_the_room_refresh_and_the_flush_names_only_produced_roots() {
        let source = include_str!("on_demand_model.rs");
        let inner = source
            .split_once("async fn ensure_exact_generation_root_inner(")
            .expect("inner")
            .1;
        let inner = &inner[..inner
            .find("\n    pub async fn ensure_model_scope_generated(")
            .expect("next method")];
        let cache_return = inner
            .find("cached_status(counts)")
            .expect("cache hit returns before generation");
        let align = inner
            .find("align_room_reference_before_generate(root)")
            .expect("a miss aligns the room reference");
        let generate = inner
            .find("generate_unit_model(")
            .expect("generation");
        assert!(
            cache_return < align && align < generate,
            "缓存命中必须在房间对齐之前返回，对齐必须早于生成"
        );
        let scope = source
            .split_once("async fn regenerate_scope(")
            .expect("scope")
            .1;
        let scope = &scope[..scope.find("\n    pub async fn ").unwrap_or(scope.len())];
        let scope_align = scope
            .find("align_room_reference_before_generate(root.root)")
            .expect("scope aligns once");
        let per_root = scope
            .find("ensure_exact_generation_root(root.root, root.root, &root.noun, force, false)")
            .expect("scope does not align again per root");
        assert!(scope_align < per_root);

        let handlers = include_str!("../../crates/aios-server/src/handlers/model_gen.rs");
        let http = handlers
            .split_once("pub async fn model_generate(")
            .expect("http generate")
            .1;
        let http = &http[..http.find("\npub async fn ").expect("next handler")];
        assert!(
            !http.contains("refresh_room_reference_before_task"),
            "缓存命中的 HTTP 入口不再先刷新房间参照"
        );
        assert!(
            http.contains("flush_newly_generated_roots(&result.generated_root_refnos)"),
            "只刷本次实际生成的根"
        );
        assert!(
            !http.contains("flush_roots("),
            "HTTP 入口不直接把 generation_roots 整表送去刷盘"
        );
        let identity = source
            .split_once("async fn generation_source_identity(")
            .expect("identity")
            .1;
        let identity = &identity[..identity.find("\nfn cached_commit_token(").expect("token cache")];
        assert!(
            identity.contains("cached_commit_token("),
            "缓存命中的版本比对走文件戳缓存，不每次重开源文件"
        );
        let token = source
            .split_once("fn cached_commit_token(")
            .expect("token")
            .1;
        let token = &token[..token.find("\nstatic COMMIT_TOKENS").expect("cache")];
        let stamp = token.find("cache.get(file)").expect("stamp hit");
        let capture = token.find("FrozenSource::capture(").expect("recapture");
        assert!(stamp < capture, "文件戳没变必须在重开文件之前返回");
    }

    #[tokio::test]
    async fn active_generation_root_is_rejected_instead_of_queued() {
        let lock = generation_root_lock("test/active-root");
        let _guard = lock.lock().await;
        assert!(matches!(
            try_generation_root("test/active-root"),
            Err(ModelGenerationInProgress { .. })
        ));
    }

    #[test]
    fn subtree_delete_locks_covered_generation_roots_but_deletes_the_requested_scope() {
        let source = include_str!("on_demand_model.rs");
        let discover = source
            .split_once("async fn collect_subtree_and_root_refnos_for_delete(")
            .expect("delete scope discovery helper must exist")
            .1
            .split_once("pub async fn delete_model_subtree(")
            .expect("delete model subtree service must follow discovery helper")
            .0;
        let fused_at = discover
            .find("subtree_with_generation_context_on(")
            .expect("delete must try fused tree_idx context first");
        let collect_at = discover
            .find("collect_pe_subtree_refnos_durable(&[requested_refno])")
            .expect("delete fallback must inspect the exact requested subtree for lock coverage");
        let resolve_at = discover
            .find("resolve_generation_roots_durable(")
            .expect("delete fallback must resolve every covered generation root");
        assert!(
            fused_at < collect_at && collect_at < resolve_at,
            "fused tree_idx path must precede fallback subtree/root steps: {discover}"
        );
        assert_eq!(
            discover
                .matches("collect_pe_subtree_refnos_durable(&[requested_refno])")
                .count(),
            1,
            "the requested subtree is walked once and reused by the cleanup: {discover}"
        );

        let body = source
            .split_once("pub async fn delete_model_subtree(")
            .expect("delete model subtree service must exist")
            .1
            .split_once("pub async fn ensure_model_generated(")
            .expect("ensure service must follow delete service")
            .0;

        let discover_at = body
            .find("collect_subtree_and_root_refnos_for_delete(")
            .expect("delete must discover subtree and covered roots first");
        let members_at = body.find("deleted_geometry_members_under_via(").expect(
            "children deleted with the request have no pe_owner edge; only anc still finds them",
        );
        // 这三步都读持久层，语句多时分到写道上（`helper::ReadVia::Durable`）：一个 SITE 是几百到上千句。
        assert!(
            body.contains("crate::data_interface::helper::ReadVia::Durable,"),
            "找已删成员也走持久层的大批量读: {body}"
        );
        let lock_at = body
            .find("let _removal = projection_removal::remove_subtree(")
            .expect(
                "the removal entry rejects roots with active generation and its locks stay held",
            );
        let delete_at = body
            .find("delete_inst_relate_elements(cleanup, 300)")
            .expect("cleanup must cover the requested subtree and its deleted members");
        let forget_at = body
            .find("model_root_ledger::forget_root(")
            .expect("deleted roots leave the process ledger");

        assert!(
            discover_at < members_at
                && members_at < lock_at
                && lock_at < delete_at
                && delete_at < forget_at,
            "scope discovery, root locking, and exact deletion must stay ordered; the tombstone drops the anc rows: {body}"
        );
        assert!(
            body.contains("let mut cleanup = subtree.clone();")
                && body.contains("collect_pe_subtree_refnos_durable(&deleted_members)")
                && body.contains("cleanup.extend(under_members);"),
            "the cleanup scope is the requested subtree plus the subtrees of the deleted members found under it and its roots: {body}"
        );
        assert!(
            body.contains("let member_scope = [roots.as_slice(), &[requested_refno]].concat();")
                && body.contains("&member_scope,"),
            "the tombstone drops every row under the roots, so deleted members are looked up under the roots too: {body}"
        );
        assert!(
            body.contains("tombstone: TombstoneSink::Database"),
            "摄入形态的墓碑直接写库: {body}"
        );
    }

    /// 右键「重新生成模型」= 先删后生成（2026-10-10 定）：`force` 在逐根加锁之前先清整个请求范围；
    /// 「只写内存」/ 读透走投影删法、不过初始化门、不碰 durable 权威库；摄入形态走带门的
    /// `delete_model_subtree`。不先清的话执行层会拿旧回执走「只重盖章」/「几何不动」的捷径。
    #[test]
    fn forced_regeneration_clears_the_requested_scope_before_generating() {
        let source = include_str!("on_demand_model.rs");
        let scope = source
            .split_once("pub async fn ensure_model_scope_generated_from_roots(")
            .expect("direct scope entry exists")
            .1
            .split_once("pub struct ModelGenerationInProgress")
            .expect("direct scope entry end exists")
            .0;
        let clear_at = scope
            .find("self.clear_model_scope(requested_refno, &roots, ClearGeometry::Purge)")
            .expect("force must clear the requested scope first, geometry included");
        let fallback_at = scope
            .find("ensure_model_generated(requested_refno, force)")
            .expect("single-root fallback exists");
        let generate_at = scope
            .find("ensure_exact_generation_root(")
            .expect("roots are generated after the clear");
        assert!(
            clear_at < fallback_at && clear_at < generate_at,
            "the clear must precede both the fallback and the per-root loop: {scope}"
        );

        let clear = source
            .split_once("pub async fn clear_model_scope(")
            .expect("clear helper exists")
            .1
            .split_once("pub async fn delete_model_subtree(")
            .expect("ingest delete follows the clear helpers")
            .0;
        assert!(clear.contains("memory_only_scope()"), "{clear}");
        assert!(clear.contains("is_read_through()"), "{clear}");
        assert!(
            clear.contains(".clear_projected_scope(requested_refno, roots, read_through)"),
            "memory-only / read-through clear the projection: {clear}"
        );
        assert!(
            clear.contains("self.delete_model_subtree(requested_refno)"),
            "{clear}"
        );
        assert!(
            !clear.contains("require_model_generation()"),
            "只写内存作用域不过初始化门，与同作用域下的生成路径同一口径: {clear}"
        );

        let removal = include_str!("projection_removal.rs");
        let database_sink = removal
            .split_once("async fn write_database_tombstone(")
            .expect("写库墓碑自成一个函数")
            .1
            .split_once("\n}")
            .expect("写库墓碑函数有结尾")
            .0;
        assert_eq!(
            removal.matches("SUL_DB").count(),
            database_sink.matches("SUL_DB").count(),
            "投影删法不碰 durable 权威库：删除入口只在摄入形态的写库墓碑里碰它: {removal}"
        );
        let projected = source
            .split_once("async fn clear_projected_scope(")
            .expect("projection clear exists")
            .1
            .split_once("pub async fn delete_model_subtree(")
            .expect("ingest delete follows the projection clear")
            .0;
        assert!(
            !projected.contains("TombstoneSink::Database"),
            "「只写内存」/ 读透不写库墓碑: {projected}"
        );
    }

    /// 范围清理只有一份实现（2026-10-10 清理模型计划 G1）：`DELETE /model/subtree` 与 `force = true` 都从
    /// `clear_model_scope` 进；三条删法都经删除入口 `projection_removal::remove_subtree`（先 try-lock 再删）。
    /// 投影两路从 `clear_projected_scope` 进，摄入形态的 `delete_model_subtree` 自己进、读透分支转给
    /// `clear_projected_scope`——此前那一支不先对生成根 try-lock，spec §4.5.1 写的「范围内有根正在生成
    /// 回 409」在读透形态不成立。
    #[test]
    fn scope_cleanup_has_exactly_one_implementation() {
        let source = include_str!("on_demand_model.rs");
        let production = source.split_once("#[cfg(test)]").expect("tests follow").0;
        assert_eq!(
            production
                .matches("projection_removal::remove_subtree(")
                .count(),
            2,
            "删除入口只有两处调用：投影两路的 clear_projected_scope 与摄入形态的 delete_model_subtree: {production}"
        );
        let delete = production
            .split_once("pub async fn delete_model_subtree(")
            .expect("delete exists")
            .1
            .split_once("pub async fn ensure_model_generated(")
            .expect("ensure follows")
            .0;
        assert!(
            delete.contains("return self.clear_projected_scope(requested_refno, &[], true).await;"),
            "读透分支转给 clear_projected_scope: {delete}"
        );
        assert!(
            !delete.contains("try_generation_root"),
            "摄入形态的根锁也归删除入口，不再自己拿: {delete}"
        );
    }

    #[test]
    fn availability_is_checked_only_after_the_generation_root_is_owned() {
        let source = include_str!("on_demand_model.rs");
        let body = source
            .split_once("pub async fn ensure_model_generated(")
            .expect("ensure entrypoint must exist")
            .1
            .split_once("#[derive(Debug, Clone, PartialEq, Eq)]")
            .expect("ensure implementation must end before its error type")
            .0;
        let lock_at = body
            .find("try_generation_root")
            .expect("ensure must own the generation root");
        let availability_at = body
            .find("generation_root_cache_current")
            .expect("ensure must validate the latest model completion credential");
        assert!(
            lock_at < availability_at,
            "a concurrent partial write must return busy instead of looking complete"
        );
    }

    /// A subtree that generated rows but nothing drawable must settle instead of
    /// asking for another generation run: that is the case the viewer hits on
    /// every single show of an EQUI whose only child is an ELCONN.
    #[test]
    fn generated_but_undrawable_settles_without_regenerating() {
        assert_eq!(
            cached_status(InstanceCounts {
                written: 1,
                renderable: 0
            }),
            OnDemandModelStatus::NoRenderableGeometry
        );
        assert_eq!(
            cached_status(InstanceCounts {
                written: 4,
                renderable: 2
            }),
            OnDemandModelStatus::AlreadyAvailable
        );
        assert_eq!(
            cached_status(InstanceCounts::default()),
            OnDemandModelStatus::NoRenderableGeometry
        );
    }

    /// 同一个 `written == 0`，在生成前后含义相反：生成前是「还没跑过，去跑」，
    /// 生成后是「跑过了，这份数据就是空的」。这里曾经把后者当成 500 内部错误，
    /// 7997 全量 sweep 里 22 个 STRU 根因此被反复当作服务故障重试。
    #[test]
    fn empty_unit_after_generation_is_terminal_not_an_error() {
        assert_eq!(
            cached_status(InstanceCounts::default()),
            OnDemandModelStatus::NoRenderableGeometry
        );
        assert_eq!(
            post_generation_status(InstanceCounts::default()),
            OnDemandModelStatus::NoRenderableGeometry
        );
        assert_eq!(
            post_generation_status(InstanceCounts {
                written: 3,
                renderable: 0
            }),
            OnDemandModelStatus::NoRenderableGeometry
        );
        assert_eq!(
            post_generation_status(InstanceCounts {
                written: 3,
                renderable: 3
            }),
            OnDemandModelStatus::Generated
        );
    }

    /// HTTP 层靠 `downcast_ref` 分型，所以缘由必须活着穿过 `anyhow` 链——
    /// 把 `Error::new(..).context(..)` 写成 `anyhow!(..)` 就会把它丢掉，
    /// 而那样丢了也照样编译、照样返回 500，没人会发现。
    #[test]
    fn unresolvable_reason_survives_the_anyhow_chain() {
        let error = anyhow::Error::new(UnresolvableRoot::Container)
            .context("构件 24384/22400 无法解析生成根");
        assert_eq!(
            error.downcast_ref::<UnresolvableRoot>(),
            Some(&UnresolvableRoot::Container)
        );
        let rendered = format!("{error:#}");
        assert!(rendered.contains("24384/22400"), "{rendered}");
        assert!(rendered.contains("展开一层"), "{rendered}");
    }

    /// `NoRenderableGeometry` is not "available": the viewer has nothing to draw
    /// and must not report the element as shown.
    #[test]
    fn undrawable_result_is_not_reported_as_available() {
        let result = describe(
            RefnoEnum::from("24384/24882"),
            RefnoEnum::from("24384/24882"),
            "EQUI",
            OnDemandModelStatus::NoRenderableGeometry,
            InstanceCounts {
                written: 1,
                renderable: 0,
            },
            false,
        );
        assert!(!result.model_available);
        assert!(result.generated_root_refnos.is_empty());
        assert_eq!(result.model_instance_count, 0);
        assert_eq!(result.generated_instance_count, 1);
    }

    /// Without project overrides the on-demand path must still recover the
    /// delivery units the viewer asks for most often.
    #[test]
    fn default_units_include_required_types() {
        let units = crate::data_interface::generation_root::resolve_delivery_unit_types(&[]);
        for required in ["BRAN", "HANG", "SUPPO", "EQUI"] {
            assert!(units.iter().any(|unit| unit == required));
        }
    }

    /// Live recovery probe for the configured local SurrealDB/E3D dataset.
    ///
    /// Prepare a target without `inst_relate`, set
    /// `AIOS_ON_DEMAND_TEST_REFNO=24384/24777`, then run this ignored test.
    #[tokio::test]
    #[ignore = "requires the configured local SurrealDB and parsed E3D project"]
    async fn live_generates_a_missing_model() {
        let refno =
            std::env::var("AIOS_ON_DEMAND_TEST_REFNO").expect("set AIOS_ON_DEMAND_TEST_REFNO");
        let refno = RefnoEnum::from(refno.as_str());
        assert!(refno.is_valid(), "invalid test refno");

        aios_core::init_test_surreal()
            .await
            .expect("connect to local SurrealDB");
        let manager = AiosDBManager::init_form_config()
            .await
            .expect("initialize local database manager");
        let result = manager
            .ensure_model_generated(refno, false)
            .await
            .expect("generate missing model");

        assert!(result.model_available);
        assert!(result.model_instance_count > 0);
        if let Ok(expected) = std::env::var("AIOS_ON_DEMAND_EXPECT_ROOT_NOUN") {
            assert_eq!(result.generation_root_noun, expected);
        }
        if let Ok(expected) = std::env::var("AIOS_ON_DEMAND_EXPECT_ROOT") {
            assert_eq!(result.generation_root, expected);
        }
    }

    /// 初始化门排在「复用已有模型」之后、生成之前；生成前不再落 durable pending 行
    /// （ADR-072 D5），生成完也没有 pending 行要收口。
    #[test]
    fn initialization_gate_precedes_generation_but_follows_existing_model_reuse() {
        let source = include_str!("on_demand_model.rs");
        let body = source
            .split_once("pub async fn ensure_model_generated(")
            .expect("ensure_model_generated exists")
            .1
            .split_once("pub struct ModelGenerationInProgress")
            .expect("ensure_model_generated end exists")
            .0;
        let reuse = body.find("generation_root_cache_current").unwrap();
        let gate = body.find("require_model_generation()").unwrap();
        let generate = body.find("generate_unit_model(self, &root_refno)").unwrap();
        assert!(reuse < gate && gate < generate);
        for retired in ["ensure_regen_pending_current", "settle_regen_work"] {
            assert!(!body.contains(retired), "pending 行不得回来 `{retired}`");
        }
    }

    #[test]
    fn direct_scope_does_not_reresolve_an_e3dio_generation_root_through_db() {
        let source = include_str!("on_demand_model.rs");
        let body = source
            .split_once("pub async fn ensure_model_scope_generated_from_roots(")
            .expect("direct scope entry exists")
            .1
            .split_once("pub struct ModelGenerationInProgress")
            .expect("direct scope entry end exists")
            .0;
        assert!(body.contains("ensure_exact_generation_root("));
        assert!(!body.contains("ensure_model_generated(root.root"));
    }

    fn sample_result(root: &str, status: OnDemandModelStatus, produced: bool) -> OnDemandModelResult {
        describe(
            RefnoEnum::from(root),
            RefnoEnum::from(root),
            "EQUI",
            status,
            InstanceCounts {
                written: 1,
                renderable: usize::from(status == OnDemandModelStatus::Generated),
            },
            produced,
        )
    }

    /// 测试用生成根都落在 dbnum 6911（`word0 < 0x2000` 时 dbnum 就是 `word0`），不与别的测试共用账本页。
    fn scope_root(id: u32, noun: &str) -> crate::data_interface::generation_root::GenerationRoot {
        crate::data_interface::generation_root::GenerationRoot {
            root: aios_core::RefU64::from_two_nums(6911, id).into(),
            noun: noun.into(),
            name: String::new(),
            kind: crate::data_interface::generation_root::GenerationRootKind::DeliveryUnit,
        }
    }

    fn in_progress(root: &str) -> anyhow::Error {
        anyhow::Error::new(ModelGenerationInProgress {
            root_refno: root.into(),
        })
    }

    /// 范围里一根失败不拦其余根：部分失败仍是成功回执，失败根逐个点名、各带可不可重试。
    #[test]
    fn a_partially_failed_scope_still_answers_and_names_the_failed_roots() {
        let requested = RefnoEnum::from("6911/1");
        let mut tally = ScopeRootTally::default();
        tally.settled(&sample_result(
            "6911/9",
            OnDemandModelStatus::Generated,
            true,
        ));
        tally.settled(&sample_result(
            "6911/10",
            OnDemandModelStatus::NoRenderableGeometry,
            true,
        ));
        tally.failed(
            requested,
            &scope_root(11, "BRAN"),
            anyhow::anyhow!("几何坏了"),
            false,
        );
        tally.failed(
            requested,
            &scope_root(12, "EQUI"),
            in_progress("6911/12").context("生成根 6911/12"),
            false,
        );
        let (cached, generated, produced, failed) = tally
            .into_counts(requested, 4)
            .expect("部分失败仍回成功回执");
        assert_eq!((cached, generated), (1, 1));
        assert_eq!(produced, vec!["6911/9".to_string(), "6911/10".to_string()]);
        assert_eq!(
            failed
                .iter()
                .map(|failure| (failure.generation_root.as_str(), failure.retryable))
                .collect::<Vec<_>>(),
            vec![("6911/11", false), ("6911/12", true)]
        );
        assert_eq!(failed[0].error, "几何坏了");
    }

    /// 全灭 = 整个请求失败，首错原样上抛：HTTP 面靠 `downcast_ref` 分型（根锁冲突仍是 409）。
    /// 全是命中、或一根都不用跑，都不是「全灭」。
    #[test]
    fn an_all_failed_scope_rethrows_the_first_failure_with_its_type() {
        let requested = RefnoEnum::from("6911/2");
        let mut tally = ScopeRootTally::default();
        tally.failed(
            requested,
            &scope_root(21, "BRAN"),
            in_progress("6911/21"),
            false,
        );
        tally.failed(
            requested,
            &scope_root(22, "BRAN"),
            anyhow::anyhow!("几何坏了"),
            false,
        );
        let error = tally
            .into_counts(requested, 2)
            .expect_err("全部失败 = 请求失败");
        assert_eq!(
            error
                .downcast_ref::<ModelGenerationInProgress>()
                .map(|busy| busy.root_refno.as_str()),
            Some("6911/21")
        );

        let mut cached = ScopeRootTally::default();
        cached.settled(&sample_result(
            "6911/8",
            OnDemandModelStatus::AlreadyAvailable,
            false,
        ));
        assert_eq!(
            cached.into_counts(requested, 1).unwrap(),
            (1, 0, vec![], vec![])
        );
        assert_eq!(
            ScopeRootTally::default().into_counts(requested, 0).unwrap(),
            (0, 0, vec![], vec![])
        );
    }

    /// 一组根被同一个错误拦下（批量入口整个报错）：逐根点名、判决相同、次序不变；全灭时上抛的仍是
    /// 那个带类型的错误，HTTP 面照旧靠 `downcast_ref` 分得出 409。
    #[test]
    fn a_group_stopped_by_one_error_names_every_root_and_keeps_the_typed_error() {
        let requested = RefnoEnum::from("6911/3");
        let roots = [
            scope_root(31, "BRAN"),
            scope_root(32, "EQUI"),
            scope_root(33, "BRAN"),
        ];
        let group = roots.iter().collect::<Vec<_>>();

        let mut all_failed = ScopeRootTally::default();
        all_failed.group_failed(requested, &group, in_progress("6911/31"), false);
        let error = all_failed
            .into_counts(requested, 3)
            .expect_err("全部失败 = 请求失败");
        assert_eq!(
            error
                .downcast_ref::<ModelGenerationInProgress>()
                .map(|busy| busy.root_refno.as_str()),
            Some("6911/31")
        );

        let mut partial = ScopeRootTally::default();
        partial.settled(&sample_result(
            "6911/30",
            OnDemandModelStatus::Generated,
            true,
        ));
        partial.group_failed(requested, &group, in_progress("6911/31"), false);
        let (_, generated, _, failed) = partial
            .into_counts(requested, 4)
            .expect("部分失败仍回成功回执");
        assert_eq!(generated, 1);
        assert_eq!(
            failed
                .iter()
                .map(|failure| (failure.generation_root.as_str(), failure.retryable))
                .collect::<Vec<_>>(),
            vec![("6911/31", true), ("6911/32", true), ("6911/33", true)]
        );
        assert!(
            failed
                .iter()
                .all(|failure| failure.error == failed[0].error),
            "同一个错误拦下的根记同一句话: {failed:?}"
        );

        let mut nothing = ScopeRootTally::default();
        nothing.group_failed(requested, &[], anyhow::anyhow!("没有根"), false);
        assert_eq!(
            nothing.into_counts(requested, 0).unwrap(),
            (0, 0, vec![], vec![])
        );
    }

    /// 一组交多少根：没设、空白、认不出的值按缺省；`0` 是回退开关（回到一根一根排队）。
    #[test]
    fn the_scope_batch_width_defaults_and_zero_turns_batching_off() {
        assert_eq!(scope_batch_roots_from(None), DEFAULT_SCOPE_BATCH_ROOTS);
        assert_eq!(
            scope_batch_roots_from(Some("  ")),
            DEFAULT_SCOPE_BATCH_ROOTS
        );
        assert_eq!(
            scope_batch_roots_from(Some("abc")),
            DEFAULT_SCOPE_BATCH_ROOTS
        );
        assert_eq!(scope_batch_roots_from(Some("0")), 0);
        assert_eq!(scope_batch_roots_from(Some(" 64 ")), 64);
    }

    /// 范围里没命中的根攒成组、一组一次交给批量入口，不再一根一根排队（2026-12-01 方案 A1）：
    /// 逐根排队时批量入口的常驻 worker 每次只领得到一根，1541 根的 SITE 实测 102 s，一次交齐只要几秒。
    /// 根锁必须在交出去之前拿齐（被占的点名、不排队），两道后验排在生成之后；宽度写 0 的老路留着当回退。
    #[test]
    fn scope_misses_are_handed_to_the_batch_entry_one_group_at_a_time() {
        let source = include_str!("on_demand_model.rs");
        let production = source.split_once("#[cfg(test)]").expect("tests follow").0;
        let scope = production
            .split_once("async fn regenerate_scope(")
            .expect("regenerate_scope exists")
            .1
            .split_once("async fn generate_scope_group(")
            .expect("generate_scope_group follows regenerate_scope")
            .0;
        let collect = scope
            .find("misses.push(root);")
            .expect("misses are collected");
        let legacy = scope
            .find("ensure_exact_generation_root(")
            .expect("the one-by-one path stays as the fallback");
        let hand_off = scope
            .find("self.generate_scope_group(")
            .expect("groups are handed off");
        assert!(
            scope.contains("if batch_width > 0 {") && collect < legacy && legacy < hand_off,
            "没命中的根先攒、宽度 0 才走逐根、循环之后按组交: {scope}"
        );

        let group = production
            .split_once("async fn generate_scope_group(")
            .expect("generate_scope_group exists")
            .1
            .split_once("pub struct ModelGenerationInProgress")
            .expect("generate_scope_group end exists")
            .0;
        let lock = group.find("try_generation_root(").expect("root locks");
        let generate = group
            .find("ModelRefreshPolicy::generate_roots_report(")
            .expect("batch entry");
        let moved = group
            .find("源文件版本在生成期间前移")
            .expect("source identity post-check");
        let receipt = group
            .find("投影回执的模型目标核对不过")
            .expect("receipt post-check");
        assert!(
            lock < generate && generate < moved && moved < receipt,
            "根锁 → 批量入口 → 两道后验: {group}"
        );
        assert_eq!(
            group
                .matches("ModelRefreshPolicy::generate_roots_report(")
                .count(),
            1,
            "一组只交一次"
        );
        assert!(
            !group.contains("ensure_exact_generation_root(")
                && !group.contains("generate_unit_model("),
            "组里不得再绕回逐根入口: {group}"
        );
    }

    /// 强制重生成那一轮里，不可重试的失败进账本（下一窗并进 regen、一致性判决数它「还在赶」）；
    /// 可重试的不进；`force = false` 的补齐轮次一根也不记——客户端续跑会把同一根反复重试，
    /// 记了就是虚抬 ISSUE-029 连败。
    #[test]
    fn only_non_retryable_failures_of_a_forced_round_enter_the_root_ledger() {
        use crate::data_interface::model_root_ledger as ledger;
        let dbnum =
            crate::data_interface::generation_root::refno_to_e3d(scope_root(31, "BRAN").root)
                .dbno();
        assert_eq!(dbnum, 6911);
        ledger::forget_dbnum(dbnum);
        let requested = RefnoEnum::from("6911/3");
        let mut tally = ScopeRootTally::default();
        tally.failed(
            requested,
            &scope_root(31, " bran "),
            anyhow::anyhow!("几何坏了"),
            true,
        );
        tally.failed(
            requested,
            &scope_root(32, "BRAN"),
            in_progress("6911/32"),
            true,
        );
        tally.failed(
            requested,
            &scope_root(33, "BRAN"),
            anyhow::anyhow!("几何坏了"),
            false,
        );

        let entry =
            ledger::entry(dbnum, scope_root(31, "BRAN").root).expect("不可重试的失败进账本");
        assert!(entry.is_chasing());
        assert_eq!(entry.noun, "BRAN");
        assert_eq!(entry.source_end_sesno, 0, "按需生成不知道源版本");
        assert_eq!(entry.error(), Some("几何坏了"));
        assert!(
            ledger::entry(dbnum, scope_root(32, "BRAN").root).is_none(),
            "可重试的不进账本"
        );
        assert!(
            ledger::entry(dbnum, scope_root(33, "BRAN").root).is_none(),
            "force = false 的补齐轮次不记"
        );
        ledger::forget_dbnum(dbnum);
    }

    /// 可重试 = HTTP 面那几类「等一等再来」，套了几层 context 也认得出；其余都是终局失败。
    #[test]
    fn retryable_root_failures_are_the_http_retry_classes() {
        use crate::data_interface::direct_store::DirectStoreError;
        let retryable = [
            in_progress("6911/1").context("生成根 6911/1"),
            anyhow::Error::new(ModelStaleAfterGeneration {
                root_refno: "6911/1".into(),
                reason: "源文件版本在生成期间前移",
            }),
            anyhow::Error::new(super::super::initialization_phase::InitializationNotReady {
                snapshot: super::super::initialization_phase::InitializationCoordinator::global()
                    .snapshot(),
            }),
            anyhow::Error::new(crate::fast_model::model_memory_store::OverlayRejected)
                .context("publish"),
            anyhow::anyhow!(
                "{}: room resident model is not ready (loading)",
                crate::fast_model::room_resident::RESIDENT_MODEL_UPDATING
            )
            .context("房间归属"),
            anyhow::Error::new(DirectStoreError::Session {
                dbnum: 7004,
                detail: "locked".into(),
            })
            .context("读目录库"),
            anyhow::Error::new(e3d_io::DbElementError::Open {
                file: "\\\\remote\\share\\ams1112_0001".into(),
                detail: "source changed while opening frozen session".into(),
            })
            .context("钉依赖库会话"),
        ];
        for error in &retryable {
            assert!(root_failure_is_retryable(error), "{error:#}");
        }
        let terminal = [
            anyhow::anyhow!("几何坏了"),
            anyhow::Error::new(e3d_io::DbElementError::DbTypeMismatch {
                file: "x.db".into(),
                expected: "DESI".into(),
                actual: "CATA".into(),
            }),
            anyhow::Error::new(DirectStoreError::DbNumberMismatch {
                dbnum: 7004,
                actual: 7005,
                file: "x.db".into(),
            }),
            anyhow::Error::new(UnresolvableRoot::NoRoot).context("构件 6911/1 无法解析生成根"),
        ];
        for error in &terminal {
            assert!(!root_failure_is_retryable(error), "{error:#}");
        }
    }

    /// issue #59 根因 2：先删后生成的范围在清理**之前**落持久留痕，整轮跑完才收口；只写内存 / 读透不落。
    #[test]
    fn forced_regeneration_records_the_scope_before_clearing_and_settles_after_the_run() {
        let source = include_str!("on_demand_model.rs");
        let entry = source
            .split_once("pub async fn ensure_model_scope_generated_from_roots(")
            .expect("direct scope entry exists")
            .1
            .split_once("async fn regenerate_scope(")
            .expect("the scope body follows its entry")
            .0;
        let durable = entry
            .find("memory_only_scope().is_none()")
            .expect("只写内存不落留痕");
        assert!(
            entry.contains("!crate::options::data_face().is_read_through()"),
            "读透不落留痕: {entry}"
        );
        let begin = entry
            .find("model_scope_regen::begin(requested_refno, roots.len()).await?")
            .expect("强制重生成先落留痕");
        let run = entry
            .find(".regenerate_scope(requested_refno, roots, force)")
            .expect("清理与生成都在本体里");
        let settle = entry
            .find("model_scope_regen::settle(run, outcome.as_ref())")
            .expect("整轮跑完才收口");
        assert!(durable < begin && begin < run && run < settle, "{entry}");
        assert!(
            entry.contains("model_scope_regen::adopt(requested_refno)"),
            "force = false 接手未完成的留痕: {entry}"
        );
        assert!(
            !entry.contains("clear_model_scope("),
            "清理只在本体里、留痕落下之后: {entry}"
        );
    }
}
