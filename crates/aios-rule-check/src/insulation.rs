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
        .trim_end_matches(['C', 'c', '°', ' '])
        .trim_end_matches("deg");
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

pub fn unknown(reason: &str) -> Insulation {
    Insulation {
        kind: "unknown",
        thickness_mm: None,
        source: reason.to_string(),
    }
}

pub fn resolve_layer<A: ElementAttributes + ?Sized>(
    attrs: &A,
    member: RefU64,
    branch: RefU64,
    bore: Option<f64>,
) -> Insulation {
    let ids = [member, branch];
    let mut explicit_bare = false;
    for id in ids {
        if let Some(raw) = attrs.attr_string_of(id, "INSU") {
            let s = raw.trim();
            if s.is_empty() || s.eq_ignore_ascii_case("unset") || s == "0/0" {
                continue;
            }
            if s.eq_ignore_ascii_case("NONE") {
                explicit_bare = true;
                continue;
            }
            let Some(mm) = number(s) else {
                return unknown("INSU 不是合法径向厚度");
            };
            if mm == 0.0 {
                explicit_bare = true;
                continue;
            }
            if !(0.0..=1000.0).contains(&mm) {
                return unknown("INSU 超出范围");
            }
            return Insulation {
                kind: "attribute",
                thickness_mm: Some(mm as f32),
                source: format!("{id} INSU"),
            };
        }
    }
    for id in ids {
        let Some(raw) = attrs.attr_string_of(id, "ISPE") else {
            continue;
        };
        if matches!(raw.trim(), "" | "0/0" | "0_0" | "unset" | "UNSET") {
            continue;
        }
        let Some(spec) = reference(&raw) else {
            return unknown("ISPE 引用无效");
        };
        let temp = ids.into_iter().find_map(|key| {
            attrs
                .attr_string_of(key, "TEMP")
                .and_then(|s| number(&s))
                .filter(|v| *v > -9999.0)
        });
        return catalogue(
            attrs,
            spec,
            temp,
            bore.filter(|b| b.is_finite() && *b > 0.0),
        )
        .unwrap_or_else(|| unknown("保温目录或选型条件不完整，未唯一匹配"));
    }
    if explicit_bare {
        Insulation {
            kind: "bare",
            thickness_mm: Some(0.0),
            source: "INSU 明确无保温".into(),
        }
    } else {
        unknown("缺少保温属性或规格依据")
    }
}
