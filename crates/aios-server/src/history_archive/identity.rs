//! Effective historical query parameters. The same key coordinates in-flight
//! readers and persisted DuckLake results. Transport-only fields are excluded
//! after checking the project, source generation and revision.
use super::store;
use aios_database::history::unit_versions::{DEFAULT_LIMIT, MAX_LIMIT};
use anyhow::{Result, bail};
use std::collections::BTreeMap;

type Params = BTreeMap<String, String>;

pub(super) fn generator() -> String {
    store::hash(aios_database::model::generator_identity::generator_fingerprint().as_bytes())
}

pub(super) fn cache_key(
    route: &str,
    p: &Params,
    revision: &str,
    types: &[String],
) -> Result<String> {
    key_for(route, p, revision, types, &generator())
}

fn key_for(
    route: &str,
    p: &Params,
    revision: &str,
    types: &[String],
    generator: &str,
) -> Result<String> {
    let mut q = Params::new();
    let fields: &[&str] = match route {
        "node/versions" => &[
            "refno",
            "scope",
            "include_attributes",
            "since_sesno",
            "limit",
        ],
        "element/versions" | "model/versions" | "element/attribute-history" => {
            &["refno", "since_sesno", "limit"]
        }
        "node/versions/resolve" => &["refno", "scope", "at"],
        "node/history-manifest" => &["refno", "scope", "sesno", "base_sesno", "offset", "limit"],
        "node/history-tree" => &["refno", "scope", "sesno", "parent_refno", "offset", "limit"],
        "node/history-level" => &["refno", "sesno", "parent_refno", "offset", "limit"],
        "node/diff-summary" => &["refno", "scope", "a", "b", "include_attributes"],
        "element/attribute-diff" => &["refno", "a", "b"],
        "element/attributes-at" => &["refno", "sesno"],
        "model/history/geometry" => &["unit_refno", "sesno", "time", "manifest_revision"],
        _ => bail!("未登记的按需查询"),
    };
    for name in fields.iter().copied().chain([
        "dbnum",
        "archive_dbnum",
        "archive_sesno",
        "archive_base_sesno",
        "archive_a",
        "archive_b",
    ]) {
        if let Some(value) = p.get(name) {
            let canonical = match name {
                "refno" => aios_database::model::service::parse_refno(value)
                    .map(|r| format!("{}_{}", r.word0, r.word1))
                    .unwrap_or_else(|_| value.clone()),
                "unit_refno" | "parent_refno" => value.replace('/', "_"),
                "scope" if route == "node/versions/resolve" => match value.trim() {
                    "" => "self".into(),
                    name => name.into(),
                },
                "scope" if value == "self_only" => "self".into(),
                "at" => value.trim().into(),
                // Only normalize valid decimal strings. Never turn malformed input
                // into the key of an existing successful response.
                "offset" | "limit" | "dbnum" | "sesno" | "base_sesno" | "since_sesno" | "a"
                | "b"
                    if value.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    value
                        .parse::<u64>()
                        .map_or_else(|_| value.clone(), |n| n.to_string())
                }
                _ => value.clone(),
            };
            q.insert(name.into(), canonical);
        }
    }
    if fields.contains(&"scope") {
        q.entry("scope".into()).or_insert_with(|| {
            if route == "node/versions/resolve" {
                "self"
            } else {
                "subtree"
            }
            .into()
        });
    }
    if fields.contains(&"include_attributes") {
        q.entry("include_attributes".into())
            .or_insert_with(|| "false".into());
    }
    match route {
        "node/versions" | "element/versions" | "model/versions" | "element/attribute-history" => {
            let v = q
                .entry("limit".into())
                .or_insert_with(|| DEFAULT_LIMIT.to_string());
            if let Ok(n) = v.parse::<usize>() {
                *v = n.clamp(1, MAX_LIMIT).to_string()
            }
        }
        "node/history-tree" | "node/history-manifest" | "node/history-level" => {
            // The tree handler has a separate unpaged response when no paging fields are supplied.
            let paged = route != "node/history-tree"
                || ["parent_refno", "offset", "limit"]
                    .iter()
                    .any(|k| q.contains_key(*k));
            if paged {
                q.entry("offset".into()).or_insert_with(|| "0".into());
                q.entry("limit".into()).or_insert_with(|| {
                    if route == "node/history-level" {
                        "256"
                    } else {
                        "1000"
                    }
                    .into()
                });
            }
            // A supplied, validated revision on a first manifest page is redundant.
            // Its presence matters on continuations, initial-level and tree reads.
            let required = route == "node/history-tree"
                || q.contains_key("base_sesno")
                || q.contains_key("parent_refno")
                || q.get("offset").is_some_and(|o| o != "0")
                || (route == "node/history-level" && !q.contains_key("sesno"));
            if required && p.contains_key("revision") {
                q.insert("pinned".into(), "true".into());
            }
        }
        _ => {}
    }
    Ok(store::hash(&serde_json::to_vec(&(
        "history-v4",
        route,
        q,
        revision,
        types,
        generator,
    ))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(route: &str, fields: &[(&str, &str)]) -> String {
        let p = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        key_for(route, &p, "rev", &[], "g1").unwrap()
    }

    #[test]
    fn eight_equivalent_first_pages_share_an_identity() {
        let route = "node/history-manifest";
        let expected = key(
            route,
            &[("dbnum", "8000"), ("refno", "24384/46"), ("sesno", "711")],
        );
        for extra in [
            vec![],
            vec![("offset", "0")],
            vec![("limit", "1000")],
            vec![("x_unused", "a")],
            vec![("x_unused", "b")],
            vec![("revision", "rev"), ("refno", "=24384_46")],
            vec![("scope", "subtree")],
            vec![
                ("offset", "0"),
                ("limit", "1000"),
                ("revision", "rev"),
                ("a", "710"),
            ],
        ] {
            let mut args = vec![("dbnum", "8000"), ("refno", "24384_46"), ("sesno", "711")];
            args.extend(extra);
            assert_eq!(key(route, &args), expected);
        }
    }
    #[test]
    fn version_scope_paging_and_confirmation_fields_remain_distinct() {
        let p = Params::from([
            ("refno".into(), "24384/46".into()),
            ("sesno".into(), "711".into()),
        ]);
        let route = "node/history-manifest";
        let a = key_for(route, &p, "rev", &[], "g1").unwrap();
        for (field, value) in [
            ("dbnum", "1"),
            ("refno", "24384/47"),
            ("sesno", "709"),
            ("base_sesno", "709"),
            ("offset", "1"),
            ("limit", "2"),
            ("scope", "self"),
        ] {
            let mut q = p.clone();
            q.insert(field.into(), value.into());
            assert_ne!(key_for(route, &q, "rev", &[], "g1").unwrap(), a);
        }
        assert_ne!(
            key_for(route, &p, "rev", &["BRAN".into()], "g1").unwrap(),
            a
        );
        assert_ne!(key_for(route, &p, "rev", &[], "g2").unwrap(), a);
        assert_ne!(key_for(route, &p, "rev-new", &[], "g1").unwrap(), a);
        assert_ne!(
            key(route, &[("offset", "2")]),
            key(route, &[("offset", "2"), ("revision", "rev")])
        );
        assert_ne!(
            key("node/history-tree", &[]),
            key("node/history-tree", &[("limit", "1000")])
        );
        assert_ne!(
            key("node/history-tree", &[]),
            key("node/history-tree", &[("revision", "rev")])
        );
        for field in ["a", "b", "include_attributes", "scope"] {
            assert_ne!(
                key("node/diff-summary", &[]),
                key("node/diff-summary", &[(field, "1")])
            );
        }
        assert_eq!(
            key("node/versions", &[]),
            key(
                "node/versions",
                &[
                    ("scope", "subtree"),
                    ("include_attributes", "false"),
                    ("limit", "500")
                ]
            )
        );
        assert_eq!(
            key("node/versions/resolve", &[]),
            key("node/versions/resolve", &[("scope", "self")])
        );
        assert_ne!(
            key("model/history/geometry", &[("sesno", "711")]),
            key(
                "model/history/geometry",
                &[("sesno", "711"), ("time", "other")]
            )
        );
    }
}
