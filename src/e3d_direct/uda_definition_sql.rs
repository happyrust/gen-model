//! Shared SurrealQL rendering for UDA definitions; does not read or write storage.

use aios_core::RefU64;
use e3d_io::uda_catalog::UdaDefinition;

pub(super) fn uda_definition_upsert(definition: &UdaDefinition) -> String {
    let id = RefU64::from_two_nums(definition.refno.word0, definition.refno.word1);
    let name =
        serde_json::to_string(&format!(":{}", definition.name)).unwrap_or_else(|_| "\"\"".into());
    let value_type = serde_json::to_string(definition.value_type.as_deref().unwrap_or(""))
        .unwrap_or_else(|_| "\"\"".into());
    format!(
        "UPSERT UDA:{id} MERGE {{ UKEY: {}, UDNA: {name}, DYUDNA: {name}, UTYP: {value_type} }};",
        definition.key as i32
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use e3d_io::refno::RefNo;

    #[test]
    fn definition_upsert_keeps_escaped_names_and_empty_type() {
        let mut definition = UdaDefinition {
            refno: RefNo::new(7006, 32),
            owner: RefNo::new(7006, 1),
            key: u32::MAX,
            old_key: None,
            element_name: "/UDA/test".into(),
            name: r#"Inlet "A"\east"#.into(),
            dynamic_name: false,
            is_pseudo: false,
            value_type_hash: 0,
            value_type: None,
            length: 1,
            applicable_nouns: vec![],
            default_is_defined: false,
            default_type: None,
            default_mode: 0,
            default_text: None,
            default_real: None,
            default_location: None,
            default_attribute: None,
            default_expression: None,
        };

        assert_eq!(
            uda_definition_upsert(&definition),
            r#"UPSERT UDA:7006_32 MERGE { UKEY: -1, UDNA: ":Inlet \"A\"\\east", DYUDNA: ":Inlet \"A\"\\east", UTYP: "" };"#,
        );

        definition.value_type = Some("TEXT".into());
        assert_eq!(
            uda_definition_upsert(&definition),
            r#"UPSERT UDA:7006_32 MERGE { UKEY: -1, UDNA: ":Inlet \"A\"\\east", DYUDNA: ":Inlet \"A\"\\east", UTYP: "TEXT" };"#,
        );
    }
}
