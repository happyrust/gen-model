//! 规则和量距共用同一套保温规格选型。
use crate::types::ElementAttributes;
use aios_core::RefU64;
use serde::Serialize;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Insulation {
    pub kind: &'static str,
    pub thickness_mm: Option<f32>,
    pub source: String,
}

fn number(s: &str) -> Option<f64> {
    let s = s
        .trim()
        .trim_end_matches("mm")
        .trim_end_matches("MM")
        .trim_end_matches('℃')
        .trim_end_matches('C');
    s.trim().parse::<f64>().ok().filter(|x| x.is_finite())
}

fn reference(s: &str) -> Option<RefU64> {
    RefU64::from_str(s.trim()).ok().filter(RefU64::is_valid)
}

pub fn catalogue<A: ElementAttributes + ?Sized>(
    attrs: &A,
    mut current: RefU64,
    temp: Option<f64>,
    bore: Option<f64>,
) -> Option<Insulation> {
    if attrs
        .noun_of(current)
        .or_else(|| attrs.attr_string_of(current, "TYPE"))?
        .trim()
        != "SPEC"
    {
        return None;
    }
    let mut path = format!("ISPE {current}");
    let mut visited = std::collections::HashSet::new();
    for _ in 0..8 {
        if !visited.insert(current) {
            return None;
        }
        let q = attrs
            .attr_string_of(current, "QUES")?
            .trim()
            .to_ascii_uppercase();
        let mut matches = Vec::new();
        for (child, noun) in attrs.try_children_of(current).ok()? {
            if noun != "SELE" && noun != "SPCO" {
                continue;
            }
            let matched = match q.as_str() {
                "TYPE" => attrs
                    .attr_string_of(child, "TANS")?
                    .trim()
                    .eq_ignore_ascii_case("INSU"),
                "TEMP" | "PBOR" => {
                    let probe = if q == "TEMP" { temp? } else { bore? };
                    let lo = number(&attrs.attr_string_of(child, "ANSW")?)?;
                    let hi = match attrs.attr_string_of(child, "MAXA") {
                        Some(s) => number(&s)?.max(lo),
                        None => lo,
                    };
                    probe >= lo && probe <= hi
                }
                _ => return None,
            };
            if matched {
                matches.push((child, noun));
            }
        }
        if matches.len() != 1 {
            return None;
        }
        let (child, noun) = matches.pop()?;
        path.push_str(&format!(" → {q} {child}"));
        if noun == "SPCO" {
            let component = reference(&attrs.attr_string_of(child, "CATR")?)?;
            let para = attrs.attr_string_of(component, "PARA")?;
            let delta = number(para.split([',', ' ']).find(|s| !s.is_empty())?)?;
            let gtyp = attrs.attr_string_of(component, "GTYP");
            let corroborated = match gtyp.as_deref().map(str::trim) {
                Some("INSU") => true,
                None | Some("unset" | "UNSET" | "") => {
                    attrs.noun_of(component).as_deref() == Some("SCOM")
                        && attrs
                            .name_of(component)
                            .or_else(|| attrs.attr_string_of(component, "NAME"))
                            .and_then(|n| n.trim().strip_prefix("/INSU").and_then(number))
                            .is_some_and(|v| (v * 2.0 - delta).abs() < 1e-6)
                }
                _ => false,
            };
            if !corroborated || !(0.0..=2000.0).contains(&delta) {
                return None;
            }
            return Some(Insulation {
                kind: if delta == 0. { "bare" } else { "catalogue" },
                thickness_mm: Some((delta * 0.5) as f32),
                source: format!("{path} → CATR {component} · INSU PARA[1] / 2"),
            });
        }
        current = child;
    }
    None
}
