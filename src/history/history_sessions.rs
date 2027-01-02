//! Resolve a foreign design member against the actual timestamp of its
//! containing save. Pins live only for one snapshot. Both routes use the
//! same clock and never open another database at its latest session.
use super::element_versions::SessionSets;
use super::history_manifest::{check_revision, revision};
use super::unit_versions::UnitVersionsError as Error;
use crate::model::service::E3dModelService;
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::db_element::DbSet;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionPin {
    pub dbnum: u32,
    pub sesno: u32,
    pub revision: String,
    #[serde(skip_serializing_if="Option::is_none")]
    pub archive_sesno: Option<u32>,
}

fn missing(dbnum: u32, at: Option<i64>, reason: &str) -> Error {
    let range = at
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|t| t.to_rfc3339())
        .unwrap_or_else(|| "未知时间".into());
    let mut e = Error::new(
        "HISTORY_INCOMPLETE",
        format!("库 {dbnum} 在 {range} 的历史不可用，{reason}"),
    );
    e.detail = Some(serde_json::json!({"dbnum":dbnum,"at":range,"reason":reason}));
    e
}

// A clock rollback makes the interval spanning the reversal ambiguous.
// At or beyond the high-water mark, the chain again has a complete prefix.
// The last save in that prefix wins ties. An undecodable timestamp cannot
// supply proof that the selected prefix is complete.
pub(crate) fn match_time(dbnum: u32, chain: &[(u32, Option<i64>)], cutoff: Option<i64>) -> Result<u32, Error> {
    let at = cutoff.ok_or_else(|| missing(dbnum, cutoff, "来源保存无时间"))?;
    let mut found = None;
    let mut future = false;
    for &(sesno, stamp) in chain {
        let time = stamp.ok_or_else(|| missing(dbnum, cutoff, "会话链存在未知时间"))?;
        if time > at {
            future = true;
        } else if future {
            return Err(missing(dbnum, cutoff, "时间回退，无法确定保存边界"));
        } else {
            found = Some(sesno);
        }
    }
    found.ok_or_else(|| missing(dbnum, cutoff, "该时刻之前无可用保存"))
}

pub(crate) struct Snapshot<'a> {
    service: &'a E3dModelService,
    source: SessionPin,
    at: Option<i64>,
    pub set: Arc<DbSet>,
    pub foreign: BTreeMap<u32, SessionPin>,
    readers: BTreeMap<u32, SessionSets>,
}
impl<'a> Snapshot<'a> {
    pub fn new(
        service: &'a E3dModelService,
        set: Arc<DbSet>,
        dbnum: u32,
        sesno: u32,
        version: &str,
        at: Option<i64>,
    ) -> Self {
        Self {
            service,
            set,
            source: SessionPin {
                dbnum,
                sesno,
                revision: version.to_owned(),
                archive_sesno: None,
            },
            at,
            foreign: BTreeMap::new(),
            readers: BTreeMap::new(),
        }
    }

    pub fn ensure(&mut self, dbnum: u32) -> Result<(), Error> {
        if self.source.dbnum == dbnum || self.foreign.contains_key(&dbnum) {
            return Ok(());
        }
        let (file, db_type) = self
            .service
            .source_pin(dbnum)
            .map_err(|_| missing(dbnum, self.at, "不在当前 MDB"))?;
        if !db_type.eq_ignore_ascii_case("DESI") {
            return Err(missing(dbnum, self.at, "非设计库"));
        }
        let rev = revision(&file).map_err(|_| missing(dbnum, self.at, "无法读取来源版本"))?;
        let chain = session_chain(&file).map_err(|_| missing(dbnum, self.at, "无法读取会话链"))?;
        let times = chain
            .iter()
            .map(|s| (s.sesno, s.local_time().map(|t| t.timestamp())))
            .collect::<Vec<_>>();
        let sesno = match_time(dbnum, &times, self.at)?;
        let reader = SessionSets::open(self.service, dbnum)
            .map_err(|_| missing(dbnum, self.at, "无法打开历史库"))?;
        reader
            .attach(&self.set, sesno)
            .map_err(|_| missing(dbnum, self.at, "无法钉住保存"))?;
        check_revision(&file, &rev)?;
        self.readers.insert(dbnum, reader);
        self.foreign.insert(
            dbnum,
            SessionPin {
                dbnum,
                sesno,
                revision: rev,
                archive_sesno: Some(self.source.sesno),
            },
        );
        Ok(())
    }
    pub fn pin(&self, dbnum: u32) -> &SessionPin {
        if dbnum == self.source.dbnum {
            &self.source
        } else {
            &self.foreign[&dbnum]
        }
    }
    pub fn reader<'b>(&'b self, dbnum: u32, root: &'b SessionSets) -> &'b SessionSets {
        self.readers.get(&dbnum).unwrap_or(root)
    }
    pub fn verify(&self) -> Result<(), Error> {
        verify_pins(self.service, self.foreign.values())
    }
}

