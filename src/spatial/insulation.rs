//! 中心线与解析量距共用的逐段保温证据。缺少选型条件不能按零厚度处理。
use super::query::ElementAttributes;
use aios_core::RefU64;
pub use aios_rule_check::insulation::Insulation;
#[cfg(test)]
use aios_rule_check::insulation::catalogue;
use std::str::FromStr;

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
        return aios_rule_check::insulation::unknown("直段上游编号无效");
    };
    aios_rule_check::insulation::resolve_layer(attrs, member, branch, bore)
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
