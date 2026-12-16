use super::*;
use serde::Deserialize;
use serde_json::json;
use surrealdb::{
    Surreal,
    engine::any::{self, Any},
    types::Array,
};

async fn fixture() -> Result<Surreal<Any>> {
    let db = any::connect("mem://").await?;
    db.use_ns("fixture").use_db("compat").await?;
    Ok(db)
}

#[derive(Debug, Deserialize, PartialEq)]
struct Row {
    n: i64,
}

#[tokio::test]
async fn rows_keep_statement_and_field_cardinality() -> Result<()> {
    let db = fixture().await?;
    let mut res = db.query("RETURN []; RETURN [{n:1}]; RETURN [{n:2},{n:3}]; RETURN 4; RETURN [{n:5},{n:6}]; RETURN {n:7}").await?.check()?;
    assert_eq!(res.take_serde::<Option<Row>>(0)?, None);
    assert_eq!(res.take_serde::<Option<Row>>(1)?, Some(Row { n: 1 }));
    assert!(res.take_serde::<Option<Row>>(2).is_err());
    assert_eq!(res.take_serde::<Vec<i64>>(3)?, vec![4]);
    assert_eq!(res.take_serde::<Vec<i64>>((4, "n"))?, vec![5, 6]);
    assert_eq!(res.take_serde::<Option<i64>>((5, "n"))?, Some(7));
    assert_eq!(res.take_serde::<Vec<Row>>(19)?, Vec::new());
    assert_eq!(res.take_serde::<Option<Row>>(19)?, None);
    let mut res = db.query("RETURN [{n:8}]").await?.check()?;
    assert_eq!(res.take_serde::<Option<i64>>("n")?, Some(8));
    Ok(())
}

#[tokio::test]
async fn null_and_none_clear_optional_fields_without_hiding_wrong_types() -> Result<()> {
    let db = fixture().await?;
    let mut res = db
        .query("RETURN NULL; RETURN NONE; RETURN [NULL]; RETURN {a:NULL}; RETURN 3; RETURN NULL")
        .await?
        .check()?;
    for index in 0..3 {
        assert_eq!(res.take_serde::<Option<String>>(index)?, None);
    }
    assert_eq!(res.take_serde::<Option<String>>((3, "a"))?, None);
    assert!(res.take_serde::<Option<String>>(4).is_err());
    assert_eq!(res.take::<Value>(5)?, Value::Null);
    Ok(())
}

#[tokio::test]
async fn errors_keep_their_statement_and_do_not_hide_other_rows() -> Result<()> {
    let db = fixture().await?;
    let mut res = db
        .query("RETURN 1; THROW 'boom'; RETURN 3; RETURN 'bad number'")
        .await?;
    assert_eq!(res.take_serde::<Option<i64>>(0)?, Some(1));
    assert!(
        res.take_serde::<Vec<Row>>(1)
            .unwrap_err()
            .message()
            .contains("boom")
    );
    assert_eq!(res.take_serde::<Vec<i64>>(2)?, vec![3]);
    assert!(res.take_serde::<Option<i64>>(3).is_err());
    let err = db
        .query("SELECT * FROM missing_table")
        .await?
        .check()
        .unwrap_err();
    assert!(is_missing_table_error(&err), "{err:?}");
    assert!(!is_missing_table_error(&surrealdb::Error::internal(
        "connection lost".into()
    )));
    Ok(())
}

#[tokio::test]
async fn transaction_returns_counts_before_commit_and_rolls_back_on_error() -> Result<()> {
    let db = fixture().await?;
    let mut res = db
        .query("BEGIN; CREATE receipt:1 SET n = 9; RETURN {n:9}; COMMIT")
        .await?
        .check()?;
    assert_eq!(res.num_statements(), 4);
    assert_eq!(
        res.take_serde::<Option<Row>>(res.num_statements() - 2)?,
        Some(Row { n: 9 })
    );
    assert_eq!(res.take::<Value>(3)?, Value::None);
    assert!(
        db.query("BEGIN; UPDATE receipt:1 SET n = 10; CREATE receipt:1; COMMIT")
            .await?
            .check()
            .is_err()
    );
    let row: Option<Row> = db
        .query("SELECT n FROM receipt:1")
        .await?
        .check()?
        .take_serde(0)?;
    assert_eq!(row, Some(Row { n: 9 }));
    Ok(())
}

#[tokio::test]
async fn record_keys_survive_native_bindings_and_sql_literals() -> Result<()> {
    #[derive(Deserialize, Debug)]
    struct Link {
        rid: Thing,
    }
    let db = fixture().await?;
    let parent = Thing::new("pe", "24383_8201");
    assert_eq!(record_key_raw(&parent.key), "24383_8201");
    for rid in [
        parent.clone(),
        Thing::new("pe", "12"),
        Thing::new("pe", 12_i64),
        Thing::new("pe", "a`b:c /空"),
        Thing::new(
            "tree_idx",
            Array::from(vec![parent.into_value(), 3_i64.into_value()]),
        ),
    ] {
        let mut res = db
            .query(format!(
                "RETURN {{rid:$key}}; RETURN {}",
                record_id_to_sql(&rid)
            ))
            .bind(("key", rid.clone()))
            .await?
            .check()?;
        let link: Option<Link> = res.take_serde(0)?;
        assert_eq!(link.unwrap().rid, rid);
        assert_eq!(res.take::<Option<Thing>>(1)?, Some(rid));
    }
    Ok(())
}

#[tokio::test]
async fn typed_values_and_json_round_trip() -> Result<()> {
    #[derive(Deserialize)]
    struct Timestamp {
        ts: chrono::DateTime<chrono::Utc>,
        native: Vec<surrealdb::types::Datetime>,
    }
    let db = fixture().await?;
    let data = json!({"a":[true, null, "应保留原值", 5], "b":{"c": 0.25}});
    let mut res = db
        .query("RETURN NONE; RETURN NULL; RETURN $data; RETURN {ts:d'2026-01-02T03:04:05Z',native:[d'2026-01-02T03:04:05Z']}")
        .bind(("data", to_value(&data)?))
        .await?
        .check()?;
    assert_eq!(res.take_serde::<Option<Row>>(0)?, None);
    assert_eq!(
        res.take_serde::<Option<serde_json::Value>>(1)?,
        Some(json!(null))
    );
    assert_eq!(res.take_serde::<Option<serde_json::Value>>(2)?, Some(data));
    let row: Option<Timestamp> = res.take_serde(3)?;
    assert_eq!(
        row.as_ref().unwrap().native[0].to_rfc3339(),
        "2026-01-02T03:04:05+00:00"
    );
    assert_eq!(row.unwrap().ts.to_rfc3339(), "2026-01-02T03:04:05+00:00");
    Ok(())
}
