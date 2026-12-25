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

struct PlateContact<'a> {
    panel: Panel,
    section: &'a parts::Section,
    mesh: Arc<aios_surface_clearance::LeafMesh>,
    outer_contour_only: bool,
}

impl PlateContact<'_> {
    fn into_offset(self) -> Result<Offset, Error> {
        let sec = self.section;
        let near_start = geometry::point_distance(&self.mesh, sec.start);
        let near_end = geometry::point_distance(&self.mesh, sec.end);
        let start = near_start <= near_end;
        let ambiguous = (near_start - near_end).abs() <= 0.001 || (near_start < 0.001 && near_end < 0.001);
        offset_from_joint(
            self.panel,
            sec.joint(start),
            if start { sec.start } else { sec.end },
            start,
            ambiguous,
            self.outer_contour_only,
        )
    }
}

fn offset_from_joint(
    mut panel: Panel,
    joint: Result<Option<(DVec3, RefNo)>, Error>,
    endpoint: DVec3,
    start: bool,
    ambiguous: bool,
    outer_contour_only: bool,
) -> Result<Offset, Error> {
    let mut review = panel.review.take();
    let (anchor_point, anchor_refno, anchor_kind) = match joint? {
        Some((point, id)) => (point, wire_refno(id), "PNOD.NPOS"),
        None => {
            if let Some(a) = &mut review {
                a.flag("endpoint_fallback")
            }
            (
                endpoint,
                panel.section_refno.clone(),
                if start { "section.start" } else { "section.end" },
            )
        }
    };
    if let Some(a) = &mut review {
        if ambiguous {
            a.flag("ambiguous_end")
        }
        if outer_contour_only {
            a.flag("outer_contour_only")
        }
    }
    Ok(Offset {
        vector: panel.panel_center - anchor_point,
        panel,
        review,
        anchor_point,
        anchor_refno,
        anchor_kind,
    })
}

impl Context<'_> {
    fn contacts<'a>(&mut self, s: &'a parts::Support) -> Result<Vec<PlateContact<'a>>, Error> {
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
                let mut assessment = review::contact_assessment("section-panel-mesh", distance, intersects);
                if self.incomplete.contains(&pane.refno()) || self.incomplete.contains(&sec.element.refno()) {
                    assessment.flag("geometry_incomplete");
                }
                let contact_point = if self.params.review {
                    geometry::section_witness(&mesh, steel, sec.start, sec.end, distance, intersects)
                } else {
                    None
                };
                matches.push(PlateContact {
                    section: sec,
                    mesh: mesh.clone(),
                    outer_contour_only: !plate.ncyls.is_empty(),
                    panel: Panel {
                        review: self.params.review.then_some(assessment),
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
                });
            }
        }
        matches.sort_by(|a, b| {
            (self.params.operation == Operation::Panel && review::pending(&a.panel.review))
                .cmp(&(self.params.operation == Operation::Panel && review::pending(&b.panel.review)))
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
    let support = ctx.support()?;
    let mut seen = HashSet::new();
    let results = ctx
        .contacts(&support)?
        .into_iter()
        .map(|v| v.panel)
        .filter(|v| seen.insert(v.panel_refno.clone()))
        .collect();
    ctx.finish(results)
}
/// 逐对返回板中心减去安装节点的世界系有向偏移。
pub fn get_position_with_panel(set: &Arc<DbSet>, params: &Params) -> ResultSet<Offset> {
    let mut ctx = Context::new(set, params)?;
    let support = ctx.support()?;
    let results = ctx
        .contacts(&support)?
        .into_iter()
        .map(PlateContact::into_offset)
        .collect::<Result<Vec<_>, _>>()?;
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

    fn contact_panel() -> Panel {
        Panel {
            review: Some(review::contact_assessment("section-panel-mesh", 0., true)),
            identification: Some("civil_frame"),
            contact_point: Some(DVec3::ZERO),
            panel_refno: "17496_120666".into(),
            name: None,
            panel_center: DVec3::new(7., 4., 3.),
            section_refno: "24383_89908".into(),
            contact_distance_mm: 0.,
            intersects: true,
            match_method: "section-panel-mesh",
        }
    }

    #[test]
    fn contact_does_not_require_a_joint_but_missing_and_broken_joints_differ() {
        let panel = contact_panel();
        assert!(!review::pending(&panel.review));
        let offset = offset_from_joint(panel, Ok(None), DVec3::new(1., 5., 2.), false, true, true).unwrap();
        assert_eq!(offset.vector, DVec3::new(6., -1., 1.));
        assert_eq!(offset.anchor_kind, "section.end");
        assert_eq!(offset.anchor_refno, offset.panel.section_refno);
        let reasons = &offset.review.as_ref().unwrap().reason_codes;
        for why in ["endpoint_fallback", "ambiguous_end", "outer_contour_only"] {
            assert!(reasons.contains(why));
        }
        let json = serde_json::to_string(&offset).unwrap();
        assert_eq!(json.matches("confidence").count(), 1);
        assert!(matches!(
            offset_from_joint(
                contact_panel(),
                Err(Error::Invalid("节点不可读".into())),
                DVec3::ZERO,
                true,
                false,
                false
            ),
            Err(Error::Invalid(_))
        ));
    }
}
