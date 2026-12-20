use super::geometry::{contact, surface};
use super::*;
use crate::mbd::support_geometry::read_plate;
use host::optional_text;

#[derive(Debug, Serialize)]
pub struct Panel {
    #[serde(flatten)]
    pub review: Option<Assessment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identification: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_point: Option<DVec3>,
    pub panel_refno: String,
    pub name: Option<String>,
    pub panel_center: DVec3,
    pub section_refno: String,
    pub contact_distance_mm: f64,
    pub intersects: bool,
    pub match_method: &'static str,
}
#[derive(Debug, Serialize)]
pub struct Offset {
    #[serde(flatten)]
    pub panel: Panel,
    #[serde(flatten)]
    pub review: Option<Assessment>,
    pub anchor_point: DVec3,
    pub anchor_refno: String,
    pub anchor_kind: &'static str,
    pub vector: DVec3,
}

fn embedded(pane: &DbElement) -> Result<Option<&'static str>, Error> {
    let mut civil_frame = false;
    for link in host::owner_chain(pane)? {
        if matches!(link.noun.as_str(), "SUPPO" | "REST" | "HANG" | "SBFR") {
            return Ok(None);
        }
        if link.noun == "FRMW"
            && let Some(name) = link.element.stored_name()?
        {
            civil_frame |= name
                .split('-')
                .any(|s| matches!(s.to_ascii_uppercase().as_str(), "AB" | "AK" | "AT"));
        }
    }
    if civil_frame {
        return Ok(Some("civil_frame"));
    }
    let mut text = pane.stored_name()?.unwrap_or_default();
    for attr in [":JGOBJBASE", "DESC", "STEX"] {
        if let Some(s) = optional_text(pane, attr)? {
            text.push(' ');
            text.push_str(&s);
        }
    }
    let upper = text.to_ascii_uppercase();
    Ok(["埋件", "预埋", "EMBED", "YMJ", "-EP", "/EP"]
        .iter()
        .any(|s| upper.contains(s))
        .then_some("plate_metadata"))
}

/// 以 PLOO 基面的有向面积为权重。凹多边形也不能用顶点平均或包围盒中心。
fn centroid(points: &[[f64; 3]], normal: DVec3) -> Option<DVec3> {
    let origin = DVec3::from_array(*points.first()?);
    let mut sum = DVec3::ZERO;
    let mut area = 0.;
    for pair in points[1..].windows(2) {
        let a = DVec3::from_array(pair[0]) - origin;
        let b = DVec3::from_array(pair[1]) - origin;
        let weight = a.cross(b).dot(normal);
        area += weight;
        sum += (a + b) * weight;
    }
    (area.abs() > 1e-9)
        .then(|| origin + sum / (3. * area))
        .filter(|p| p.is_finite())
}

