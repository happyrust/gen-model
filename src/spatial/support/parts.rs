use super::*;
use crate::mbd::{
    self,
    host::{noun_of, optional_element, optional_text, soft, world_point},
    support_geometry::read_section,
};

pub(super) struct Section {
    pub element: DbElement,
    pub kind: String,
    pub start: DVec3,
    pub end: DVec3,
    pub profile: Vec<DVec3>,
}
impl Section {
    pub fn region(&self, padding: f64) -> Aabb {
        let shift = self.end - self.start;
        self.profile.iter().fold(bounds(self.start, self.end, padding), |b, p| {
            b.union(&bounds(*p, *p + shift, padding))
        })
    }
    pub fn joint(&self, start: bool) -> Result<Option<(DVec3, RefNo)>, Error> {
        let Some(j) = soft(optional_element(&self.element, if start { "JOIS" } else { "JOIE" }))?.flatten() else {
            return Ok(None);
        };
        if soft(noun_of(&j))?.as_deref() != Some("PJOI") {
            return Ok(None);
        }
        if let Some(beam) = optional_element(&j, "CREF")?
            && beam.refno() != self.element.refno()
        {
            return Ok(None);
        }
        let Some(node) = j.owner()? else { return Ok(None) };
        if noun_of(&node)? != "PNOD" {
            return Ok(None);
        }
        let Some(parent) = node.owner()? else { return Ok(None) };
        let Some(frame) = host::world_matrix_soft(&parent)? else {
            return Ok(None);
        };
        Ok(node
            .get_position("NPOS")?
            .map(|p| (frame.transform_point3(DVec3::from_array(p)), node.refno()))
            .filter(|(p, _)| p.is_finite()))
    }
}
pub(super) struct Support {
    pub root: DbElement,
    pub members: Vec<DbElement>,
    pub sections: Vec<Section>,
}
impl Support {
    pub fn contains(&self, r: RefNo) -> bool {
        self.root.refno() == r || self.members.iter().any(|x| x.refno() == r)
    }
}
pub(super) fn support_root(el: &DbElement) -> Result<Option<DbElement>, Error> {
    let Some(parts) = mbd::support_parts(el)? else {
        return Ok(None);
    };
    let Some(root) = parts.root() else { return Ok(None) };
    if parts.suppo.is_none() && parts.supp.is_none() {
        let zone = host::ancestor_of_type(root, "ZONE")?;
        let purpose = zone.as_ref().map(|z| optional_text(z, "PURP")).transpose()?.flatten();
        let rules = mbd::MbdTypeRules::current();
        if !rules.is_support_zone(host::zone_name(root)?.as_deref(), purpose.as_deref())
            || rules.excludes_support(root.stored_name()?.as_deref())
        {
            return Ok(None);
        }
    }
    Ok(Some(root.clone()))
}
impl Context<'_> {
    pub(super) fn support(&mut self) -> Result<Support, Error> {
        let root = support_root(&self.source)?
            .ok_or_else(|| Error::Invalid("请选择 SUPPO、:SUPP 或支架区的 STRU / REST".into()))?;
        let parts = mbd::support_parts(&root)?.ok_or_else(|| Error::Invalid("缺少支架结构".into()))?;
        let mut members = Vec::new();
        let mut todo = if parts.suppo.is_some() || parts.supp.is_some() {
            vec![root.clone()]
        } else {
            parts.stru.into_iter().chain(parts.rest).collect()
        };
        let mut visited = HashSet::new();
        while let Some(el) = todo.pop() {
            if !visited.insert(el.refno()) {
                continue;
            }
            todo.extend(el.members()?);
            members.push(el);
        }
        let mut sections = Vec::new();
        for el in &members {
            let noun = noun_of(el)?;
            if !matches!(noun.as_str(), "SCTN" | "GENSEC") {
                continue;
            }
            let mut notes = Vec::new();
            let (start, end, profile) = if noun == "SCTN" && optional_element(el, "SPRE")?.is_none() {
                (world_point(el, "POSS")?, world_point(el, "POSE")?, Vec::new())
            } else {
                let view = read_section(el, &noun, host::world_matrix_soft(el)?, &mut notes)?;
                let section = view.section;
                let (start, end) = if noun == "SCTN" {
                    (world_point(el, "POSS")?, world_point(el, "POSE")?)
                } else if view.frame.is_some() {
                    (
                        Some(DVec3::from_array(section.posstart)),
                        Some(DVec3::from_array(section.posend)),
                    )
                } else {
                    (None, None)
                };
                (
                    start,
                    end,
                    section.section_points.into_iter().map(DVec3::from_array).collect(),
                )
            };
            for note in notes {
                self.missing(note)
            }
            match (start, end) {
                (Some(a), Some(b)) if a.is_finite() && b.is_finite() && a.distance(b) > 1e-6 => {
                    let kind = optional_text(el, "GTYP")?
                        .or(optional_text(el, "GTYPE")?)
                        .unwrap_or_default()
                        .to_ascii_uppercase();
                    sections.push(Section {
                        element: el.clone(),
                        kind,
                        start: a,
                        end: b,
                        profile,
                    })
                }
                _ => self.missing(format!("{} 缺少可用的型钢端点", el.refno())),
            }
        }
        sections.sort_by_key(|s| {
            let r = s.element.refno();
            (r.word0, r.word1)
        });
        Ok(Support {
            root,
            members,
            sections,
        })
    }
}
