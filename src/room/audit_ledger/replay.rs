//! 仅在手动整库复核中按水位重放设计文件。只求值，不发布模型。
//! 用独立的 PE 子树计数核对生成器遍历，再逐根比对持久化的源构件与实例数。
use super::*;
use crate::model::{
    service::E3dModelService,
    types::{geometry_source_refno, parse_refno},
};
use crate::model_domain::generation_root::refno_from_e3d;
use crate::store_ops::geom_error::GeometryFailurePolicy;
use anyhow::{Context, Result, ensure};
use std::sync::atomic::Ordering;

#[derive(serde::Deserialize)]
struct Node {
    id: aios_core::RefnoEnum,
    owner: Option<aios_core::RefnoEnum>,
    noun: String,
}

#[derive(Default)]
pub(super) struct Replay {
    pub roots: BTreeMap<RefNo, Value>,
    pub reasons: BTreeMap<String, Value>,
    pub rows: Vec<Value>,
}

fn subtree(root: RefNo, children: &BTreeMap<RefNo, Vec<RefNo>>) -> Result<BTreeSet<RefNo>> {
    let mut tree = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        ensure!(tree.insert(id), "源树有环或节点重复 {id}");
        if let Some(nodes) = children.get(&id) {
            stack.extend(nodes);
        }
    }
    Ok(tree)
}

// 只有生成器明确说明不出实体，才允许把缺实例记为已解释。
// 保留完整说明，未知格式和非零局部失败均需人工核对。
fn no_visible_geometry(detail: &str) -> bool {
    let mut failures = detail.match_indices("局部失败").peekable();
    if failures.peek().is_some() {
        return failures.all(|(pos, key)| {
            let tail = detail[pos + key.len()..].trim_start();
            tail.split_whitespace().next() == Some("0")
        }) && (detail.contains("无一成体") || detail.contains("目录侧无可见几何"));
    }
    detail.contains("无 GMRE：按设计不画，无几何")
        || detail.contains("设计件无 SPRE：没有目录链，无几何")
        || detail == "设计件无 CATR：没有目录链，无几何（E3D 同样不出）"
}

/// 只给重放和存储双方都确认的房间面板及其结构容器放行。
/// 其它空根逐根记录缺口，不能中止同一库其它根的来源核对。
fn empty_root_gaps(
    tree: &BTreeSet<RefNo>,
    nouns: &BTreeMap<RefNo, String>,
    parents: &BTreeMap<RefNo, RefNo>,
    panels: &BTreeMap<RefNo, usize>,
    excluded: Option<&BTreeMap<RefNo, usize>>,
    broken: &BTreeSet<RefNo>,
    explained: impl Fn(&RefNo) -> bool,
) -> BTreeSet<RefNo> {
    let mut panel_path = BTreeSet::new();
    let actual: BTreeMap<_, _> = tree
        .iter()
        .filter_map(|id| panels.get(id).map(|n| (*id, *n)))
        .collect();
    if excluded != Some(&actual) {
        return tree.clone();
    }
    for &id in tree.iter().filter(|id| panels.contains_key(id)) {
        if nouns.get(&id).is_some_and(|noun| noun == "PANE") {
            let mut current = id;
            while tree.contains(&current) && panel_path.insert(current) {
                let Some(&parent) = parents.get(&current) else {
                    break;
                };
                current = parent;
            }
        }
    }
    tree.iter()
        .copied()
        .filter(|id| {
            if broken.contains(id) {
                return true;
            }
            if explained(id) {
                return false;
            }
            match nouns.get(id).map(String::as_str) {
                Some("STRU" | "FRMW" | "SUPPO" | "SUPC") => false,
                Some("SBFR" | "CWALL" | "CFLOOR" | "PANE") => !panel_path.contains(id),
                _ => true,
            }
        })
        .collect()
}

// 调用方已经逐件排除了有子成员、有输出及目录断链的节点。
fn empty_container(
    noun: &str,
    visited_branches: usize,
    accounted: Option<usize>,
    omitted: bool,
) -> bool {
    use e3d_model::category::{Category, classify};
    match classify(noun) {
        Category::List => true,
        Category::RouteContainer if noun == "BRAN" => {
            visited_branches > 0 && accounted == Some(visited_branches) && !omitted
        }
        _ => false,
    }
}