impl Context<'_> {
    fn matches(&mut self) -> Result<Vec<Offset>, Error> {
        let s = self.support()?;
        if s.sections.is_empty() {
            return Err(Error::Invalid("支架缺少有效的型钢".into()));
        }
        let tol = self.params.tolerance;
        let regions: Vec<_> = s.sections.iter().map(|sec| sec.region(tol)).collect();
        let candidates = self.candidates(&regions, |noun| matches!(noun, "PANE" | "PANEL"))?;
        let mut sections = Vec::new();
        for sec in &s.sections {
            match surface(self, &sec.element) {
                Ok(mesh) => sections.push((sec, mesh)),
                Err(reason) => self.missing(reason),
            }
        }
        if sections.is_empty() {
            return Err(Error::Invalid("支架无可接触的实体截面".into()));
        }
        let mut matches = Vec::new();
        for (pane, _) in candidates {
            let Some(identification) = embedded(&pane)? else {
                continue;
            };
            if s.contains(pane.refno()) || super::parts::support_root(&pane)?.is_some() {
                continue;
            }
            let Some(world) = host::world_matrix_soft(&pane)? else {
                self.missing(format!("板 {} 无世界变换", pane.refno()));
                continue;
            };
            let mut notes = Vec::new();
            let data = read_plate(&pane, world, &mut notes)?;
            for note in notes {
                self.missing(note)
            }
            let Some(plate) = data.plate else {
                self.missing(format!("板 {} 缺少轮廓", pane.refno()));
                continue;
            };
            let Some(center) = centroid(&plate.vertices, DVec3::from_array(plate.normal)) else {
                self.missing(format!("板 {} 轮廓退化", pane.refno()));
                continue;
            };
            let mesh = match surface(self, &pane) {
                Ok(m) => m,
                Err(e) => {
                    self.missing(e);
                    continue;
                }
            };
            for (sec, steel) in &sections {
                let Some((distance, intersects)) = contact(steel, &mesh, tol)? else {
                    continue;
                };
                let near_start = geometry::point_distance(&mesh, sec.start);
                let near_end = geometry::point_distance(&mesh, sec.end);
                let start = near_start <= near_end;
                let mut assessment = review::contact_assessment("section-panel-mesh", distance, intersects);
                if self.incomplete.contains(&pane.refno()) || self.incomplete.contains(&sec.element.refno()) {
                    assessment.flag("geometry_incomplete");
                }
                let panel_review =
                    (self.params.review && self.params.operation == Operation::Panel).then(|| assessment.clone());
                let (anchor, reference, kind) = match sec.joint(start)? {
                    Some((point, id)) => (point, id, "PNOD.NPOS"),
                    None => (
                        if start { sec.start } else { sec.end },
                        sec.element.refno(),
                        if start { "section.start" } else { "section.end" },
                    ),
                };
                let offset = self.params.operation == Operation::Offset;
                if kind != "PNOD.NPOS" {
                    assessment.flag("endpoint_fallback")
                }
                if (near_start - near_end).abs() <= 0.001 || (near_start < 0.001 && near_end < 0.001) {
                    assessment.flag("ambiguous_end");
                }
                if offset && !plate.ncyls.is_empty() {
                    assessment.flag("outer_contour_only");
                }
                let contact_point = if self.params.review {
                    geometry::section_witness(&mesh, steel, sec.start, sec.end, distance, intersects)
                } else {
                    None
                };
                matches.push(Offset {
                    review: (self.params.review && offset).then_some(assessment),
                    panel: Panel {
                        review: panel_review,
                        identification: self.params.review.then_some(identification),
                        contact_point,
                        panel_refno: wire_refno(pane.refno()),
                        name: pane.stored_name()?.map(|n| n.trim_start_matches('/').to_string()),
                        panel_center: center,
                        section_refno: wire_refno(sec.element.refno()),
                        contact_distance_mm: distance,
                        intersects,
                        match_method: "section-panel-mesh",
                    },
                    anchor_point: anchor,
                    anchor_refno: wire_refno(reference),
                    anchor_kind: kind,
                    vector: center - anchor,
                });
            }
        }
        matches.sort_by(|a, b| {
            review::pending(&a.panel.review)
                .cmp(&review::pending(&b.panel.review))
                .then_with(|| a.panel.contact_distance_mm.total_cmp(&b.panel.contact_distance_mm))
                .then_with(|| a.panel.panel_refno.cmp(&b.panel.panel_refno))
                .then_with(|| a.panel.section_refno.cmp(&b.panel.section_refno))
        });
        Ok(matches)
    }
}

/// 返回与型钢接触的外部埋板，同一块板只保留最近的接触。
pub fn get_supp_panel(set: &Arc<DbSet>, params: &Params) -> ResultSet<Panel> {
    let mut ctx = Context::new(set, params)?;
    let mut seen = HashSet::new();
    let results = ctx
        .matches()?
        .into_iter()
        .map(|v| v.panel)
        .filter(|v| seen.insert(v.panel_refno.clone()))
        .collect();
    ctx.finish(results)
}
/// 逐对返回板中心减去安装节点的世界系有向偏移。
pub fn get_position_with_panel(set: &Arc<DbSet>, params: &Params) -> ResultSet<Offset> {
    let mut ctx = Context::new(set, params)?;
    let results = ctx.matches()?;
    ctx.finish(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base_center_uses_area_even_with_extra_vertices() {
        let p = [[0., 0., 9.], [0., 1., 9.], [0., 2., 9.], [4., 2., 9.], [4., 0., 9.]];
        assert_eq!(centroid(&p, DVec3::NEG_Z), Some(DVec3::new(2., 1., 9.)));
        assert!(centroid(&p[..3], DVec3::Z).is_none());
    }
}
