//! 中心线与解析量距共用的逐段保温证据。缺少选型条件不能按零厚度处理。
use super::query::ElementAttributes;
use aios_core::RefU64;
pub use aios_rule_check::insulation::Insulation;
use aios_rule_check::insulation::catalogue;
use std::str::FromStr;

fn unknown(reason: &str) -> Insulation {
    Insulation {
        kind: "unknown",
        thickness_mm: None,
        source: reason.to_string(),
    }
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

pub fn resolve(
    attrs: &dyn ElementAttributes,
    branch: RefU64,
    segment: &str,
    bore: Option<f64>,
) -> Insulation {
    let start = segment.split('~').next().unwrap_or_default();
    let member = if start == "Head" {
        branch
    } else if let Some(id) = reference(start) {
        id
    } else {
        return unknown("直段上游编号无效");
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    struct Attrs(Option<&'static str>, bool);
    impl ElementAttributes for Attrs {
        fn dbnum_of(&self, _: RefU64) -> Option<u32> {
            Some(1)
        }
        fn name_of(&self, _: RefU64) -> Option<String> {
            None
        }
        fn noun_of(&self, _: RefU64) -> Option<String> {
            Some("SPEC".into())
        }
        fn children_of(&self, _: RefU64) -> Vec<(RefU64, String)> {
            vec![(reference("1/3").unwrap(), "SPCO".into())]
        }
        fn attr_string_of(&self, _: RefU64, key: &str) -> Option<String> {
            (match key {
                "INSU" => self.0,
                "ISPE" if self.1 => Some("1/2"),
                "QUES" => Some("PBOR"),
                "ANSW" => Some("50"),
                "MAXA" => Some("150"),
                "CATR" => Some("1/4"),
                "GTYP" => Some("INSU"),
                "PARA" => Some("80, 20"),
                _ => None,
            })
            .map(str::to_string)
        }
    }
    #[test]
    fn per_segment_evidence() {
        let read = |raw, spec, bore| {
            resolve(
                &Attrs(raw, spec),
                reference("1/1").unwrap(),
                "Head~1_3",
                bore,
            )
        };
        assert_eq!(read(None, false, None).kind, "unknown");
        assert_eq!(read(Some("0"), false, None).kind, "bare");
        assert_eq!(read(Some("20 mm"), true, None).thickness_mm, Some(20.));
        assert_eq!(read(None, true, Some(90.)).thickness_mm, Some(40.));
        assert_eq!(read(None, true, Some(170.)).kind, "unknown");
        assert_eq!(read(None, true, None).kind, "unknown");
        assert_eq!(read(Some("-5"), false, None).kind, "unknown");
    }

    #[test]
    #[ignore = "需要可读的 AMS 项目与目录文件"]
    fn ams_insulation_sample() {
        let service =
            crate::model_domain::direct_tree::DirectTreeService::open("AvevaMarineSample", "/ALL")
                .unwrap();
        let branch = reference("24381/100817").unwrap();

        let spec = reference("23274/295635").unwrap();
        let sample = resolve(&service, branch, "Head~24381_100818", Some(1800.0));
        println!("AMS insulation {sample:?}");
        assert_eq!(sample.kind, "bare");
        for (temp, expected) in [(0., 0.), (25., 25.), (30., 30.)] {
            let layer = catalogue(&service, spec, Some(temp), Some(1800.0)).unwrap();
            println!("{temp} °C {layer:?}");
            assert_eq!(layer.thickness_mm, Some(expected));
            assert_eq!(
                service.resolve_ispe_mm(spec, Some(temp), Some(1800.0)),
                Some(expected)
            );
        }
        assert!(catalogue(&service, spec, Some(10.), Some(1800.)).is_none());
    }
}