pub(super) async fn verify(
    job: &Job,
    run: &Run,
    inventory: &aggregate::Inventory,
) -> Result<Replay> {
    use crate::model_domain::generation_root::refno_to_e3d;
    let dbnum = job.dbnum;
    let session = u32::try_from(
        run.watermark["model_sesno"]
            .as_u64()
            .context("缺少模型会话")?,
    )?;
    ensure!(
        session > 0 && run.watermark["applied_sesno"] == session,
        "模型与应用会话未对齐"
    );
    let svc = E3dModelService::from_current().await?;
    let key = svc.frozen_input_key(dbnum)?;
    ensure!(key.1 == session, "源会话与水位不符");
    let nodes: Vec<Node> = aios_core::SUL_DB
        .query(format!(
            "SELECT id, owner, noun FROM pe WHERE dbnum={dbnum} AND deleted != true;"
        ))
        .await?
        .check()?
        .take(0)?;
    let mut children = BTreeMap::<RefNo, Vec<RefNo>>::new();
    let mut nouns = BTreeMap::new();
    let mut parents = BTreeMap::new();
    for node in nodes {
        let id = refno_to_e3d(node.id);
        if let Some(parent) = node.owner.map(refno_to_e3d) {
            children.entry(parent).or_default().push(id);
            parents.insert(id, parent);
        }
        ensure!(nouns.insert(id, node.noun).is_none(), "源节点重复");
    }
    let zones = svc.elements_with_noun(dbnum, "ZONE")?;
    ensure!(!zones.is_empty(), "没有设计分区");
    let mut proof = Replay::default();
    let mut covered = BTreeSet::new();
    let mut generated = BTreeMap::<RefNo, usize>::new();
    // 面板不参与构件排名，但要留存重放时确实生成了哪些面板。
    let mut panel_instances = BTreeMap::<RefNo, usize>::new();
    let mut issued = BTreeSet::new();
    let mut assigned = BTreeMap::new();
    let mut explanations = BTreeMap::new();
    let mut broken = BTreeSet::new();
    for zone in &zones {
        ensure!(!run.cancel.load(Ordering::Acquire), "已取消");
        let tree = subtree(*zone, &children)?;
        ensure!(
            nouns.get(zone).is_some_and(|s| s == "ZONE") && covered.is_disjoint(&tree),
            "分区不符 {zone}"
        );
        let snapshot = svc
            .generate_snapshot_source(dbnum, *zone, session, GeometryFailurePolicy::Required)
            .await?;
        let report = &snapshot.report;
        report
            .accounts_for(tree.len())
            .map_err(anyhow::Error::msg)?;
        ensure!(
            report.failed.is_empty()
                && report.catalogue_unresolved.is_empty()
                && report.orphans.is_empty()
                && report.generated == snapshot.elements.len(),
            "源模型存在未完成的生成 {zone}"
        );
        let visited: BTreeSet<_> = snapshot.visited.iter().copied().collect();
        ensure!(
            visited.len() == report.visited && visited.is_subset(&tree),
            "访问节点身份不符 {zone}"
        );
        let mut consumed = BTreeMap::<String, usize>::new();
        for id in tree.difference(&visited) {
            let mut ancestor = *id;
            while let Some(parent) = parents.get(&ancestor) {
                if visited.contains(parent) {
                    break;
                }
                ancestor = *parent;
            }
            let noun = nouns.get(&ancestor).context("缺少宿主")?;
            *consumed.entry(noun.clone()).or_default() += 1;
            explanations.insert(*id, ("consumed", format!("{} {ancestor}", noun)));
        }
        ensure!(
            consumed == report.consumed,
            "被宿主消费的节点与源树不符 {zone}"
        );
        for item in &snapshot.elements {
            let id = geometry_source_refno(&item.geometry_id)?;
            ensure!(
                tree.contains(&id) && issued.insert(serde_json::to_string(&item.geometry_id)?),
                "实体不属于本区或重复"
            );
            if job.calculator.room_panels().contains(&refno_from_e3d(id)) {
                *panel_instances.entry(id).or_default() += 1;
            } else {
                *generated.entry(id).or_default() += 1;
            }
        }
        for entry in &report.catalogue_chain_broken {
            let id = parse_refno(&entry.refno)?;
            broken.insert(id);
            proof.rows.push(json!({"kind":"catalogue_gap","status":"review","element":refno_from_e3d(id).to_string(),
                "noun":entry.noun,"detail":entry.detail,"zone":zone.to_string()}));
        }
        for entry in report.notes.iter().chain(&report.skipped) {
            if no_visible_geometry(&entry.detail) {
                explanations.insert(
                    parse_refno(&entry.refno)?,
                    ("no_visible_solid", entry.detail.clone()),
                );
            }
        }
        for entry in &report.centreline_only_detail {
            explanations.insert(
                parse_refno(&entry.refno)?,
                ("line_only", entry.detail.clone()),
            );
        }
        for table in [&report.proven_non_graphic, &report.centreline_only] {
            for (noun, &count) in table {
                let group: Vec<_> = visited
                    .iter()
                    .filter(|id| nouns.get(*id) == Some(noun))
                    .collect();
                if count == group.len() {
                    for &id in group {
                        explanations.entry(id).or_insert((
                            "non_solid",
                            format!("{noun} 分区内 {count} 项均不生成实体"),
                        ));
                    }
                }
            }
        }
        // 只有实际遍历、没有独立实体和子成员的容器才能作为空叶解释。
        // 路由容器可能派生管身，必须再核对分区路由计数与未绘制管身明细。
        let branches = visited
            .iter()
            .filter(|id| nouns.get(*id).is_some_and(|n| n == "BRAN"))
            .count();
        for &id in &visited {
            let Some(noun) = nouns.get(&id) else { continue };
            if children.contains_key(&id)
                || generated.contains_key(&id)
                || broken.contains(&id)
                || panel_instances.contains_key(&id)
                || explanations.contains_key(&id)
            {
                continue;
            }
            if empty_container(
                noun,
                branches,
                report.route_containers.get(noun).copied(),
                noun == "BRAN"
                    && report
                        .implied_tubes
                        .not_drawn
                        .iter()
                        .any(|item| item.container_refno == id.to_string()),
            ) {
                explanations.insert(
                    id,
                    (
                        "non_solid",
                        format!("{noun} {id} 已遍历，无子成员、实体或派生管身"),
                    ),
                );
            }
        }
        for &id in &tree {
            assigned.insert(id, *zone);
        }
        covered.extend(tree);
    }
    let mut counts = BTreeMap::new();
    for (&id, &n) in &generated {
        counts.insert(refno_from_e3d(id).to_string(), n);
    }
    ensure!(inventory.matches_instances(&counts), "重放与去重实例不符");
    for &root in &job.roots {
        let zone = assigned.get(&root).context("生成根不在源树")?;
        let tree = subtree(root, &children)?;
        let mut actual = BTreeMap::new();
        for id in &tree {
            if let Some(n) = generated.get(id) {
                actual.insert(refno_from_e3d(*id).to_string(), *n);
            }
        }
        ensure!(
            inventory.matches_root(root, &actual),
            "生成根与持久化记录不符 {root}"
        );
        let empty = actual.is_empty();
        let gaps = if empty {
            empty_root_gaps(
                &tree,
                &nouns,
                &parents,
                &panel_instances,
                inventory.excluded_panels(root),
                &broken,
                |id| explanations.contains_key(id),
            )
        } else {
            BTreeSet::new()
        };
        let lines = tree
            .iter()
            .filter(|id| {
                explanations
                    .get(id)
                    .is_some_and(|(why, _)| *why == "line_only")
            })
            .count();
        let mut row = json!({"kind":"root_replay","status":"info","zone":zone.to_string(),
            "session":session,"nodes":tree.len(),"line_only":lines,"elements":actual,"empty":empty});
        if !gaps.is_empty() {
            row["status"] = json!("unknown");
            row["reason"] = json!("unexplained_empty_root");
            row["unverified_nodes"] =
                json!(gaps.iter().map(ToString::to_string).collect::<Vec<_>>());
        }
        proof.roots.insert(root, row);
    }
    for (id, (reason, detail)) in explanations {
        if let Some(zone) = assigned.get(&id) {
            proof.reasons.insert(
                refno_from_e3d(id).to_string(),
                json!({"session":session,"zone":zone.to_string(),
                "basis":reason,"detail":detail,"noun":nouns.get(&id)}),
            );
        }
    }
    ensure!(svc.frozen_input_key(dbnum)? == key, "重放中输入已改变");
    proof.rows.push(json!({"kind":"source_replay","status":"info","session":session,"zones":zones.len(),
        "nodes":covered.len(),"roots":proof.roots.len(),"elements":counts.len(),"instances":counts.values().sum::<usize>(),
        "catalogue_gaps":broken.len()}));
    Ok(proof)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accounted_empty_containers_can_explain_a_leaf() {
        assert!(empty_container("SBFR", 0, None, false));
        assert!(empty_container("EQUI", 0, None, false));
        assert!(empty_container("BRAN", 2, Some(2), false));
        assert!(!empty_container("BRAN", 2, Some(1), false));
        assert!(!empty_container("BRAN", 2, Some(2), true));
        assert!(!empty_container("PANE", 0, None, false));
        assert!(!empty_container("NOZZ", 0, None, false));
        assert!(!empty_container("VALV", 0, None, false));
    }

    #[test]
    fn only_registered_panels_explain_their_own_empty_structural_path() {
        let root = RefNo::new(24384, 26249);
        let panel = RefNo::new(24384, 26250);
        let extra = RefNo::new(24384, 26251);
        let tree = BTreeSet::from([root, panel, extra]);
        let nouns = BTreeMap::from([
            (root, "SBFR".into()),
            (panel, "PANE".into()),
            (extra, "SBFR".into()),
        ]);
        let parents = BTreeMap::from([(panel, root), (extra, root)]);
        let panels = BTreeMap::from([(panel, 1)]);
        let wrong_panel = BTreeMap::from([(extra, 1)]);
        let check = |inventory: &BTreeMap<_, _>, broken: BTreeSet<_>| {
            empty_root_gaps(
                &tree,
                &nouns,
                &parents,
                &panels,
                Some(inventory),
                &broken,
                |_| false,
            )
        };
        assert_eq!(check(&panels, BTreeSet::new()), BTreeSet::from([extra]));
        assert_eq!(check(&wrong_panel, BTreeSet::new()), tree);
        assert_eq!(check(&BTreeMap::new(), BTreeSet::new()), tree);
        assert_eq!(
            check(&panels, BTreeSet::from([panel])),
            BTreeSet::from([panel, extra])
        );
        let only_panel = BTreeSet::from([root, panel]);
        assert!(
            empty_root_gaps(
                &only_panel,
                &nouns,
                &parents,
                &panels,
                Some(&panels),
                &BTreeSet::new(),
                |_| false
            )
            .is_empty()
        );
        assert_eq!(
            empty_root_gaps(
                &only_panel,
                &nouns,
                &parents,
                &BTreeMap::new(),
                Some(&BTreeMap::new()),
                &BTreeSet::new(),
                |_| false
            ),
            only_panel
        );
    }

    #[test]
    fn an_unrecognized_or_failed_generation_does_not_explain_a_missing_instance() {
        assert!(no_visible_geometry(
            "目录件共 2 个图元无一成体：局部失败 0 / LINE 2"
        ));
        assert!(no_visible_geometry("设计件无 SPRE：没有目录链，无几何"));
        assert!(no_visible_geometry(
            "设计件无 CATR：没有目录链，无几何（E3D 同样不出）"
        ));
        assert!(!no_visible_geometry("CATR 悬空：目录读取失败"));
        assert!(!no_visible_geometry("无几何"));
        assert!(!no_visible_geometry("目录侧无可见几何（局部失败 1 条）"));
        assert!(!no_visible_geometry(
            "目录侧无可见几何（局部失败 0 条）（局部失败 2 条）"
        ));
    }

    #[test]
    fn duplicate_or_cyclic_ownership_never_proves_an_empty_root() {
        let a = RefNo::new(42, 1);
        let b = RefNo::new(42, 2);
        let mut map = BTreeMap::from([(a, vec![b])]);
        assert_eq!(subtree(a, &map).unwrap(), BTreeSet::from([a, b]));
        map.insert(b, vec![a]);
        assert!(subtree(a, &map).is_err());
        map.remove(&b);
        map.insert(a, vec![b, b]);
        assert!(subtree(a, &map).is_err());
    }
}