pub(crate) fn verify_pins<'a>(
    service: &E3dModelService,
    pins: impl Iterator<Item = &'a SessionPin>,
) -> Result<(), Error> {
    for pin in pins {
        let file = service.source_file(pin.dbnum).map_err(|_| {
            Error::new("SOURCE_CHANGED", format!("库 {} 已离开当前 MDB", pin.dbnum))
        })?;
        check_revision(file, &pin.revision)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_chains_and_rollback() {
        let a = [(5, Some(100)), (10, Some(180)), (15, Some(200))];
        let b = [
            (1, Some(89)),
            (5, Some(181)),
            (6, Some(181)),
            (15, Some(300)),
        ];
        assert_eq!(match_time(8000, &a, Some(180)).unwrap(), 10);
        assert_eq!(match_time(7999, &b, Some(180)).unwrap(), 1);
        assert_eq!(match_time(7999, &b, Some(181)).unwrap(), 6);
        assert!(match_time(7999, &b, Some(80)).is_err());
        assert!(match_time(7999, &b, None).is_err());
        assert!(match_time(7999, &[], Some(180)).is_err());
        assert!(match_time(7999, &[(1, None)], Some(180)).is_err());
        let rollback = [(5, Some(89)), (10, Some(200)), (11, Some(151))];
        assert!(match_time(7999, &rollback, Some(180)).is_err());
        assert_eq!(match_time(7999, &rollback, Some(201)).unwrap(), 11);
    }

    #[test]
    #[ignore = "requires isolated AMS"]
    fn ams_foreign_design_pin() {
        crate::init_host_bridges();
        let svc = super::super::historical_model::source_service().unwrap();
        let file = svc.source_file(8000).unwrap();
        let rev = revision(file).unwrap();
        let chain = session_chain(file).unwrap();
        let mut sets = SessionSets::open(&svc, 8000).unwrap();
        let stamp = chain.iter().find(|s| s.sesno == 1214).unwrap();
        let mut snap = Snapshot::new(
            &svc,
            sets.at(1214).unwrap(),
            8000,
            1214,
            &rev,
            stamp.local_time().map(|t| t.timestamp()),
        );
        let mut mapped = 0;
        for db in [7997, 7998, 7999] {
            if let Err(e) = snap.ensure(db) {
                println!("AMS db {db} {}", e.message);
                continue;
            }
            let pin = snap.pin(db);
            let saved = session_chain(svc.source_file(db).unwrap()).unwrap();
            let target = saved.iter().find(|s| s.sesno == pin.sesno).unwrap();
            assert!(target.local_time().unwrap() <= stamp.local_time().unwrap());
            println!(
                "AMS 8000/1214 -> {db}/{} {}",
                pin.sesno,
                target.rfc3339().unwrap()
            );
            mapped += 1;
        }
        assert!(mapped > 0);
        assert!(snap.ensure(99999999).is_err());
        snap.verify().unwrap();
        let mut stale = snap.foreign.values().next().unwrap().clone();
        stale.revision = "invalid".into();
        assert_eq!(
            verify_pins(&svc, std::iter::once(&stale)).unwrap_err().code,
            "SOURCE_CHANGED"
        );
    }

    #[test]
    fn a_foreign_member_moving_between_scopes_uses_both_save_clocks() {
        // Two independent design clocks. Foreign save 15 is later than
        // local save 15, and the same node is absent from the final tree.
        let foreign = [
            (3, Some(100)),
            (7, Some(120)),
            (9, Some(140)),
            (15, Some(180)),
        ];
        let owners = [(3, None), (7, Some(10)), (9, Some(12)), (15, None)];
        let actual = [(10, 110), (12, 130), (15, 150), (16, 190)].map(|(root, at)| {
            let session = match_time(7999, &foreign, Some(at)).unwrap();
            let owner = owners.iter().find(|row| row.0 == session).unwrap().1;
            (root, session, owner)
        });
        assert_eq!(
            actual,
            [
                (10, 3, None),
                (12, 7, Some(10)),
                (15, 9, Some(12)),
                (16, 15, None)
            ]
        );
        let reversed = match_time(7999, &foreign, Some(130)).unwrap();
        assert_eq!(reversed, 7);
    }

    // Verify the actual resolver against independent persisted histories,
    // including the period when the source is gone but the destination
    // element still exists. Both sides use the same controlled save instant.
    #[test]
    #[ignore = "requires the AMS transfer fixture and REPLAY_EVIDENCE"]
    fn ams_copy_delete_pinned_by_peer_clock() {
        use crate::model::service::parse_refno;
        crate::init_host_bridges();
        let dir = std::path::PathBuf::from(std::env::var_os("REPLAY_EVIDENCE").unwrap());
        let input: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("migration.json")).unwrap()).unwrap();
        let svc = super::super::historical_model::source_service().unwrap();
        let mut results = vec![];
        for (home, other, events) in [
            (
                "source",
                "destination",
                [
                    ("empty", "empty", false, false),
                    ("added", "empty", true, false),
                    ("removed", "added", false, true),
                    ("added", "empty", true, false),
                ],
            ),
            (
                "destination",
                "source",
                [
                    ("empty", "empty", false, false),
                    ("added", "removed", true, false),
                    ("removed", "removed", false, false),
                    ("added", "removed", true, false),
                ],
            ),
        ] {
            let number = |side: &str, field: &str| input[side][field].as_u64().unwrap() as u32;
            let id = |side: &str, field: &str| {
                parse_refno(input[side][field].as_str().unwrap()).unwrap()
            };
            let db = number(home, "db");
            let peer = number(other, "db");
            assert_ne!(db, peer);
            let file = svc.source_file(db).unwrap();
            let rev = revision(file).unwrap();
            let chain = session_chain(file).unwrap();
            for (here, there, in_home, in_peer) in events {
                let at = number(home, here);
                let other_at = number(other, there);
                let stamp = chain.iter().find(|s| s.sesno == at).unwrap();
                let mut sets = SessionSets::open(&svc, db).unwrap();
                let mut snap = Snapshot::new(
                    &svc,
                    sets.at(at).unwrap(),
                    db,
                    at,
                    &rev,
                    stamp.local_time().map(|t| t.timestamp()),
                );
                snap.ensure(peer).unwrap();
                snap.verify().unwrap();
                assert_eq!(snap.pin(peer).sesno, other_at);
                assert_ne!(at, other_at);
                for (side, expected) in [(home, in_home), (other, in_peer)] {
                    assert!(snap.set.element(id(side, "root")).exists().unwrap());
                    let zone = snap.set.element(id(side, "zone"));
                    let unit = id(side, "unit");
                    let leaf = id(side, "leaf");
                    assert_eq!(zone.member_refnos().unwrap().contains(&unit), expected);
                    assert_eq!(snap.set.element(unit).exists().unwrap(), expected);
                    assert_eq!(snap.set.element(leaf).exists().unwrap(), expected);
                    if expected {
                        assert_eq!(
                            snap.set.element(leaf).owner().unwrap().unwrap().refno(),
                            unit
                        );
                    }
                }
                results.push(serde_json::json!({"db":db,"at":at,"peer":peer,"mapped":other_at,"local_exists":in_home,"peer_exists":in_peer}));
            }
        }
        std::fs::write(
            dir.join("peer-pins.json"),
            serde_json::to_vec_pretty(&results).unwrap(),
        )
        .unwrap();
        println!("Verified {} pinned database pairs", results.len());
    }
}
